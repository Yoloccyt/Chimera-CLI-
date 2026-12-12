//! repo-wiki L5 工作流适配 —— `WorkflowPort` 的共享 DAG 内核消费方（x-23 Task 9）
//!
//! 对应架构层:L5 Knowledge（repo-wiki）
//!
//! # 位置与边界（x-23 歧义裁决 #2）
//! `ComputeBridge::route` 调用点在 **adapter 层**（本模块），不在共享内核——
//! 内核只收执行闭包，route 决策由本适配层注入，满足「ComputeBridge 唯一路由
//! 入口」铁律；共享内核（`nexus_compute::workflow`）零 L5/L7 业务类型。
//!
//! # 职责划分
//! - **内核管**:图校验/拓扑推进/优先级就绪队列/在飞窗口/绝对 deadline/取消
//!   双裁决/失败传播;
//! - **本层管**:领域映射（`NodeSpec`→节点上下文）、资源门（per-`ResourceClass`
//!   信号量,DbWrite=1 单写者纪律）、启动间隔 limiter（Io/Subprocess 间隔
//!   **待校准**,默认 ZERO=只限并发）、业务重试（只包 `Transient` /
//!   `DeadlineExceeded` 指数退避,`initial_backoff`/`max_backoff` 双界）、
//!   有界 `RunRegistry`（cancel/snapshot,**锁内不 await**）、审计与遥测。
//!
//! # 取消与幂等
//! - 取消 = 内核 drop future + 协作旗标（`WorkflowContext.cancelled`）双通道,
//!   不遗留 async 子任务（在飞集合由内核单所有者轮询）;
//! - 副作用任务（DbWrite 类）的幂等键 = `(run_id, node_id)` + 输入 digest 随
//!   审计落盘;重试语义由 handler 自证幂等（x-23 Task 10 装配真实写路径）。
//!
//! # LIVE 状态（x-23 Task 10）
//! 本端口 + `handler` 模块（WikiIngest/WikiSearch/WikiIndexRebuild/SkillLoad
//! 执行体）已由
//! L10 组合根 `WorkflowPlane` 装配，经 `chimera wiki --ingest/--skills/<query>`
//! 承载真实生产流量（GATED → LIVE 台账翻转随 Task 12 文档批同批落档）。

pub mod audit;
pub mod breaker;
pub mod chunked;
pub mod error_map;
pub mod gates;
pub mod handler;
pub mod registry;
pub mod state;
pub mod telemetry;

use crate::WikiError;
use crate::workflow::audit::{AuditEvent, NoopAuditWriter, SqliteAuditWriter, WorkflowAuditWriter, node_record, run_record};
use crate::workflow::breaker::{BreakerPolicy, FailureRateBreaker};
use crate::workflow::chunked::{CHUNKED_HANDLER_MISSING_PREFIX, CHUNKED_NO_CHUNKS, ChunkedCpuTask};
use crate::workflow::gates::{QueueWaitMetrics, ResourceGates};
use crate::workflow::registry::{IdempotencyKey, NodeTrack, RunHandle, RunRegistry, SnapshotData};
use crate::workflow::state::{NodeReport, RunReport};
use crate::workflow::telemetry::WorkflowTelemetry;
use nexus_compute::{DispatchPlan, TaskKind, bridge};
use nexus_compute::workflow::{BoxFuture, Commit, DagBuildError, DagConfig, DagDriver, DagExit, DagGraph, DagNode, ReadyEdit, ReadyOrderKind, Termination, run_dag};
use nexus_contracts::TaskPriority;
use nexus_contracts::workflow_contract::{BoxFuture as ContractBoxFuture, NodeId, NodeSpec, ResourceClass, WorkflowError, WorkflowKind, WorkflowNodeSnapshot, WorkflowNodeState, WorkflowOutput, WorkflowPort, WorkflowRunId, WorkflowRunState, WorkflowSnapshot, WorkflowSubmission, WorkflowTask};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

/// 端口配置（背压与资源界）
#[derive(Debug, Clone)]
pub struct WorkflowPortConfig {
    /// 有界 RunRegistry 容量（满载拒绝新提交 = 显式背压）
    pub max_runs: usize,
    /// 全局在飞节点窗口上限（内核 `DagConfig::max_parallel`）
    pub max_parallel: usize,
    /// 运行级绝对 deadline 上限（节点级 deadline 另由
    /// `NodeSpec::budget.max_duration` 在 future 内自裁）
    pub run_timeout: Duration,
    /// DbRead 并发上限
    pub db_read_concurrency: usize,
    /// Cpu 并发上限
    pub cpu_concurrency: usize,
    /// Io 并发上限
    pub io_concurrency: usize,
    /// Subprocess 并发上限
    pub subprocess_concurrency: usize,
    /// Io 相邻启动最小间隔（**待校准**,ZERO = 不限启动间隔,只限并发）
    pub io_start_interval: Duration,
    /// Subprocess 相邻启动最小间隔（**待校准**,ZERO = 不限启动间隔,只限并发）
    pub subprocess_start_interval: Duration,
    /// 优先级就绪队列防饥饿阈值（调度循环轮数;0 = 关闭）
    pub aging_tick_threshold: u64,
    /// Cpu 节点路由的 `TaskKind`（ComputeBridge 阈值表归因键）
    pub cpu_task_kind: TaskKind,
    /// 提交幂等键开关（**默认关**）
    ///
    /// WHY 默认关且必须显式开启：重复提交在网络重试 / 编排层重放场景下会产生
    /// 重复副作用（重复写库、重复发事件、重复计费），去重确实有价值；但去重
    /// 会让「同一份提交第二次调用」不再产生新运行，对既有调用方是**行为变更**。
    /// 默认关保证既有行为逐字等价、默认路径连摘要都不计算（零额外开销）。
    ///
    /// 本字段**不进** [`Self::validate`]：`false` 与 `true` 都是合法取值，
    /// 不存在需要 fail-closed 拒绝的非法配置。
    pub idempotency_enabled: bool,
    /// run 级重试预算（**默认 `0` = 不限**）
    ///
    /// # 计的是「重试」而不是「尝试」
    /// 第 1 次尝试不消耗预算；此后每进入一次「退避并重试」消耗 1。`max_attempts = 5`
    /// 的节点在预算为 0 时最多可发生 4 次重试，预算为 1 时只发生 1 次重试
    /// （共 2 次尝试）。
    ///
    /// # WHY 默认 0 = 不限
    /// 节点级 `RetryPolicy::max_attempts` 是既有语义；引入 run 级上限会改变
    /// 「重试到底跑几次」这一既有可观测行为。默认不限保证默认配置与重构前
    /// **逐字等价**（且默认路径连原子量都不碰）。
    ///
    /// # WHY 需要 run 级而非节点级
    /// 节点级上限只能防单个节点自旋，防不住「一个 DAG 里 20 个节点各自重试 3 次」
    /// 把已经劣化的下游打穿；run 级预算是整个运行共享的一份余量，先到先得。
    ///
    /// 本字段**不进** [`Self::validate`]：`0` 与任意 `u32` 都是合法取值。
    pub max_retry_budget: u32,
    /// per-class 失败率熔断策略（**默认 `None` = 不启用**）
    ///
    /// # WHY 默认 `None`
    /// 熔断会**拒绝**本会被执行的节点，是纯粹的 fail-closed 行为变更；默认不启用
    /// 保证默认配置与重构前逐字等价（默认路径连熔断器对象都不构造）。
    ///
    /// # WHY 是 port 级共享而非 per-run
    /// 熔断的价值在于跨运行保护已劣化的下游；per-run 每次重置等于没有熔断。
    ///
    /// # 校验
    /// `Some(policy)` 时 [`Self::validate`] **必须**调用 `policy.validate()` 并上抛
    /// 错误（不静默忽略）；策略的构造期 fail-closed 见 [`BreakerPolicy::new`]。
    pub breaker: Option<BreakerPolicy>,
    /// CPU 节点分块的工作单元上限（**默认 `0` = 退化为现状单闭包**）
    ///
    /// # WHY 默认 `0`
    /// `0` 表示「不分块」：CPU 节点仍走 [`run_cpu_via_bridge`] 的**单闭包**路径，
    /// 默认配置与重构前**逐字等价**（零额外开销、零行为变更）。
    ///
    /// # WHY `> 0` 必须由执行体显式 opt-in
    /// `run_cpu` 的入参是不透明字节，适配层不得擅自切分（详见
    /// [`crate::workflow::chunked`] 模块头）。因此 `> 0` 时该 kind 必须已注册
    /// [`ChunkedCpuTask`]，**未注册即 fail-closed 显式拒绝**——静默回退单闭包会让
    /// 「配了分块却没生效」在观测面上完全不可见。
    ///
    /// # 块间语义
    /// 每一块之间检查协作式取消旗标与绝对 deadline，并 `yield_now` 给内核一个真实的
    /// await/drop 点——这是「CPU 节点可取消」的唯一来源（块内是同步阻塞计算）。
    ///
    /// 本字段**不进** [`Self::validate`]：`0` 与任意正整数都是合法取值。
    pub cpu_chunk_size: usize,
}

impl Default for WorkflowPortConfig {
    fn default() -> Self {
        Self {
            max_runs: 64,
            max_parallel: 8,
            run_timeout: Duration::from_secs(300),
            db_read_concurrency: 8,
            cpu_concurrency: 8,
            io_concurrency: 8,
            subprocess_concurrency: 4,
            // 计划 §3.4:DbWrite/Cpu 默认只限并发;Io/Subprocess 启动间隔待校准
            io_start_interval: Duration::ZERO,
            subprocess_start_interval: Duration::ZERO,
            aging_tick_threshold: 256,
            cpu_task_kind: TaskKind::Generic,
            idempotency_enabled: false,
            // 0 = 不限：默认配置与重构前逐字等价
            max_retry_budget: 0,
            // None = 不启用熔断：默认配置与重构前逐字等价
            breaker: None,
            // 0 = 不分块：默认配置与重构前逐字等价（单闭包路径）
            cpu_chunk_size: 0,
        }
    }
}

