//! PlanRunner — 声明式 ToolPlan 解释执行（P3-T8，v4.0 WI-16）
//!
//! 对应架构层: **L7 Execution**（gqep-executor，ADR-151 裁决：挂既有 crate 增强）
//! 对应任务: **P3-T8**（手册 W17，WI-16：ToolPlan DAG + 计划期冲突拒绝）
//!
//! # 设计（v4.0 WI-16 规格）
//! - 解释执行 L0 [`ToolPlan`]（有界 DAG:tool_call/map/filter/aggregate/limit/sort）;
//! - 中间结果驻留执行环境,仅聚合结果回填（批处理往返降一个量级）;
//! - [`PlanGuards`] 硬约束:步数 ≤64 / 单计划超时 / 回填预算 / 只读模式;
//! - **冲突拒绝**:非法计划（环/超步数/悬空边）100% 拒绝（校验即拒,退化逐次调用）;
//! - **安全不变量**:每个 ToolCall 子节点经注入的 [`ToolExecutor`] 执行——接入方
//!   在 executor 内挂 execpolicy 审批/沙箱/超时/审计完整流水线。
//!
//! # 数据流
//! ```text
//! ToolPlan(1 次模型往返) → topo 序执行(M 子调用 0 往返) → PlanSummary 回填(1 次)
//! ```
//!
//! # panic 姿态（ADR-271，诚实声明）
//!
//! `[profile.release]` 开 `panic = "abort"`（体积 SLO 的刻意权衡，见根 `Cargo.toml`）
//! ⇒ **工具执行中的 panic 会中止整个进程**，且 `catch_unwind` 在 release 下**抓不住**
//! （abort 不走 unwind）。因此本层只承诺 **Err 级 fail-soft**（缺字段/执行失败转为
//! 节点错误文本），**不承诺** panic 隔离。
//!
//! 反向锁 `tests/panic_posture_lock.rs` 断言：本声明在场 + 工具路径**零 `catch_unwind`** ——
//! 防止有人加一个在 release 下无效、却制造「已隔离」错觉的包装。

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::stream::FuturesUnordered;
use futures::StreamExt;
use nexus_compute::workflow::{
    run_dag, BoxFuture, Commit, DagBuildError, DagConfig, DagDriver, DagExit, DagGraph, DagNode,
    ReadyEdit, ReadyOrderKind, Termination,
};
use nexus_contracts::spec::tool_access::{conflicts, AccessSet};
use nexus_contracts::tool_effects::{resolve_effect, SideEffectIndex};
use nexus_contracts::tool_plan::{guards, PlanError, SideEffectDecl, ToolNode, ToolOp, ToolPlan};
use nexus_contracts::tool_result::ToolExecStatus;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::tool_plane::budget::{ArbiterPermit, BudgetArbiter, BudgetLayer, BudgetSaturated};

/// 计划级执行上下文 —— 一次 `run_with` 内恒定不变的部分
///
/// WHY 合成一个借用结构体而不是把 5 个标量逐个透传给执行器:上下文属于**同一次运行**，
/// 逐参数透传会让 [`ToolExecutor`] 的签名随每个新需求增长（每加一个字段就改 10 个实现）;
/// 结构体承载则可继续加字段而不破坏既有实现（加性要求）。
///
/// # 字段
/// - `plan_id`:计划 ID（执行器据此构造可追溯的 `call_id`）;
/// - `approve_writes`:[`PlanRunOptions::approve_writes`]（显式写放行位）;
/// - `cancel`:调用方取消令牌（`None` = 无外部取消，执行器自决）。
///
/// 全部是借用（`&'a str` / `Option<&'a _>`），故 `Copy`：传递不产生所有权转移。
#[derive(Debug, Clone, Copy)]
pub struct PlanExecCtx<'a> {
    /// 计划 ID（用于构造可追溯的 `call_id`）
    pub plan_id: &'a str,
    /// 运行选项里的显式写放行位（[`PlanRunOptions::approve_writes`]）
    pub approve_writes: bool,
    /// 调用方的取消令牌（`None` = 无外部取消，执行器自决）
    pub cancel: Option<&'a CancellationToken>,
}

/// 节点级执行上下文 —— 执行器要据此判断「该节点是否已获批准」
///
/// # 字段
/// - `plan`:所属计划的 [`PlanExecCtx`]（同一运行内各节点共享）;
/// - `node_id`:节点 ID（计划内唯一，区别于工具名：同工具的两个节点必须可分辨）;
/// - `side_effect`:节点**自己**声明的副作用（`None` = 未声明）。
///
/// WHY `side_effect` 只用节点声明而不再回落到执行器能力表:这里是「执行器该不该
/// 已经拿到批准」的输入，节点声明是计划作者的意图；能力表是执行器的自报（可能错），
/// 拿它来放行写入等于让被审计方给自己发许可。
#[derive(Debug, Clone, Copy)]
pub struct NodeExecCtx<'a> {
    /// 所属计划的上下文
    pub plan: PlanExecCtx<'a>,
    /// 节点 ID（计划内唯一）
    pub node_id: &'a str,
    /// 节点自己声明的副作用（`None` = 未声明，按不需要批准处理）
    pub side_effect: Option<SideEffectDecl>,
}

/// 工具执行器 — 接入方注入（execpolicy 审批/沙箱/超时/审计流水线挂载点）
///
/// WHY trait 注入而非内置执行:工具执行依赖 L4 审批与沙箱（seccore）,
/// gqep 保持执行编排层职责,安全流水线由接入方在实现内装配（WI-16 安全不变量）。
#[async_trait]
pub trait ToolExecutor: Send + Sync {
    /// 执行单个工具调用
    ///
    /// # 参数
    /// - `tool_name`:工具名
    /// - `args_json`:参数 JSON（原样透传）
    ///
    /// # 返回
    /// 执行结果字符串（JSON 形态;失败返回 Err,由调用方按节点错误处理）
    ///
    /// # Deprecated（W4b / ADR-325 D6）
    /// 消费方一律改走 [`Self::execute_typed`]（L0 `ToolExecResult` typed 终点，
    /// 错误归因编译期保证 + 截断标志可传）。本方法保留一个版本窗供未迁移
    /// 实现方经默认桥接回环（`from_legacy_err` 前缀解析脚手架），随后随
    /// `from_legacy_err` 同批物理退役。
    #[deprecated(
        since = "2.30.0-omega",
        note = "consume `execute_typed` (L0 typed 终点, ADR-325 D6); legacy String 面一个版本窗后随 from_legacy_err 退役"
    )]
    async fn execute(&self, tool_name: &str, args_json: &str) -> Result<String, String>;

    /// 带节点上下文的执行入口 —— [`PlanRunner::run_with`] 实际调用的方法
    ///
    /// # 参数
    /// - `ctx`:节点上下文（计划 ID / 写放行位 / 取消令牌 / 节点 ID / 节点副作用声明）;
    /// - `tool_name`:工具名;
    /// - `args_json`:参数 JSON（原样透传）。
    ///
    /// # 返回
    /// 与 [`execute`](Self::execute) 同型：成功为结果字符串，失败为 Err（由调用方按
    /// `PlanRunOptions::fail_fast` 决定终止还是写回节点错误）。
    ///
    /// # WHY 默认实现丢弃上下文并退回 `execute`
    /// 加性是硬要求：`execute` 有 10 个实现（含全部测试夹具），直接扩它的签名会把一次
    /// 编排层修复扩散成 10 处无关改动。默认实现 ⇒ legacy 执行器行为**逐位不变**，
    /// 只有真要把 `approved` / `call_id` / 取消令牌装配进真实调用的适配器
    /// （如 `tool_plane::runtime::RuntimeExecutor`）才覆盖本方法。
    ///
    /// # Deprecated（W4b / ADR-325 D6）
    /// 同 [`Self::execute`]：消费方改走 [`Self::execute_typed`]（ctx 全穿透）。
    #[deprecated(
        since = "2.30.0-omega",
        note = "consume `execute_typed` (L0 typed 终点, ADR-325 D6); 一个版本窗后退役"
    )]
    async fn execute_node(
        &self,
        _ctx: &NodeExecCtx<'_>,
        tool_name: &str,
        args_json: &str,
    ) -> Result<String, String> {
        #[allow(deprecated)]
        self.execute(tool_name, args_json).await
    }

    /// 类型化执行入口（W4 / L2 方案 §6.3 加性）——[`ToolExecResult`] 终点。
    ///
    /// # WHY 默认实现桥接 legacy `execute`（前缀解析脚手架）
    /// 与 `execute_node` 同款加性纪律：10 个既有实现零改动即保持今日行为；
    /// 默认实现把 `Err(String)` 经
    /// [`ToolExecResult::from_legacy_err`](nexus_contracts::tool_result::
    /// ToolExecResult::from_legacy_err) 前缀解析归因（**迁移脚手架**——
    /// 全实现覆盖后随旧方法删除）。只有真能把内部状态映射为类型化结果的
    /// 实现方（统一适配器 / 四环 dispatch）才覆盖本方法。
    async fn execute_typed(
        &self,
        ctx: &NodeExecCtx<'_>,
        tool_name: &str,
        args_json: &str,
    ) -> nexus_contracts::tool_result::ToolExecResult {
        let call_id = format!("{}-{}", ctx.plan.plan_id, ctx.node_id);
        #[allow(deprecated)]
        match self.execute_node(ctx, tool_name, args_json).await {
            Ok(payload) => nexus_contracts::tool_result::ToolExecResult::ok(call_id, payload),
            Err(err) => {
                nexus_contracts::tool_result::ToolExecResult::from_legacy_err(call_id, &err)
            }
        }
    }

    /// 自报该工具的副作用属性 —— 计划未写 `side_effect` 时的**派生真值源**
    ///
    /// WHY 默认实现返回 `None`（＝未知）而不是让每个实现方都必须声明:
    /// 加性是硬要求 —— 既有实现（含测试夹具）零改动即保持今日行为，
    /// `tests/toolplan_concurrency_proptest.rs` 的四条不变量因此原样成立。
    ///
    /// WHY 真值源放在执行器而不是工具名前缀启发表（原 streaming_dispatch 面，
    /// 该模块已随 S4 退役——前缀表只认 `read:` / `query:` / `search:`）:
    /// 前缀表对 `text.echo` / `fs.read` / `fs.list`
    /// 一律判 Write ⇒ 接了等于没接；而**要执行该工具的对象**才知道它是否只读。
    /// 计划里的显式声明优先级仍高于本方法（见 `effective_side_effect`）。
    fn capability_of(&self, _tool_name: &str) -> Option<SideEffectDecl> {
        None
    }

    /// 执行器的批量副作用声明（可选，默认空集 = 未知）
    ///
    /// WHY 与 `capability_of` 并存：本方法面向「配置驱动、一次返回全表」的执行器
    /// （如 MCP 服务器声明的只读工具清单）；默认空集保证既有实现零改动。
    /// 优先级：计划节点显式声明 > `capability_of` > 本方法 > 未知（按可能写）。
    fn declared_side_effects(&self) -> Vec<(String, SideEffectDecl)> {
        Vec::new()
    }

    /// 工具声明的资源访问集合。默认 Unknown，装饰器必须逐层透传。
    fn declared_access(&self, _tool_name: &str) -> AccessSet {
        AccessSet::unknown()
    }

    /// 参数感知的资源访问集合。默认与无参声明同源；需要路径参数的执行器覆写。
    fn declared_access_for(&self, tool_name: &str, _args_json: &str) -> AccessSet {
        self.declared_access(tool_name)
    }

    /// 底层执行面是否已对同一个仲裁实例执行准入。
    ///
    /// PlanRunner 据此避免对同一次 provider 调用重复扣费；仅生产 runtime
    /// 及其装饰链可返回 true，且必须用 `Arc::ptr_eq` 验证实例同一性。
    fn manages_shared_budget(&self, _arbiter: &Arc<BudgetArbiter>) -> bool {
        false
    }

    /// 本执行器是否提供 **原生 typed 终点**（W4b / ADR-325 D6，默认 `false`）
    ///
    /// WHY 探测位而不是无条件走 `execute_typed`：未覆盖执行器经默认桥接回环
    /// 会比 legacy `execute` 多付 **async_trait 装箱 + call_id 构造**的热路径税
    /// （R4-1 分配棘轮实测 7→13）——桥接层（`InProcDispatcher`）据此分派：
    /// 原生 typed 执行器（统一适配器 / RuntimeExecutor / 四环）走 typed 面
    /// （截断标志与精确归因透传），其余走 legacy 快径（分配数逐位不变）。
    /// 覆写了 [`Self::execute_typed`] 的实现方**必须**覆写本方法返回 `true`，
    /// 否则桥接层不会走它的 typed 面（桥接快径优先）。
    fn typed_terminal(&self) -> bool {
        false
    }

    /// 本执行器可服务的工具名全集 —— 路由环（`RouteLayer`）的注册表来源
    ///
    /// WHY 与 `capability_of` 并列而非另立注册表:同一个实现方既是「谁能执行」
    /// 也是「执行什么属性」的唯一知情人；两处真值分叉就会重现
    /// 「路由表恒空 ⇒ 环永不裁决」的现状。默认空集 ⇒ 路由环退回 fallback，
    /// 与今日行为逐字一致。
    fn declared_tools(&self) -> Vec<String> {
        Vec::new()
    }
}

