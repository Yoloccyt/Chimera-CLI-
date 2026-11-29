//! 跨执行面预算仲裁面（ADR-333 D1/D2/D4）。
//!
//! 三个执行面（gatherer/batch、tool_plane、toolplan_runner）的并发上界
//! 相互独立、无跨面仲裁（ADR-333 §1 病灶 P-2）。本模块提供
//! [`BudgetArbiter`]：全局在飞预算总池的唯一真源——它不是「第四层额度」
//! （不做拒绝判定、不替代任何一层的准入逻辑，ADR-325 D4 语义原样保留），
//! `Observe` 饱和时 **fail-open**；`Apply` 饱和时返回显式饱和错误，
//! 由执行面映射为 `Overloaded`，不建立无界等待队列。
//!
//! WHY 默认禁用（ADR-333 D2）：`GqepConfig.arbiter_total = None` 时
//! composition 不装配仲裁面，本模块零行为足迹。
//!
//! 实现约束：热路径（`try_acquire`）全原子操作、零堆分配
//! （`Arc::clone` 只做引用计数自增，不触碰分配器）、零锁、零 unsafe。

use serde::{Deserialize, Serialize};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// 共享预算模式；默认 Observe，保持既有 `arbiter_total` 配置的 fail-open 行为。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetMode {
    /// 不装配、不计数、不拒绝。
    Off,
    /// 观测共享压力；饱和仍按各执行面原有行为放行。
    #[default]
    Observe,
    /// 强制共享上界；饱和返回错误，绝不无限排队。
    Apply,
}

/// Apply 模式下共享预算已饱和。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("shared execution budget saturated")]
pub struct BudgetSaturated;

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
    /// Cumulative acquire attempts by layer.
    pub attempts_total: [u64; 3],
    /// Cumulative successful budget leases by layer.
    pub acquired_total: [u64; 3],
    /// 各层累计未满足 acquire 数（准确名称；不是瞬时等待队列长度）。
    pub unmet_acquires_total: [u64; 3],
    /// 兼容旧快照字段；与 [`Self::unmet_acquires_total`] 同值。
    pub waiting_by_layer: [u64; 3],
}

/// 跨执行面预算仲裁面（ADR-333 D1）。
///
/// 全局在飞预算总池：签发上界 `total`，余量 `> 0` 时减一签发
/// RAII 许可（[`ArbiterPermit`]，Drop 归还），饱和返回 `None`
/// 非阻塞：所有 acquire 入口永不等待。
pub struct BudgetArbiter {
    mode: BudgetMode,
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
    /// Odd while a multi-field snapshot mutation is in progress.
    snapshot_seq: AtomicU32,
}

impl BudgetArbiter {
    /// 以非零总池创建仲裁面。
    pub fn new(total: NonZeroUsize) -> Self {
        Self::new_with_mode(total, BudgetMode::Observe)
    }

