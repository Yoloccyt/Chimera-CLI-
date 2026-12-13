use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_compute::workflow::{BoxFuture, Commit, DagDriver, DagNode, ReadyEdit, Termination};
use nexus_compute::{bridge, DispatchPlan, TaskKind};
use nexus_contracts::spec::l5_error::RetryClass;
use nexus_contracts::workflow_contract::{
    NodeId, NodeSpec, ResourceClass, WorkflowError, WorkflowKind, WorkflowNodeState,
    WorkflowOutput, WorkflowRunId, WorkflowRunState, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::workflow::audit::{node_record, AuditEvent, WorkflowAuditWriter};
use crate::workflow::breaker::FailureRateBreaker;
use crate::workflow::chunked::{ChunkedCpuTask, CHUNKED_HANDLER_MISSING_PREFIX, CHUNKED_NO_CHUNKS};
use crate::workflow::gates::{QueueWaitMetrics, ResourceGates};
use crate::workflow::registry::SnapshotData;
use crate::workflow::retry_class::workflow_error_retry_class;
use crate::workflow::telemetry::WorkflowTelemetry;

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
                // 业务重试环(纯抽取为 `run_retry_loop`;口径与等价性论证见其 doc)
                let attempt_ctx = AttemptCtx {
                    spec,
                    node_id,
                    input,
                    handler,
                    attempts_counter,
                    sink,
                    cancelled,
                    snapshot,
                    telemetry,
                    cpu_task_kind,
                    retry_budget,
                    retry_budget_limit,
                    breaker,
                    chunked,
                    cpu_chunk_size,
                    span_inner,
                };
                run_retry_loop(&attempt_ctx).await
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

/// 把一次 handler 结果记进 per-class 失败率熔断窗口（W-V8 P4 语义修正）。
///
/// # WHY 取消不入窗
/// 熔断回答的是「这一类下游**现在还要不要打**」；取消是**调用方主动撤回**，
/// 不是下游劣化。把取消计入失败窗口，会让「用户取消一批任务」把熔断器打开，
/// 进而拒绝后续**健康**的同类请求 —— 这是把调用方行为误判为下游故障。
///
/// # WHY 与内核 drop 路径口径一致
/// 内核级 Deadline / Cancelled 终止**不经本路径**（节点 future 被 drop，`record`
/// 根本不被调用）。自报取消若仍入窗，同一个「节点被取消」的事实在熔断面上就会
/// **取决于竞态**（`run_cpu_chunked` 的块间 `tokio::task::yield_now().await` 正是
/// 两条路径的竞争点）。本函数让两条路径在熔断面上归一为「都不入窗」。
///
/// # WHY 走 `workflow_error_retry_class` 而非硬编码 `matches!`
/// 分类真值源必须唯一且**穷举**（新增 `WorkflowError` 变体而漏分类即编译失败）。
/// 硬编码 `matches!(result, Err(WorkflowError::Cancelled))` 会在变体新增时
/// **静默漏判**，把新的失败类型误归入「不入窗」——熔断器于是对真实劣化视而不见。
///
/// # 作用域边界（**不得**外溢到重试环）
/// 本判定**只**作用于熔断窗口。`failure_verdict` 的
/// `matches!(error, Transient(_) | DeadlineExceeded)` 是既有重试语义，本波次不动；
/// 分类函数**不得**用于改变它，否则会改变重试行为。
///
/// # `breaker = None`（默认）
/// 整段不执行，零开销、零行为变更（与 W-V7 逐字等价）。
fn record_breaker_outcome(
    breaker: Option<&Arc<FailureRateBreaker>>,
    resource: ResourceClass,
    result: &Result<WorkflowOutput, WorkflowError>,
) {
    let Some(breaker) = breaker else {
        return;
    };
    match result {
        Ok(_) => breaker.record(resource, true),
        Err(error) => {
            // 取消 = 调用方主动撤回 ⇒ 既不记失败也不记成功（窗口样本数不变）。
            // 其余五类真失败照旧入窗（未误伤）。
            if workflow_error_retry_class(error) != RetryClass::Cancelled {
                breaker.record(resource, false);
            }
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

/// `WikiDriver::execute` 预绑定捕获面的显式化包（重试环与单跳裁决共用）。
///
/// # WHY 收成结构体
/// 重试环要拿到的捕获局部共 16 个。逐个具名传参会触发
/// `clippy::too_many_arguments`（默认阈值 7），而本波次**禁止新增 `#[allow]`**；
/// 结构体是 clippy 自身推荐的收法。字段名与 `execute` 的捕获局部**逐字同名**，
/// 故搬移进辅助函数的语句保持原样（仅在参数已是引用时去掉多余的 `&`）。
///
/// # WHY 字段按值持有
/// `execute` 的预绑定本就是 owned 局部；按值搬进结构体**不新增任何 clone**。
/// 资源门 permit（`_permit`）**不**进本结构体 —— 它必须继续留在 `execute` 的
/// future 里覆盖整个节点执行区间（见 `execute` 内 `gates.acquire` 的注释）。
struct AttemptCtx {
    spec: NodeSpec,
    node_id: NodeId,
    input: Arc<Vec<u8>>,
    handler: Arc<dyn WorkflowTask>,
    attempts_counter: Arc<AtomicU32>,
    sink: AuditSink,
    cancelled: Arc<AtomicBool>,
    snapshot: Arc<Mutex<SnapshotData>>,
    telemetry: Arc<WorkflowTelemetry>,
    cpu_task_kind: TaskKind,
    retry_budget: Arc<AtomicU32>,
    retry_budget_limit: u32,
    breaker: Option<Arc<FailureRateBreaker>>,
    chunked: Arc<Mutex<HashMap<WorkflowKind, Arc<dyn ChunkedCpuTask>>>>,
    cpu_chunk_size: usize,
    span_inner: tracing::Span,
}

/// 单跳裁决结果 —— 把原 `execute` 重试环里的 `return` 语义**逐字还原**成返回值。
///
/// # WHY 不用 `Option<Termination>`
/// 「继续重试」这一支还要带回下一跳退避与末次错误（原为循环承载的两个可变局部）；
/// `Option<Termination>` 表达不了「终态 vs 继续 + 两个回传值」，元组则会让终态分支
/// 也去解构两个用不到的回传值。
enum AttemptOutcome {
    /// 终态出口 —— 调用方必须 `return` 它（原四处 `return`：重试环顶部早退
    /// `cancel_exit` / 成功跳 `finish_success` / 预算耗尽 `budget_exhausted_exit` /
    /// 不可重试或已耗尽 `Termination::Completed(Err(error))`）。
    Terminal(Termination<WorkflowOutput, WorkflowError>),
    /// 继续下一跳 —— 原循环尾部的「退避 + backoff 倍增」，带回下一跳退避与末次错误。
    Retry {
        backoff: Duration,
        last_error: WorkflowError,
    },
}

/// 业务重试环（原 `execute` 的内联重试环，纯抽取）。
///
/// # WHY 抽出来
/// `WikiDriver::execute` 逼近 200 行红线（`scripts/audit_fnlen.py`）；重试环是
/// 「判定 + 记账 + 退避」的自洽整体，抽出后 `execute` 只剩编排骨架。
///
/// # 等价性
/// `max_attempts` / `backoff` / `last_error` 三个初值、`for attempt in 1..=max_attempts`
/// 循环头与尾部 `Termination::Completed(Err(last_error))` 逐字搬移。原循环体的每一条
/// `return` 经 [`AttemptOutcome`] 还原为「返回值 + 调用方 `return`」——**未**改成 `?`
/// 或 `break`；原循环体不含 `break` / `continue`，故无控制流语义需要还原。
/// 循环承载的两个可变局部（`backoff` / `last_error`）由 `Retry` 变体带回，赋值点在
/// 「本跳退避完成之后」，其间无任何读取，故与原逐跳赋值**语义等价**。
async fn run_retry_loop(ctx: &AttemptCtx) -> Termination<WorkflowOutput, WorkflowError> {
    let AttemptCtx { spec, .. } = ctx;
    // 业务重试环:只包 Transient / DeadlineExceeded,指数退避双界。
    // 共享内核不实现通用 retry(brief Step 5)——重试只包在节点 future 外层。
    let max_attempts = spec.retry.max_attempts.max(1);
    let mut backoff = spec.retry.initial_backoff;
    let mut last_error = WorkflowError::Permanent("unattempted".into());
    for attempt in 1..=max_attempts {
        match run_attempt(ctx, attempt, max_attempts, backoff).await {
            AttemptOutcome::Terminal(termination) => return termination,
            AttemptOutcome::Retry {
                backoff: next_backoff,
                last_error: failed,
            } => {
                backoff = next_backoff;
                last_error = failed;
            }
        }
    }
    Termination::Completed(Err(last_error))
}

/// 单跳执行 + 成功跳出口（原 `execute` 重试环的单跳体，纯抽取）。
///
/// # 等价性
/// - `.await` 点唯一且位置不变（`run_one_attempt(...)` 之后紧跟 `duration_ms`）；
/// - `record_breaker_outcome` 仍在 `match result` **之前**、每跳恰好一次
///   （P4/ADR-371 语义：取消既不记失败也不记成功）；
/// - 重试环顶部早退与成功跳两条 `return` 经 [`AttemptOutcome::Terminal`] 还原；
/// - 失败臂整体交给 [`handle_failed_attempt`]（判据顺序见其 doc）。
async fn run_attempt(
    ctx: &AttemptCtx,
    attempt: u32,
    max_attempts: u32,
    backoff: Duration,
) -> AttemptOutcome {
    let AttemptCtx {
        cancelled,
        attempts_counter,
        span_inner,
        spec,
        handler,
        input,
        chunked,
        breaker,
        sink,
        snapshot,
        node_id,
        ..
    } = ctx;
    let cpu_task_kind = ctx.cpu_task_kind;
    let cpu_chunk_size = ctx.cpu_chunk_size;
    if cancelled.load(Ordering::Relaxed) {
        // 重试环顶部早退:已消耗尝试数 = `attempt - 1`(见 `cancel_exit` doc)
        return AttemptOutcome::Terminal(cancel_exit(sink, spec, attempt - 1));
    }
    attempts_counter.store(attempt, Ordering::Relaxed);
    span_inner.record("attempt", attempt);
    let context = attempt_context(cancelled, spec, attempt);
    let started = Instant::now();
    let (result, error_code) = run_one_attempt(
        spec,
        handler,
        input,
        &context,
        cpu_task_kind,
        chunked,
        cpu_chunk_size,
    )
    .await;
    let duration_ms = started.elapsed().as_millis() as u64;
    // 只统计 handler 结果：内核级 Deadline / Cancelled 终止不经本路径
    // （节点 future 被 drop），不计入窗口——否则取消会伪装成下游劣化。
    // 自报取消同样不入窗（WHY 见 `record_breaker_outcome` doc）。
    record_breaker_outcome(breaker.as_ref(), spec.resource, &result);
    match result {
        Ok(output) => {
            // 观测三字段与审计行**同源**：同一个 `duration_ms` /
            // `None` 码 / `output.output_digest` 同时写审计与 track。
            AttemptOutcome::Terminal(finish_success(
                snapshot,
                node_id,
                spec,
                sink,
                attempt,
                duration_ms,
                output,
            ))
        }
        Err(error) => {
            handle_failed_attempt(
                ctx,
                error,
                attempt,
                max_attempts,
                duration_ms,
                error_code,
                backoff,
            )
            .await
        }
    }
}

/// 失败跳裁决 + 记账 + 退避（原 `execute` 重试环 `Err` 臂，纯抽取）。
///
/// # 等价性
/// - 语句顺序逐字不变：自报取消归一 → `last_error` 赋值 → `failure_verdict` →
///   run 级预算判定（**先于记账**）→ 观测/审计记账 → 终态或退避；
/// - `failure_verdict` 的 `retryable` 判据**一行未改**（P4/ADR-371：分类函数不得
///   驱动重试环）；
/// - 退避 `tokio::time::sleep(backoff).await` 的位置与 `.await` 点不变；
/// - 四条 `return` 经 [`AttemptOutcome::Terminal`] 还原；`Retry` 变体带回下一跳
///   退避与末次错误。
async fn handle_failed_attempt(
    ctx: &AttemptCtx,
    error: WorkflowError,
    attempt: u32,
    max_attempts: u32,
    duration_ms: u64,
    error_code: Option<&'static str>,
    mut backoff: Duration,
) -> AttemptOutcome {
    let AttemptCtx {
        spec,
        sink,
        snapshot,
        node_id,
        telemetry,
        retry_budget,
        ..
    } = ctx;
    let retry_budget_limit = ctx.retry_budget_limit;
    // 自报取消归一:不耗预算/不进退避/不记 retry_wait(见 `cancel_exit` doc)
    if matches!(error, WorkflowError::Cancelled) {
        return AttemptOutcome::Terminal(cancel_exit(sink, spec, attempt));
    }
    let last_error = error.clone();
    let (retryable, exhausted, state) = failure_verdict(&error, attempt, max_attempts);
    // run 级预算判定同样**先于记账**:预算耗尽是终态失败,
    // 本跳必须记 "failed" 而非 "retry_wait"(否则观测面会把
    // 一次调度决策误读成"还在等下一次重试")。
    // 上限为 0 = 不限时短路在第二个条件上 ⇒ 默认路径零行为变更。
    if retryable && !exhausted && retry_budget_limit > 0 && !consume_retry_budget(retry_budget) {
        return AttemptOutcome::Terminal(budget_exhausted_exit(
            snapshot,
            node_id,
            spec,
            sink,
            telemetry,
            attempt,
            duration_ms,
        ));
    }
    // 只有 `WikiError` 归因的失败才有稳定码;handler 直接
    // 构造的 `WorkflowError`（取消/超时/输入解析等）落 None。
    record_node_observation(snapshot, node_id, Some(duration_ms), error_code, None);
    record_failed_attempt(sink, spec, state, attempt, duration_ms, &error, error_code);
    if !retryable || exhausted {
        return AttemptOutcome::Terminal(Termination::Completed(Err(error)));
    }
    // 指数退避(双界封顶),取消即由内核 drop 中断
    tokio::time::sleep(backoff).await;
    backoff = (backoff.saturating_mul(2)).min(spec.retry.max_backoff);
    AttemptOutcome::Retry {
        backoff,
        last_error,
    }
}