impl WorkflowPortConfig {
    /// fail-closed 校验(与 [`crate::WikiConfig::validate`] 同哲学):非法值显式
    /// 拒绝,不静默 clamp。
    ///
    /// WHY:本配置的每一项都直接决定运行时资源面。`max_runs = 0` 会让
    /// `RunRegistry` 恒满,所有提交立刻被拒(背压退化成全拒);`max_parallel = 0`
    /// 会让内核在飞窗口为 0,DAG 永不推进;各类并发上限为 0 会让对应资源门
    /// 信号量恒不可 acquire(`ResourceGates::new` 今日用 `.max(1)` 静默兜底,
    /// 掩盖配置错误);`run_timeout = 0` 会让运行级 deadline 立刻触界。
    /// 这些都是「写错一个 0 就得到一个与预期完全不同、且不报错的系统」,
    /// 必须在校验面显式拒绝。
    ///
    /// WHY 不校验 `io_start_interval` / `subprocess_start_interval`:
    /// `Duration::ZERO` 是既有合法语义 —— 表示「只限并发、不限启动间隔」
    /// (见字段文档与 `ResourceGates::new` 的 `is_zero()` 分支),拒绝 ZERO
    /// 会把默认配置判为非法。
    ///
    /// WHY 不校验 `aging_tick_threshold`:该字段 `0` 表示**关闭**防饥饿
    /// (见字段文档与 `build_graph_and_nodes` 的注释),是合法语义。
    ///
    /// WHY 不校验 `max_retry_budget` / `idempotency_enabled` / `breaker` /
    /// `cpu_chunk_size`:
    /// 前两者 `0` / `false` 分别是「不限」「关闭」的合法语义;`breaker` 为
    /// `Some(_)` 时其非法性由 `BreakerPolicy::new` 的类型级 fail-closed 与本方法
    /// 内的 `policy.validate()` 复检承担,不在本层重复判定;`cpu_chunk_size` 的 `0`
    /// 是「不分块」的合法语义,任意正整数同样合法（未注册执行体的拒绝发生在运行期
    /// 分派面,不在配置面）。
    ///
    /// 本方法只读配置,不触碰 `ResourceGates` 或任何运行时状态。
    pub fn validate(&self) -> Result<(), WikiError> {
        if self.max_runs < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.max_runs 必须 >= 1,实际为 {}",
                self.max_runs
            )));
        }
        if self.max_parallel < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.max_parallel 必须 >= 1,实际为 {}",
                self.max_parallel
            )));
        }
        if self.run_timeout.is_zero() {
            return Err(WikiError::InvalidInput(
                "workflow.run_timeout 必须 > 0,实际为 0".to_string(),
            ));
        }
        if self.db_read_concurrency < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.db_read_concurrency 必须 >= 1,实际为 {}",
                self.db_read_concurrency
            )));
        }
        if self.cpu_concurrency < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.cpu_concurrency 必须 >= 1,实际为 {}",
                self.cpu_concurrency
            )));
        }
        if self.io_concurrency < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.io_concurrency 必须 >= 1,实际为 {}",
                self.io_concurrency
            )));
        }
        if self.subprocess_concurrency < 1 {
            return Err(WikiError::InvalidInput(format!(
                "workflow.subprocess_concurrency 必须 >= 1,实际为 {}",
                self.subprocess_concurrency
            )));
        }
        // 熔断策略必须显式复检并上抛：非法策略若被静默忽略，运维侧看到的是
        // 「配了熔断」而运行时其实一次都没熔断（或恒熔断）——比没配更危险。
        if let Some(policy) = self.breaker.as_ref() {
            policy.validate()?;
        }
        Ok(())
    }
}

/// 优先级 → u8 排名（Low < Medium < High < Critical）
pub(super) fn priority_rank(priority: TaskPriority) -> u8 {
    match priority {
        TaskPriority::Low => 0,
        TaskPriority::Medium => 1,
        TaskPriority::High => 2,
        TaskPriority::Critical => 3,
    }
}

tokio::task_local! {
    /// 当前节点的计算桥归因键；仅在 handler 执行 future 的作用域内可见。
    static NODE_CPU_TASK_KIND: TaskKind;
    /// 当前节点执行作用域的「最近一次 `WikiError` 稳定错误码」捕获槽。
    static NODE_ERROR_CODE: Arc<Mutex<Option<&'static str>>>;
}

/// handler 读取本节点计算桥归因键；直接单测等无作用域场景回退 Generic。
pub(super) fn current_cpu_task_kind() -> TaskKind {
    NODE_CPU_TASK_KIND
        .try_with(|kind| *kind)
        .unwrap_or(TaskKind::Generic)
}

/// 在当前节点执行作用域登记本次失败的稳定错误码（供审计/遥测按码分桶）。
///
/// # WHY 走 task-local 旁路
/// L0 `WorkflowTask` 的返回类型固定为 `Result<WorkflowOutput, WorkflowError>`，
/// 而 `WorkflowError` 信封**不携带**稳定码——`error_map.rs` 是信封映射的唯一
/// 真值源且受「零行为变更」承诺约束（`tests/workflow_error_map_parity.rs`
/// 逐变体对拍 payload），不允许把码塞进 payload；`WorkflowContext` 同为 L0
/// 契约，也没有本层可用的旁路槽位。于是错误码只能在 handler 侧 `WikiError`
/// 仍存活的那一刻登记，再由 `execute` 在同一节点 future 的作用域外读回。
/// 与 `NODE_CPU_TASK_KIND` 同款理由：作用域只覆盖本节点 future，无进程全局状态。
///
/// # WHY `try_with` 而非 `with`
/// handler 也可能在 rayon 线程（`run_cpu_via_bridge` 的 `DispatchPlan::Rayon`）
/// 或直接单测里运行，那里没有本作用域；必须静默降级为「无码」而不是 panic。
pub(super) fn record_error_code(code: &'static str) {
    let _ = NODE_ERROR_CODE.try_with(|slot| {
        let mut guard = slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(code);
    });
}

/// 节点执行上下文（`DagNode` 载荷）
pub(super) struct NodeCtx {
    pub(super) spec: NodeSpec,
    /// 节点输入正文（审计只留 digest;正文走本通道）
    pub(super) input: Arc<Vec<u8>>,
    /// 领域执行体（Task 8 契约双入口）
    pub(super) handler: Arc<dyn WorkflowTask>,
    /// 已消耗尝试次数（future 写入,commit 读取——内核 Deadline 归因用）
    pub(super) attempts: Arc<AtomicU32>,
}

/// 驱动共享面（内核 `DagDriver::Shared`）
pub(super) struct WikiShared {
    pub(super) gates: Arc<ResourceGates>,
    pub(super) audit: Arc<dyn WorkflowAuditWriter>,
    pub(super) telemetry: Arc<WorkflowTelemetry>,
    /// 协作式取消旗标（`WorkflowContext.cancelled` 的共享源）
    pub(super) cancelled: Arc<AtomicBool>,
    /// per-run 内核取消令牌的共享副本（资源门等待自身也要响应取消）
    pub(super) cancel: CancellationToken,
    pub(super) run_id: WorkflowRunId,
    pub(super) cpu_task_kind: TaskKind,
    /// 与 [`WikiState::snapshot`] **同一个 `Arc`**（不得改成两份）
    ///
    /// WHY 放进共享面：节点 future 要把排队等待时长写回本节点的 track，而
    /// `DagDriver::execute` 只拿得到 `Shared`（`State` 是驱动独占的可变借用）。
    /// 两份快照会让「等待度量」与「终态快照」分叉成两个真值源。
    pub(super) snapshot: Arc<Mutex<SnapshotData>>,
    /// 完成标记（`RunRegistry` 满载驱逐的判定依据;终局记账置位）
    pub(super) finished: Arc<AtomicBool>,
    /// DAG 标识（运行终局审计行用）
    pub(super) dag_id: String,
    /// 受理时刻（RFC 3339;运行终局审计行用）
    pub(super) started_at: String,
    /// 节点总数（运行终局审计行用）
    pub(super) node_total: u32,
    /// run 级重试预算**余量**（由 `config.max_retry_budget` 初始化;run 结束即弃）
    ///
    /// WHY per-run：预算回答的是「这一次运行还能再打下游几次」，跨运行累计会把
    /// 两次互不相干的运行耦合成同一个计数器。
    pub(super) retry_budget: Arc<AtomicU32>,
    /// run 级重试预算**上限**（不可变;`0` = 不限）
    ///
    /// WHY 与余量分开存：余量会随消耗递减，单独看它无法区分「本来就是 0 = 不限」
    /// 与「已经扣到 0 = 耗尽」；上限是不变量，只有它能回答「要不要检查预算」。
    /// 上限为 `0` 时整条预算路径**完全不执行**（零原子操作、零行为变更）。
    pub(super) retry_budget_limit: u32,
    /// per-class 失败率熔断器（port 级共享；`None` = 不启用）
    ///
    /// WHY 随 `WikiShared` 传给节点 future：`execute` 只能拿到 `Shared`，而熔断
    /// 判定必须发生在资源门**之前**（否则熔断期内仍会占住 permit）。
    pub(super) breaker: Option<Arc<FailureRateBreaker>>,
    /// 分块 CPU 执行体注册表（与端口**同一个 `Arc`**，不得改成两份）
    ///
    /// WHY 放进共享面：节点 future 只能拿到 `Shared`，而分块分派必须查到端口级
    /// 注册表；两份表会让「注册在端口、读取在 future」分叉成两个真值源。
    pub(super) chunked: Arc<Mutex<HashMap<WorkflowKind, Arc<dyn ChunkedCpuTask>>>>,
    /// CPU 节点分块的工作单元上限（`0` = 不分块，逐字走现状单闭包路径）
    pub(super) cpu_chunk_size: usize,
}

/// 驱动记账面（内核 `DagDriver::State`）
pub(super) struct WikiState {
    pub(super) snapshot: Arc<Mutex<SnapshotData>>,
}

/// 节点视图别名（`DagNode` 载荷 = L5 节点执行上下文）
pub(super) type DagNodes = Vec<DagNode<NodeId, NodeCtx>>;

/// L5 领域驱动（单元结构）
pub(super) struct WikiDriver;

impl<'a> DagDriver<'a, NodeId, NodeCtx, WorkflowOutput, WorkflowError> for WikiDriver {
    type Fut = BoxFuture<'a, Termination<WorkflowOutput, WorkflowError>>;
    type Shared = WikiShared;
    type State = WikiState;

    fn pick(
        _shared: &'a Self::Shared,
        _state: &mut Self::State,
        ready: &mut ReadyEdit<'_>,
        _in_flight: usize,
    ) -> Option<usize> {
        ready.pop()
    }

    fn admit(
        _shared: &'a Self::Shared,
        _state: &mut Self::State,
        _idx: usize,
        _node: &'a DagNode<NodeId, NodeCtx>,
        _in_flight: usize,
    ) -> Result<bool, WorkflowError> {
        // 资源 permit 在节点 future 内获取(§3.4:future 由同一调度循环轮询,
        // 无「线程先拿 permit 再 push」死锁模式);本层无派发前准入。
        Ok(false)
    }

