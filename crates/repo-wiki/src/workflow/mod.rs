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
pub mod handler;
pub mod telemetry;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_compute::workflow::{
    run_dag, BoxFuture, Commit, DagBuildError, DagConfig, DagDriver, DagExit, DagGraph, DagNode,
    ExecutionLimiter, LimitOutcome, ReadyEdit, ReadyOrderKind, Termination,
};
use nexus_compute::{bridge, DispatchPlan, TaskKind};
use nexus_contracts::workflow_contract::{
    BoxFuture as ContractBoxFuture, NodeId, NodeSpec, ResourceClass, WorkflowError, WorkflowKind,
    WorkflowNodeSnapshot, WorkflowNodeState, WorkflowOutput, WorkflowPort, WorkflowRunId,
    WorkflowRunState, WorkflowSnapshot, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::workflow::audit::{
    node_record, run_record, AuditEvent, SqliteAuditWriter, WorkflowAuditWriter,
};
use crate::workflow::telemetry::WorkflowTelemetry;
use crate::WikiError;

use self::audit::NoopAuditWriter;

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
        }
    }
}

/// 资源门 —— 每 `ResourceClass` 信号量 + 启动间隔 limiter
///
/// `DbWrite` 恒为 1（单写者纪律,Task 1/2 契约）,不进配置。
struct ResourceGates {
    db_read: Arc<Semaphore>,
    db_write: Arc<Semaphore>,
    cpu: Arc<Semaphore>,
    io: Arc<Semaphore>,
    subprocess: Arc<Semaphore>,
    io_limiter: Option<ExecutionLimiter>,
    subprocess_limiter: Option<ExecutionLimiter>,
}

impl ResourceGates {
    fn new(config: &WorkflowPortConfig) -> Self {
        let limiter_of = |interval: Duration| {
            if interval.is_zero() {
                None
            } else {
                let rate = u32::try_from(1_000_000_000u128 / interval.as_nanos().max(1))
                    .unwrap_or(u32::MAX)
                    .max(1);
                ExecutionLimiter::new(rate, 1)
            }
        };
        Self {
            db_read: Arc::new(Semaphore::new(config.db_read_concurrency.max(1))),
            // DbWrite=1:单写者纪律是存储面红线,不经配置放宽
            db_write: Arc::new(Semaphore::new(1)),
            cpu: Arc::new(Semaphore::new(config.cpu_concurrency.max(1))),
            io: Arc::new(Semaphore::new(config.io_concurrency.max(1))),
            subprocess: Arc::new(Semaphore::new(config.subprocess_concurrency.max(1))),
            io_limiter: limiter_of(config.io_start_interval),
            subprocess_limiter: limiter_of(config.subprocess_start_interval),
        }
    }

    fn gate(&self, class: ResourceClass) -> Arc<Semaphore> {
        match class {
            ResourceClass::DbRead => Arc::clone(&self.db_read),
            ResourceClass::DbWrite => Arc::clone(&self.db_write),
            ResourceClass::Cpu => Arc::clone(&self.cpu),
            ResourceClass::Io => Arc::clone(&self.io),
            ResourceClass::Subprocess => Arc::clone(&self.subprocess),
        }
    }

    fn limiter(&self, class: ResourceClass) -> Option<&ExecutionLimiter> {
        match class {
            ResourceClass::Io => self.io_limiter.as_ref(),
            ResourceClass::Subprocess => self.subprocess_limiter.as_ref(),
            _ => None,
        }
    }
}

/// 节点跟踪 —— 快照/审计的终态记账
#[derive(Debug, Clone)]
struct NodeTrack {
    state: WorkflowNodeState,
    attempts: u32,
    error: Option<String>,
}

/// 运行期快照数据（`snapshot` 的单一真值源）
#[derive(Debug)]
struct SnapshotData {
    run_state: WorkflowRunState,
    nodes: HashMap<NodeId, NodeTrack>,
    started_at: String,
    finished_at: Option<String>,
}

/// 运行句柄 —— 取消/快照/完成标记
struct RunHandle {
    cancel: CancellationToken,
    /// 协作式取消旗标（`WorkflowContext.cancelled` 的共享源,先置位后取消）
    flag: Arc<AtomicBool>,
    snapshot: Arc<Mutex<SnapshotData>>,
    finished: Arc<AtomicBool>,
}

/// 有界运行注册表（`Mutex` 保护,**锁内不 await**——所有锁内操作均为
/// 短临界区:查找/插入/克隆 `Arc`）
struct RunRegistry {
    runs: HashMap<WorkflowRunId, RunHandle>,
    max: usize,
}

