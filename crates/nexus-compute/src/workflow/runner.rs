//! 共享 DAG 内核 — 单所有者调度循环（x-23 Task 9，关 C-08）
//!
//! 对应架构层:L0-B 核心基础面（nexus-compute；L5 领域工作流与 L7 ToolPlan
//! 共用的派发内核）
//!
//! # 执行模型（x-23 计划 §3.4 逐条落地）
//! - **`DagRunner` 单所有者**:`FuturesUnordered` 在飞集合由本循环唯一持有,
//!   提交只发生在单点(派发即 push、完成即 pop),不新增 actor/mpsc 调度器;
//! - **`max_parallel` 与节点数上限构成背压**:在飞窗口满即停止填充,满载拒绝新提交;
//! - **绝对 deadline + 外部取消**:`tokio::time::timeout_at` 包裹节点 future,
//!   `CancellationToken` 在派发顶与在飞 select 两处裁决;
//! - **失败只阻塞依赖节点**:`Commit::PropagateFailure` 经
//!   [`DagGraph::skip_dependents`] 把后继传递闭包标记为终态,无关分支继续;
//! - **取消不遗留 async 子任务**:在飞 future 由本循环所有,取消即随循环退出 drop。
//!
//! # 共享/状态分裂(并发安全由构造保证)
//! [`DagDriver`] 显式分裂 `Shared`(不可变共享面,节点 future 的借用之源)与
//! `State`(可变记账面,commit/admit 的唯一写入面)——两引用类型层不相交,
//! 在飞 future 持 `&Shared` 与记账 `&mut State` 天然无冲突,杜绝"持共享引用
//! 又抢可变借用"的借阅 checker 格斗。

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures::stream::FuturesUnordered;
use futures::StreamExt;
use tokio_util::sync::CancellationToken;

use super::graph::{DagGraph, ReadyEdit};

/// 端口/驱动异步面统一 future 别名
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// DAG 节点 — `id` 为领域身份(驱动方使用),`data` 为领域载荷
#[derive(Debug, Clone)]
pub struct DagNode<I, T> {
    /// 节点 ID(图内核不解读,仅供驱动方记账/错误面)
    pub id: I,
    /// 领域载荷(gqep=`&ToolNode`;L5=节点执行上下文)
    pub data: T,
}

/// 节点终止态 — 内核把「业务结果 / 绝对 deadline / 外部取消」分类后交给驱动方提交
#[derive(Debug, Clone, PartialEq)]
pub enum Termination<O, E> {
    /// 业务完成(成功或业务错误;重试语义由驱动方在 future 内实现)
    Completed(Result<O, E>),
    /// 绝对 deadline 触界(节点 future 被 `timeout_at` 折断)
    Deadline,
    /// 外部取消(在飞 select 命中取消臂)
    Cancelled,
}

/// 运行终止态 — 内核只报告「为何停止」,终态解释(Succeeded/Partial/…或 Err 面)归驱动方
#[derive(Debug, Clone, PartialEq)]
pub enum DagExit<I, E> {
    /// 全部可达节点提交完毕(预算/写窗折断由驱动方经 `Halt`/`Abort` 另行表达)
    Completed,
    /// deadline 触界(派发顶或节点 `timeout_at`)
    TimedOut {
        /// 终止前已提交节点数
        completed: usize,
    },
    /// 外部取消
    Cancelled {
        /// 终止前已提交节点数
        completed: usize,
    },
    /// 节点失败(fail-fast 面)
    NodeFailed {
        /// 失败节点
        node_id: I,
        /// 失败载荷
        error: E,
        /// 失败前已提交节点数(不含本节点)
        completed: usize,
    },
    /// 驱动方主动中止(如预算饱和拒绝新提交)
    Aborted {
        /// 中止原因(驱动方错误面)
        error: E,
    },
}

/// 运行报告
#[derive(Debug, Clone, PartialEq)]
pub struct DagReport<I, E> {
    /// 终止态
    pub exit: DagExit<I, E>,
    /// 已提交节点总数(成功+失败折叠)
    pub completed: usize,
}

/// 提交一个节点完成后的处置(驱动方经 [`DagDriver::commit`] 返回)
#[derive(Debug, Clone, PartialEq)]
pub enum Commit<I, E> {
    /// 推进出边:后继入度递减,归零入队(成功;或 gqep fail-soft 失败——后继照跑)
    Advance,
    /// 失败传播:后继传递闭包标记终态并回告 `blocked`
    PropagateFailure,
    /// 记账后停止调度,收敛为 [`DagExit::Completed`](如回填预算耗尽)
    Halt,
    /// 立即以指定终止态退出(软/硬 deadline 的翻译归驱动方包装层)
    Abort(DagExit<I, E>),
}