/// 写窗口策略（ADR-333 D3）—— 写屏障的尾随并发口径
///
/// # WHY 只有两档而非通用并发模型
/// 写屏障的红线是「写/写、写/读永不并发」（审计链可复现的前提，ADR-281）。
///  Exclusive 即现状（写节点独占窗口）；Batched 是**唯一**被允许的放宽：
/// 声明序在写节点之后、且与写无依赖边的只读节点，可在写完成前尾随并发
/// 至多 `max_reads_behind_write` 个 —— 它们是纯读，并发不改变可观测结果，
/// 只压缩墙钟。DAG 依赖序由 Graph 就绪队列保证，与本策略正交。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteWindowPolicy {
    /// 现状写屏障：写节点准入后独占整个派发窗口（本轮停止填充），
    /// 读写/写写在飞永不重叠。默认值 = 零行为变化。
    Exclusive,
    /// 集束写窗口：写节点准入后，允许至多 `max_reads_behind_write` 个
    /// 尾随读安全节点并发在飞（额度耗尽即停填，窗口排空后恢复无约束）。
    /// 写/写不并发红线不变（第二个写仍须等在飞排空）。
    Batched {
        /// 每个写节点后允许尾随并发的读安全节点上限
        max_reads_behind_write: usize,
    },
    /// 显式资源冲突感知：写/写仅在不冲突时并行，Unknown 写独占窗口。
    ConflictAware,
}

/// 计划守卫 — WI-16 硬约束（可覆盖默认值）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlanGuards {
    /// 步数上限（默认 64）
    pub max_steps: usize,
    /// 单计划超时（ms,默认 30s）
    pub timeout_ms: u64,
    /// 回填预算（字节,默认 64KB）
    pub budget_bytes: usize,
    /// 只读模式（true = 拒绝 Write 节点——Plan 模式投影）
    pub readonly_only: bool,
    /// 在飞节点上限（默认 8；1 = 串行）
    ///
    /// 用途:[`PlanRunner::run_with`] 在 `PlanRunOptions::max_parallel == 0` 时的
    /// **回落基线**（派发窗口上界，最终钳到 ≥ 1）。
    ///
    /// # WHY 与 [`PlanRunner::concurrency`] 分设两个字段而不复用同一个值
    /// 两者调度单位不同:`concurrency` 是 legacy [`PlanRunner::run`] 里**只读层的段内
    /// 并发上界**（层屏障版，`with_concurrency` 覆写），而本字段是 `run_with` 的**在飞
    /// 节点窗口**（依赖就绪即派发，无层概念）。若让 `run_with` 去读 `concurrency`，
    /// `with_concurrency` 就会悄悄改变新入口的派发形状，反之亦然 —— 两条路径各自有
    /// 独立的行为锁定测试，任何一个旋钮都不该同时移动两处。默认值同为 8，故默认
    /// 配置下两者的数字观感一致，但**永不互相写入**。
    pub max_parallel: usize,
    /// 写窗口策略（默认 [`WriteWindowPolicy::Exclusive`] = 现状写屏障零变化）
    ///
    /// 用途：[`PlanRunner::run_with`] 的 `dispatch_kernel` 填窗循环按本字段决定
    /// 写节点准入后是否允许尾随读并发。`Copy` 保持：枚举仅含 `usize`，
    /// 不破坏 [`PlanGuards`] 的 `Copy` 派生（既有调用方按值传递的用法不动）。
    pub write_window: WriteWindowPolicy,
}

impl Default for PlanGuards {
    fn default() -> Self {
        Self {
            max_steps: guards::MAX_STEPS,
            timeout_ms: guards::MAX_TIMEOUT_MS,
            budget_bytes: guards::MAX_BUDGET_BYTES,
            readonly_only: false,
            max_parallel: 8,
            write_window: WriteWindowPolicy::Exclusive,
        }
    }
}

/// [`PlanRunner::run_with`] 的运行选项（与 legacy `run` 解耦，便于渐进接线）
///
/// `Default` 即「沿用 [`PlanGuards`] 的基线 + 非 fail-fast + 不放行写 + 无外部取消」，
/// 与 legacy `run` 的隐式行为一致。
#[derive(Debug, Clone, Default)]
pub struct PlanRunOptions {
    /// 在飞节点上限（0 = 使用 [`PlanGuards::max_parallel`]；最终钳到 ≥ 1）
    pub max_parallel: usize,
    /// 计划级**绝对** deadline（ms；0 = 使用 [`PlanGuards::timeout_ms`]）
    pub timeout_ms: u64,
    /// true = 任一节点失败立即返回 [`PlanRunError::NodeFailed`]；
    /// false = 错误作为该节点的结果继续（legacy `run` 的 fail-soft 语义）
    pub fail_fast: bool,
    /// true = 放行可能写节点（仅在 [`PlanGuards::readonly_only`] 为真时有意义：
    /// 只读投影下写节点默认被拒，本旗是显式覆盖；`false` 保持 fail-closed）
    pub approve_writes: bool,
    /// 外部取消令牌（`None` = 不可外部取消）
    pub cancel: Option<CancellationToken>,
}

/// [`PlanRunner::run_with`] 的失败类型
///
/// WHY 与 legacy `run` 的 `Result<_, PlanError>` 分开:legacy 的 `Err` 只有「计划非法」
/// 一个来源（`PlanError`），而 `run_with` 多出 deadline / 取消 / fail-fast 节点失败三类
/// **运行期**终止 —— 把它们硬塞进 `PlanError` 会让「计划不合法」与「计划跑超时」共用一个
/// 类型，调用方无法区分「退化逐次调用」与「该重试还是该放弃」。
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum PlanRunError {
    /// 计划校验失败（环/超步数/悬空边/不完整调用）。
    #[error("invalid plan: {0}")]
    Invalid(PlanError),
    /// 计划级 deadline 到期（`completed` = 终止前已提交的节点数）。
    #[error("plan timed out after {completed} completed nodes")]
    TimedOut {
        /// 已完成节点数。
        completed: usize,
    },
    /// 外部取消（`completed` = 终止前已提交的节点数）。
    #[error("plan cancelled after {completed} completed nodes")]
    Cancelled {
        /// 已完成节点数。
        completed: usize,
    },
    /// 共享执行预算饱和（Apply 模式），调用未进入无界等待队列。
    #[error("shared execution budget saturated: issued={issued}, total={total}")]
    Overloaded {
        /// 拒绝时共享预算的在飞数。
        issued: usize,
        /// 共享预算总容量。
        total: usize,
    },
    /// `fail_fast = true` 时某节点失败。
    #[error("node {node_id} failed after {completed} completed nodes: {error}")]
    NodeFailed {
        /// 失败节点 ID。
        node_id: String,
        /// 失败原因（纯文本）。
        error: String,
        /// 失败前已完成的节点数。
        completed: usize,
    },
}

impl From<PlanError> for PlanRunError {
    fn from(value: PlanError) -> Self {
        Self::Invalid(value)
    }
}

/// 内部节点失败分类（不暴露给调用方 —— 公开面统一折叠成 [`PlanRunError`]）
///
/// x-23 Task 9：共享 DAG 内核（`nexus_compute::workflow`）的下沉使超时/取消
/// 由内核 `Termination` 分类承载，本枚举只剩两类内核无法知晓的**领域**错误。
#[derive(Debug, Clone, PartialEq, Eq)]
enum PlanNodeError {
    /// 工具返回 Err（`fail_fast` 决定终止或写回节点错误）
    Node(String),
    /// 共享执行预算饱和（Apply 模式）——admit 期产出，内核包成 `Aborted` 上抛
    Overloaded {
        /// 拒绝时共享预算的在飞数
        issued: usize,
        /// 共享预算总容量
        total: usize,
    },
}

/// 单节点执行产物（W4b typed 消费的内聚形态，ADR-325 D6）
///
/// WHY 单独结构而不返回 `(String, bool)`：`executor_truncated` 与值必须
/// **同源同传**——拆开传参或经两条通道回传都会丢单边（W2 登记的层间熔断
/// 点后移，成因正是 legacy String 面把截断标志丢在了执行器边界）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct NodeOutcome {
    /// 节点值（成功载荷或 fail-soft 错误 JSON）
    value: String,
    /// 执行器侧载荷截断（typed 契约直传；数据算子与 legacy 桥接恒 `false`）
    executor_truncated: bool,
}

/// 截断原因 — 区分「计划级熔断」与「回填预算超限」（ADR-268）
///
/// WHY 由执行器返回枚举，而不是 CLI 侧用 `duration_ms >= plan_ms` 反推：
/// 两个截断源的真值只有 `PlanRunner` 知道；反推会在「预算超限恰好发生在
/// 计划级超时之前」时误判，把结构事实降级成启发式猜测。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncationReason {
    /// 计划级超时熔断（`PlanGuards::timeout_ms`）
    PlanTimeout,
    /// 回填预算超限（`PlanGuards::budget_bytes`）
    BudgetBytes,
}

impl TruncationReason {
    /// 稳定字符串标识（CLI 的 JSON 字段用它；勿随意改名——脚本可能依赖）
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlanTimeout => "plan_timeout",
            Self::BudgetBytes => "budget_bytes",
        }
    }
}

/// 计划执行结果 — 聚合回填（模型视图）
#[derive(Debug, Clone, PartialEq)]
pub struct PlanSummary {
    /// 计划 ID
    pub plan_id: String,
    /// 聚合结果（回填预算内截断）
    pub summary: String,
    /// 工具调用数（0 往返语义:子调用不占模型往返）
    pub tool_calls: usize,
    /// 节点执行数
    pub nodes_executed: usize,
    /// 总耗时（ms）
    pub duration_ms: u64,
    /// 截断标记（计划级熔断**或**回填预算超限）
    pub truncated: bool,
    /// 截断原因（仅 `truncated == true` 时非 `None`）
    pub truncation: Option<TruncationReason>,
}

/// 计划运行器 — topo 序解释执行 DAG
///
/// 分层执行:只读/纯数据算子层有界并发（`Semaphore` 上界 = 默认 8 或
/// [`Self::with_concurrency`] 覆写值）;含「可能写」节点的层整层串行。
pub struct PlanRunner {
    /// 工具执行器（注入）
    executor: Box<dyn ToolExecutor>,
    /// 守卫
    guards: PlanGuards,
    /// 只读层并发上界（有界,恒 ≥ 1）
    concurrency: usize,
    /// W3：副作用声明索引 —— 构造时对 `executor.declared_side_effects()`
    /// 做一次 O(n) 构建,每节点查表 O(1)（取代逐节点 clone 整 Vec + 线性
    /// find 的热点;执行器声明在运行期内静态,构造时快照无漂移风险）。
    declared_index: SideEffectIndex,
    /// 跨执行面共享预算；None 保持既有独立窗口行为。
    arbiter: Option<Arc<BudgetArbiter>>,
}

impl std::fmt::Debug for PlanRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Box<dyn ToolExecutor> 无 Debug:trait 对象边界（与 AppServer 同模式）
        f.debug_struct("PlanRunner")
            .field("guards", &self.guards)
            .field("concurrency", &self.concurrency)
            .finish_non_exhaustive()
    }
}

impl PlanRunner {
    /// 默认只读层并发上界:默认 8 = 有界上界，语义不变（结果与顺序契约不受并发度影响）
    const DEFAULT_CONCURRENCY: usize = 8;