    /// 以指定模式创建仲裁面。`Off` 不消耗预算，`Apply` 饱和返回错误。
    pub fn new_with_mode(total: NonZeroUsize, mode: BudgetMode) -> Self {
        Self {
            mode,
            total: AtomicIsize::new(isize::try_from(total.get()).unwrap_or(isize::MAX)),
            issued: AtomicIsize::new(0),
            attempts: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
            acquired: [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)],
            snapshot_seq: AtomicU32::new(0),
        }
    }

    /// 当前模式（装配期固定）。
    #[must_use]
    pub const fn mode(&self) -> BudgetMode {
        self.mode
    }

    fn snapshot_write_begin(&self) {
        loop {
            let current = self.snapshot_seq.load(Ordering::Relaxed);
            if current & 1 == 0
                && self
                    .snapshot_seq
                    .compare_exchange_weak(
                        current,
                        current + 1,
                        Ordering::Acquire,
                        Ordering::Relaxed,
                    )
                    .is_ok()
            {
                return;
            }
            std::hint::spin_loop();
        }
    }

    fn snapshot_write_end(&self) {
        self.snapshot_seq.fetch_add(1, Ordering::Release);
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
        self.acquire(layer).unwrap_or_default()
    }

    /// 模式感知准入：Off/Observe 饱和均返回 `Ok(None)`，Apply 饱和返回错误。
    pub fn acquire(
        self: &Arc<Self>,
        layer: BudgetLayer,
    ) -> Result<Option<ArbiterPermit>, BudgetSaturated> {
        if self.mode == BudgetMode::Off {
            return Ok(None);
        }
        self.snapshot_write_begin();
        self.attempts[layer.index()].fetch_add(1, Ordering::Relaxed);
        let mut current = self.issued.load(Ordering::Acquire);
        loop {
            // 饱和判定的唯一来源：在飞数 vs 总池。total 实践上不可变，
            // 每次循环重读即可（CAS 失败重试路径上不需要额外的一致性）。
            if current >= self.total.load(Ordering::Relaxed) {
                self.snapshot_write_end();
                return if self.mode == BudgetMode::Apply {
                    Err(BudgetSaturated)
                } else {
                    Ok(None)
                };
            }
            match self.issued.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.acquired[layer.index()].fetch_add(1, Ordering::Relaxed);
                    self.snapshot_write_end();
                    return Ok(Some(ArbiterPermit {
                        arbiter: Arc::clone(self),
                    }));
                }
                // 竞争失败：以实际值重试（compare_exchange_weak 允许
                // 在弱保证平台上伪失败，故必须接实际值而非直接重载）。
                Err(actual) => current = actual,
            }
        }
    }

    /// 诊断快照（累计未满足 acquire 口径见 [`ArbiterSnapshot::unmet_acquires_total`]）。
    #[must_use]
    pub fn snapshot(&self) -> ArbiterSnapshot {
        loop {
            let before = self.snapshot_seq.load(Ordering::Acquire);
            if before & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let total = usize::try_from(self.total.load(Ordering::Relaxed)).unwrap_or(0);
            let issued = usize::try_from(self.issued.load(Ordering::Relaxed)).unwrap_or(0);
            let attempts_total = std::array::from_fn(|i| self.attempts[i].load(Ordering::Relaxed));
            let acquired_total = std::array::from_fn(|i| self.acquired[i].load(Ordering::Relaxed));
            std::sync::atomic::fence(Ordering::Acquire);
            if before == self.snapshot_seq.load(Ordering::Relaxed) {
                let unmet_acquires_total =
                    std::array::from_fn(|i| attempts_total[i].saturating_sub(acquired_total[i]));
                return ArbiterSnapshot {
                    total,
                    issued,
                    attempts_total,
                    acquired_total,
                    unmet_acquires_total,
                    waiting_by_layer: unmet_acquires_total,
                };
            }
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
        self.arbiter.snapshot_write_begin();
        self.arbiter.issued.fetch_sub(1, Ordering::AcqRel);
        self.arbiter.snapshot_write_end();
    }
}

/// 诊断输出走 [`ArbiterSnapshot`] 口径（与观测出口一致，不暴露内部计数器）。
impl std::fmt::Debug for BudgetArbiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let snap = self.snapshot();
        f.debug_struct("BudgetArbiter")
            .field("total", &snap.total)
            .field("issued", &snap.issued)
            .field("unmet_acquires_total", &snap.unmet_acquires_total)
            .finish()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_snapshots_keep_budget_counters_conserved() {
        let arbiter = Arc::new(BudgetArbiter::new_with_mode(
            NonZeroUsize::new(3).unwrap(),
            BudgetMode::Apply,
        ));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let arbiter = Arc::clone(&arbiter);
                scope.spawn(move || {
                    for _ in 0..500 {
                        let _permit = arbiter.try_acquire(BudgetLayer::ToolPlane);
                        let snapshot = arbiter.snapshot();
                        assert!(snapshot.issued <= snapshot.total);
                        assert_eq!(
                            snapshot.attempts_total.iter().sum::<u64>(),
                            snapshot.acquired_total.iter().sum::<u64>()
                                + snapshot.unmet_acquires_total.iter().sum::<u64>()
                        );
                    }
                });
            }
        });
        let snapshot = arbiter.snapshot();
        assert_eq!(snapshot.issued, 0);
        assert_eq!(snapshot.attempts_total[1], 2_000);
    }
}