/// 内核配置
#[derive(Debug, Clone, Default)]
pub struct DagConfig {
    /// 在飞节点窗口上限(0 经 `max(1)` 钳制——窗口 0 会让排空永远等不到完成事件)
    pub max_parallel: usize,
    /// 运行级绝对 deadline(`None` = 无运行级超时;节点级超时可由驱动方在 future 内自裁)
    pub deadline: Option<tokio::time::Instant>,
    /// 外部取消令牌(`None` = 不可外部取消)
    pub cancel: Option<CancellationToken>,
}

impl DagConfig {
    /// 便捷构造:相对时长 deadline
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            deadline: Some(tokio::time::Instant::now() + timeout),
            ..Self::default()
        }
    }
}

/// DAG 调度驱动 — 领域语义的挂载点(gqep 写屏障/BudgetArbiter,L5 资源门/重试/审计)
///
/// # 类型分裂
/// - `Shared`:不可变共享面;`execute` 返回的 future 只能借用之源,跨整个运行
///   存活(在飞 future 持有它),必须 `Sync`;
/// - `State`:可变记账面;`pick`/`admit`/`commit`/`blocked` 的唯一写入目标,
///   与 `Shared` 引用类型层不相交。
///
/// # 生命周期(每个节点)
/// 1. `pick` — 填充窗口从就绪队列挑选下一个可派发节点(`None` = 本轮停止填充);
/// 2. `admit` — 派发前准入(预算获取/写屏障计数);`Err` 立即中止整个运行;
/// 3. `execute` — 构造节点 future(绝对 deadline 与外部取消由内核包裹,
///    **资源 permit 应在本 future 内获取**——在飞 future 由同一调度循环轮询,
///    不存在「线程先拿 permit 再 push」的死锁模式);
/// 4. `commit` — 单点提交:计数/预算/环境/快照记账只在这里发生,
///    提交序列因此是 DAG 偏序的一条线性化。
pub trait DagDriver<'a, I, T, O, E> {
    /// 节点 future(内核包裹 deadline/取消后推入在飞集合)
    type Fut: Future<Output = Termination<O, E>> + Send + 'a;
    /// 不可变共享面(节点 future 借用之源)
    type Shared: Send + Sync + 'a;
    /// 可变记账面
    type State: Send + 'a;

    /// 填充窗口挑选(Fifo 默认实现可直接 `edit.pop()`;gqep 写屏障覆写)。
    /// `in_flight` = 当前在飞数(写窗口空窗判定的输入)。
    fn pick(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        ready: &mut ReadyEdit<'_>,
        in_flight: usize,
    ) -> Option<usize>;

    /// 每轮派发顶回调(告知在飞窗口是否已排空;gqep 写集束窗口复位用)
    fn on_dispatch_top(_shared: &'a Self::Shared, _state: &mut Self::State, _window_empty: bool) {}

    /// 派发前准入(写屏障/预算);`Ok(true)` = 本节点 push 后停止填充
    fn admit(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        idx: usize,
        node: &'a DagNode<I, T>,
        in_flight: usize,
    ) -> Result<bool, E>;

    /// 构造节点 future(deadline/取消包裹前的裸业务 future)。
    /// `state` 可用于取回 `admit` 期暂存的派发附着物(输入/许可)。
    fn execute(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        idx: usize,
        node: &'a DagNode<I, T>,
    ) -> Self::Fut;

    /// 单点提交:`completed_before` = 不含本节点的已提交数(错误面归因用)
    fn commit(
        shared: &'a Self::Shared,
        state: &mut Self::State,
        node: &'a DagNode<I, T>,
        result: Termination<O, E>,
        completed_before: usize,
    ) -> Commit<I, E>;

    /// 收敛回告:这些节点已确定**永远不会运行**(失败传播闭包,或排空后残留的
    /// 不可达节点)——驱动方据此记录 Skipped/Cancelled 并审计
    fn blocked(
        _shared: &'a Self::Shared,
        _state: &mut Self::State,
        _remaining: &[&'a DagNode<I, T>],
    ) {
    }
}

/// 包裹节点 future:绝对 deadline(`timeout_at`) + 外部取消(select 双裁决)
///
/// 与 gqep 旧 `node_future` 逐位同序:取消臂命中即返回 `Cancelled`(不消费业务结果);
/// timeout 臂命中将业务输出折叠为 `Deadline`。
async fn wrap_node<'a, O, E, F>(
    idx: usize,
    fut: F,
    deadline: Option<tokio::time::Instant>,
    cancel: Option<&'a CancellationToken>,
) -> (usize, Termination<O, E>)
where
    F: Future<Output = Termination<O, E>> + 'a,
{
    match (deadline, cancel) {
        (Some(dl), Some(ct)) => {
            let result = tokio::select! {
                result = tokio::time::timeout_at(dl, fut) => result,
                _ = ct.cancelled() => return (idx, Termination::Cancelled),
            };
            (
                idx,
                match result {
                    Ok(out) => out,
                    Err(_) => Termination::Deadline,
                },
            )
        }
        (Some(dl), None) => {
            let result = tokio::time::timeout_at(dl, fut).await;
            (
                idx,
                match result {
                    Ok(out) => out,
                    Err(_) => Termination::Deadline,
                },
            )
        }
        (None, Some(ct)) => {
            tokio::select! {
                out = fut => (idx, out),
                _ = ct.cancelled() => (idx, Termination::Cancelled),
            }
        }
        (None, None) => (idx, fut.await),
    }
}