    /// 新建运行器
    ///
    /// 默认并发度 8 = 有界上界，语义不变（结果与顺序契约不受并发度影响，
    /// 并发度只影响只读层的墙钟并行度）。
    #[must_use]
    pub fn new(executor: Box<dyn ToolExecutor>, guards: PlanGuards) -> Self {
        // W3：声明索引一次构建（O(n) clone 一份取代每节点 O(n) clone+find）
        let declared_index = SideEffectIndex::from_declarations(executor.declared_side_effects());
        Self {
            executor,
            guards,
            concurrency: Self::DEFAULT_CONCURRENCY,
            declared_index,
            arbiter: None,
        }
    }

    /// 注入 Gather / ToolPlane / PlanRunner 共享的预算仲裁面。
    #[must_use]
    pub fn with_arbiter(mut self, arbiter: Option<Arc<BudgetArbiter>>) -> Self {
        self.arbiter = arbiter;
        self
    }

    /// 数据算子不消耗 provider 预算；ToolCall 在首次 poll 前取得非阻塞许可。
    fn acquire_node_budget(&self) -> Result<Option<ArbiterPermit>, PlanRunError> {
        let Some(arbiter) = &self.arbiter else {
            return Ok(None);
        };
        if self.executor.manages_shared_budget(arbiter) {
            return Ok(None);
        }
        arbiter
            .acquire(BudgetLayer::PlanRunner)
            .map_err(|BudgetSaturated| {
                let snapshot = arbiter.snapshot();
                PlanRunError::Overloaded {
                    issued: snapshot.issued,
                    total: snapshot.total,
                }
            })
    }

    /// 覆写只读层并发上界
    ///
    /// `n == 0` 按 1 处理:信号量为 0 时首个 `acquire` 永久挂起 = 死锁。
    #[must_use]
    pub fn with_concurrency(mut self, n: usize) -> Self {
        self.concurrency = n.max(1);
        self
    }

    /// 执行计划 — 校验即拒（冲突计划 100% 拒绝），**统一依赖就绪内核**（W-U1 / ADR-326 D1）
    ///
    /// # 执行模型（ADR-326）
    /// 单内核 = 依赖就绪派发 + 写屏障窗口（口径由 [`PlanGuards::write_window`] 定，
    /// 原 `run_with` 机制，`dispatch_kernel`）；
    /// 本入口叠加 legacy 公开契约：
    /// - **软截止**（D2）：deadline 触界 → Ok + `truncated=true` + `truncation=PlanTimeout`
    ///   （部分 env 摘要，CLI `--plan-strict` 退出码 4 链路逐字保留）；
    /// - **终端聚合**（D3）：拓扑终端声明序倒序取第一个已执行（ADR-277 锁）；
    /// - **逃生门**（D5）：`CHIMERA_PLAN_KERNEL=legacy` ⇒ 分层屏障内核
    ///   [`Self::run_legacy_segmented`]（一个版本窗，回滚面）。
    ///
    /// # 返回
    /// - `Ok(PlanSummary)`:聚合结果回填（预算内截断）;
    /// - `Err(PlanError)`:校验失败（环/超步数/悬空边/不完整调用）——调用方
    ///   据此退化逐次调用（WI-16 回退路径）。
    pub async fn run(&self, plan: &ToolPlan) -> Result<PlanSummary, PlanError> {
        if plan_kernel_legacy() {
            if self
                .arbiter
                .as_ref()
                .is_some_and(|arbiter| arbiter.mode() == crate::tool_plane::BudgetMode::Apply)
            {
                return Err(PlanError::IncompleteToolCall(
                    "legacy plan kernel cannot bypass Apply shared budget; use unified kernel"
                        .into(),
                ));
            }
            return self.run_legacy_segmented(plan).await;
        }
        let started = Instant::now();
        plan.validate(self.guards.max_steps)?;
        // 只读模式:拒绝「非只读」节点（Plan 模式投影）——判据逐字保留：
        // 省略 `side_effect` 字段不得绕过只读模式（F-A21），未知按可能写保守。
        if self.guards.readonly_only {
            for n in &plan.nodes {
                if n.op == ToolOp::ToolCall
                    && effective_side_effect(
                        n,
                        self.executor.as_ref(),
                        n.tool_name.as_deref().unwrap_or_default(),
                        &self.declared_index,
                    ) != Some(SideEffectDecl::ReadOnly)
                {
                    return Err(PlanError::IncompleteToolCall(n.id.clone()));
                }
            }
        }
        // legacy 契约的运行选项：无写放行（fail-closed）、无外部取消（`Cancelled`
        // 臂结构不可达）、fail-soft（错误折叠为节点结果，`NodeFailed` 不可达）。
        // 旋钮映射（ADR-326 D1 补遗，proptest 实测纠正）：legacy `concurrency`
        // （`with_concurrency`，readonly_layer_respects_concurrency_bound 锁定）
        // = 层内并发上界 → 统一内核的派发窗口 `max_parallel`——映射缺位会让
        // with_concurrency(1) 的在飞峰值突破上界（实测红）。默认 8 与
        // PlanGuards.max_parallel 基线同值，数字观感一致。
        let opts = PlanRunOptions {
            approve_writes: false,
            max_parallel: self.concurrency,
            ..PlanRunOptions::default()
        };
        let (env, counters, stop) =
            self.dispatch_kernel(plan, &opts, true)
                .await
                .map_err(|e| match e {
                    // 内核不校验（validate 已在本包装层完成）；防御臂保持 PlanError 面
                    PlanRunError::Invalid(pe) => pe,
                    // 内核不校验（validate 已在本包装层完成）；Apply 饱和仍走 legacy
                    // PlanError 面，但必须显式失败，不能退回逐次执行绕过共享预算。
                    PlanRunError::Overloaded { issued, total } => {
                        PlanError::IncompleteToolCall(format!(
                            "shared execution budget saturated: issued={issued}, total={total}"
                        ))
                    }
                    other => {
                        debug_assert!(
                            false,
                            "soft 内核（cancel=None + fail_fast=false）结构不可达: {other:?}"
                        );
                        PlanError::IncompleteToolCall(String::new())
                    }
                })?;
        // 截断归因（D2）：软截止折断 → PlanTimeout；预算/执行器侧截断 → BudgetBytes
        let (truncated, truncation) = match stop {
            KernelExit::Completed => (
                counters.truncated,
                counters.truncated.then_some(TruncationReason::BudgetBytes),
            ),
            KernelExit::TimedOut { .. } | KernelExit::Cancelled { .. } => {
                (true, Some(TruncationReason::PlanTimeout))
            }
            // fail_fast=false ⇒ 结构不可达；防御折断为截断口径（不谎报收敛）
            KernelExit::NodeFailed { .. } => (true, Some(TruncationReason::BudgetBytes)),
        };

        // 聚合回填：取**拓扑终端**节点（无出边）中执行序最后的那一个（ADR-277）。
        //
        // WHY 不能用 `plan.nodes.last()`：那是**声明序**末位，不保证是拓扑终端 ——
        // 当末位声明节点有后继时，它会先于后继执行，于是旧实现把「中间节点」的
        // 结果当成了计划输出（正确性缺陷，不是性能问题）。反向锁：
        // `tests/toolplan_terminal_aggregation.rs::plan_summary_uses_topological_terminal`。
        // 多终端时按**声明序倒序**取「已执行」的第一个 —— 不能按层序取：
        // 层内顺序曾不确定（ADR-277 实测），声明序是唯一稳定的定序。
        let summary = plan
            .nodes
            .iter()
            .rev()
            .filter(|n| !plan.edges.iter().any(|e| e.from == n.id))
            .find_map(|n| env.get(n.id.as_str()).cloned())
            .unwrap_or_else(|| "{}".into());
        Ok(PlanSummary {
            plan_id: plan.id.clone(),
            summary,
            tool_calls: counters.tool_calls,
            nodes_executed: counters.nodes_executed,
            duration_ms: started.elapsed().as_millis() as u64,
            truncated,
            truncation,
        })
    }

    /// 逃生门内核（ADR-326 D5）—— legacy 分层屏障实现（Kahn 分层 + 层内三分支）
    ///
    /// 默认不达（`CHIMERA_PLAN_KERNEL=legacy` 才进入）；保留一个版本窗供回滚与
    /// bench 对照，随后随 ADR-325 D6 退役节奏与 `compute_layers`/exec_layer
    /// 家族同批物理删除。
    ///
    /// # 执行模型（WI-16 门禁:无冲突层内并行）
    /// DAG 按节点深度分层（Kahn 最长路径）;同层节点互无依赖（DAG 性质）,
    /// 层间串行（数据依赖）。层内策略:只读/纯数据算子层经 `FuturesUnordered`
    /// + `Semaphore` 有界并发;含「可能写」节点的层整层串行（不可重排、不可并发）。
    async fn run_legacy_segmented(&self, plan: &ToolPlan) -> Result<PlanSummary, PlanError> {
        let started = Instant::now();
        plan.validate(self.guards.max_steps)?;
        if self.guards.readonly_only {
            for n in &plan.nodes {
                if n.op == ToolOp::ToolCall
                    && effective_side_effect(
                        n,
                        self.executor.as_ref(),
                        n.tool_name.as_deref().unwrap_or_default(),
                        &self.declared_index,
                    ) != Some(SideEffectDecl::ReadOnly)
                {
                    return Err(PlanError::IncompleteToolCall(n.id.clone()));
                }
            }
        }
        // 分层（深度 = 最长路径;同层无依赖 → 可并行）
        let layers = compute_layers(plan)?;
        // 执行环境:节点 ID → 结果（中间结果驻留,不占模型上下文）
        let mut env: HashMap<String, String> = HashMap::new();
        let mut tool_calls = 0usize;
        let mut nodes_executed = 0usize;
        let mut truncated = false;
        let mut truncation: Option<TruncationReason> = None;

        for layer in &layers {
            // 单计划超时熔断（WI-16 守卫）
            if started.elapsed() > Duration::from_millis(self.guards.timeout_ms) {
                truncated = true;
                truncation = Some(TruncationReason::PlanTimeout);
                break;
            }
            // 层内策略:副作用层串行,只读/纯算子层有界并发
            let layer_truncated = self
                .exec_layer(plan, layer, &mut env, &mut tool_calls, &mut nodes_executed)
                .await;
            // 回填预算守卫:环境累积超限即截断（串行/并发两条路径同口径）
            if layer_truncated {
                truncated = true;
                truncation = Some(TruncationReason::BudgetBytes);
                break;
            }
        }

        // 聚合回填：拓扑终端声明序倒序（聚合注释见统一内核 `run`——D3 双策略）。
        let summary = plan
            .nodes
            .iter()
            .rev()
            .filter(|n| !plan.edges.iter().any(|e| e.from == n.id))
            .find_map(|n| env.get(n.id.as_str()).cloned())
            .unwrap_or_else(|| "{}".into());
        Ok(PlanSummary {
            plan_id: plan.id.clone(),
            summary,
            tool_calls,
            nodes_executed,
            duration_ms: started.elapsed().as_millis() as u64,
            truncated,
            truncation,
        })
    }