    fn execute(
        shared: &'a Self::Shared,
        _state: &mut Self::State,
        _idx: usize,
        node: &'a DagNode<NodeId, NodeCtx>,
    ) -> Self::Fut {
        let ctx = &node.data;
        let spec = ctx.spec.clone();
        let node_id = node.id.clone();
        let input = Arc::clone(&ctx.input);
        let handler = Arc::clone(&ctx.handler);
        let attempts_counter = Arc::clone(&ctx.attempts);
        let sink = shared.sink();
        let gates = Arc::clone(&shared.gates);
        let cancelled = Arc::clone(&shared.cancelled);
        let run_cancel = shared.cancel.clone();
        let snapshot = Arc::clone(&shared.snapshot);
        let telemetry = Arc::clone(&shared.telemetry);
        let cpu_task_kind = shared.cpu_task_kind;
        let retry_budget = Arc::clone(&shared.retry_budget);
        let retry_budget_limit = shared.retry_budget_limit;
        let breaker = shared.breaker.clone();
        let chunked = Arc::clone(&shared.chunked);
        let cpu_chunk_size = shared.cpu_chunk_size;
        // 调度 span(P2-4):静态字段建 span 时写入;attempt 与 permit_wait_ms
        // 只有进入 future 后才可知,故声明为 Empty 再动态 record。
        let span = node_span(shared, &node_id, &spec);
        let span_inner = span.clone();
        Box::pin(
            async move {
                // 前置熔断判定：**必须先于资源门**——否则熔断期内仍会占住 permit，
                // 把「拒绝」变成「排队」。
                if let Err(error) = breaker_precheck(breaker.as_ref(), &spec, &telemetry, &sink) {
                    return Termination::Completed(Err(error));
                }
                // 资源门(per-class 信号量,permit 覆盖整个节点执行区间)+ 启动间隔
                // limiter(Io/Subprocess 待校准;默认 ZERO 关闭);两段等待如实计时。
                let (_permit, wait) = match gates.acquire(spec.resource, &run_cancel).await {
                    Ok(acquired) => acquired,
                    // limiter 等待被取消:此前该路径零终态审计行(见 `cancel_exit` doc)
                    Err(WorkflowError::Cancelled) => return cancel_exit(&sink, &spec, 0),
                    Err(error) => return Termination::Completed(Err(error)),
                };
                // 排队等待可观测(P2-4 span 字段口径不变:permit + limiter 合计)
                record_queue_wait(&span_inner, &telemetry, &snapshot, &node_id, &spec, &wait);

                // 业务重试环:只包 Transient / DeadlineExceeded,指数退避双界。
                // 共享内核不实现通用 retry(brief Step 5)——重试只包在节点 future 外层。
                let max_attempts = spec.retry.max_attempts.max(1);
                let mut backoff = spec.retry.initial_backoff;
                let mut last_error = WorkflowError::Permanent("unattempted".into());
                for attempt in 1..=max_attempts {
                    if cancelled.load(Ordering::Relaxed) {
                        // 重试环顶部早退:已消耗尝试数 = `attempt - 1`(见 `cancel_exit` doc)
                        return cancel_exit(&sink, &spec, attempt - 1);
                    }
                    attempts_counter.store(attempt, Ordering::Relaxed);
                    span_inner.record("attempt", attempt);
                    let context = attempt_context(&cancelled, &spec, attempt);
                    let started = Instant::now();
                    let (result, error_code) = run_one_attempt(
                        &spec,
                        &handler,
                        &input,
                        &context,
                        cpu_task_kind,
                        &chunked,
                        cpu_chunk_size,
                    )
                    .await;
                    let duration_ms = started.elapsed().as_millis() as u64;
                    // 只统计 handler 结果：内核级 Deadline / Cancelled 终止不经本路径
                    // （节点 future 被 drop），不计入窗口——否则取消会伪装成下游劣化。
                    if let Some(breaker) = breaker.as_ref() {
                        breaker.record(spec.resource, result.is_ok());
                    }
                    match result {
                        Ok(output) => {
                            // 观测三字段与审计行**同源**：同一个 `duration_ms` /
                            // `None` 码 / `output.output_digest` 同时写审计与 track。
                            return finish_success(
                                &snapshot,
                                &node_id,
                                &spec,
                                &sink,
                                attempt,
                                duration_ms,
                                output,
                            );
                        }
                        Err(error) => {
                            // 自报取消归一:不耗预算/不进退避/不记 retry_wait(见 `cancel_exit` doc)
                            if matches!(error, WorkflowError::Cancelled) {
                                return cancel_exit(&sink, &spec, attempt);
                            }
                            last_error = error.clone();
                            let (retryable, exhausted, state) =
                                failure_verdict(&error, attempt, max_attempts);
                            // run 级预算判定同样**先于记账**:预算耗尽是终态失败,
                            // 本跳必须记 "failed" 而非 "retry_wait"(否则观测面会把
                            // 一次调度决策误读成"还在等下一次重试")。
                            // 上限为 0 = 不限时短路在第二个条件上 ⇒ 默认路径零行为变更。
                            if retryable
                                && !exhausted
                                && retry_budget_limit > 0
                                && !consume_retry_budget(&retry_budget)
                            {
                                return budget_exhausted_exit(
                                    &snapshot,
                                    &node_id,
                                    &spec,
                                    &sink,
                                    &telemetry,
                                    attempt,
                                    duration_ms,
                                );
                            }
                            // 只有 `WikiError` 归因的失败才有稳定码;handler 直接
                            // 构造的 `WorkflowError`（取消/超时/输入解析等）落 None。
                            record_node_observation(
                                &snapshot,
                                &node_id,
                                Some(duration_ms),
                                error_code,
                                None,
                            );
                            record_failed_attempt(
                                &sink,
                                &spec,
                                state,
                                attempt,
                                duration_ms,
                                &error,
                                error_code,
                            );
                            if !retryable || exhausted {
                                return Termination::Completed(Err(error));
                            }
                            // 指数退避(双界封顶),取消即由内核 drop 中断
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff.saturating_mul(2)).min(spec.retry.max_backoff);
                        }
                    }
                }
                Termination::Completed(Err(last_error))
            }
            .instrument(span),
        )
    }

    fn commit(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        node: &'a DagNode<NodeId, NodeCtx>,
        result: Termination<WorkflowOutput, WorkflowError>,
        _completed_before: usize,
    ) -> Commit<NodeId, WorkflowError> {
        let attempts = node.data.attempts.load(Ordering::Relaxed);
        // 调度 span(P2-4):commit 是同步回调,用 enter 覆盖整个记账区间
        let span = tracing::debug_span!(
            "wiki_workflow_commit",
            run_id = %shared.run_id,
            node_id = %node.id,
            kind = %kind_wire(node.data.spec.kind),
            resource = ?node.data.spec.resource,
            attempt = attempts,
        );
        let _span_guard = span.enter();
        // 终态遥测/审计的 Completed 分支由节点 future 自行记录(它持有尝试次数/
        // 耗时/digest);commit 只补内核 Deadline/Cancelled 两个 future 不可见的分支。
        //
        // SubTask 5.7 语义修正:节点**自报** `Err(WorkflowError::Cancelled)` 与内核
        // drop 节点 future 归一为同一个终态语义 `cancelled`。改动前自报取消被一律
        // 按信封归类为 `"failed"`,与内核 drop 路径不一致 ⇒ 节点/运行终态**取决于
        // 竞态**。终态审计行由节点 future 侧的 `cancel_exit` 负责,本分支**不补行**
        // (避免双写),只翻快照终态并 `Halt`。
        let (terminal_state, error) = match &result {
            Termination::Completed(Ok(_)) => ("succeeded", None),
            Termination::Completed(Err(WorkflowError::Cancelled)) => ("cancelled", None),
            Termination::Completed(Err(error)) => ("failed", Some(error.to_string())),
            Termination::Deadline => ("failed", Some("workflow deadline exceeded".into())),
            Termination::Cancelled => ("cancelled", None),
        };
        // 快照记账(短临界区,锁内无 await)
        {
            let mut snapshot = state.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(track) = snapshot.nodes.get_mut(&node.id) {
                track.attempts = attempts.max(track.attempts);
                match terminal_state {
                    "succeeded" => track.state = WorkflowNodeState::Succeeded,
                    "failed" => {
                        track.state = WorkflowNodeState::Failed;
                        track.error = error.clone();
                    }
                    "cancelled" => track.state = WorkflowNodeState::Cancelled,
                    _ => {}
                }
            }
        }
        match result {
            Termination::Completed(Ok(_)) => Commit::Advance,
            // 自报取消:与内核 `Termination::Cancelled` 分支同款 `Halt`(停止调度),
            // 终态行已由节点 future 侧的 `cancel_exit` 写入,此处**不得**再补行。
            Termination::Completed(Err(WorkflowError::Cancelled)) => Commit::Halt,
            Termination::Completed(Err(_error)) => Commit::PropagateFailure,
            Termination::Deadline => {
                // 运行级 deadline 触界:节点标 DeadlineExceeded 并审计,失败传播
                shared.sink().record_node(
                    &node.data.spec,
                    "failed",
                    attempts.max(1),
                    None,
                    None,
                    Some("workflow deadline exceeded".to_string()),
                    // 内核级终止不经 handler,无 `WikiError` 归因 ⇒ 无稳定码
                    None,
                );
                Commit::PropagateFailure
            }
            Termination::Cancelled => {
                shared.sink().record_node(
                    &node.data.spec,
                    "cancelled",
                    attempts.max(1),
                    None,
                    None,
                    None,
                    None,
                );
                Commit::Halt
            }
        }
    }

    fn blocked(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        remaining: &[&'a DagNode<NodeId, NodeCtx>],
    ) {
        let cancelled = shared.cancelled.load(Ordering::Relaxed);
        let mut snapshot = state.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        for node in remaining {
            let terminal = if cancelled {
                WorkflowNodeState::Cancelled
            } else {
                WorkflowNodeState::Skipped
            };
            if let Some(track) = snapshot.nodes.get_mut(&node.id) {
                if matches!(
                    track.state,
                    WorkflowNodeState::Pending | WorkflowNodeState::Ready
                ) {
                    track.state = terminal;
                }
            }
            shared.telemetry.record_node_finished(
                &kind_wire(node.data.spec.kind),
                if cancelled { "cancelled" } else { "skipped" },
            );
            shared.audit.submit(AuditEvent::Node(node_record(
                shared.run_id.as_str(),
                node.id.as_str(),
                &kind_wire(node.data.spec.kind),
                if cancelled { "cancelled" } else { "skipped" },
                node.data.attempts.load(Ordering::Relaxed),
                &node.data.spec.input_digest,
                None,
                None,
                None,
                None,
                // 未派发节点从未执行过 handler ⇒ 不存在 `WikiError` 归因
                None,
            )));
        }
    }
}

/// run 级重试预算耗尽的**唯一**文案（审计行与返回错误面共用同一字面量）。
///
/// WHY 提常量而非两处各写一遍：测试与观测面按稳定前缀匹配这句文案；两处各写
/// 一份时，改写其中一处就会让「预算耗尽」在审计面与错误面分裂成两种归因。
const RETRY_BUDGET_EXHAUSTED: &str = "retry budget exhausted";