impl RunRegistry {
    /// 注册新运行;满载时先驱逐已完成运行,仍满则拒绝（显式背压）
    fn insert(&mut self, run_id: WorkflowRunId, handle: RunHandle) -> Result<(), WorkflowError> {
        if self.runs.len() >= self.max {
            self.runs
                .retain(|_, handle| !handle.finished.load(Ordering::Relaxed));
        }
        if self.runs.len() >= self.max {
            return Err(WorkflowError::Transient(format!(
                "workflow run registry full (max {})",
                self.max
            )));
        }
        self.runs.insert(run_id, handle);
        Ok(())
    }
}

/// L5 工作流端口 —— `WorkflowSubmission` → 共享 DAG 内核的领域适配
pub struct WikiWorkflowPort {
    registry: Mutex<RunRegistry>,
    audit: Arc<dyn WorkflowAuditWriter>,
    telemetry: Arc<WorkflowTelemetry>,
    config: WorkflowPortConfig,
    gates: Arc<ResourceGates>,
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
            registry: Mutex::new(RunRegistry {
                runs: HashMap::new(),
                max: config.max_runs.max(1),
            }),
            audit,
            telemetry: Arc::new(WorkflowTelemetry::new()),
            gates: Arc::new(ResourceGates::new(&config)),
            config,
        }
    }

    /// 遥测句柄（注册/读数）
    #[must_use]
    pub fn telemetry(&self) -> &Arc<WorkflowTelemetry> {
        &self.telemetry
    }

    /// 审计 flush（停机/测试确定性回执;异步等待写线程排空）
    pub async fn flush_audit(&self) {
        let _ = self.audit.flush().await;
    }

    /// 校验并映射提交为内核图 + 节点视图
    fn build_graph_and_nodes(
        submission: &WorkflowSubmission,
        aging_tick_threshold: u64,
    ) -> Result<(DagGraph, DagNodes, Vec<NodeId>), WorkflowError> {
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
        Ok((graph, dag_nodes, ids))
    }
}

/// 优先级 → u8 排名（Low < Medium < High < Critical）
fn priority_rank(priority: TaskPriority) -> u8 {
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
}

/// handler 读取本节点计算桥归因键；直接单测等无作用域场景回退 Generic。
pub(super) fn current_cpu_task_kind() -> TaskKind {
    NODE_CPU_TASK_KIND
        .try_with(|kind| *kind)
        .unwrap_or(TaskKind::Generic)
}

/// 节点执行上下文（`DagNode` 载荷）
struct NodeCtx {
    spec: NodeSpec,
    /// 节点输入正文（审计只留 digest;正文走本通道）
    input: Arc<Vec<u8>>,
    /// 领域执行体（Task 8 契约双入口）
    handler: Arc<dyn WorkflowTask>,
    /// 已消耗尝试次数（future 写入,commit 读取——内核 Deadline 归因用）
    attempts: Arc<AtomicU32>,
}

/// 驱动共享面（内核 `DagDriver::Shared`）
struct WikiShared {
    gates: Arc<ResourceGates>,
    audit: Arc<dyn WorkflowAuditWriter>,
    telemetry: Arc<WorkflowTelemetry>,
    /// 协作式取消旗标（`WorkflowContext.cancelled` 的共享源）
    cancelled: Arc<AtomicBool>,
    /// per-run 内核取消令牌的共享副本（资源门等待自身也要响应取消）
    cancel: CancellationToken,
    run_id: WorkflowRunId,
    cpu_task_kind: TaskKind,
}

/// 驱动记账面（内核 `DagDriver::State`）
struct WikiState {
    snapshot: Arc<Mutex<SnapshotData>>,
}

/// 节点视图别名（`DagNode` 载荷 = L5 节点执行上下文）
type DagNodes = Vec<DagNode<NodeId, NodeCtx>>;