    /// 依赖就绪即派发的新执行入口（ADR-233 追加节九）
    ///
    /// # 与 legacy [`run`](Self::run) 的差异
    /// - 并发单位是**在飞节点窗口**（`max_parallel`）而不是「层」:节点前驱全部提交后
    ///   即可派发，不再被同层无关慢节点挡住（旧层屏障的代价见 ADR-233 W1a）;
    /// - 超时是**绝对 deadline**（`timeout_at`），不是每层重置;
    /// - 支持 [`CancellationToken`] 外部取消;
    /// - 回填预算按**增量**累加（legacy `run` 仍是 O(n²) 全量求和，保持逐位不变）;
    /// - 多终端节点返回 `{"terminals":{...}}`，单终端保持旧语义。
    ///
    /// # 写屏障（派发准入与 legacy 同一真值源）
    /// 每个待派发节点都过 [`node_is_read_safe`]（进而 [`effective_side_effect`]）:
    /// **非读安全节点（显式 Write / 未声明但执行器未报只读）独占窗口** —— 只有在飞为空时
    /// 才派发它；默认 [`WriteWindowPolicy::Exclusive`] 下派发后立即停止填充窗口，
    /// 于是「写/读」与「写/写」永不并发。[`WriteWindowPolicy::Batched`] 是 ADR-333 D3
    /// 唯一允许的放宽：写准入后至多 `max_reads_behind_write` 个**尾随**读安全节点
    /// 可并发在飞（声明序在写后、与写无依赖边），写/写不并发红线不变。
    ///
    /// WHY 不能沿用「整层无条件 `FuturesUnordered`」:那会按 `node.side_effect == Some(Write)`
    /// 之外的判据放行，**省略 `side_effect` 字段即可绕过写屏障**（F-A21 的同一类缺陷），
    /// 执行器能力表/批量声明提供的只读真值也会被无视。窗口内的只读并发仍受
    /// `max_parallel` 上界约束（`Semaphore` 由窗口长度天然给出，无需第二个信号量）。
    ///
    /// 写节点的**相对执行序**由就绪队列决定:播种按节点声明序、推进按边表序，
    /// 都可复现 ⇒ 同层多个写节点的顺序跨运行稳定（不被 `HashMap` 迭代序污染）。
    ///
    /// # 返回
    /// - `Ok(PlanSummary)`:运行收敛（预算耗尽时 `truncated = true`，
    ///   `truncation = Some(BudgetBytes)`）;
    /// - `Err(PlanRunError)`:校验失败 / deadline / 取消 / `fail_fast` 下节点失败。
    pub async fn run_with(
        &self,
        plan: &ToolPlan,
        opts: &PlanRunOptions,
    ) -> Result<PlanSummary, PlanRunError> {
        let started = Instant::now();
        plan.validate(self.guards.max_steps)?;

        // 只读投影：写节点默认被拒，`approve_writes` 是显式覆盖（fail-closed 默认）。
        // 判据与 legacy `run` 逐字同口径：未知属性按「可能写」保守处理（F-A21）。
        if self.guards.readonly_only && !opts.approve_writes {
            for node in &plan.nodes {
                if node.op == ToolOp::ToolCall
                    && effective_side_effect(
                        node,
                        self.executor.as_ref(),
                        node.tool_name.as_deref().unwrap_or_default(),
                        &self.declared_index,
                    ) != Some(SideEffectDecl::ReadOnly)
                {
                    return Err(PlanRunError::Invalid(PlanError::IncompleteToolCall(
                        node.id.clone(),
                    )));
                }
            }
        }

        let (env, counters, _stop) = self.dispatch_kernel(plan, opts, false).await?;
        Ok(PlanSummary {
            plan_id: plan.id.clone(),
            summary: terminal_summary(plan, &env),
            tool_calls: counters.tool_calls,
            nodes_executed: counters.nodes_executed,
            duration_ms: started.elapsed().as_millis() as u64,
            truncated: counters.truncated,
            // 硬契约（ADR-326 D2）：deadline/取消/节点失败经内核 `Err` 面上行
            //（上方 `?`），能走到摘要的只有 Completed/预算耗尽——
            // 故摘要上的截断原因只可能是回填预算（ADR-268 的两个真值源在此不重不漏）。
            truncation: counters.truncated.then_some(TruncationReason::BudgetBytes),
        })
    }

    /// 统一派发内核（W-U1 / ADR-326 D1）——依赖就绪派发 + 写屏障窗口 + 单点提交
    ///
    /// x-23 Task 9：循环骨架（在飞窗口 / 绝对 deadline / CancellationToken /
    /// 完成事件单点消费）下沉 L0-B [`run_dag`]，与 L5 领域工作流共用同一
    /// DAG 内核（关 C-08）；本方法只剩领域装配（图构建 / 上下文）与软/硬
    /// deadline 的退出态翻译。写屏障 / BudgetArbiter / ToolExecutor 仍在本层。
    ///
    /// # 参数
    /// - `soft_deadline=true`：deadline 触界（派发顶检查或节点 `timeout_at`）
    ///   **折断**为 [`KernelExit::TimedOut`]——部分 env 保留，包装层构建软截止
    ///   摘要（legacy `run` 契约，CLI `--plan-strict` 依赖）；`false`：
    ///   `Err(PlanRunError::TimedOut/Cancelled)`（`run_with` 硬契约）。
    ///
    /// # 前置（调用方完成，内核不重复）
    /// `ToolPlan::validate` + 只读投影已在包装层执行；`opts.fail_fast=false` 且
    /// `opts.cancel=None` 时 [`KernelExit::NodeFailed`] / [`KernelExit::Cancelled`]
    /// 结构不可达。
    ///
    /// # 返回
    /// `(env, counters, kernel_started, stop)` —— 提交序列是 DAG 偏序的一条
    /// 线性化（单点提交不变式见驱动 `commit`）。
    async fn dispatch_kernel(
        &self,
        plan: &ToolPlan,
        opts: &PlanRunOptions,
        soft_deadline: bool,
    ) -> Result<(HashMap<String, String>, RunCounters, KernelExit), PlanRunError> {
        // 一次性建图（O(V+E)）：调度只看依赖是否就绪，不再分批于「层」。
        // （wrapper 已 validate ⇒ Duplicate/Unknown/Cycle 不可达；`?` 经映射防御）
        let graph = build_dag_graph(plan)?;
        let preds = predecessor_map(plan);
        let timeout_ms = if opts.timeout_ms == 0 {
            self.guards.timeout_ms
        } else {
            opts.timeout_ms
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        let max_parallel = if opts.max_parallel == 0 {
            self.guards.max_parallel
        } else {
            opts.max_parallel
        }
        .max(1); // 窗口 0 会让「排空即提交」永远拿不到完成事件 = 挂死
        let cancel = opts.cancel.as_ref();

        // 每次运行一份计划级上下文：执行器据此构造可追溯、可取消、审批语义显式的调用。
        let plan_ctx = PlanExecCtx {
            plan_id: &plan.id,
            approve_writes: opts.approve_writes,
            cancel,
        };
        let shared = PlanShared {
            runner: self,
            plan,
            opts,
            preds: &preds,
            plan_ctx,
        };
        let mut state = PlanDriverState {
            env: HashMap::new(),
            counters: RunCounters::default(),
            in_flight_writes: Vec::new(),
            trailing: usize::MAX,
            dispatches: VecDeque::new(),
        };
        // 节点视图：ID 为克隆（每节点一次,计划级有界），载荷为 plan.nodes 下标
        // (usize 'static,避免引用型 I/T 触发的 HRTB "not general enough"——
        //  dispatch_kernel 的 RPIT future 须对任意调用生命期证明 Send)。
        let dag_nodes: Vec<DagNode<String, usize>> = plan
            .nodes
            .iter()
            .enumerate()
            .map(|(pos, node)| DagNode {
                id: node.id.clone(),
                data: pos,
            })
            .collect();
        let report = run_dag::<String, usize, NodeOutcome, PlanNodeError, PlanDriver>(
            graph,
            &dag_nodes,
            &shared,
            &mut state,
            DagConfig {
                max_parallel,
                deadline: Some(deadline),
                cancel: opts.cancel.clone(),
            },
        )
        .await;
        let env = state.env;
        let counters = state.counters;
        match report.exit {
            DagExit::Completed => Ok((env, counters, KernelExit::Completed)),
            DagExit::TimedOut { completed } => {
                if soft_deadline {
                    return Ok((env, counters, KernelExit::TimedOut { completed }));
                }
                Err(PlanRunError::TimedOut { completed })
            }
            DagExit::Cancelled { completed } => {
                if soft_deadline {
                    return Ok((env, counters, KernelExit::Cancelled { completed }));
                }
                Err(PlanRunError::Cancelled { completed })
            }
            DagExit::NodeFailed {
                node_id,
                error,
                completed,
            } => {
                let PlanNodeError::Node(error) = error else {
                    // NodeFailed 只承载 Node 错误（防御臂，结构不可达）
                    debug_assert!(false, "NodeFailed 只承载 Node 错误: {error:?}");
                    return Err(PlanRunError::Invalid(PlanError::IncompleteToolCall(
                        String::new(),
                    )));
                };
                if soft_deadline {
                    return Ok((
                        env,
                        counters,
                        KernelExit::NodeFailed {
                            node_id,
                            error,
                            completed,
                        },
                    ));
                }
                Err(PlanRunError::NodeFailed {
                    node_id,
                    error,
                    completed,
                })
            }
            DagExit::Aborted { error } => match error {
                PlanNodeError::Overloaded { issued, total } => {
                    Err(PlanRunError::Overloaded { issued, total })
                }
                PlanNodeError::Node(error) => {
                    // admit 只产出 Overloaded（防御臂，不谎报收敛）
                    debug_assert!(false, "Aborted 只承载 Overloaded: {error}");
                    Err(PlanRunError::Invalid(PlanError::IncompleteToolCall(error)))
                }
            },
        }
    }
}

// ===== 共享 DAG 内核驱动（x-23 Task 9）——gqep 写屏障 / BudgetArbiter / 回填预算的
// 领域钩子，挂在 L0-B `DagDriver` 上 =====

/// 图构建适配：`ToolPlan` → [`DagGraph`]（错误面映射，校验语义逐位保留）
fn build_dag_graph(plan: &ToolPlan) -> Result<DagGraph, PlanError> {
    let ids: Vec<&str> = plan.nodes.iter().map(|node| node.id.as_str()).collect();
    let edges: Vec<(&str, &str)> = plan
        .edges
        .iter()
        .map(|edge| (edge.from.as_str(), edge.to.as_str()))
        .collect();
    // Fifo 就绪序 = 声明序播种 + 边表序推进 ⇒ 派发与写序跨运行可复现（零 diff 关键）
    DagGraph::build(&ids, &edges, ReadyOrderKind::Fifo, &[]).map_err(|error| match error {
        DagBuildError::DuplicateNodeId(id) => PlanError::DuplicateNodeId(id.to_string()),
        DagBuildError::UnknownNode(id) => PlanError::UnknownNode(id.to_string()),
        DagBuildError::Cycle => PlanError::Cycle,
    })
}

/// 派发内核的不可变共享面（[`DagDriver::Shared`]）
///
/// WHY 与 State 分裂：节点 future 借用本面跨整个运行在飞存活，`State` 持可变
/// 记账（env/counters/写窗口）——两引用类型层不相交，借用冲突由构造排除。
struct PlanShared<'a> {
    /// 运行器（guards / executor / 声明索引 / arbiter）
    runner: &'a PlanRunner,
    /// 本次执行的计划
    plan: &'a ToolPlan,
    /// 运行选项
    opts: &'a PlanRunOptions,
    /// 前驱表（输入拼接，`predecessor_map` 一次构建）
    preds: &'a HashMap<&'a str, Vec<&'a str>>,
    /// 计划级执行上下文（执行器构造可追溯调用）
    plan_ctx: PlanExecCtx<'a>,
}

/// 派发附着物 —— admit 期产物（输入拼接 + 预算许可），execute 期移入 future
struct NodeDispatch {
    /// 节点下标（admit 顺序核对，`dispatches` 同进同出的不变式锁）
    idx: usize,
    /// 由前驱结果拼出的节点输入
    input: String,
    /// 共享预算许可（由节点 future 持有，覆盖整个执行区间并在取消/超时 drop 时归还）
    budget: Option<ArbiterPermit>,
}

/// 派发内核的可变记账面（[`DagDriver::State`]）
struct PlanDriverState {
    /// 节点结果环境（中间结果驻留，不占模型上下文）
    env: HashMap<String, String>,
    /// 运行计数与回填预算
    counters: RunCounters,
    /// ConflictAware 在飞写的资源访问集合（写准入冲突判据）
    in_flight_writes: Vec<(String, AccessSet)>,
    /// 写集束窗口的尾随读额度（ADR-333 D3）：
    /// `usize::MAX` = 哨兵「本集束周期内尚无写准入」——此刻读安全节点不受
    /// 尾随约束（与现状逐位一致，纯读 DAG 行为不变）；写准入时重置为
    /// `max_reads_behind_write`，尾随读准入递减一，归零即停填；派发迭代顶
    /// 检测到窗口排空（= 写已完成，写只在空窗准入、必在窗口内到完成）即恢复
    /// 哨兵，开始新的集束周期。
    trailing: usize,
    /// admit → execute 的派发附着物（内核同序调用，先进先出）
    dispatches: VecDeque<NodeDispatch>,
}

/// 统一内核的 gqep 驱动（单元结构；生命周期只活在 impl 的关联类型上）
struct PlanDriver;