/// 前置熔断判定（**必须先于资源门**）。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 逼近 200 行红线（`scripts/audit_fnlen.py`）；判定 + 拒绝
/// 记账是一个自洽的整体（拒绝发生在任何 handler 执行之前 ⇒ 尝试数为 0、无稳定码），
/// 内联在 future 里只会让重试环离红线更近。
///
/// # WHY 先于资源门
/// 否则熔断期内仍会占住 permit，把「拒绝」变成「排队」——被拒节点因此还会产生一条
/// permit 等待样本，让观测面把「下游已劣化」误读成「资源门饱和」。
///
/// `breaker` 为 `None`（默认）时整段不执行，零开销、零行为变更。
fn breaker_precheck(
    breaker: Option<&Arc<FailureRateBreaker>>,
    spec: &NodeSpec,
    telemetry: &WorkflowTelemetry,
    sink: &AuditSink,
) -> Result<(), WorkflowError> {
    let Some(breaker) = breaker else {
        return Ok(());
    };
    match breaker.check(spec.resource) {
        Ok(()) => Ok(()),
        Err(open) => {
            telemetry.breaker_rejections.inc();
            let message = open.to_string();
            sink.record_node(
                spec,
                "failed",
                // 判定发生在任何尝试之前 ⇒ 已消耗尝试数为 0
                0,
                None,
                None,
                Some(message.clone()),
                // 适配层合成失败,无 `WikiError` 归因 ⇒ 无稳定码
                None,
            );
            Err(WorkflowError::Permanent(message))
        }
    }
}

/// 原子扣减一次 run 级重试预算；`false` = 余量为 0，预算耗尽。
///
/// # WHY 用 `fetch_update` 而非 `load` + `store`
/// 同一 run 内多个节点 future 可能并发进入「退避并重试」。读改写必须原子，
/// 否则两个节点会各自读到余量 1 并各扣一次——预算是 1 却放行了 2 次重试。
fn consume_retry_budget(budget: &AtomicU32) -> bool {
    budget
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |remaining| {
            remaining.checked_sub(1)
        })
        .is_ok()
}

/// 把一次尝试的观测三字段写回节点 track（短临界区，**锁内无 await**）。
///
/// # WHY 与 `sink.record_node` 成对调用
/// `error_code` 必须与审计行**同源**：报告面与审计面若各自推断一次，改写其中一处
/// 就会让两条观测链对同一节点给出不同的码。故本函数与 `sink.record_node` 收**同一
/// 组实参**，由调用点保证同源。
///
/// # WHY 抽出来
/// 重试环的三个记账分支（成功 / 预算耗尽 / 失败或重试等待）都要写同一组字段；内联
/// 三遍既让 `execute` 逼近 200 行红线，也让「漏写其中一个分支」变成静默缺口。
fn record_node_observation(
    snapshot: &Arc<Mutex<SnapshotData>>,
    node_id: &NodeId,
    duration_ms: Option<u64>,
    error_code: Option<&str>,
    output_digest: Option<&str>,
) {
    let mut data = snapshot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(track) = data.nodes.get_mut(node_id) {
        track.duration_ms = duration_ms;
        track.error_code = error_code.map(str::to_string);
        track.output_digest = output_digest.map(str::to_string);
    }
}

/// 构造节点调度 span（P2-4）。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 贴 200 行红线（`scripts/audit_fnlen.py`）；span 的静态字段
/// 清单与重试环的执行逻辑无耦合，内联在 future 里只会让重试环离红线更近。
///
/// # 字段口径
/// `attempt` / `permit_wait_ms` 声明为 `Empty`，由 [`record_queue_wait`] 与重试环在
/// 进入 future 后动态 `record`（建 span 时二者尚不可知）。
fn node_span(shared: &WikiShared, node_id: &NodeId, spec: &NodeSpec) -> tracing::Span {
    tracing::debug_span!(
        "wiki_workflow_node",
        run_id = %shared.run_id,
        node_id = %node_id,
        kind = %kind_wire(spec.kind),
        resource = ?spec.resource,
        attempt = tracing::field::Empty,
        permit_wait_ms = tracing::field::Empty,
    )
}

/// 失败跳的调度裁决 —— `(可重试, 尝试已耗尽, 本跳审计行状态)`。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 贴 200 行红线（`scripts/audit_fnlen.py`）；三条判定同源于
/// 同一个 `error` 与 `attempt`，内联只会让重试环离红线更近。
fn failure_verdict(
    error: &WorkflowError,
    attempt: u32,
    max_attempts: u32,
) -> (bool, bool, &'static str) {
    let retryable = matches!(
        error,
        WorkflowError::Transient(_) | WorkflowError::DeadlineExceeded
    );
    // 判定先于记账:重试耗尽的最后一跳必须记 "failed"——
    // 否则审计/遥测末行滞留 "retry_wait",观测面与快照面分叉
    let exhausted = attempt >= max_attempts;
    let state = if retryable && !exhausted {
        "retry_wait"
    } else {
        "failed"
    };
    (retryable, exhausted, state)
}

/// 构造单跳的 `WorkflowContext`（协作取消旗标 + 绝对 deadline + 尝试序号）。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 贴 200 行红线（`scripts/audit_fnlen.py`）；上下文构造是一次
/// 尝试的固定前置，内联只会让重试环离红线更近。
fn attempt_context(
    cancelled: &Arc<AtomicBool>,
    spec: &NodeSpec,
    attempt: u32,
) -> nexus_contracts::workflow_contract::WorkflowContext {
    nexus_contracts::workflow_contract::WorkflowContext {
        cancelled: Arc::clone(cancelled),
        deadline: Instant::now() + spec.budget.max_duration,
        attempt,
    }
}

/// 排队等待记账 —— span 字段 / 等待直方图 / 节点 track 三处**同一个** `wait` 样本。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 贴 200 行红线（`scripts/audit_fnlen.py`）；三处记账是一个
/// 自洽的整体（样本同源），内联在 future 里只会让重试环离红线更近。
///
/// # 锁纪律
/// 节点 track 写入是短临界区，**锁内无 await**。
fn record_queue_wait(
    span: &tracing::Span,
    telemetry: &WorkflowTelemetry,
    snapshot: &Arc<Mutex<SnapshotData>>,
    node_id: &NodeId,
    spec: &NodeSpec,
    wait: &QueueWaitMetrics,
) {
    span.record("permit_wait_ms", wait.total_wait_ms);
    telemetry.record_permit_wait(&resource_wire(spec.resource), wait.total_wait_ms);
    // 等待时长写回节点 track(短临界区,锁内无 await)
    let mut data = snapshot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(track) = data.nodes.get_mut(node_id) {
        track.permit_wait_ms = Some(wait.permit_wait_ms);
        track.limiter_wait_ms = Some(wait.limiter_wait_ms);
    }
}

/// 成功跳的终态出口 —— 观测三字段与审计行**同源**记账后返回 `Completed(Ok)`。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 贴 200 行红线（`scripts/audit_fnlen.py`）；成功跳的
/// 「观测 + 审计 + 终态」是一个自洽整体，内联只会让重试环离红线更近。
fn finish_success(
    snapshot: &Arc<Mutex<SnapshotData>>,
    node_id: &NodeId,
    spec: &NodeSpec,
    sink: &AuditSink,
    attempt: u32,
    duration_ms: u64,
    output: WorkflowOutput,
) -> Termination<WorkflowOutput, WorkflowError> {
    record_node_observation(
        snapshot,
        node_id,
        Some(duration_ms),
        None,
        Some(output.output_digest.as_str()),
    );
    sink.record_node(
        spec,
        "succeeded",
        attempt,
        Some(&output),
        Some(duration_ms),
        None,
        None,
    );
    Termination::Completed(Ok(output))
}

/// run 级重试预算耗尽跳的终态出口 —— 记 `"failed"` 并返回 `Permanent`。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 贴 200 行红线（`scripts/audit_fnlen.py`）；预算耗尽跳的
/// 「计数 + 观测 + 审计 + 终态」是一个自洽整体，内联只会让重试环离红线更近。
fn budget_exhausted_exit(
    snapshot: &Arc<Mutex<SnapshotData>>,
    node_id: &NodeId,
    spec: &NodeSpec,
    sink: &AuditSink,
    telemetry: &WorkflowTelemetry,
    attempt: u32,
    duration_ms: u64,
) -> Termination<WorkflowOutput, WorkflowError> {
    telemetry.retry_budget_exhausted.inc();
    record_node_observation(snapshot, node_id, Some(duration_ms), None, None);
    sink.record_node(
        spec,
        "failed",
        attempt,
        None,
        Some(duration_ms),
        Some(RETRY_BUDGET_EXHAUSTED.to_string()),
        // 适配层合成失败,无 `WikiError` 归因 ⇒ 无稳定码
        None,
    );
    Termination::Completed(Err(WorkflowError::Permanent(RETRY_BUDGET_EXHAUSTED.into())))
}

/// 失败 / 重试等待跳的审计行记账（无产出 ⇒ `output` / `artifacts` 恒 `None`）。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 贴 200 行红线（`scripts/audit_fnlen.py`）；失败面审计行的
/// 形状（无产出、耗时 + 文案 + 可选稳定码）是一组固定列，内联只会让重试环离红线
/// 更近。
fn record_failed_attempt(
    sink: &AuditSink,
    spec: &NodeSpec,
    state: &str,
    attempt: u32,
    duration_ms: u64,
    error: &WorkflowError,
    error_code: Option<&str>,
) {
    sink.record_node(
        spec,
        state,
        attempt,
        None,
        Some(duration_ms),
        Some(error.to_string()),
        error_code.map(str::to_string),
    );
}

/// 节点 future **自报取消**的终态出口 —— 恰好一条 `"cancelled"` 终态审计行 + 遥测。
///
/// # WHY 存在（W-V7 P5 补遗 SubTask 5.7 · 语义修正）
/// 改动前「节点自报 `WorkflowError::Cancelled`」与「内核 drop 节点 future」被记成
/// **两个不同终态**：前者落 `Termination::Completed(Err(Cancelled))`，被 `commit`
/// 按信封一律归类为 `"failed"`；只有后者才是 `"cancelled"`。于是同一个「节点被取消」
/// 的事实，节点/运行终态**取决于竞态**（`run_cpu_chunked` 的块间
/// `tokio::task::yield_now().await` 正是两条路径的竞争点），运行终态随之在
/// `Cancelled` / `Failed` / `Partial` 之间漂移。
///
/// 本出口把自报取消归一为 `cancelled`，并让**每一条**自报取消路径都留下恰好一条
/// 终态审计行——改动前「重试环顶部早退」与「limiter 等待取消」两条路径**完全
/// 没有终态行**（观测缺口，与 P2 可观测性目标直接冲突）。
///
/// # 载荷口径
/// 与内核 `Termination::Cancelled` 分支**逐字同款**：`output` / `duration_ms` /
/// `error` / `error_code` 皆 `None`（取消不是失败，无 `WikiError` 归因；取消点也
/// 不产生可归因的尝试耗时）。`attempts` 取 `.max(1)`，与内核行同一口径。
///
/// # 不做的事
/// 终态行**只写一次**：`commit` 侧对 `Completed(Err(Cancelled))` 只翻快照终态并
/// `Halt`，**不再补行**（否则同一节点会留下两行终态）。
fn cancel_exit(
    sink: &AuditSink,
    spec: &NodeSpec,
    attempts: u32,
) -> Termination<WorkflowOutput, WorkflowError> {
    sink.record_node(spec, "cancelled", attempts.max(1), None, None, None, None);
    Termination::Completed(Err(WorkflowError::Cancelled))
}