/// L5 领域驱动（单元结构）
struct WikiDriver;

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
        let input = Arc::clone(&ctx.input);
        let handler = Arc::clone(&ctx.handler);
        let attempts_counter = Arc::clone(&ctx.attempts);
        let sink = AuditSink {
            audit: Arc::clone(&shared.audit),
            telemetry: Arc::clone(&shared.telemetry),
            run_id: shared.run_id.clone(),
        };
        let gates = Arc::clone(&shared.gates);
        let cancelled = Arc::clone(&shared.cancelled);
        let run_cancel = shared.cancel.clone();
        let cpu_task_kind = shared.cpu_task_kind;
        Box::pin(async move {
            // 资源门:per-class 信号量(permit 覆盖整个节点执行区间)
            let gate = gates.gate(spec.resource);
            let _permit = match gate.acquire().await {
                Ok(permit) => permit,
                Err(_) => {
                    return Termination::Completed(Err(WorkflowError::Transient(
                        "resource gate closed".into(),
                    )))
                }
            };
            // 启动间隔 limiter(Io/Subprocess 待校准;默认 ZERO 关闭)
            if let Some(limiter) = gates.limiter(spec.resource) {
                // WHY 传 per-run token:等待本身响应取消，不再仅依赖内核 drop。
                match limiter.acquire(run_cancel).await {
                    LimitOutcome::Ready => {}
                    LimitOutcome::Cancelled => {
                        return Termination::Completed(Err(WorkflowError::Cancelled));
                    }
                }
            }

            // 业务重试环:只包 Transient / DeadlineExceeded,指数退避双界。
            // 共享内核不实现通用 retry(brief Step 5)——重试只包在节点 future 外层。
            let max_attempts = spec.retry.max_attempts.max(1);
            let mut backoff = spec.retry.initial_backoff;
            let mut last_error = WorkflowError::Permanent("unattempted".into());
            for attempt in 1..=max_attempts {
                if cancelled.load(Ordering::Relaxed) {
                    return Termination::Completed(Err(WorkflowError::Cancelled));
                }
                attempts_counter.store(attempt, Ordering::Relaxed);
                let deadline = Instant::now() + spec.budget.max_duration;
                let context = nexus_contracts::workflow_contract::WorkflowContext {
                    cancelled: Arc::clone(&cancelled),
                    deadline,
                    attempt,
                };
                let started = Instant::now();
                // WHY WikiIndexRebuild 例外:其 SQLite 快照必须异步等待，纯 CPU
                // 建图已在 store 的 spawn_blocking 内再经计算桥路由；外层
                // run_cpu 同步入口无法 await 快照，block_on 会阻塞 async worker。
                let rebuild_is_async = spec.kind == WorkflowKind::WikiIndexRebuild;
                let result = if spec.resource == ResourceClass::Cpu && !rebuild_is_async {
                    run_cpu_via_bridge(cpu_task_kind, &handler, &input, &context).await
                } else if rebuild_is_async {
                    // WHY task-local:WorkflowContext 是 L0 契约，不携带 adapter
                    // 的 TaskKind；作用域只覆盖本节点 future，无进程全局状态。
                    NODE_CPU_TASK_KIND
                        .scope(cpu_task_kind, handler.run_async(&input, &context))
                        .await
                } else {
                    handler.run_async(&input, &context).await
                };
                let duration_ms = started.elapsed().as_millis() as u64;
                match result {
                    Ok(output) => {
                        sink.record_node(
                            &spec,
                            "succeeded",
                            attempt,
                            Some(&output),
                            Some(duration_ms),
                            None,
                        );
                        return Termination::Completed(Ok(output));
                    }
                    Err(error) => {
                        last_error = error.clone();
                        let retryable = matches!(
                            error,
                            WorkflowError::Transient(_) | WorkflowError::DeadlineExceeded
                        );
                        // 判定先于记账:重试耗尽的最后一跳必须记 "failed"——
                        // 否则审计/遥测末行滞留 "retry_wait",观测面与快照面分叉
                        let exhausted = attempt >= max_attempts;
                        sink.record_node(
                            &spec,
                            if retryable && !exhausted {
                                "retry_wait"
                            } else {
                                "failed"
                            },
                            attempt,
                            None,
                            Some(duration_ms),
                            Some(error.to_string()),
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
        })
    }

    fn commit(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        node: &'a DagNode<NodeId, NodeCtx>,
        result: Termination<WorkflowOutput, WorkflowError>,
        _completed_before: usize,
    ) -> Commit<NodeId, WorkflowError> {
        let attempts = node.data.attempts.load(Ordering::Relaxed);
        // 终态遥测/审计的 Completed 分支由节点 future 自行记录(它持有尝试次数/
        // 耗时/digest);commit 只补内核 Deadline/Cancelled 两个 future 不可见的分支。
        let (terminal_state, error) = match &result {
            Termination::Completed(Ok(_)) => ("succeeded", None),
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
            )));
        }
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
struct AuditSink {
    audit: Arc<dyn WorkflowAuditWriter>,
    telemetry: Arc<WorkflowTelemetry>,
    run_id: WorkflowRunId,
}

impl AuditSink {
    /// 记录一次节点终态（遥测计数 + append-only 审计行）
    fn record_node(
        &self,
        spec: &NodeSpec,
        state: &str,
        attempts: u32,
        output: Option<&WorkflowOutput>,
        duration_ms: Option<u64>,
        error: Option<String>,
    ) {
        self.telemetry
            .record_node_finished(&kind_wire(spec.kind), state);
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
        )));
    }
}

impl WikiShared {
    fn sink(&self) -> AuditSink {
        AuditSink {
            audit: Arc::clone(&self.audit),
            telemetry: Arc::clone(&self.telemetry),
            run_id: self.run_id.clone(),
        }
    }
}