impl<'a> DagDriver<'a, String, usize, NodeOutcome, PlanNodeError> for PlanDriver {
    type Fut = BoxFuture<'a, Termination<NodeOutcome, PlanNodeError>>;
    type Shared = PlanShared<'a>;
    type State = PlanDriverState;

    fn pick(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        ready: &mut ReadyEdit<'_>,
        in_flight: usize,
    ) -> Option<usize> {
        let executor = shared.runner.executor.as_ref();
        let index = &shared.runner.declared_index;
        if shared.runner.guards.write_window == WriteWindowPolicy::ConflictAware {
            return pick_conflict_aware(
                ready,
                shared.plan,
                executor,
                index,
                &state.in_flight_writes,
                in_flight == 0,
            );
        }
        let idx = ready.peek()?;
        let node = &shared.plan.nodes[idx];
        if node_is_read_safe(node, executor, index) {
            // 读安全：集束额度耗尽即停填（哨兵 MAX 期永不触零）
            if state.trailing == 0 {
                return None;
            }
            state.trailing -= 1;
            return ready.pop();
        }
        // 非读安全（显式 Write / 未知）：独占窗口——空窗才准入
        if in_flight == 0 {
            ready.pop()
        } else {
            None
        }
    }

    fn on_dispatch_top(_shared: &'a Self::Shared, state: &mut Self::State, window_empty: bool) {
        // 窗口排空 ⇒ 无写集束在飞，恢复读无约束态，
        // 防止「尾随额度归零」泄漏到下一个集束周期饿死后续读节点。
        if window_empty {
            state.trailing = usize::MAX;
        }
    }

    fn admit(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        idx: usize,
        node: &'a DagNode<String, usize>,
        _in_flight: usize,
    ) -> Result<bool, PlanNodeError> {
        let node = &shared.plan.nodes[node.data];
        let executor = shared.runner.executor.as_ref();
        let index = &shared.runner.declared_index;
        let read_safe = node_is_read_safe(node, executor, index);
        let mut stop_filling = false;
        if !read_safe {
            match shared.runner.guards.write_window {
                WriteWindowPolicy::Exclusive => stop_filling = true,
                WriteWindowPolicy::Batched {
                    max_reads_behind_write,
                } => {
                    state.trailing = max_reads_behind_write;
                }
                WriteWindowPolicy::ConflictAware => {
                    let access = executor.declared_access_for(
                        node.tool_name.as_deref().unwrap_or_default(),
                        node.args_json.as_deref().unwrap_or_default(),
                    );
                    if access.has_unknown() {
                        stop_filling = true;
                    }
                    state.in_flight_writes.push((node.id.clone(), access));
                }
            }
        }
        let input = inputs_of_precomputed(shared.preds, &state.env, &node.id);
        // 数据算子不消耗 provider 预算；ToolCall 在首次 poll 前取得非阻塞许可。
        let budget = if node.op == ToolOp::ToolCall {
            shared
                .runner
                .acquire_node_budget()
                .map_err(|error| match error {
                    PlanRunError::Overloaded { issued, total } => {
                        PlanNodeError::Overloaded { issued, total }
                    }
                    other => {
                        // acquire_node_budget 只产出 Overloaded（防御臂，不谎报）
                        debug_assert!(false, "acquire_node_budget 非 Overloaded: {other:?}");
                        PlanNodeError::Overloaded {
                            issued: 0,
                            total: 0,
                        }
                    }
                })?
        } else {
            None
        };
        state
            .dispatches
            .push_back(NodeDispatch { idx, input, budget });
        Ok(stop_filling)
    }

    fn execute(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        idx: usize,
        node: &'a DagNode<String, usize>,
    ) -> Self::Fut {
        let dispatch = state.dispatches.pop_front().unwrap_or(NodeDispatch {
            idx,
            input: "[]".to_string(),
            budget: None,
        });
        debug_assert_eq!(
            dispatch.idx, idx,
            "admit 与 execute 必须同序配对（单所有者填窗循环不变式）"
        );
        let runner = shared.runner;
        let node = &shared.plan.nodes[node.data];
        let input = dispatch.input;
        let budget = dispatch.budget;
        let plan_ctx = shared.plan_ctx;
        // 绝对 deadline / 外部取消由内核 wrap_node 包裹（与旧 node_future 同序）
        Box::pin(async move {
            // 许可由本 future 持有，覆盖整个节点执行区间并在取消/超时 drop 时归还。
            let _budget = budget;
            match runner.exec_node_ctx(node, &input, plan_ctx).await {
                Ok(value) => Termination::Completed(Ok(value)),
                Err(error) => Termination::Completed(Err(PlanNodeError::Node(error))),
            }
        })
    }

    /// 提交一次节点完成 —— 计数、预算、环境、后继就绪四件事都只在这里发生
    ///
    /// WHY 单点提交：提交序列因此是 DAG 偏序的**一条线性化**（内核在飞集合由
    /// 单所有者循环轮询，完成事件只有本路径消费）。
    fn commit(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        node: &'a DagNode<String, usize>,
        result: Termination<NodeOutcome, PlanNodeError>,
        completed_before: usize,
    ) -> Commit<String, PlanNodeError> {
        state.counters.nodes_executed += 1;
        let node_id = node.id.clone();
        let node = &shared.plan.nodes[node.data];
        // ConflictAware 写完成即摘出在飞写集合（原 dispatch_kernel 在循环内摘除,
        // 提交单点化后归 commit 入口——所有可继续调度的路径都在此覆盖）
        state.in_flight_writes.retain(|(id, _)| id != &node.id);
        if node.op == ToolOp::ToolCall {
            state.counters.tool_calls += 1;
        }
        let fail_fast = shared.opts.fail_fast;
        let value = match result {
            Termination::Completed(Ok(out)) => {
                // W4b（ADR-325 D6）：执行器侧载荷截断 ⇒ 真实输出规模 ≥ 载荷上界。
                // 载荷上界与回填预算上界同源对齐（MAX_BUDGET_BYTES）时即预算触界，
                // 按 halted 处理恢复层间熔断细粒度（V8 翻回）；`truncated` 标志
                // 置位保证 --plan-strict 可见。
                if out.executor_truncated {
                    state.counters.truncated = true;
                    state.counters.halted = true;
                }
                out.value
            }
            // 非 fail-fast：错误作为节点结果，下游可见并自行处理（legacy fail-soft 语义）。
            Termination::Completed(Err(PlanNodeError::Node(error))) if !fail_fast => {
                format!(r#"{{"error":{error:?}}}"#)
            }
            Termination::Completed(Err(PlanNodeError::Node(error))) => {
                return Commit::Abort(DagExit::NodeFailed {
                    node_id,
                    error: PlanNodeError::Node(error),
                    completed: completed_before,
                });
            }
            Termination::Completed(Err(PlanNodeError::Overloaded { .. })) => {
                // 结构不可达（Overloaded 仅 admit 期产出）；防御折叠为节点错误
                debug_assert!(false, "commit 不承载 Overloaded");
                r#"{"error":"overloaded"}"#.to_string()
            }
            Termination::Deadline => {
                return Commit::Abort(DagExit::TimedOut {
                    completed: completed_before,
                });
            }
            Termination::Cancelled => {
                return Commit::Abort(DagExit::Cancelled {
                    completed: completed_before,
                });
            }
        };

        let remaining = shared
            .runner
            .guards
            .budget_bytes
            .saturating_sub(state.counters.used_bytes);
        let (value, cut) = truncate_to_budget(value, remaining);
        if cut {
            state.counters.truncated = true;
        }
        state.counters.used_bytes += value.len();
        state.env.insert(node.id.clone(), value);
        if state.counters.used_bytes >= shared.runner.guards.budget_bytes {
            state.counters.truncated = true;
            state.counters.halted = true;
        }
        if state.counters.halted {
            // 预算/执行器截断耗尽：与旧实现「commit 返回后循环检 halted 折断」逐位等价
            return Commit::Halt;
        }
        Commit::Advance
    }
}

/// ConflictAware 的写准入：未知写仅在空窗准入，其他写扫描就绪队列跳过冲突项
fn pick_conflict_aware(
    ready: &mut ReadyEdit<'_>,
    plan: &ToolPlan,
    executor: &dyn ToolExecutor,
    index: &SideEffectIndex,
    active: &[(String, AccessSet)],
    window_empty: bool,
) -> Option<usize> {
    let entries = ready.fifo_entries()?;
    for (offset, &pos) in entries.iter().enumerate() {
        let node = &plan.nodes[pos];
        let admissible = if node_is_read_safe(node, executor, index) {
            // 读节点保持队首顺序（首个读安全项即准入）
            true
        } else {
            let access = executor.declared_access_for(
                node.tool_name.as_deref().unwrap_or_default(),
                node.args_json.as_deref().unwrap_or_default(),
            );
            if access.has_unknown() {
                window_empty
            } else {
                !active.iter().any(|(_, other)| conflicts(&access, other))
            }
        };
        if admissible {
            return if offset == 0 {
                ready.pop()
            } else {
                ready.fifo_take_offset(offset)
            };
        }
    }
    None
}

impl PlanRunner {
    /// 单层执行 — 全读并发 / 全写串行 / 混层按「写屏障」分段
    ///
    /// # 返回
    /// `true` = 回填预算超限（调用方置 `truncated` 并终止后续层）;
    /// `false` = 本层正常完成。
    async fn exec_layer(
        &self,
        plan: &ToolPlan,
        layer: &[ToolNode],
        env: &mut HashMap<String, String>,
        tool_calls: &mut usize,
        nodes_executed: &mut usize,
    ) -> bool {
        let read_flags: Vec<bool> = layer
            .iter()
            .map(|n| node_is_read_safe(n, self.executor.as_ref(), &self.declared_index))
            .collect();
        if read_flags.iter().all(|r| *r) {
            return self
                .exec_layer_concurrent(plan, layer, env, tool_calls, nodes_executed)
                .await;
        }
        if read_flags.iter().all(|r| !*r) {
            return self
                .exec_layer_serial(plan, layer, env, tool_calls, nodes_executed)
                .await;
        }
        self.exec_layer_segmented(plan, layer, &read_flags, env, tool_calls, nodes_executed)
            .await
    }

    /// 混层执行 — 以「可能写」节点为屏障切分为读段
    ///
    /// WHY 不是整层串行也不是全层并发：
    /// - 整层串行会让 1 个写节点拖住同层最多 64 个只读节点（ADR-281 实测的退化点）；
    /// - 全层并发会让写序由调度器决定（不可复现、审计链失序）。
    ///
    /// 读段内部并发、读段之间按声明序被写节点隔开、读写**不**并发 —— 既保住
    /// 「写节点严格按声明序执行、读节点不跨越写节点观察外部状态」的既有语义，
    /// 又让同段只读节点并行。
    ///
    /// 层内无边界（Kahn 分层保证），故读节点不依赖同层写节点的输出；跨段回填
    /// 仍走同一 `accumulate`，不引入第二套预算/取消真值源（ADR-277 教训）。
    async fn exec_layer_segmented(
        &self,
        plan: &ToolPlan,
        layer: &[ToolNode],
        read_flags: &[bool],
        env: &mut HashMap<String, String>,
        tool_calls: &mut usize,
        nodes_executed: &mut usize,
    ) -> bool {
        let mut seg_start = 0usize;
        for (idx, node) in layer.iter().enumerate() {
            if read_flags[idx] {
                continue;
            }
            if seg_start < idx
                && self
                    .exec_layer_concurrent(
                        plan,
                        &layer[seg_start..idx],
                        env,
                        tool_calls,
                        nodes_executed,
                    )
                    .await
            {
                return true;
            }
            // 单节点写：复用串行路径，保持与「整层串行」逐字同口径的累计/预算判定。
            if self
                .exec_layer_serial(
                    plan,
                    std::slice::from_ref(node),
                    env,
                    tool_calls,
                    nodes_executed,
                )
                .await
            {
                return true;
            }
            seg_start = idx + 1;
        }
        if seg_start < layer.len() {
            return self
                .exec_layer_concurrent(plan, &layer[seg_start..], env, tool_calls, nodes_executed)
                .await;
        }
        false
    }