/// 单次 handler 尝试（含计算桥路由 + 本跳错误码捕获槽）。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 逼近 200 行红线（`scripts/audit_fnlen.py`）；把「一次
/// 尝试」独立成函数后，重试环只剩「判定 + 记账 + 退避」三步。
///
/// # WHY 每跳一个全新的捕获槽
/// 上一跳的码不得渗进本跳——重试环里每一跳的归因可能不同，审计行必须逐跳如实
/// 记录。故捕获槽在函数内新建、函数返回时取出，调用方拿到的就是「本跳的码」。
///
/// # 分派规则（CPU 分块，SubTask 5.5）
/// - `Cpu` 且非 `WikiIndexRebuild` 且 `cpu_chunk_size > 0`：
///   - 该 `kind` **已注册** [`ChunkedCpuTask`] ⇒ 走 [`run_cpu_chunked`]；
///   - **未注册** ⇒ fail-closed 显式拒绝（`Permanent`，稳定前缀
///     [`CHUNKED_HANDLER_MISSING_PREFIX`]）。**禁止静默回退单闭包**——静默回退会让
///     「配了分块却没生效」在观测面上完全不可见。
/// - 其余情况 ⇒ **逐字走现状路径**（零行为变更）。
///
/// # 返回
/// `(handler 结果, 本跳的稳定错误码)`；非 `WikiError` 归因的失败码为 `None`。
#[allow(clippy::too_many_arguments)] // 参数列 = 一次尝试的全部输入面，逐个具名传参即分派表
async fn run_one_attempt(
    spec: &NodeSpec,
    handler: &Arc<dyn WorkflowTask>,
    input: &[u8],
    context: &nexus_contracts::workflow_contract::WorkflowContext,
    cpu_task_kind: TaskKind,
    chunked: &Arc<Mutex<HashMap<WorkflowKind, Arc<dyn ChunkedCpuTask>>>>,
    cpu_chunk_size: usize,
) -> (Result<WorkflowOutput, WorkflowError>, Option<&'static str>) {
    // WHY WikiIndexRebuild 例外:其 SQLite 快照必须异步等待，纯 CPU 建图已在
    // store 的 spawn_blocking 内再经计算桥路由；外层 run_cpu 同步入口无法 await
    // 快照，block_on 会阻塞 async worker。
    let rebuild_is_async = spec.kind == WorkflowKind::WikiIndexRebuild;
    let error_code_slot = Arc::new(Mutex::new(None::<&'static str>));
    let result = NODE_ERROR_CODE
        .scope(Arc::clone(&error_code_slot), async {
            if spec.resource == ResourceClass::Cpu && !rebuild_is_async {
                if cpu_chunk_size > 0 {
                    dispatch_chunked(
                        spec.kind,
                        handler,
                        input,
                        context,
                        cpu_task_kind,
                        chunked,
                        cpu_chunk_size,
                    )
                    .await
                } else {
                    run_cpu_via_bridge(cpu_task_kind, handler, input, context).await
                }
            } else if rebuild_is_async {
                // WHY task-local:WorkflowContext 是 L0 契约，不携带 adapter 的
                // TaskKind；作用域只覆盖本节点 future，无进程全局状态。
                NODE_CPU_TASK_KIND
                    .scope(cpu_task_kind, handler.run_async(input, context))
                    .await
            } else {
                handler.run_async(input, context).await
            }
        })
        .await;
    let error_code = error_code_slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();
    (result, error_code)
}

/// 分块分派：查注册表 ⇒ 已注册走 [`run_cpu_chunked`]，未注册 fail-closed 拒绝。
///
/// # WHY 未注册必须拒绝而非静默回退
/// 静默回退会让「运维配了分块、执行体却没注册」表现为一次完全正常的成功运行——
/// 指标为 0、无告警、无错误，没有任何信号能告诉调用方配置没生效。显式 `Permanent`
/// 把配置错误变成一次可见的节点失败（且不进重试环）。
#[allow(clippy::too_many_arguments)] // 与 run_one_attempt 同款理由：分派表的具名参数列
async fn dispatch_chunked(
    kind: WorkflowKind,
    handler: &Arc<dyn WorkflowTask>,
    input: &[u8],
    context: &nexus_contracts::workflow_contract::WorkflowContext,
    cpu_task_kind: TaskKind,
    chunked: &Arc<Mutex<HashMap<WorkflowKind, Arc<dyn ChunkedCpuTask>>>>,
    cpu_chunk_size: usize,
) -> Result<WorkflowOutput, WorkflowError> {
    let registered = {
        let table = chunked.lock().unwrap_or_else(|e| e.into_inner());
        table.get(&kind).cloned()
    };
    match registered {
        Some(task) => {
            run_cpu_chunked(cpu_task_kind, handler, task, input, context, cpu_chunk_size).await
        }
        None => Err(WorkflowError::Permanent(format!(
            "{CHUNKED_HANDLER_MISSING_PREFIX}: {}",
            kind_wire(kind)
        ))),
    }
}

/// 单块执行结果 —— 区分「块产出 / 已无更多块」与「防御性整节点 async 结果」。
///
/// # WHY 需要第三个变体
/// `DispatchPlan::Async` 对 Cpu kind 结构性不可达，但防御分支仍要落地。若把它当成
/// 「本块产出」喂回循环，`Ok(None)` 永不出现，循环会无限执行；若当成「已无更多块」，
/// 分块执行体的 `merge` 就被跳过、节点输出变成半截结果。显式第三态让这条不可达
/// 路径的语义与 [`run_cpu_via_bridge`] 的 Async 分支**逐字一致**（整节点 async）。
enum ChunkStep {
    /// 本块产出
    Part(WorkflowOutput),
    /// 已无更多块（执行体返回 `Ok(None)`）
    Done,
    /// 防御分支：整节点 async 输出（不再分块、不再 merge）
    WholeNode(WorkflowOutput),
}

/// Cpu 节点分块执行（每块仍经 ComputeBridge 唯一路由入口）
///
/// # 块间语义（这正是「CPU 节点可取消」的唯一来源）
/// 块**内**是同步阻塞计算，内核无法在块内抢占；因此取消/超时裁决全部落在**块间**：
/// 1. 协作式取消旗标 ⇒ `Err(WorkflowError::Cancelled)`；
/// 2. 绝对 deadline ⇒ `Err(WorkflowError::DeadlineExceeded)`；
/// 3. `tokio::task::yield_now().await` —— 给内核一个**真实的 await/drop 点**，
///    让 `wrap_node` 的 `tokio::select!` 取消臂能在块间真正折断本 future。
///    没有这个让出点，节点 future 会在一次同步批调用里跑到底，取消只能等整批跑完。
///
/// # WHY 不得用 `spawn_blocking` 包 bridge 调用
/// 那会叠加一层线程池并**绕过** ComputeBridge 的路由语义（`route` 决策 + 饱和三态
/// 分流 + 专用池），与「ComputeBridge 唯一路由入口」铁律冲突。
///
/// # 错误
/// - 任一块 `Err` ⇒ 立即上抛，不吞、不继续后续块；
/// - 第 0 块即 `Ok(None)` ⇒ `Permanent(CHUNKED_NO_CHUNKS)`（不静默产出空结果）。
async fn run_cpu_chunked(
    kind: TaskKind,
    handler: &Arc<dyn WorkflowTask>,
    task: Arc<dyn ChunkedCpuTask>,
    input: &[u8],
    context: &nexus_contracts::workflow_contract::WorkflowContext,
    chunk_size: usize,
) -> Result<WorkflowOutput, WorkflowError> {
    let mut parts: Vec<WorkflowOutput> = Vec::new();
    let mut chunk_index = 0usize;
    loop {
        if context.cancelled.load(Ordering::Relaxed) {
            return Err(WorkflowError::Cancelled);
        }
        if Instant::now() > context.deadline {
            return Err(WorkflowError::DeadlineExceeded);
        }
        match run_chunk_via_bridge(
            kind,
            handler,
            &task,
            input,
            chunk_index,
            chunk_size,
            context,
        )
        .await?
        {
            ChunkStep::Part(part) => parts.push(part),
            ChunkStep::Done => break,
            ChunkStep::WholeNode(output) => return Ok(output),
        }
        chunk_index += 1;
        // 真实 await/drop 点：内核的取消臂在此折断本 future（见 fn doc）
        tokio::task::yield_now().await;
    }
    if parts.is_empty() {
        return Err(WorkflowError::Permanent(CHUNKED_NO_CHUNKS.to_string()));
    }
    task.merge(parts)
}

/// 单块经 ComputeBridge 唯一路由入口执行（`route` 决策在 adapter）
///
/// 与 [`run_cpu_via_bridge`] 同款三态：
/// - `Inline` ⇒ 直调（零调度开销）；
/// - `Rayon` ⇒ `bridge().spawn_compute_batch(kind, vec![单块闭包])`；
/// - `Async` ⇒ Cpu kind 结构性不可达（`is_io_bound == false`），防御走已注册
///   handler 的 async 面**整节点执行一次**（见 [`ChunkStep::WholeNode`]）。
#[allow(clippy::too_many_arguments)] // 参数列 = 单块执行的全部输入面
async fn run_chunk_via_bridge(
    kind: TaskKind,
    handler: &Arc<dyn WorkflowTask>,
    task: &Arc<dyn ChunkedCpuTask>,
    input: &[u8],
    chunk_index: usize,
    chunk_size: usize,
    context: &nexus_contracts::workflow_contract::WorkflowContext,
) -> Result<ChunkStep, WorkflowError> {
    let plan = bridge().route(kind, chunk_size);
    match plan {
        DispatchPlan::Inline => {
            let outcome = task.run_chunk(input, chunk_index, chunk_size, context)?;
            Ok(match outcome {
                Some(part) => ChunkStep::Part(part),
                None => ChunkStep::Done,
            })
        }
        DispatchPlan::Rayon => {
            // 闭包须 'static:Arc/Vec 移动,上下文做拥有的副本
            let task = Arc::clone(task);
            let input = input.to_vec();
            let context_owned = nexus_contracts::workflow_contract::WorkflowContext {
                cancelled: Arc::clone(&context.cancelled),
                deadline: context.deadline,
                attempt: context.attempt,
            };
            let mut results = bridge().spawn_compute_batch(
                kind,
                vec![move || task.run_chunk(&input, chunk_index, chunk_size, &context_owned)],
            );
            // 元素 = Result<Result<Option<WorkflowOutput>, WorkflowError>, ComputeError>
            let outcome = match results.pop() {
                Some(Ok(outcome)) => outcome?,
                Some(Err(compute_error)) => {
                    return Err(WorkflowError::Transient(format!(
                        "compute bridge: {compute_error}"
                    )))
                }
                None => return Err(WorkflowError::Permanent("empty compute batch".into())),
            };
            Ok(match outcome {
                Some(part) => ChunkStep::Part(part),
                None => ChunkStep::Done,
            })
        }
        // IoBound 型 kind 才会直投 Async;Cpu kind 结构性不可达（防御走 async 面）
        DispatchPlan::Async => handler
            .run_async(input, context)
            .await
            .map(ChunkStep::WholeNode),
    }
}

/// Cpu 节点经 ComputeBridge 唯一路由入口（歧义裁决 #2:route 决策在 adapter）
///
/// IO 不上 rayon 的对偶纪律由 `ResourceClass` 映射保证（Cpu 才进本函数）;
/// `DispatchPlan::Async` 对 Cpu kind 结构性不可达（is_io_bound=false）,防御走
/// run_async。Rayon 批完成后检查 deadline 标超时（计划 §3.4）。
async fn run_cpu_via_bridge(
    kind: TaskKind,
    handler: &Arc<dyn WorkflowTask>,
    input: &[u8],
    context: &nexus_contracts::workflow_contract::WorkflowContext,
) -> Result<WorkflowOutput, WorkflowError> {
    let plan = bridge().route(kind, input.len());
    match plan {
        DispatchPlan::Inline => handler.run_cpu(input, context),
        DispatchPlan::Rayon => {
            // 闭包须 'static:Arc/Vec 移动,上下文做拥有的副本
            let handler = Arc::clone(handler);
            let input = input.to_vec();
            let context_owned = nexus_contracts::workflow_contract::WorkflowContext {
                cancelled: Arc::clone(&context.cancelled),
                deadline: context.deadline,
                attempt: context.attempt,
            };
            let mut results = bridge()
                .spawn_compute_batch(kind, vec![move || handler.run_cpu(&input, &context_owned)]);
            // 元素 = Result<Result<WorkflowOutput, WorkflowError>, ComputeError>
            let result = match results.pop() {
                Some(Ok(outcome)) => outcome,
                Some(Err(compute_error)) => {
                    return Err(WorkflowError::Transient(format!(
                        "compute bridge: {compute_error}"
                    )));
                }
                None => Err(WorkflowError::Permanent("empty compute batch".into())),
            };
            // CPU Rayon 批完成后检查 deadline 标超时（§3.4）
            if Instant::now() > context.deadline {
                return Err(WorkflowError::DeadlineExceeded);
            }
            result
        }
        // IoBound 型 kind 才会直投 Async;Cpu kind 结构性不可达（防御走 async 面）
        DispatchPlan::Async => handler.run_async(input, context).await,
    }
}

/// 审计 + 遥测的共享出口（future/commit 共用;全 owned,可 'static 捕获）
#[derive(Clone)]
pub(super) struct AuditSink {
    audit: Arc<dyn WorkflowAuditWriter>,
    telemetry: Arc<WorkflowTelemetry>,
    run_id: WorkflowRunId,
}

impl AuditSink {
    /// 记录一次节点终态（遥测计数 + append-only 审计行）
    ///
    /// WHY 放行 `clippy::too_many_arguments`:参数列 = `workflow_node_audit`
    /// 表列镜像(同 `audit::node_record` 的既有理由),逐列传参即审计 schema 的
    /// 编译期对拍表;收成结构体只会把同一组字段搬到调用侧二次命名。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_node(
        &self,
        spec: &NodeSpec,
        state: &str,
        attempts: u32,
        output: Option<&WorkflowOutput>,
        duration_ms: Option<u64>,
        error: Option<String>,
        error_code: Option<String>,
    ) {
        self.telemetry
            .record_node_finished(&kind_wire(spec.kind), state);
        // 稳定码打点与审计落盘同源:只有带码的失败才进分桶（无码失败不造
        // "unknown" 之类既非稳定码又无诊断价值的标签值）。
        if let Some(code) = error_code.as_deref() {
            self.telemetry.record_node_error_code(code);
        }
        self.audit.submit(AuditEvent::Node(node_record(
            self.run_id.as_str(),
            spec.id.as_str(),
            &kind_wire(spec.kind),
            state,
            attempts,
            &spec.input_digest,
            output.map(|output| output.output_digest.clone()),
            output.map(|output| output.artifacts.clone()),
            duration_ms,
            error,
            error_code,
        )));
    }
}

impl WikiShared {
    /// 审计 + 遥测出口的**唯一**构造点（节点 future / `commit` / 终局记账共用）。
    ///
    /// WHY 收成一处：此前 `WikiDriver::execute` 就地再拼了一份逐字相同的
    /// `AuditSink { audit, telemetry, run_id }`；两处各写一份时，后续给审计出口
    /// 加字段必然只改一处，节点 future 就会持有一个与 `commit` / 终局记账
    /// **不同构**的 sink（同一节点在两条路径上写出不同列的审计行）。
    pub(super) fn sink(&self) -> AuditSink {
        AuditSink {
            audit: Arc::clone(&self.audit),
            telemetry: Arc::clone(&self.telemetry),
            run_id: self.run_id.clone(),
        }
    }
}

/// WorkflowKind → snake_case 线名（serde 线名是唯一真值源）
pub(super) fn kind_wire(kind: WorkflowKind) -> String {
    let value = serde_json::to_string(&kind).unwrap_or_else(|_| "\"unknown\"".to_string());
    value.trim_matches('"').to_string()
}

/// ResourceClass → snake_case 线名（serde 线名是唯一真值源）
///
/// WHY 与 `kind_wire` 同款实现而非手写映射表：等待直方图按 `resource` 分桶，
/// 手写表一旦与 L0 的 `#[serde(rename_all = "snake_case")]` 漂移，就会出现
/// 「代码里叫 db_read、面板里叫 dbread」的双真值源。
pub(super) fn resource_wire(class: ResourceClass) -> String {
    let value = serde_json::to_string(&class).unwrap_or_else(|_| "\"unknown\"".to_string());
    value.trim_matches('"').to_string()
}

/// 运行状态 → snake_case 线名
pub(super) fn run_state_wire(state: WorkflowRunState) -> &'static str {
    match state {
        WorkflowRunState::Running => "running",
        WorkflowRunState::Succeeded => "succeeded",
        WorkflowRunState::Partial => "partial",
        WorkflowRunState::Failed => "failed",
        WorkflowRunState::Cancelled => "cancelled",
        WorkflowRunState::Interrupted => "interrupted",
    }
}