/// 依赖就绪即派发的单所有者调度循环(x-23 计划 §3.4 / brief §5.2 逐条落地)
///
/// ```text
/// while !收敛 {
///     while in_flight.len() < max_parallel { pop_ready → admit → execute → push }
///     if in_flight.empty { blocked → 收敛; break }
///     completed = in_flight.next().await;
///     commit(completed) → advance / propagate / halt / abort
/// }
/// ```
///
/// # 返回
/// 运行报告(终止态 + 已提交数);领域环境/计数留在驱动方的 `State`(它就是
/// DagState 的记账面,§3.4 语义)。
pub async fn run_dag<'a, I, T, O, E, D>(
    mut graph: DagGraph,
    nodes: &'a [DagNode<I, T>],
    shared: &'a D::Shared,
    state: &'a mut D::State,
    cfg: DagConfig,
) -> DagReport<I, E>
where
    I: Send + Sync,
    T: Send + Sync,
    O: Send,
    E: Send,
    D: DagDriver<'a, I, T, O, E>,
{
    let max_parallel = cfg.max_parallel.max(1);
    let mut in_flight: FuturesUnordered<_> = FuturesUnordered::new();
    let mut completed = 0usize;
    let mut exit = DagExit::Completed;
    let mut tick = 0u64;

    'dispatch: loop {
        tick = tick.wrapping_add(1);
        // 派发顶统一裁决取消与 deadline(取消先于 deadline,与 gqep 同序);
        // completed 始终取已提交节点数。
        if cfg
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            exit = DagExit::Cancelled { completed };
            break 'dispatch;
        }
        if let Some(deadline) = cfg.deadline {
            if tokio::time::Instant::now() >= deadline {
                exit = DagExit::TimedOut { completed };
                break 'dispatch;
            }
        }
        // 防饥饿老化(仅 Priority 形态;Fifo no-op,不影响 gqep 可复现性)
        graph.age_ready(tick);
        D::on_dispatch_top(shared, state, in_flight.is_empty());

        // 窗口未满就把已就绪的节点发出去 —— 不再等整层。
        while in_flight.len() < max_parallel {
            let Some(idx) = D::pick(shared, state, &mut graph.ready_edit(), in_flight.len()) else {
                break;
            };
            let node = &nodes[idx];
            let stop_filling = match D::admit(shared, state, idx, node, in_flight.len()) {
                Ok(stop) => stop,
                Err(error) => {
                    exit = DagExit::Aborted { error };
                    break 'dispatch;
                }
            };
            let fut = wrap_node(
                idx,
                D::execute(shared, state, idx, node),
                cfg.deadline,
                cfg.cancel.as_ref(),
            );
            in_flight.push(fut);
            if stop_filling {
                break;
            }
        }

        // 无在飞:本运行无可推进工作 —— 失败传播/不可达残留经 blocked 收敛
        if in_flight.is_empty() {
            let remaining = graph.unplaced();
            if !remaining.is_empty() {
                let refs: Vec<&DagNode<I, T>> = remaining.iter().map(|&i| &nodes[i]).collect();
                D::blocked(shared, state, &refs);
            }
            break 'dispatch;
        }

        // 排空即提交:完成事件只在这个单所有者循环里被消费,
        // 于是提交序列是 DAG 偏序的一条线性化 —— 节点的全部前驱在派发时已提交。
        let Some((idx, result)) = in_flight.next().await else {
            break 'dispatch;
        };
        let node = &nodes[idx];
        let decision = D::commit(shared, state, node, result, completed);
        completed += 1;
        match decision {
            Commit::Advance => {
                graph.advance(idx, tick);
            }
            Commit::PropagateFailure => {
                let skipped = graph.skip_dependents(idx);
                if !skipped.is_empty() {
                    let refs: Vec<&DagNode<I, T>> = skipped.iter().map(|&i| &nodes[i]).collect();
                    D::blocked(shared, state, &refs);
                }
            }
            Commit::Halt => break 'dispatch,
            Commit::Abort(abort) => {
                exit = abort;
                break 'dispatch;
            }
        }
    }

    DagReport { exit, completed }
}