    /// 串行层执行 — 按既有层序逐节点 `await`（不 spawn、不并发）
    ///
    /// WHY 整层串行:该层存在 `op == ToolCall && side_effect != Some(ReadOnly)` 的节点,
    /// 即有副作用（显式 `Write` 或未声明 `None` 保守按「可能写」处理）。有副作用节点
    /// 不可重排、不可并发:并发会让同层写入顺序由调度器决定 ⇒ 结果不可复现,
    /// 审计链也无法对齐「计划声明顺序」的可审计性契约。
    async fn exec_layer_serial(
        &self,
        plan: &ToolPlan,
        layer: &[ToolNode],
        env: &mut HashMap<String, String>,
        tool_calls: &mut usize,
        nodes_executed: &mut usize,
    ) -> bool {
        for node in layer {
            // 每个节点用「前序节点已回填」的 env 计算输入（数据依赖需逐节点可见）
            let input = self.inputs_of(plan, env, &node.id);
            let out = self.exec_node(node, &input).await;
            let exec_truncated = accumulate(node, out, env, tool_calls, nodes_executed);
            // W4b：执行器侧截断视同预算触界（真实输出 ≥ 载荷上界，与回填预算
            // 上界对齐——层间熔断细粒度恢复，V8 翻回）
            if exec_truncated
                || env.values().map(String::len).sum::<usize>() > self.guards.budget_bytes
            {
                return true;
            }
        }
        false
    }

    /// 并发层执行 — 只读/纯数据算子层:`Semaphore` 限制同时进行的节点数
    ///
    /// WHY 有界而非无上限 spawn:无上限 spawn 会把整层一次性推入运行时就绪队列,
    /// 在飞任务数与峰值内存随层宽线性增长（层宽受 `max_steps` 限制但仍可达 64）;
    /// 信号量把在飞节点数钉死在 `concurrency`,限流只延后不拒绝。
    async fn exec_layer_concurrent(
        &self,
        plan: &ToolPlan,
        layer: &[ToolNode],
        env: &mut HashMap<String, String>,
        tool_calls: &mut usize,
        nodes_executed: &mut usize,
    ) -> bool {
        let permits = Arc::new(Semaphore::new(self.concurrency.max(1)));
        let mut tasks = FuturesUnordered::new();
        for node in layer {
            let input = self.inputs_of(plan, env, &node.id);
            let node_ref = node.clone();
            let sem = Arc::clone(&permits);
            tasks.push(async move {
                // 必须先取许可再执行:在飞节点数恒 ≤ concurrency（有界上界）
                let _permit = match sem.acquire_owned().await {
                    Ok(p) => p,
                    // 信号量在本运行器生命周期内不会被 close;防御性 fail-soft,不 panic
                    Err(_) => {
                        return (
                            node_ref,
                            NodeOutcome {
                                value: r#"{"error":"concurrency gate closed"}"#.to_string(),
                                executor_truncated: false,
                            },
                        );
                    }
                };
                let out = self.exec_node(&node_ref, &input).await;
                (node_ref, out)
            });
        }
        while let Some((node, out)) = tasks.next().await {
            let exec_truncated = accumulate(&node, out, env, tool_calls, nodes_executed);
            // 回填预算守卫:环境累积超限即截断（与串行层完全同口径；
            // W4b：执行器侧截断同判，见 exec_layer_serial 注释）
            if exec_truncated
                || env.values().map(String::len).sum::<usize>() > self.guards.budget_bytes
            {
                return true;
            }
        }
        false
    }