/// 由节点终态计数推导运行终态（x-23 计划 §3.4 状态机）
pub(super) fn derive_run_state(
    cancelled: bool,
    succeeded: u32,
    failed: u32,
    skipped: u32,
    node_cancelled: u32,
) -> WorkflowRunState {
    if cancelled || node_cancelled > 0 {
        return WorkflowRunState::Cancelled;
    }
    if failed == 0 && skipped == 0 {
        return WorkflowRunState::Succeeded;
    }
    if succeeded > 0 {
        WorkflowRunState::Partial
    } else {
        WorkflowRunState::Failed
    }
}

/// L5 工作流端口 —— `WorkflowSubmission` → 共享 DAG 内核的领域适配
pub struct WikiWorkflowPort {
    registry: Mutex<RunRegistry>,
    audit: Arc<dyn WorkflowAuditWriter>,
    telemetry: Arc<WorkflowTelemetry>,
    config: WorkflowPortConfig,
    gates: Arc<ResourceGates>,
    /// per-class 失败率熔断器（`config.breaker = None` 时不构造 ⇒ 默认零开销）
    ///
    /// WHY 放在端口而非运行上：熔断要跨运行保护已劣化的下游，见
    /// [`crate::workflow::breaker`] 模块头。
    breaker: Option<Arc<FailureRateBreaker>>,
    /// 分块 CPU 执行体注册表（`WorkflowKind` 键控）
    ///
    /// WHY 用 `Arc<Mutex<..>>` 而非裸 `Mutex<..>`：`submit` 是 `&self`（需要内部
    /// 可变性），而节点 future 只能拿到内核的 `Shared` 面——共享同一份 `Arc` 才能让
    /// 「注册发生在端口、读取发生在节点 future」看到同一张表，不会分叉成两个真值源。
    ///
    /// WHY 锁内不 await：注册与查找都是短临界区（插入 / 克隆 `Arc`）。
    chunked: Arc<Mutex<HashMap<WorkflowKind, Arc<dyn ChunkedCpuTask>>>>,
}