/// WorkflowKind → snake_case 线名（serde 线名是唯一真值源）
fn kind_wire(kind: WorkflowKind) -> String {
    let value = serde_json::to_string(&kind).unwrap_or_else(|_| "\"unknown\"".to_string());
    value.trim_matches('"').to_string()
}

/// 运行状态 → snake_case 线名
fn run_state_wire(state: WorkflowRunState) -> &'static str {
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
fn derive_run_state(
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

impl WorkflowPort for WikiWorkflowPort {
    fn submit<'a>(
        &'a self,
        submission: WorkflowSubmission,
    ) -> ContractBoxFuture<'a, Result<WorkflowRunId, WorkflowError>> {
        Box::pin(async move {
            let (graph, dag_nodes, ids) =
                Self::build_graph_and_nodes(&submission, self.config.aging_tick_threshold)?;

            // 有界 RunRegistry:满载驱逐已完成运行,仍满拒绝（显式背压）
            let run_id = WorkflowRunId::new(
                uuid::Uuid::new_v7(uuid::Timestamp::now(uuid::NoContext)).to_string(),
            );
            let cancel = CancellationToken::new();
            let flag = Arc::new(AtomicBool::new(false));
            let snapshot = Arc::new(Mutex::new(SnapshotData {
                run_state: WorkflowRunState::Running,
                nodes: ids
                    .iter()
                    .map(|id| {
                        (
                            id.clone(),
                            NodeTrack {
                                state: WorkflowNodeState::Pending,
                                attempts: 0,
                                error: None,
                            },
                        )
                    })
                    .collect(),
                started_at: chrono::Utc::now().to_rfc3339(),
                finished_at: None,
            }));
            let started_at = chrono::Utc::now().to_rfc3339();
            let dag_id = submission.spec.id.to_string();
            let node_total = dag_nodes.len() as u32;
            let finished = Arc::new(AtomicBool::new(false));
            let handle = RunHandle {
                cancel: cancel.clone(),
                flag: Arc::clone(&flag),
                snapshot: Arc::clone(&snapshot),
                finished: Arc::clone(&finished),
            };
            {
                let mut registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                registry.insert(run_id.clone(), handle)?;
            }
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

            let shared = WikiShared {
                gates: Arc::clone(&self.gates),
                audit: Arc::clone(&self.audit),
                telemetry: Arc::clone(&self.telemetry),
                cancelled: Arc::clone(&flag),
                cancel: cancel.clone(),
                run_id: run_id.clone(),
                cpu_task_kind: self.config.cpu_task_kind,
            };
            let mut state = WikiState { snapshot };
            let max_parallel = self.config.max_parallel;
            // deadline 钳下界 1ms(防零/负时长),不钳上界——短 deadline 是
            // 运行级超时保险丝的合法配置(评审 I1 测试钉住该路径)
            let deadline =
                tokio::time::Instant::now() + self.config.run_timeout.max(Duration::from_millis(1));
            let audit = Arc::clone(&self.audit);
            let telemetry = Arc::clone(&self.telemetry);

            tokio::spawn(async move {
                let report = run_dag::<NodeId, NodeCtx, WorkflowOutput, WorkflowError, WikiDriver>(
                    graph,
                    &dag_nodes,
                    &shared,
                    &mut state,
                    DagConfig {
                        max_parallel,
                        deadline: Some(deadline),
                        cancel: Some(cancel),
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
                    let (terminal, wire, error): (WorkflowNodeState, &str, Option<String>) =
                        if cancelled {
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
                    let run_state =
                        derive_run_state(cancelled, succeeded, failed, skipped, node_cancelled);
                    snapshot.run_state = run_state;
                    snapshot.finished_at = Some(chrono::Utc::now().to_rfc3339());
                    (run_state, (succeeded, failed, skipped, node_cancelled))
                };
                audit.submit(AuditEvent::Run(run_record(
                    shared.run_id.as_str(),
                    &dag_id,
                    run_state_wire(run_state),
                    started_at,
                    Some(chrono::Utc::now().to_rfc3339()),
                    node_total,
                    counts.0,
                    counts.1,
                    counts.2,
                    counts.3,
                    None,
                )));
                telemetry.record_run_finished(run_state_wire(run_state));
                // 置完成标记:RunRegistry 满载驱逐的判定依据
                finished.store(true, Ordering::Relaxed);
            });
            Ok(run_id)
        })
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
            let snapshot_arc = {
                let registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                registry
                    .runs
                    .get(&run_id)
                    .map(|handle| Arc::clone(&handle.snapshot))
            };
            let Some(snapshot_arc) = snapshot_arc else {
                return Err(WorkflowError::InvalidInput(format!(
                    "unknown run: {}",
                    run_id.as_str()
                )));
            };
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
