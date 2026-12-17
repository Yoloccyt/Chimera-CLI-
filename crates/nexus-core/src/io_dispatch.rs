//! IO 调度原语 — L1 单一真值源（ADR-328 D3 / W5-1）
//!
//! 对应架构层：L1 Core
//!
//! # 职责边界（本模块只提供**原语**，不提供调度策略）
//!
//! - [`IoBudget`] + [`IoPermit`]：有界 IO 额度 + 背压。额度耗尽时调用方
//!   **等待**（不丢、不阻塞 async worker、不无界排队）。
//! - [`OrderedCollector`]：按**提交序号**把乱序完成的 IO 结果归位。
//! - [`BatchOutcome`]：批量结果的守恒判据（成功 + 失败 == 总数）。
//! - [`run_blocking`]：统一的「阻塞 IO 离开 async worker」入口
//!   （有 runtime 走 `spawn_blocking`，无 runtime 降级同步执行）。
//!
//! # WHY 落 L1 而非 L0
//!
//! L0 契约层**禁 tokio 依赖**（纯类型契约面），而 IO 调度原语必须能
//! `spawn_blocking` ⇒ 只能落 L1（L1 → L0 恒允许，L3 → L1 向下合法，
//! 依赖铁律 §2.2 无新增向上边）。**不新增 crate**。
//!
//! # WHY 结果按「提交序号」而非「完成序」归位
//!
//! 并行 IO 的**完成顺序不确定**，但业务语义要求「按提交顺序」落盘/回放
//! （session-store 的权威序是 `Offset.seq`）。若按完成序归位，同一批事件的
//! 序号会被打乱，回放流与写入流不一致 ⇒ 归位必须由提交序号决定。
//! 序号有缺口时 [`OrderedCollector::into_ordered`] **显式报错**（不静默丢）。
//!
//! # 与既有调度器的关系（不重造）
//!
//! 计算侧继续走既有唯一计算池 `nexus_compute::bridge::spawn_compute_batch`
//! （`block_in_place` 桥接）；本模块只补 IO 侧的**共享原语**，不引入
//! 第三个运行时、不接管任何既有调度器的职责。

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::NexusError;

/// IO 调度错误 — 区分「业务错误」与「join 失败」
///
/// # WHY 泛型
///
/// L3 各 crate 有自己的错误类型（`StoreError` / `CmtError` …）。共享原语若把
/// 错误类型钉死成 L1 的 `NexusError`，调用方只能做**有损**映射（结构化错误
/// 降级成字符串）⇒ 原语反而不会被采用。故业务错误按调用方类型**原样透传**，
/// 只有「join 失败」是原语自身的失败。
///
/// # WHY `#[non_exhaustive]`
///
/// 本类型是 L1 的**公开**错误面（G-167 硬判据）：变体集将来可能增补
/// （例如新增「预算已关闭」「取消」等），下游必须留通配分支，不得对变体集
/// 做穷尽匹配。
#[derive(Debug)]
#[non_exhaustive]
pub enum IoDispatchError<E> {
    /// 阻塞闭包返回的业务错误（原样透传，调用方按自己的错误类型决策）
    Inner(E),
    /// 阻塞池任务 join 失败（任务 panic / runtime 关闭）——业务错误不可得
    Join(String),
}

impl<E: fmt::Display> fmt::Display for IoDispatchError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inner(e) => write!(f, "阻塞任务业务错误: {e}"),
            Self::Join(msg) => write!(f, "阻塞池任务 join 失败: {msg}"),
        }
    }
}

impl<E: fmt::Display + fmt::Debug> std::error::Error for IoDispatchError<E> {}

/// IO 额度预算 — 有界并发额度 + 背压
///
/// # 语义
///
/// - 上限 `limit`：同时在途的 IO 操作数不超过该值；
/// - 额度耗尽时 [`IoBudget::acquire`] **等待**（背压），不丢请求、不无界排队；
/// - 额度随 [`IoPermit`] 的 drop **自动归还**（RAII，不漏归还）。
///
/// # WHY 用信号量而不是「计数器 + Condvar」
///
/// 额度耗尽时调用方必须在 async 语境下**挂起等待**（而不是阻塞 worker 线程）
/// —— `tokio::sync::Semaphore` 正是这一语义，且其许可的 RAII 归还不会漏。
#[derive(Debug, Clone)]
pub struct IoBudget {
    /// 额度信号量（`Arc` 便于把 `IoPermit` 与预算解耦生命周期）
    semaphore: Arc<Semaphore>,
    /// 额度上限（诊断/容量规划用）
    limit: usize,
}