impl std::fmt::Debug for WikiWorkflowPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WikiWorkflowPort")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl WikiWorkflowPort {
    /// 打开端口:启动审计写线程（与 WikiStore 同库,独立版本键）
    pub fn open(db_path: &std::path::Path, config: WorkflowPortConfig) -> Result<Self, WikiError> {
        let audit = SqliteAuditWriter::open(db_path)?;
        Ok(Self::with_audit(Arc::new(audit), config))
    }

    /// 无 DB 构造（测试/装配缺审计面时;计数器仍工作,落盘为 Noop）
    #[must_use]
    pub fn in_memory(config: WorkflowPortConfig) -> Self {
        Self::with_audit(Arc::new(NoopAuditWriter::default()), config)
    }

    /// 注入自定义审计写器（含遥测句柄访问）
    #[must_use]
    pub fn with_audit(audit: Arc<dyn WorkflowAuditWriter>, config: WorkflowPortConfig) -> Self {
        Self {
            registry: Mutex::new(RunRegistry::new(config.max_runs)),
            audit,
            telemetry: Arc::new(WorkflowTelemetry::new()),
            gates: Arc::new(ResourceGates::new(&config)),
            // 默认 None ⇒ 不构造熔断器对象（零开销、零行为变更）
            breaker: config
                .breaker
                .clone()
                .map(FailureRateBreaker::new)
                .map(Arc::new),
            // 默认空表 ⇒ 默认路径连查找都不做（零开销、零行为变更）
            chunked: Arc::new(Mutex::new(HashMap::new())),
            config,
        }
    }

    /// 注册分块 CPU 执行体（显式 opt-in；W-V7 P5 SubTask 5.5）
    ///
    /// # WHY 必须显式注册
    /// `run_cpu` 的入参是不透明字节，适配层不得擅自切分（详见
    /// [`crate::workflow::chunked`] 模块头）；分块能力因此由执行体自己声明。
    ///
    /// # WHY 重复注册必须拒绝而不是覆盖
    /// 静默覆盖会让「后注册的没生效 / 前注册的被顶掉」在观测面上不可诊断——两个
    /// 执行体的块语义若不同（块大小解释、merge 规则），覆盖等于静默改变节点产出。
    ///
    /// # 错误
    /// 同 `kind` 已注册 ⇒ [`WikiError::InvalidInput`]（不覆盖既有注册）。
    pub fn register_chunked_cpu_handler(
        &self,
        handler: Arc<dyn ChunkedCpuTask>,
    ) -> Result<(), WikiError> {
        let kind = handler.kind();
        let mut chunked = self.chunked.lock().unwrap_or_else(|e| e.into_inner());
        if chunked.contains_key(&kind) {
            return Err(WikiError::InvalidInput(format!(
                "分块 CPU 执行体重复注册（kind = {}），拒绝覆盖既有注册",
                kind_wire(kind)
            )));
        }
        chunked.insert(kind, handler);
        Ok(())
    }

    /// 读单节点的排队等待度量（观测出口;W-V7 P5 SubTask 5.2）
    ///
    /// # WHY 是 inherent 方法而非 `WorkflowPort` trait 方法
    /// L0 `WorkflowPort` 只有提交/取消/快照三方法且本波次**禁止改 L0**;
    /// 等待度量是 L5 的实现细节，用 inherent 方法暴露既不扩契约面，也不让
    /// 其它端口实现被迫补齐。
    ///
    /// # 与 [`Self::run_report`] 的关系
    /// 本方法是 `run_report` 的**子集视图**（单节点、只含两段等待）；
    /// `run_report` 是它的超集（整运行 + 终态计数 + 耗时/错误码/产出 digest）。
    /// 本方法保留是因为既有测试与调用方按单节点取数，删除属破坏性变更。
    ///
    /// # 错误
    /// - 未知 `run_id` ⇒ `InvalidInput`;
    /// - run 已知但节点不在图内 ⇒ `InvalidInput`。
    ///
    /// 节点存在但尚未取到资源门 permit 时返回全 0（区别于「未知」，
    /// 后者才是需要显式报错的情形）。
    pub async fn node_wait_metrics(
        &self,
        run_id: WorkflowRunId,
        node_id: NodeId,
    ) -> Result<QueueWaitMetrics, WorkflowError> {
        let snapshot_arc = self.snapshot_of(&run_id)?;
        let data = snapshot_arc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(track) = data.nodes.get(&node_id) else {
            return Err(WorkflowError::InvalidInput(format!(
                "unknown node: {}",
                node_id.as_str()
            )));
        };
        let permit_wait_ms = track.permit_wait_ms.unwrap_or(0);
        let limiter_wait_ms = track.limiter_wait_ms.unwrap_or(0);
        Ok(QueueWaitMetrics {
            permit_wait_ms,
            limiter_wait_ms,
            total_wait_ms: permit_wait_ms.saturating_add(limiter_wait_ms),
        })
    }

    /// 取运行句柄的共享快照（短临界区；未知 `run_id` ⇒ `InvalidInput`）。
    ///
    /// WHY 抽出来：`snapshot` / `node_wait_metrics` / `run_report` 三处都要做
    /// 「锁注册表 → 克隆 `Arc` → 释放 → 再锁快照」这同一段；写三遍必然漂移。
    fn snapshot_of(
        &self,
        run_id: &WorkflowRunId,
    ) -> Result<Arc<Mutex<SnapshotData>>, WorkflowError> {
        let snapshot_arc = {
            let registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            registry
                .runs
                .get(run_id)
                .map(|handle| Arc::clone(&handle.snapshot))
        };
        snapshot_arc
            .ok_or_else(|| WorkflowError::InvalidInput(format!("unknown run: {}", run_id.as_str())))
    }

    /// 读运行级聚合报告（W-V7 P5 SubTask 5.6）
    ///
    /// # WHY 是 inherent 方法而非 L0 `WorkflowPort` 扩展
    /// L0 契约只有提交/取消/快照三方法且本波次**禁止改 L0**；报告里的耗时/错误码/
    /// 产出 digest/终态计数是 L5 的实现细节，上提会让其它端口实现被迫补齐。
    ///
    /// # 口径
    /// - `state` / 每节点 `state` / `attempts` / `error` 与 [`WorkflowPort::snapshot`]
    ///   **同源**（同一份 `SnapshotData`）；
    /// - `error_code` / `duration_ms` / `output_digest` 与审计行**同源**（节点 future
    ///   用同一个取值同时写审计与 track，不二次推断）；
    /// - 节点恒按 `node_id` 字典序（与 `snapshot` 同款确定性理由）。
    ///
    /// # 错误
    /// 未知 `run_id` ⇒ [`WorkflowError::InvalidInput`]（与 `snapshot` 同款）。
    pub async fn run_report(&self, run_id: WorkflowRunId) -> Result<RunReport, WorkflowError> {
        let snapshot_arc = self.snapshot_of(&run_id)?;
        let data = snapshot_arc.lock().unwrap_or_else(|e| e.into_inner());
        let mut nodes: Vec<NodeReport> = data
            .nodes
            .iter()
            .map(|(node_id, track)| NodeReport {
                node_id: node_id.clone(),
                kind: track.kind.clone(),
                resource: track.resource.clone(),
                state: track.state,
                attempts: track.attempts,
                error: track.error.clone(),
                error_code: track.error_code.clone(),
                duration_ms: track.duration_ms,
                permit_wait_ms: track.permit_wait_ms,
                limiter_wait_ms: track.limiter_wait_ms,
                output_digest: track.output_digest.clone(),
            })
            .collect();
        // 确定性排序：报告是观测面，排序键 = node_id 字符串（与 snapshot 同款）
        nodes.sort_by(|left, right| left.node_id.as_str().cmp(right.node_id.as_str()));
        let mut succeeded = 0u32;
        let mut failed = 0u32;
        let mut skipped = 0u32;
        let mut cancelled = 0u32;
        for node in &nodes {
            match node.state {
                WorkflowNodeState::Succeeded => succeeded += 1,
                WorkflowNodeState::Failed => failed += 1,
                WorkflowNodeState::Skipped => skipped += 1,
                WorkflowNodeState::Cancelled => cancelled += 1,
                _ => {}
            }
        }
        Ok(RunReport {
            run_id,
            dag_id: data.dag_id.clone(),
            state: data.run_state,
            started_at: data.started_at.clone(),
            finished_at: data.finished_at.clone(),
            total: u32::try_from(nodes.len()).unwrap_or(u32::MAX),
            nodes,
            succeeded,
            failed,
            skipped,
            cancelled,
        })
    }

    /// 遥测句柄（注册/读数）
    #[must_use]
    pub fn telemetry(&self) -> &Arc<WorkflowTelemetry> {
        &self.telemetry
    }

    /// 审计丢弃计数的共享原子量（供 `metrics::registry` 注册进 Prometheus）
    #[must_use]
    pub fn audit_dropped(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.audit.dropped_counter()
    }

    /// 审计 flush（停机/测试确定性回执;异步等待写线程排空）
    ///
    /// # WHY 返回 `Result`
    /// 旧实现 `let _ = self.audit.flush().await` 把两类失败一起吞掉：
    /// ① 队列满导致 flush 请求未入队（旧签名下 ack 被丢弃、`rx` 恒 `Err`）；
    /// ② 写线程已退出导致回执通道关闭。两者都意味着「审计可能未落盘」，
    /// 停机路径与测试必须能诊断，故显式上抛。
    pub async fn flush_audit(&self) -> Result<(), WikiError> {
        let ack = self.audit.flush()?;
        ack.await.map_err(|_| {
            WikiError::WorkflowStorage(
                "审计 flush 回执通道已关闭（写线程退出），此前事件未确认落盘".to_string(),
            )
        })
    }

    /// 校验并映射提交为内核图 + 节点视图
    fn build_graph_and_nodes(
        submission: &WorkflowSubmission,
        aging_tick_threshold: u64,
    ) -> Result<(DagGraph, DagNodes), WorkflowError> {
        let spec = &submission.spec;
        let ids: Vec<NodeId> = spec.nodes.iter().map(|node| node.id.clone()).collect();
        // TaskPriority 四档 → u8 排名(单一真值源在 L0)
        let priorities: Vec<u8> = spec
            .nodes
            .iter()
            .map(|node| priority_rank(node.priority))
            .collect();
        let mut edges: Vec<(NodeId, NodeId)> = Vec::new();
        for node in &spec.nodes {
            for dep in &node.dependencies {
                // 内核边语义 = (前驱, 后继):dep 是 node 的依赖
                edges.push((dep.clone(), node.id.clone()));
            }
        }
        let graph = DagGraph::build(
            &ids,
            &edges,
            // 阈值 0 = 关闭防饥饿(内核 age 守卫);优先级就绪序不受阈值影响
            ReadyOrderKind::Priority {
                aging_tick_threshold: Some(aging_tick_threshold),
            },
            &priorities,
        )
        .map_err(|error| match error {
            DagBuildError::DuplicateNodeId(id) => {
                WorkflowError::InvalidInput(format!("duplicate node id: {id}"))
            }
            DagBuildError::UnknownNode(id) => {
                WorkflowError::InvalidInput(format!("unknown dependency: {id}"))
            }
            DagBuildError::Cycle => WorkflowError::InvalidInput("graph contains a cycle".into()),
        })?;
        let dag_nodes: DagNodes = spec
            .nodes
            .iter()
            .map(|node_spec| {
                let handler = submission
                    .handlers
                    .get(&node_spec.kind)
                    .cloned()
                    .ok_or_else(|| {
                        WorkflowError::InvalidInput(format!(
                            "no handler registered for kind {:?}",
                            node_spec.kind
                        ))
                    })?;
                let input = submission
                    .inputs
                    .get(&node_spec.id)
                    .cloned()
                    .unwrap_or_default();
                Ok(DagNode {
                    id: node_spec.id.clone(),
                    data: NodeCtx {
                        spec: node_spec.clone(),
                        input: Arc::new(input),
                        handler,
                        attempts: Arc::new(AtomicU32::new(0)),
                    },
                })
            })
            .collect::<Result<Vec<_>, WorkflowError>>()?;
        Ok((graph, dag_nodes))
    }

    /// 注册一次运行：幂等判定 + 有界注册表插入 + 运行头审计。
    ///
    /// # WHY 抽出来
    /// `submit` 逼近 200 行红线（`scripts/audit_fnlen.py`），把「注册」与
    /// 「驱动」拆开既让两段各自可读，也让「幂等判定与插入必须同一次持锁」这条
    /// 不变量有了唯一的落点。
    ///
    /// # 强制不变量
    /// - **check-then-insert 原子**：幂等查表与插入在同一次持锁内完成，否则两次
    ///   并发的相同提交会各自插入一个 run，去重形同虚设；
    /// - **锁内不 await**：锁内只有查找 / 分配 / 插入（既有铁律）。
    fn register_run(
        &self,
        submission: &WorkflowSubmission,
        node_total: u32,
    ) -> Result<Registration, WorkflowError> {
        // WHY 默认关时不计算键：默认路径连摘要都不算，零额外开销、零行为变更。
        let key = self
            .config
            .idempotency_enabled
            .then(|| IdempotencyKey::from_submission(submission));

        let mut registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = key.as_ref() {
            if let Some(existing) = registry.find_by_key(key) {
                drop(registry);
                // 命中：不递增 runs_submitted、不写运行头审计、不新建句柄/快照
                self.telemetry.idempotent_hits.inc();
                return Ok(Registration::Hit(existing));
            }
        }

        // 有界 RunRegistry:满载驱逐已完成运行,仍满拒绝（显式背压）
        let run_id = WorkflowRunId::new(
            uuid::Uuid::new_v7(uuid::Timestamp::now(uuid::NoContext)).to_string(),
        );
        let cancel = CancellationToken::new();
        let flag = Arc::new(AtomicBool::new(false));
        let started_at = chrono::Utc::now().to_rfc3339();
        let dag_id = submission.spec.id.to_string();
        let snapshot = Arc::new(Mutex::new(SnapshotData {
            run_state: WorkflowRunState::Running,
            nodes: submission
                .spec
                .nodes
                .iter()
                .map(|node_spec| {
                    (
                        node_spec.id.clone(),
                        NodeTrack {
                            state: WorkflowNodeState::Pending,
                            attempts: 0,
                            error: None,
                            permit_wait_ms: None,
                            limiter_wait_ms: None,
                            kind: kind_wire(node_spec.kind),
                            resource: resource_wire(node_spec.resource),
                            duration_ms: None,
                            error_code: None,
                            output_digest: None,
                        },
                    )
                })
                .collect(),
            started_at: started_at.clone(),
            finished_at: None,
            dag_id: dag_id.clone(),
        }));
        let finished = Arc::new(AtomicBool::new(false));
        let handle = RunHandle {
            cancel: cancel.clone(),
            flag: Arc::clone(&flag),
            snapshot: Arc::clone(&snapshot),
            finished: Arc::clone(&finished),
        };
        // WHY 默认路径走 `insert` 薄封装：默认配置下 `by_key` 恒空，
        // 该调用与重构前的单次 `insert` 逐字等价（零行为变更）。
        match key {
            Some(key) => registry.insert_with_key(run_id.clone(), handle, Some(key))?,
            None => registry.insert(run_id.clone(), handle)?,
        }
        drop(registry);

        self.telemetry.runs_submitted.inc();
        // 运行头审计(UPSERT 第一写)
        self.audit.submit(AuditEvent::Run(run_record(
            run_id.as_str(),
            &dag_id,
            "running",
            started_at.clone(),
            None,
            node_total,
            0,
            0,
            0,
            0,
            None,
        )));

        Ok(Registration::Fresh(FreshRun {
            run_id: run_id.clone(),
            shared: WikiShared {
                gates: Arc::clone(&self.gates),
                audit: Arc::clone(&self.audit),
                telemetry: Arc::clone(&self.telemetry),
                cancelled: flag,
                cancel,
                run_id,
                cpu_task_kind: self.config.cpu_task_kind,
                snapshot: Arc::clone(&snapshot),
                finished,
                dag_id,
                started_at,
                node_total,
                retry_budget: Arc::new(AtomicU32::new(self.config.max_retry_budget)),
                retry_budget_limit: self.config.max_retry_budget,
                breaker: self.breaker.clone(),
                chunked: Arc::clone(&self.chunked),
                cpu_chunk_size: self.config.cpu_chunk_size,
            },
            state: WikiState { snapshot },
        }))
    }
}