    /// 执行单个节点（数据算子 / 工具调用）—— legacy `run` 路径
    ///
    /// W4b（ADR-325 D6）：工具调用改走 [`ToolExecutor::execute_typed`]——
    /// ctx 为 **legacy 合成形**（`approve_writes=false` + `side_effect=None`），
    /// 与旧 `execute` 路径的审批口径逐位一致；fail-soft 语义不变（Err 经
    /// `error_text` 逐字回环后折叠成节点错误 JSON）。
    async fn exec_node(&self, node: &ToolNode, input: &str) -> NodeOutcome {
        match node.op {
            ToolOp::ToolCall => {
                // validate 已保证二者齐备;但缺字段不再靠 expect 不变量——
                // 与下方执行失败同型 fail-soft(错误文本进节点结果，可审计不 panic)。
                let Some(tool) = node.tool_name.as_deref() else {
                    return NodeOutcome {
                        value: r#"{"error":"missing tool_name"}"#.to_string(),
                        executor_truncated: false,
                    };
                };
                let Some(args) = node.args_json.as_deref() else {
                    return NodeOutcome {
                        value: r#"{"error":"missing args_json"}"#.to_string(),
                        executor_truncated: false,
                    };
                };
                // legacy 合成 ctx：无计划身份（plan_id 固定），审批口径 = 旧
                // `execute` 路径（无写放行位、无节点副作用声明）。
                let ctx = NodeExecCtx {
                    plan: PlanExecCtx {
                        plan_id: "legacy",
                        approve_writes: false,
                        cancel: None,
                    },
                    node_id: &node.id,
                    side_effect: None,
                };
                // 工具失败不 panic:错误文本作为节点结果（调用方审计）
                let result = self.executor.execute_typed(&ctx, tool, args).await;
                match result.status {
                    ToolExecStatus::Ok => NodeOutcome {
                        value: result.payload.unwrap_or_default(),
                        executor_truncated: result.truncated,
                    },
                    _ => NodeOutcome {
                        value: format!(r#"{{"error":{:?}}}"#, result.error_text()),
                        executor_truncated: false,
                    },
                }
            }
            ToolOp::Map => {
                let field = node.field.as_deref().unwrap_or("");
                NodeOutcome {
                    value: map_field(input, field),
                    executor_truncated: false,
                }
            }
            ToolOp::Filter => {
                let pred = node.predicate.as_deref().unwrap_or("");
                NodeOutcome {
                    value: filter_by_predicate(input, pred),
                    executor_truncated: false,
                }
            }
            ToolOp::Aggregate => {
                let field = node.field.as_deref().unwrap_or("");
                NodeOutcome {
                    value: aggregate_field(input, field),
                    executor_truncated: false,
                }
            }
            ToolOp::Limit => NodeOutcome {
                value: limit_input(input),
                executor_truncated: false,
            },
            ToolOp::Sort => NodeOutcome {
                value: sort_by_field(input, node.field.as_deref().unwrap_or("")),
                executor_truncated: false,
            },
        }
    }

    /// 带上下文的单节点执行 —— [`Self::run_with`] 专用（legacy `run` 仍走 [`Self::exec_node`]）
    ///
    /// # 参数
    /// - `node`:待执行节点;
    /// - `input`:由前驱结果拼出的输入（数据算子用；ToolCall 忽略）;
    /// - `plan_ctx`:本次运行的计划级上下文，与 `node` 一起装配成 [`NodeExecCtx`] 交给
    ///   [`ToolExecutor::execute_node`]。
    ///
    /// # 返回
    /// - `Ok(NodeOutcome)`:执行结果（值 + 执行器侧截断标志）;
    /// - `Err(String)`:工具失败**或** ToolCall 缺字段。与 legacy 不同，这里不在内部把
    ///   错误折叠成 `{"error":...}` 节点结果 —— 是否终止由 `fail_fast` 决定，故折叠推迟到
    ///   [`Self::commit`]。
    ///
    /// WHY 与 [`Self::exec_node`] 并存而不改它的签名:legacy `run` 的行为必须逐位不变
    /// （`tests/toolplan_concurrency_proptest.rs` 的不变量锁），其「Err 折叠成节点错误文本」
    /// 的 fail-soft 语义就在这里分叉。
    ///
    /// W4b（ADR-325 D6）：消费 [`ToolExecutor::execute_typed`]——typed 终点，
    /// 非 Ok 态经 `error_text` 重构为 legacy 形态 Err（`from_legacy_err` 逐字
    /// 回环 proptest 已锁，文案零变化），截断标志随 `NodeOutcome` 上行。
    async fn exec_node_ctx(
        &self,
        node: &ToolNode,
        input: &str,
        plan_ctx: PlanExecCtx<'_>,
    ) -> Result<NodeOutcome, String> {
        match node.op {
            ToolOp::ToolCall => {
                // validate 已保证二者齐备，但缺字段仍 fail-soft（错误文本可审计、不 panic）。
                let Some(tool) = node.tool_name.as_deref() else {
                    return Err("missing tool_name".to_string());
                };
                let Some(args) = node.args_json.as_deref() else {
                    return Err("missing args_json".to_string());
                };
                let ctx = NodeExecCtx {
                    plan: plan_ctx,
                    node_id: &node.id,
                    side_effect: node.side_effect,
                };
                let result = self.executor.execute_typed(&ctx, tool, args).await;
                match result.status {
                    ToolExecStatus::Ok => Ok(NodeOutcome {
                        value: result.payload.unwrap_or_default(),
                        executor_truncated: result.truncated,
                    }),
                    _ => Err(result.error_text()),
                }
            }
            ToolOp::Map => Ok(NodeOutcome {
                value: map_field(input, node.field.as_deref().unwrap_or("")),
                executor_truncated: false,
            }),
            ToolOp::Filter => Ok(NodeOutcome {
                value: filter_by_predicate(input, node.predicate.as_deref().unwrap_or("")),
                executor_truncated: false,
            }),
            ToolOp::Aggregate => Ok(NodeOutcome {
                value: aggregate_field(input, node.field.as_deref().unwrap_or("")),
                executor_truncated: false,
            }),
            ToolOp::Limit => Ok(NodeOutcome {
                value: limit_input(input),
                executor_truncated: false,
            }),
            ToolOp::Sort => Ok(NodeOutcome {
                value: sort_by_field(input, node.field.as_deref().unwrap_or("")),
                executor_truncated: false,
            }),
        }
    }

    /// 节点输入 — 首节点用 "[]" 空数组,后续节点取前驱结果 join
    fn inputs_of(&self, plan: &ToolPlan, env: &HashMap<String, String>, node_id: &str) -> String {
        let preds: Vec<&str> = plan
            .edges
            .iter()
            .filter(|e| e.to == node_id)
            .map(|e| e.from.as_str())
            .collect();
        if preds.is_empty() {
            return "[]".to_string();
        }
        let parts: Vec<String> = preds.iter().filter_map(|p| env.get(*p).cloned()).collect();
        if parts.is_empty() {
            "[]".to_string()
        } else {
            format!("[{}]", parts.join(","))
        }
    }
}

/// 统一内核的终止态（W-U1 / ADR-326 D1）——聚合策略归包装层，内核只报告
/// 「为何停止」。软/硬截止的翻译在 [`PlanRunner::dispatch_kernel`] 内完成。
#[derive(Debug, Clone, PartialEq, Eq)]
enum KernelExit {
    /// 全部就绪节点提交完毕（含预算耗尽折断——`counters.truncated` 已置位）
    Completed,
    /// 计划级 deadline 触界（派发顶或节点 `timeout_at`）
    TimedOut {
        /// 终止前已提交节点数
        completed: usize,
    },
    /// 外部取消（legacy `run` 传 `cancel=None` ⇒ 结构不可达）
    Cancelled {
        /// 终止前已提交节点数
        completed: usize,
    },
    /// fail_fast 节点失败（legacy 契约 `fail_fast=false` ⇒ 结构不可达）
    NodeFailed {
        /// 失败节点
        node_id: String,
        /// 失败文本
        error: String,
        /// 终止前已提交节点数
        completed: usize,
    },
}

/// 逃生门读取（ADR-326 D5）：`CHIMERA_PLAN_KERNEL=legacy`（或 `layered`）⇒
/// `run` 走分层屏障内核 [`PlanRunner::run_legacy_segmented`]（一个版本窗）。
/// 未设/其他值 = unified（默认）。
fn plan_kernel_legacy() -> bool {
    matches!(
        std::env::var("CHIMERA_PLAN_KERNEL").ok().as_deref(),
        Some("legacy") | Some("layered")
    )
}

/// 一次 `run_with` 运行的可变计数与预算状态（[`PlanRunner::commit`] 的唯一写入面）
#[derive(Default)]
struct RunCounters {
    /// 已提交的 ToolCall 节点数
    tool_calls: usize,
    /// 已提交的节点数（含数据算子）
    nodes_executed: usize,
    /// 已回填的字节数（增量累加，不重扫环境）
    used_bytes: usize,
    /// 有节点结果被预算截断（或预算已耗尽）—— 粘滞位，进 `PlanSummary`
    truncated: bool,
    /// 预算耗尽:与 `truncated` 分开，因为截断只标记内容而仍可继续执行
    halted: bool,
}

/// 前驱表 —— 一次构建，替代 `run_with` 为每个节点全边扫描
fn predecessor_map(plan: &ToolPlan) -> HashMap<&str, Vec<&str>> {
    let mut preds: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &plan.edges {
        preds
            .entry(edge.to.as_str())
            .or_default()
            .push(edge.from.as_str());
    }
    preds
}

/// 用前驱表拼节点输入（与 [`PlanRunner::inputs_of`] 同语义）
///
/// 依赖就绪即派发 ⇒ 每个前驱在派发时都已提交，故 `parts` 与 `parents` **等长**；
/// 过去的静默 `filter_map` 会把缺失的前驱吃掉，节点于是拿到一个少了某段输入的数组
/// 却毫无征兆。debug 档当场中止，release 档仍走原路径（不新增 panic 面）。
fn inputs_of_precomputed(
    preds: &HashMap<&str, Vec<&str>>,
    env: &HashMap<String, String>,
    node_id: &str,
) -> String {
    let Some(parents) = preds.get(node_id) else {
        return "[]".to_string();
    };
    let parts: Vec<&str> = parents
        .iter()
        .filter_map(|parent| env.get(*parent).map(String::as_str))
        .collect();
    debug_assert_eq!(
        parts.len(),
        parents.len(),
        "node {node_id} dispatched before all its predecessors committed"
    );
    if parts.is_empty() {
        "[]".to_string()
    } else {
        format!("[{}]", parts.join(","))
    }
}

/// 回填预算截断（退到 UTF-8 字符边界，绝不切出半个多字节字符）
fn truncate_to_budget(mut value: String, remaining: usize) -> (String, bool) {
    if value.len() <= remaining {
        return (value, false);
    }
    let mut end = remaining;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    (value, true)
}

/// 终端节点汇总：单终端保持 legacy 语义；多终端返回 `{"terminals":{...}}`
///
/// WHY 多终端要带键:legacy `run` 在多个终端里按声明序倒序取一个（ADR-277），
/// 那是**丢信息**的 —— 依赖就绪派发下多条分支同时收敛是常态，其余终端的结果同样是
/// 计划产出，静默丢弃会让模型误以为只有一条路径被执行过。
fn terminal_summary(plan: &ToolPlan, env: &HashMap<String, String>) -> String {
    let terminals: Vec<&str> = plan
        .nodes
        .iter()
        .filter(|node| !plan.edges.iter().any(|edge| edge.from == node.id))
        .map(|node| node.id.as_str())
        .collect();
    match terminals.as_slice() {
        [] => "{}".to_string(),
        [only] => env.get(*only).cloned().unwrap_or_else(|| "{}".to_string()),
        many => {
            let mut entries: Vec<String> = Vec::with_capacity(many.len());
            for id in many {
                let value = env.get(*id).cloned().unwrap_or_else(|| "{}".to_string());
                let key = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
                entries.push(format!("{key}:{value}"));
            }
            format!("{{\"terminals\":{{{}}}}}", entries.join(","))
        }
    }
}

/// 节点结果回填 — `tool_calls`/`nodes_executed` 累加 + 环境写入
///
/// WHY 抽公共函数:串行层与并发层必须共用同一回填口径,否则「层策略」会悄悄
/// 改变统计计数与截断判定语义（等价性硬门槛:同计划不同并发度 `PlanSummary` 相等）。
///
/// # 返回
/// `out.executor_truncated`（W4b）：执行器侧载荷截断标志——调用方按预算触界
/// 同判（层间熔断细粒度恢复）。
fn accumulate(
    node: &ToolNode,
    out: NodeOutcome,
    env: &mut HashMap<String, String>,
    tool_calls: &mut usize,
    nodes_executed: &mut usize,
) -> bool {
    if node.op == ToolOp::ToolCall {
        *tool_calls += 1;
    }
    *nodes_executed += 1;
    let executor_truncated = out.executor_truncated;
    env.insert(node.id.clone(), out.value);
    executor_truncated
}

/// 节点的有效副作用属性 —— 计划声明 > 执行器能力表 > 配置声明索引 > 未知
///
/// WHY 这个优先级次序:显式声明是计划作者的意图，实现方不得推翻它
/// （否则接入方可把写操作自报为只读来换取并发，层内写序不再由计划决定，
/// 可复现性与审计链同时失效）；三者都不知道时返回 `None`，
/// 由调用方 `node_is_read_safe` 按「可能写」保守处理。
///
/// W3（L2 方案 §6.4）：优先序实现收敛到 L0
/// [`resolve_effect`](nexus_contracts::tool_effects::resolve_effect)（单一真值源,
/// proptest 锁与旧三级形态逐位等价）;第三级查表从「每节点 clone 整 Vec + 线性
/// find」换为 [`SideEffectIndex`] O(1) lookup（索引在 [`PlanRunner::new`]
/// 构造时一次构建）。
fn effective_side_effect(
    node: &ToolNode,
    executor: &dyn ToolExecutor,
    declared: &str,
    index: &SideEffectIndex,
) -> Option<SideEffectDecl> {
    resolve_effect(
        node.side_effect,
        executor.capability_of(declared),
        index.lookup(declared),
    )
}

/// 单节点是否「读安全」——纯数据算子恒安全；ToolCall 需有效副作用 == ReadOnly。
///
/// 「有效副作用」按 `effective_side_effect` 取值：显式声明优先，其次执行器能力表，
/// 再次配置声明索引，皆无 ⇒ 按「可能写」保守处理（未声明 ≠ 只读）。WHY 保守：
/// 并发会让同层写入顺序由调度器决定 ⇒ 结果不可复现、审计链失序（ADR-254 D1 / ADR-281）。
fn node_is_read_safe(
    node: &ToolNode,
    executor: &dyn ToolExecutor,
    index: &SideEffectIndex,
) -> bool {
    node.op != ToolOp::ToolCall
        || effective_side_effect(
            node,
            executor,
            node.tool_name.as_deref().unwrap_or_default(),
            index,
        ) == Some(SideEffectDecl::ReadOnly)
}

/// 分层 — 每节点深度 = 最长路径长度（Kahn 扩展）;同层节点互无依赖
///
/// 返回按深度升序的层列表；**层内按计划声明序**（稳定定序）。
/// 实现:按「入度清零轮次」分层（Kahn 每轮弹出入度=0 的节点 = 一层）;
/// 若放置节点数 < 总数 → 环（validate 已保证无环,防御性校验）。
///
/// WHY 层内必须显式按声明序排序：frontier 由 `HashMap` 迭代构造，层内顺序
/// 不确定（ADR-277 D3 实测：两个终端同层时摘要随并发度漂移）。只读层并发时
/// 顺序不影响结果；有写节点的层由 [`exec_layer_serial`] 逐节点执行，若沿用
/// 不确定的层序，「同层写节点的执行顺序」会跨运行漂移 —— 审计链无法对齐。
fn compute_layers(plan: &ToolPlan) -> Result<Vec<Vec<ToolNode>>, PlanError> {
    // 声明序索引：层内排序键。
    let decl: HashMap<&str, usize> = plan
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let mut indegree: HashMap<&str, usize> =
        plan.nodes.iter().map(|n| (n.id.as_str(), 0)).collect();
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &plan.edges {
        *indegree.entry(e.to.as_str()).or_insert(0) += 1;
        adj.entry(e.from.as_str()).or_default().push(e.to.as_str());
    }
    let mut layer_nodes: Vec<Vec<ToolNode>> = Vec::new();
    let mut frontier: VecDeque<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(n, _)| *n)
        .collect();
    frontier
        .make_contiguous()
        .sort_by_key(|n| decl.get(*n).copied().unwrap_or(usize::MAX));
    let mut placed = 0usize;
    while !frontier.is_empty() {
        let mut next = VecDeque::new();
        let mut layer = Vec::new();
        while let Some(n) = frontier.pop_front() {
            let node = plan
                .nodes
                .iter()
                .find(|x| x.id == n)
                .ok_or_else(|| PlanError::UnknownNode(n.into()))?
                .clone();
            layer.push(node);
            placed += 1;
            if let Some(nexts) = adj.get(n) {
                for m in nexts {
                    let d = indegree
                        .get_mut(m)
                        .ok_or_else(|| PlanError::UnknownNode((*m).into()))?;
                    *d -= 1;
                    if *d == 0 {
                        next.push_back(*m);
                    }
                }
            }
        }
        next.make_contiguous()
            .sort_by_key(|n| decl.get(*n).copied().unwrap_or(usize::MAX));
        layer_nodes.push(layer);
        frontier = next;
    }
    if placed != plan.nodes.len() {
        return Err(PlanError::Cycle);
    }
    Ok(layer_nodes)
}

/// Map — 提取 field 字段（简化:对 JSON 数组元素做字段抽取;非 JSON 原样透传）
fn map_field(input: &str, field: &str) -> String {
    if field.is_empty() {
        return input.to_string();
    }
    // 简化实现:按逗号分隔顶层元素,提取 "field":value 模式（DSL 有界性保证）
    let items: Vec<&str> = input
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let extracted: Vec<String> = items
        .iter()
        .filter_map(|item| extract_field(item, field))
        .collect();
    format!("[{}]", extracted.join(","))
}

/// 提取 JSON 对象的字段值（简化:查找 `"field":value` 模式）
fn extract_field(item: &str, field: &str) -> Option<String> {
    let needle = format!("\"{field}\":");
    let pos = item.find(&needle)?;
    let rest = &item[pos + needle.len()..];
    let end = rest.find([',', '}']).unwrap_or(rest.len());
    Some(rest[..end].trim().to_string())
}

/// Filter — 谓词过滤（简化:`field==value` 字面量相等）
fn filter_by_predicate(input: &str, predicate: &str) -> String {
    if predicate.is_empty() {
        return input.to_string();
    }
    let (field, value) = predicate
        .split_once("==")
        .map(|(f, v)| (f.trim(), v.trim()))
        .unwrap_or(("", ""));
    let items: Vec<&str> = input
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let kept: Vec<&str> = items
        .iter()
        .filter(|item| {
            extract_field(item, field)
                .map(|v| v.trim_matches('"') == value.trim_matches('"'))
                .unwrap_or(false)
        })
        .copied()
        .collect();
    format!("[{}]", kept.join(","))
}

/// Aggregate — 字段求和/计数（field 前缀 `sum:` = 求和,`count:` = 计数,默认求和）
fn aggregate_field(input: &str, field: &str) -> String {
    let (op, field_name) = field.split_once(':').unwrap_or(("sum", field));
    let items: Vec<&str> = input
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    match op {
        "count" => format!("{}", items.len()),
        _ => {
            // 求和:提取数值字段
            let total: f64 = items
                .iter()
                .filter_map(|item| extract_field(item, field_name))
                .filter_map(|v| v.parse::<f64>().ok())
                .sum();
            format!("{total}")
        }
    }
}

/// Limit — 截断（简化:取前 10 项;有界 DSL）
fn limit_input(input: &str) -> String {
    let items: Vec<&str> = input
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(10)
        .collect();
    format!("[{}]", items.join(","))
}

/// Sort — 按字段降序（简化:数值/字典序,稳定）
fn sort_by_field(input: &str, field: &str) -> String {
    let mut items: Vec<&str> = input
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    items.sort_by(|a, b| {
        let va = extract_field(a, field).unwrap_or_default();
        let vb = extract_field(b, field).unwrap_or_default();
        // 数值优先,否则字典序（降序）
        match (va.parse::<f64>(), vb.parse::<f64>()) {
            (Ok(x), Ok(y)) => y.partial_cmp(&x).unwrap_or(std::cmp::Ordering::Equal),
            _ => vb.cmp(&va),
        }
    });
    format!("[{}]", items.join(","))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;
    use nexus_contracts::tool_plan::PlanEdge;

    /// 内存工具执行器（测试用;零 IO,无沙箱依赖）
    struct MemExecutor;

    #[async_trait]
    impl ToolExecutor for MemExecutor {
        async fn execute(&self, tool_name: &str, args_json: &str) -> Result<String, String> {
            // 回显工具:产出 JSON 数组元素（模拟检索结果）
            match tool_name {
                "search:docs" => Ok(
                    r#"[{"title":"a","score":3},{"title":"b","score":5},{"title":"c","score":1}]"#
                        .to_string(),
                ),
                "echo" => Ok(args_json.to_string()),
                _ => Err(format!("unknown tool: {tool_name}")),
            }
        }
    }

    fn runner() -> PlanRunner {
        PlanRunner::new(Box::new(MemExecutor), PlanGuards::default())
    }

    /// R9：声明式执行器 —— 仅 `declared_side_effects` 提供只读声明
    struct DeclaringExecutor;

    #[async_trait]
    impl ToolExecutor for DeclaringExecutor {
        async fn execute(&self, _tool_name: &str, args_json: &str) -> Result<String, String> {
            Ok(args_json.to_string())
        }
        fn declared_side_effects(&self) -> Vec<(String, SideEffectDecl)> {
            vec![("mcp.srv.audit".to_string(), SideEffectDecl::ReadOnly)]
        }
    }

    fn tool_call_node(tool: &str, side_effect: Option<SideEffectDecl>) -> ToolNode {
        ToolNode {
            id: format!("call-{tool}"),
            op: ToolOp::ToolCall,
            tool_name: Some(tool.into()),
            args_json: Some("{}".into()),
            field: None,
            predicate: None,
            side_effect,
        }
    }

    #[test]
    fn declared_side_effects_make_tool_read_safe_without_node_declaration() {
        let executor = DeclaringExecutor;
        // W3:索引从执行器声明一次构建(与 PlanRunner::new 同构)
        let index = SideEffectIndex::from_declarations(executor.declared_side_effects());
        let declared = tool_call_node("mcp.srv.audit", None);
        assert!(
            node_is_read_safe(&declared, &executor, &index),
            "执行器批量声明为 ReadOnly ⇒ 计划未声明也应进入并发段"
        );
        let unknown = tool_call_node("mcp.srv.write", None);
        assert!(
            !node_is_read_safe(&unknown, &executor, &index),
            "未声明工具必须按可能写保守串行（fail-closed 不扩散）"
        );
        let explicit_write = tool_call_node("mcp.srv.audit", Some(SideEffectDecl::Write));
        assert!(
            !node_is_read_safe(&explicit_write, &executor, &index),
            "计划显式声明优先于执行器声明"
        );
    }

    #[test]
    fn default_executor_declares_no_side_effects() {
        assert!(MemExecutor.declared_side_effects().is_empty());
        let index = SideEffectIndex::empty();
        let unknown = tool_call_node("mcp.srv.audit", None);
        assert!(
            !node_is_read_safe(&unknown, &MemExecutor, &index),
            "默认空集 ⇒ 行为与改造前逐字一致（保守串行）"
        );
    }

    fn node(id: &str, op: ToolOp) -> ToolNode {
        ToolNode {
            id: id.into(),
            op,
            tool_name: None,
            args_json: None,
            field: None,
            predicate: None,
            side_effect: None,
        }
    }

    /// 端到端 — ToolCall → Sort → Limit → Map 链式执行
    #[tokio::test]
    async fn full_pipeline_executes() {
        let mut map = node("map1", ToolOp::Map);
        map.field = Some("title".into());
        let plan = ToolPlan {
            id: "plan-1".into(),
            nodes: vec![
                ToolNode {
                    id: "fetch".into(),
                    op: ToolOp::ToolCall,
                    tool_name: Some("search:docs".into()),
                    args_json: Some(r#"{"q":"rust"}"#.into()),
                    field: None,
                    predicate: None,
                    side_effect: Some(SideEffectDecl::ReadOnly),
                },
                node("sort1", ToolOp::Sort),
                node("limit1", ToolOp::Limit),
                map,
            ],
            edges: vec![
                PlanEdge {
                    from: "fetch".into(),
                    to: "sort1".into(),
                },
                PlanEdge {
                    from: "sort1".into(),
                    to: "limit1".into(),
                },
                PlanEdge {
                    from: "limit1".into(),
                    to: "map1".into(),
                },
            ],
        };
        let summary = runner().run(&plan).await.expect("计划必须执行成功");
        assert_eq!(summary.tool_calls, 1, "1 次工具调用（0 模型往返）");
        assert_eq!(summary.nodes_executed, 4);
        // sort 降序:score 5,3,1 → limit 前 10 → map title
        assert!(
            summary.summary.contains("b"),
            "最高分 b 必须保留: {}",
            summary.summary
        );
        assert!(summary.summary.contains("a"));
        assert!(!summary.truncated);
    }

    /// 冲突拒绝 — 环计划 100% 拒绝（W17 门禁）
    #[tokio::test]
    async fn cycle_rejected() {
        let plan = ToolPlan {
            id: "plan-cycle".into(),
            nodes: vec![
                ToolNode {
                    id: "a".into(),
                    op: ToolOp::ToolCall,
                    tool_name: Some("echo".into()),
                    args_json: Some("{}".into()),
                    field: None,
                    predicate: None,
                    side_effect: Some(SideEffectDecl::ReadOnly),
                },
                node("b", ToolOp::Map),
            ],
            edges: vec![
                PlanEdge {
                    from: "a".into(),
                    to: "b".into(),
                },
                PlanEdge {
                    from: "b".into(),
                    to: "a".into(),
                },
            ],
        };
        assert_eq!(
            runner().run(&plan).await,
            Err(PlanError::Cycle),
            "环必须 100% 拒绝"
        );
    }

    /// 冲突拒绝 — 超步数计划拒绝
    #[tokio::test]
    async fn max_steps_rejected() {
        let nodes: Vec<ToolNode> = (0..10)
            .map(|i| node(&format!("n{i}"), ToolOp::Map))
            .collect();
        let plan = ToolPlan {
            id: "plan-steps".into(),
            nodes,
            edges: vec![],
        };
        let g = PlanGuards {
            max_steps: 5,
            ..PlanGuards::default()
        };
        let r = PlanRunner::new(Box::new(MemExecutor), g);
        assert_eq!(r.run(&plan).await, Err(PlanError::TooManySteps(10)));
    }

    /// 只读模式 — Write 节点拒绝（Plan 模式投影）
    #[tokio::test]
    async fn readonly_mode_rejects_write() {
        let plan = ToolPlan {
            id: "plan-write".into(),
            nodes: vec![ToolNode {
                id: "w".into(),
                op: ToolOp::ToolCall,
                tool_name: Some("edit:file".into()),
                args_json: Some(r#"{"f":"a.txt"}"#.into()),
                field: None,
                predicate: None,
                side_effect: Some(SideEffectDecl::Write),
            }],
            edges: vec![],
        };
        let g = PlanGuards {
            readonly_only: true,
            ..PlanGuards::default()
        };
        let r = PlanRunner::new(Box::new(MemExecutor), g);
        assert!(r.run(&plan).await.is_err(), "只读模式必须拒绝 Write 节点");
    }

    /// 工具失败 — 错误结果入环境,不 panic（调用方审计）
    #[tokio::test]
    async fn tool_failure_is_graceful() {
        let plan = ToolPlan {
            id: "plan-fail".into(),
            nodes: vec![ToolNode {
                id: "f".into(),
                op: ToolOp::ToolCall,
                tool_name: Some("ghost:tool".into()),
                args_json: Some("{}".into()),
                field: None,
                predicate: None,
                side_effect: Some(SideEffectDecl::ReadOnly),
            }],
            edges: vec![],
        };
        let summary = runner().run(&plan).await.expect("计划不因工具失败而失败");
        assert_eq!(summary.tool_calls, 1);
        assert!(
            summary.summary.contains("error"),
            "错误结果必须可见: {}",
            summary.summary
        );
    }

    /// 数据算子 — Filter / Aggregate 独立行为
    #[tokio::test]
    async fn filter_and_aggregate_ops() {
        // Filter
        let filtered = filter_by_predicate(r#"[{"t":"a","v":1},{"t":"b","v":2}]"#, "t==b");
        assert!(filtered.contains("b"));
        assert!(!filtered.contains("\"a\""));
        // Aggregate sum
        let summed = aggregate_field(r#"[{"v":1},{"v":2},{"v":3}]"#, "v");
        assert_eq!(summed, "6");
        // Aggregate count
        let counted = aggregate_field(r#"[{"v":1},{"v":2}]"#, "count:");
        assert_eq!(counted, "2");
    }

    /// 回填预算 — 超限截断标记
    #[tokio::test]
    async fn budget_truncation() {
        let plan = ToolPlan {
            id: "plan-budget".into(),
            nodes: vec![ToolNode {
                id: "big".into(),
                op: ToolOp::ToolCall,
                tool_name: Some("echo".into()),
                args_json: Some(r#"{"big":"x"}"#.into()),
                field: None,
                predicate: None,
                side_effect: Some(SideEffectDecl::ReadOnly),
            }],
            edges: vec![],
        };
        let g = PlanGuards {
            budget_bytes: 8,
            ..PlanGuards::default()
        };
        let r = PlanRunner::new(Box::new(MemExecutor), g);
        let summary = r.run(&plan).await.expect("执行成功");
        assert!(summary.truncated, "超预算必须截断标记");
        assert_eq!(
            summary.truncation,
            Some(TruncationReason::BudgetBytes),
            "回填预算截断必须归因 BudgetBytes（ADR-268）"
        );
    }

    /// 同层并行 — 无依赖节点并行执行（WI-16 门禁:无冲突层内全并行）
    ///
    /// 两个 ToolCall 各 sleep 100ms,并行下总耗时 < 180ms（串行需 200ms）
    #[tokio::test]
    async fn same_layer_parallel() {
        struct SlowExec;
        #[async_trait]
        impl ToolExecutor for SlowExec {
            async fn execute(&self, _tool: &str, _args: &str) -> Result<String, String> {
                tokio::time::sleep(Duration::from_millis(100)).await;
                Ok("{}".into())
            }
        }
        // 两个无依赖的 ToolCall（同层）→ 并行
        let plan = ToolPlan {
            id: "plan-parallel".into(),
            nodes: vec![
                ToolNode {
                    id: "t1".into(),
                    op: ToolOp::ToolCall,
                    tool_name: Some("a".into()),
                    args_json: Some("{}".into()),
                    field: None,
                    predicate: None,
                    side_effect: Some(SideEffectDecl::ReadOnly),
                },
                ToolNode {
                    id: "t2".into(),
                    op: ToolOp::ToolCall,
                    tool_name: Some("b".into()),
                    args_json: Some("{}".into()),
                    field: None,
                    predicate: None,
                    side_effect: Some(SideEffectDecl::ReadOnly),
                },
            ],
            edges: vec![],
        };
        let r = PlanRunner::new(Box::new(SlowExec), PlanGuards::default());
        let started = std::time::Instant::now();
        let summary = r.run(&plan).await.expect("执行成功");
        let elapsed = started.elapsed();
        assert_eq!(summary.tool_calls, 2);
        assert!(
            elapsed < Duration::from_millis(180),
            "同层必须并行(串行需 200ms,实测 {}ms)",
            elapsed.as_millis()
        );
    }

    /// 超时熔断 — 慢计划截断返回
    #[tokio::test]
    async fn timeout_fuse() {
        struct SlowExecutor;
        #[async_trait]
        impl ToolExecutor for SlowExecutor {
            async fn execute(&self, _tool: &str, _args: &str) -> Result<String, String> {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok("{}".into())
            }
        }
        let plan = ToolPlan {
            id: "plan-slow".into(),
            nodes: vec![
                ToolNode {
                    id: "s1".into(),
                    op: ToolOp::ToolCall,
                    tool_name: Some("t".into()),
                    args_json: Some("{}".into()),
                    field: None,
                    predicate: None,
                    side_effect: Some(SideEffectDecl::ReadOnly),
                },
                node("s2", ToolOp::Map),
            ],
            edges: vec![PlanEdge {
                from: "s1".into(),
                to: "s2".into(),
            }],
        };
        let g = PlanGuards {
            timeout_ms: 50,
            ..PlanGuards::default()
        };
        let r = PlanRunner::new(Box::new(SlowExecutor), g);
        let summary = r.run(&plan).await.expect("执行成功");
        assert!(summary.truncated, "超时必须截断返回");
        assert_eq!(
            summary.truncation,
            Some(TruncationReason::PlanTimeout),
            "计划级熔断必须归因 PlanTimeout（ADR-268）——与预算截断可区分"
        );
    }
}