impl IoBudget {
    /// 创建额度上限为 `limit` 的预算
    ///
    /// # 参数
    /// - `limit`：同时在途的 IO 操作数上限（`0` 合法 ⇒ 任何 acquire 都会等待）
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(limit)),
            limit,
        }
    }

    /// 当前可用额度（未占用的许可数）
    #[must_use]
    pub fn available(&self) -> usize {
        self.semaphore.available_permits()
    }

    /// 额度上限（诊断用）
    #[must_use]
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// 获取一个 IO 额度 —— 额度耗尽时**等待**（背压）
    ///
    /// # 错误
    ///
    /// 返回 [`NexusError::IoBudgetClosed`] 表示额度已被关闭。
    /// 本类型**不暴露** `close()` 路径，故该分支在当前实现下不可达；
    /// 保留它是为了「不靠 `expect`/panic 掩盖不可达」——宁可返回一个显式错误，
    /// 也不让生产代码在异常路径上 panic。
    pub async fn acquire(&self) -> Result<IoPermit, NexusError> {
        match self.semaphore.clone().acquire_owned().await {
            Ok(permit) => Ok(IoPermit { _permit: permit }),
            Err(_) => Err(NexusError::IoBudgetClosed),
        }
    }
}

/// IO 额度许可 — RAII 守卫，drop 时归还额度
///
/// 由 [`IoBudget::acquire`] 产出；持有它即表示占用一个 IO 额度。
#[derive(Debug)]
pub struct IoPermit {
    /// 信号量许可（drop 即归还额度）
    _permit: OwnedSemaphorePermit,
}

/// 有序收集器 — 按**提交序号**归位乱序完成的 IO 结果
///
/// # 语义
///
/// - [`OrderedCollector::push`] 接受任意完成顺序，按序号归位；
/// - [`OrderedCollector::into_ordered`] 按序号升序返回全部结果；
/// - 序号有**缺口**时返回 [`NexusError::IoSequenceGap`]（守恒判据：缺号 ⇒
///   结果集不完整，必须显式失败而非静默少一条）。
///
/// # 泛型
///
/// `T` 为结果载荷；收集器**不要求** `T: Clone`（归位只搬运，不复制）。
#[derive(Debug)]
pub struct OrderedCollector<T> {
    /// 期望的起始序号（结果序号必须从它起连续）
    first_seq: u64,
    /// 已归位的结果（按序号有序）
    items: BTreeMap<u64, T>,
}

impl<T> OrderedCollector<T> {
    /// 创建收集器 —— 期望结果的序号自 `first_seq` 起连续
    #[must_use]
    pub fn new(first_seq: u64) -> Self {
        Self {
            first_seq,
            items: BTreeMap::new(),
        }
    }

    /// 归位一个结果（按提交序号）
    ///
    /// 重复序号以**后到者覆盖**前值（调用方语义：同序号的最新一次尝试为准）。
    pub fn push(&mut self, seq: u64, item: T) {
        self.items.insert(seq, item);
    }

    /// 已归位的结果数
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// 是否一个结果都没有
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 序号是否已连续（无缺口）
    #[must_use]
    pub fn is_contiguous(&self) -> bool {
        self.expected_count() == self.items.len()
    }

    /// 按序取出全部结果 —— 序号有缺口则报错
    ///
    /// # 错误
    ///
    /// [`NexusError::IoSequenceGap`]：从 `first_seq` 起的序号不连续
    /// （缺号 ⇒ 结果集不完整）。
    pub fn into_ordered(self) -> Result<Vec<T>, NexusError> {
        let mut out = Vec::with_capacity(self.items.len());
        // 期望序号与实际序号逐项比对（zip 随 items 结束而终止，u64 区间不溢出）
        for (expected, (seq, item)) in (self.first_seq..).zip(self.items) {
            if seq != expected {
                return Err(NexusError::IoSequenceGap {
                    expected,
                    actual: seq,
                });
            }
            out.push(item);
        }
        Ok(out)
    }