/// 注册结果 —— 幂等命中 vs 新建运行
enum Registration {
    /// 幂等命中：返回既有 `run_id`（不新建句柄/快照/审计，也不 spawn 驱动任务）
    Hit(WorkflowRunId),
    /// 新建运行：携带驱动共享面与记账面
    Fresh(FreshRun),
}

/// 新建运行的驱动入参（注册成功后的全部句柄）
struct FreshRun {
    run_id: WorkflowRunId,
    shared: WikiShared,
    state: WikiState,
}

/// 驱动一次运行至终局并记账（`tokio::spawn` 的整段终局体）。
///
/// # WHY 抽成自由函数
/// 终局记账是纯 owned 数据 + 一次内核 await，与端口实例无共享借用；抽出来后
/// `submit` 只剩「建图 → 注册 → 派发」三步，长度回到红线以内。
async fn drive_run(
    graph: DagGraph,
    dag_nodes: DagNodes,
    shared: WikiShared,
    mut state: WikiState,
    max_parallel: usize,
    deadline: tokio::time::Instant,
) {
    let report = run_dag::<NodeId, NodeCtx, WorkflowOutput, WorkflowError, WikiDriver>(
        graph,
        &dag_nodes,
        &shared,
        &mut state,
        DagConfig {
            max_parallel,
            deadline: Some(deadline),
            cancel: Some(shared.cancel.clone()),
        },
    )
    .await;
    // 保险丝出口归一(评审 I1):取消 / 运行级 deadline(TimedOut)两条路径上,
    // 在飞 future 被 drop、未派发节点留非终态——内核 `blocked` 只覆盖排空
    // 出口,Halt/派发顶断出口的残留此前无归一、无审计行,且被终局计数
    // 忽略(可把超时运行误报为 Succeeded/Partial)。
    let cancelled = shared.cancelled.load(Ordering::Relaxed);
    let timed_out = matches!(report.exit, DagExit::TimedOut { .. });
    if cancelled || timed_out {
        let (terminal, wire, error): (WorkflowNodeState, &str, Option<String>) = if cancelled {
            (WorkflowNodeState::Cancelled, "cancelled", None)
        } else {
            (
                WorkflowNodeState::Failed,
                "failed",
                Some("workflow deadline exceeded".to_string()),
            )
        };
        let mut snapshot = state.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        for dag_node in &dag_nodes {
            let Some(track) = snapshot.nodes.get_mut(&dag_node.id) else {
                continue;
            };
            if matches!(
                track.state,
                WorkflowNodeState::Pending
                    | WorkflowNodeState::Ready
                    | WorkflowNodeState::Running
                    | WorkflowNodeState::RetryWait
            ) {
                track.state = terminal;
                track.error = error.clone();
                // 终态审计行:此前这些节点在保险丝出口上完全无行
                shared.sink().record_node(
                    &dag_node.data.spec,
                    wire,
                    dag_node.data.attempts.load(Ordering::Relaxed),
                    None,
                    None,
                    error.clone(),
                    // 保险丝出口（取消 / 运行级 deadline）不经 handler
                    None,
                );
            }
        }
    }
    // 终局:节点计数 → 运行状态 → 快照/审计/遥测/完成标记
    let (run_state, counts) = {
        let mut snapshot = state.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let mut succeeded = 0u32;
        let mut failed = 0u32;
        let mut skipped = 0u32;
        let mut node_cancelled = 0u32;
        for track in snapshot.nodes.values() {
            match track.state {
                WorkflowNodeState::Succeeded => succeeded += 1,
                WorkflowNodeState::Failed => failed += 1,
                WorkflowNodeState::Skipped => skipped += 1,
                WorkflowNodeState::Cancelled => node_cancelled += 1,
                _ => {}
            }
        }
        let run_state = derive_run_state(cancelled, succeeded, failed, skipped, node_cancelled);
        snapshot.run_state = run_state;
        snapshot.finished_at = Some(chrono::Utc::now().to_rfc3339());
        (run_state, (succeeded, failed, skipped, node_cancelled))
    };
    shared.audit.submit(AuditEvent::Run(run_record(
        shared.run_id.as_str(),
        &shared.dag_id,
        run_state_wire(run_state),
        shared.started_at.clone(),
        Some(chrono::Utc::now().to_rfc3339()),
        shared.node_total,
        counts.0,
        counts.1,
        counts.2,
        counts.3,
        None,
    )));
    shared
        .telemetry
        .record_run_finished(run_state_wire(run_state));
    // 置完成标记:RunRegistry 满载驱逐的判定依据
    shared.finished.store(true, Ordering::Relaxed);
}

impl WorkflowPort for WikiWorkflowPort {
    fn submit<'a>(
        &'a self,
        submission: WorkflowSubmission,
    ) -> ContractBoxFuture<'a, Result<WorkflowRunId, WorkflowError>> {
        // 调度 span(P2-4):run_id 在 future 内生成,故先声明 Empty 再 record
        let span = tracing::info_span!(
            "wiki_workflow_submit",
            dag_id = %submission.spec.id,
            run_id = tracing::field::Empty,
        );
        let span_inner = span.clone();
        Box::pin(
            async move {
                let (graph, dag_nodes) =
                    Self::build_graph_and_nodes(&submission, self.config.aging_tick_threshold)?;

                let node_total = dag_nodes.len() as u32;
                let fresh = match self.register_run(&submission, node_total)? {
                    Registration::Hit(existing) => {
                        span_inner.record("run_id", existing.as_str());
                        // 命中既有运行：不新建句柄/快照/审计，也不 spawn 驱动任务
                        return Ok(existing);
                    }
                    Registration::Fresh(fresh) => fresh,
                };
                span_inner.record("run_id", fresh.run_id.as_str());
                // deadline 钳下界 1ms(防零/负时长),不钳上界——短 deadline 是
                // 运行级超时保险丝的合法配置(评审 I1 测试钉住该路径)
                let deadline = tokio::time::Instant::now()
                    + self.config.run_timeout.max(Duration::from_millis(1));

                let run_id = fresh.run_id.clone();
                tokio::spawn(drive_run(
                    graph,
                    dag_nodes,
                    fresh.shared,
                    fresh.state,
                    self.config.max_parallel,
                    deadline,
                ));
                Ok(run_id)
            }
            .instrument(span),
        )
    }

    fn cancel<'a>(
        &'a self,
        run_id: WorkflowRunId,
    ) -> ContractBoxFuture<'a, Result<(), WorkflowError>> {
        Box::pin(async move {
            let handle = {
                let registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                registry.runs.get(&run_id).map(|handle| {
                    (
                        handle.cancel.clone(),
                        Arc::clone(&handle.flag),
                        Arc::clone(&handle.finished),
                    )
                })
            };
            let Some((cancel, flag, finished)) = handle else {
                return Err(WorkflowError::InvalidInput(format!(
                    "unknown run: {}",
                    run_id.as_str()
                )));
            };
            // 已完成运行:幂等成功（取消语义不反转终态）
            if finished.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.telemetry.cancel_requests.inc();
            // 先置协作旗标（任务回读看见）,再取消内核令牌
            flag.store(true, Ordering::Relaxed);
            cancel.cancel();
            Ok(())
        })
    }

    fn snapshot<'a>(
        &'a self,
        run_id: WorkflowRunId,
    ) -> ContractBoxFuture<'a, Result<WorkflowSnapshot, WorkflowError>> {
        Box::pin(async move {
            let snapshot_arc = self.snapshot_of(&run_id)?;
            let data = snapshot_arc.lock().unwrap_or_else(|e| e.into_inner());
            let mut nodes: Vec<WorkflowNodeSnapshot> = data
                .nodes
                .iter()
                .map(|(node_id, track)| WorkflowNodeSnapshot {
                    node_id: node_id.clone(),
                    state: track.state,
                    attempts: track.attempts,
                    error: track.error.clone(),
                })
                .collect();
            // 确定性排序:snapshot 是观测面,排序键 = node_id 字符串
            nodes.sort_by(|a, b| a.node_id.as_str().cmp(b.node_id.as_str()));
            Ok(WorkflowSnapshot {
                run_id,
                state: data.run_state,
                nodes,
                started_at: Some(data.started_at.clone()),
                finished_at: data.finished_at.clone(),
            })
        })
    }
}
