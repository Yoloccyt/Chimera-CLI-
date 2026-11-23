//! 跨执行面预算仲裁面（ADR-333 D1/D2/D4）。
//!
//! 三个执行面（gatherer/batch、tool_plane、toolplan_runner）的并发上界
//! 相互独立、无跨面仲裁（ADR-333 §1 病灶 P-2）。本模块提供
//! [`BudgetArbiter`]：全局在飞预算总池的唯一真源——它不是「第四层额度」
//! （不做拒绝判定、不替代任何一层的准入逻辑，ADR-325 D4 语义原样保留），
//! 饱和时 **fail-open**：调用方拿不到仲裁许可仍降级放行（ADR-333 D4），
//! 不引入新的失败面。
//!
//! WHY 默认禁用（ADR-333 D2）：`GqepConfig.arbiter_total = None` 时
//! composition 不装配仲裁面，本模块零行为足迹。
//!
//! 实现约束：热路径（`try_acquire`）全原子操作、零堆分配
//! （`Arc::clone` 只做引用计数自增，不触碰分配器）、零锁、零 unsafe。

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::Arc;

/// 执行面分层标识（仲裁口径的层维度）。
///
/// WHY 现在只有 `ToolPlane` 有真实消耗方（scheduler 的 invoke/invoke_batch
/// 路径）：gather 面与 plan 面的预算注册留待后续批次，枚举值先预留，
/// 避免届时再改公开枚举的破坏性变更。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BudgetLayer {
    /// gatherer / batch 聚集执行面。
    Gather,
    /// tool_plane 调度执行面（invoke / invoke_batch）。
    ToolPlane,
    /// toolplan_runner 计划执行面。
    PlanRunner,
}

impl BudgetLayer {
    /// 层在计数数组中的下标（`waiting_by_layer` / 内部 attempt 计数共用）。
    const fn index(self) -> usize {
        match self {
            Self::Gather => 0,
            Self::ToolPlane => 1,
            Self::PlanRunner => 2,
        }
    }
}

/// 仲裁面诊断快照（ADR-333 D4 观测口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArbiterSnapshot {
    /// 预算总池容量（`new(total)` 的入参）。
    pub total: usize,
    /// **当前在飞**（已签发未归还）的许可数。
    pub issued: usize,
    /// 各层「累计尝试 acquire − 累计成功签发」的瞬时积压估计。
    ///
    /// 口径说明（刻意取**尝试计数**而非阻塞队列长度，简单可靠）：
    /// fail-open 语义下，拿不到许可的调用方不会被挂起排队，而是直接降级
    /// 继续执行，因此不存在可数的「等待队列」；本口径度量的是「该层施加过
    /// 仲裁压力但未被满足」的累计差值，作为仲裁面饱和度的观测代理。
    /// 已归还的许可计入成功签发一侧，故在飞许可不重复计入积压。
    pub waiting_by_layer: [u64; 3],
}

/// 跨执行面预算仲裁面（ADR-333 D1）。
///
/// 全局在飞预算总池：签发上界 `total`，余量 `> 0` 时减一签发
/// RAII 许可（[`ArbiterPermit`]，Drop 归还），饱和返回 `None`
/// （fail-open，调用方降级放行）。非阻塞：`try_acquire` 永不等待。
pub struct BudgetArbiter {
    /// 预算总池（`AtomicIsize` 而非 `usize`： issued 自减归还只需
    /// `fetch_sub`，无需下界钳制分支——归还不做 `> 0` 检查，
    /// 单 permit 生命周期内一签一还，`issued` 永不越界）。
    total: AtomicIsize,
    /// 当前在飞许可数（签发 `+1` / 归还 `-1`）。
    issued: AtomicIsize,
    /// 各层累计 acquire 尝试数（snapshot 积压口径分子侧）。
    attempts: [AtomicU64; 3],
    /// 各层累计成功签发数（snapshot 积压口径分母侧）。
    acquired: [AtomicU64; 3],
}