    /// 期望的结果总数（= 实际连续区间长度）
    fn expected_count(&self) -> usize {
        match (self.items.keys().next(), self.items.keys().next_back()) {
            (Some(first), Some(last)) => usize::try_from(last - first + 1).unwrap_or(usize::MAX),
            _ => 0,
        }
    }
}

/// 批量结果 — 守恒判据（成功 + 失败 == 总数）
///
/// # WHY 需要它
///
/// 并行批次里「派发数」「成功数」「失败数」三者必须守恒；一旦不守恒，说明有
/// 子任务**去向不明**（既没成功也没失败）——这在并发写路径里等价于数据丢失。
/// 构造即校验，让该不变量无法被静默破坏。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchOutcome {
    /// 本批任务总数
    total: usize,
    /// 成功数
    succeeded: usize,
    /// 失败数
    failed: usize,
}

impl BatchOutcome {
    /// 构造批量结果 —— 校验守恒（成功 + 失败 == 总数）
    ///
    /// # 错误
    ///
    /// [`NexusError::BatchNotConserved`]：成功 + 失败 != 总数。
    pub fn new(total: usize, succeeded: usize, failed: usize) -> Result<Self, NexusError> {
        if succeeded + failed != total {
            return Err(NexusError::BatchNotConserved {
                total,
                succeeded,
                failed,
            });
        }
        Ok(Self {
            total,
            succeeded,
            failed,
        })
    }

    /// 本批任务总数
    #[must_use]
    pub fn total(&self) -> usize {
        self.total
    }

    /// 成功数
    #[must_use]
    pub fn succeeded(&self) -> usize {
        self.succeeded
    }

    /// 失败数
    #[must_use]
    pub fn failed(&self) -> usize {
        self.failed
    }

    /// 守恒是否成立（构造时已校验 ⇒ 恒为 true；供调用方显式断言用）
    #[must_use]
    pub fn is_balanced(&self) -> bool {
        self.succeeded + self.failed == self.total
    }
}