impl BudgetArbiter {
    /// 以非零总池创建仲裁面。
    pub fn new(total: NonZeroUsize) -> Self {
        Self {
            total: AtomicIsize::new(isize::try_from(total.get()).unwrap_or(isize::MAX)),
            issued: AtomicIsize::new(0),
            attempts: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
            acquired: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
        }
    }

    /// 非阻塞试签发一层预算许可。
    ///
    /// - 余量 `> 0`：在飞计数 `+1`，返回 RAII 许可（Drop 自动归还）。
    /// - 饱和（在飞 `== total`）：返回 `None`。**fail-open 语义**
    ///   （ADR-333 D4）：调用方不得据此拒绝/挂起，应降级按现状
    ///   （三层独立额度）继续执行——仲裁面只做预算分配，不做拒绝判定。
    ///
    /// WHY `self: &Arc<Self>` 而非 `&self`：[`ArbiterPermit`] 要嵌入
    /// 无生命周期的 `ToolPermit`（`ToolScheduler::acquire` 签名不能
    /// 引入 lifetime），必须 `'static` 拥有仲裁面句柄；经 `Arc` 共享时
    /// `Arc::clone` 只增引用计数，**零堆分配**，热路径成本与裸引用相当。
    #[must_use]
    pub fn try_acquire(self: &Arc<Self>, layer: BudgetLayer) -> Option<ArbiterPermit> {
        self.attempts[layer.index()].fetch_add(1, Ordering::Relaxed);
        let mut current = self.issued.load(Ordering::Acquire);
        loop {
            // 饱和判定的唯一来源：在飞数 vs 总池。total 实践上不可变，
            // 每次循环重读即可（CAS 失败重试路径上不需要额外的一致性）。
            if current >= self.total.load(Ordering::Relaxed) {
                return None;
            }
            match self.issued.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.acquired[layer.index()].fetch_add(1, Ordering::Relaxed);
                    return Some(ArbiterPermit {
                        arbiter: Arc::clone(self),
                    });
                }
                // 竞争失败：以实际值重试（compare_exchange_weak 允许
                // 在弱保证平台上伪失败，故必须接实际值而非直接重载）。
                Err(actual) => current = actual,
            }
        }
    }

    /// 诊断快照（观测口径见 [`ArbiterSnapshot::waiting_by_layer`]）。
    #[must_use]
    pub fn snapshot(&self) -> ArbiterSnapshot {
        let mut waiting_by_layer = [0u64; 3];
        for (i, waiting) in waiting_by_layer.iter_mut().enumerate() {
            *waiting = self.attempts[i]
                .load(Ordering::Relaxed)
                .saturating_sub(self.acquired[i].load(Ordering::Relaxed));
        }
        ArbiterSnapshot {
            total: usize::try_from(self.total.load(Ordering::Relaxed)).unwrap_or(0),
            issued: usize::try_from(self.issued.load(Ordering::Relaxed)).unwrap_or(0),
            waiting_by_layer,
        }
    }
}

/// 仲裁面 RAII 许可：存在即在飞，Drop 归还预算。
///
/// 语义对齐 `ToolPermit` 的既有 RAII 模式（lane / provider 许可同构）：
/// 调用方持许可期间预算被占用，作用域结束（含 panic 展开路径）
/// 自动归还，杜绝「超额签发后永久流失」。
#[derive(Debug)]
pub struct ArbiterPermit {
    arbiter: Arc<BudgetArbiter>,
}

impl Drop for ArbiterPermit {
    fn drop(&mut self) {
        self.arbiter.issued.fetch_sub(1, Ordering::AcqRel);
    }
}

/// 诊断输出走 [`ArbiterSnapshot`] 口径（与观测出口一致，不暴露内部计数器）。
impl std::fmt::Debug for BudgetArbiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.snapshot();
        f.debug_struct("BudgetArbiter")
            .field("total", &snap.total)
            .field("issued", &snap.issued)
            .field("waiting_by_layer", &snap.waiting_by_layer)
            .finish()
    }
}