/// 在阻塞池执行同步闭包 —— 统一的「阻塞 IO 离开 async worker」入口
///
/// # 语义
///
/// - **有 tokio runtime**：经 `spawn_blocking` 执行，闭包**不占用** async
///   worker 线程（红线：SQLite 与一切阻塞 IO 永不进 async worker）；
/// - **无 tokio runtime**：降级为**同步执行**（测试 / 单线程 CLI 场景）。
///   降级路径要求调用方保证自身不在 async runtime 内（否则应走 runtime 路径）。
///
/// # 错误
///
/// - [`IoDispatchError::Inner`]：闭包自身的业务错误（原样透传）；
/// - [`IoDispatchError::Join`]：阻塞池任务 join 失败（任务 panic / runtime 关闭）。
///
/// # 参数
///
/// - `f`：待执行的同步闭包（`Send + 'static`，返回值与错误类型由调用方定）
///
/// # 返回
///
/// 闭包的返回值（业务错误在 `Inner` 里）。
pub async fn run_blocking<F, T, E>(f: F) -> Result<T, IoDispatchError<E>>
where
    F: FnOnce() -> Result<T, E> + Send + 'static,
    T: Send + 'static,
    E: Send + 'static,
{
    match tokio::runtime::Handle::try_current() {
        Ok(_) => match tokio::task::spawn_blocking(f).await {
            Ok(result) => result.map_err(IoDispatchError::Inner),
            Err(join_err) => Err(IoDispatchError::Join(join_err.to_string())),
        },
        // 无 runtime 降级同步（测试 / 非异步环境）
        Err(_) => f().map_err(IoDispatchError::Inner),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;

    // ---------------------------------------------------------------
    // IoBudget / IoPermit
    // ---------------------------------------------------------------

    #[tokio::test]
    async fn budget_limits_concurrency_and_returns_on_drop() {
        let budget = IoBudget::new(2);
        assert_eq!(budget.limit(), 2);
        assert_eq!(budget.available(), 2);
        let p1 = budget.acquire().await.expect("permit 1");
        let p2 = budget.acquire().await.expect("permit 2");
        assert_eq!(budget.available(), 0, "额度用尽");
        drop(p1);
        assert_eq!(budget.available(), 1, "drop 即归还");
        drop(p2);
        assert_eq!(budget.available(), 2, "全部归还");
    }

    #[tokio::test]
    async fn budget_backpressures_instead_of_failing() {
        // 额度 1：第二个 acquire 必须**等待**（背压），而不是报错或丢弃
        let budget = IoBudget::new(1);
        let held = budget.acquire().await.expect("permit");
        let waiter = {
            let budget = budget.clone();
            tokio::spawn(async move { budget.acquire().await.map(drop) })
        };
        // 让 waiter 走到等待点
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "额度耗尽 ⇒ 第二个 acquire 必须等待");
        drop(held);
        // 许可在闭包内已随 `drop(p)` 归还（返回的是 ()），此处无需再 drop
        waiter.await.expect("join").expect("permit");
    }

    // ---------------------------------------------------------------
    // OrderedCollector
    // ---------------------------------------------------------------

    #[test]
    fn collector_orders_by_submit_seq_not_completion_order() {
        let mut c = OrderedCollector::new(10);
        c.push(12, "c");
        c.push(10, "a");
        c.push(11, "b");
        assert_eq!(c.len(), 3);
        assert!(c.is_contiguous());
        let ordered = c.into_ordered().expect("无缺口");
        assert_eq!(ordered, vec!["a", "b", "c"]);
    }

    #[test]
    fn collector_reports_sequence_gap() {
        let mut c = OrderedCollector::new(10);
        c.push(10, "a");
        c.push(12, "c");
        assert!(!c.is_contiguous());
        let err = c.into_ordered().expect_err("缺号必须报错");
        match err {
            NexusError::IoSequenceGap { expected, actual } => {
                assert_eq!(expected, 11);
                assert_eq!(actual, 12);
            }
            other => panic!("期望 IoSequenceGap,实得 {other:?}"),
        }
    }

    #[test]
    fn collector_empty_is_contiguous_and_yields_empty() {
        let c: OrderedCollector<u8> = OrderedCollector::new(0);
        assert!(c.is_empty());
        assert!(c.is_contiguous());
        assert_eq!(c.into_ordered().expect("空即空"), Vec::<u8>::new());
    }

    // ---------------------------------------------------------------
    // BatchOutcome
    // ---------------------------------------------------------------

    #[test]
    fn batch_outcome_enforces_conservation() {
        let ok = BatchOutcome::new(10, 8, 2).expect("守恒");
        assert!(ok.is_balanced());
        assert_eq!(ok.total(), 10);
        assert_eq!(ok.succeeded(), 8);
        assert_eq!(ok.failed(), 2);
        let err = BatchOutcome::new(10, 8, 1).expect_err("不守恒必须报错");
        match err {
            NexusError::BatchNotConserved {
                total,
                succeeded,
                failed,
            } => {
                assert_eq!((total, succeeded, failed), (10, 8, 1));
            }
            other => panic!("期望 BatchNotConserved,实得 {other:?}"),
        }
    }

    // ---------------------------------------------------------------
    // run_blocking
    // ---------------------------------------------------------------

    #[tokio::test]
    async fn run_blocking_executes_in_pool_and_propagates_business_error() {
        let value = run_blocking(|| Ok::<u32, String>(42)).await.expect("join");
        assert_eq!(value, 42);
        let err = run_blocking(|| Err::<u32, String>("boom".to_string()))
            .await
            .expect_err("业务错误必须透传");
        match err {
            IoDispatchError::Inner(msg) => assert_eq!(msg, "boom"),
            other => panic!("期望 Inner,实得 {other:?}"),
        }
    }

    #[test]
    fn run_blocking_degrades_to_sync_without_runtime() {
        // 无 tokio runtime ⇒ 降级同步执行（futures executor 不建立 tokio runtime）
        let value =
            futures::executor::block_on(run_blocking(|| Ok::<u32, String>(7))).expect("join");
        assert_eq!(value, 7);
    }
}
