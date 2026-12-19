//! Parliament 实例级观测快照 — 无锁原子计数（Relaxed）
//!
//! 对应架构层:L8 Parliament
//!
//! WHY: 事件是唯一的跨层观测面，但缓存命中/否决/超时/发布失败等内部路径
//! 无法从事件面观测；本模块提供实例级 Copy 快照，供 CLI/测试/后续 metrics
//! sink 读取。快照为弱一致（各字段分别 Relaxed 读），不保证原子一致性。

use std::sync::atomic::{AtomicU64, Ordering};

use event_bus::EventBus;
use nexus_contracts::ActivationStrategy;

/// Parliament 实例级观测计数（内部由 `Parliament` 写入，外部只读快照）
#[derive(Debug, Default)]
pub struct ParliamentObservability {
    deliberations_total: AtomicU64,
    cache_hits: AtomicU64,
    cache_misses: AtomicU64,
    fastpath_total: AtomicU64,
    simplified_total: AtomicU64,
    full_total: AtomicU64,
    override_total: AtomicU64,
    vetoes: AtomicU64,
    timeouts: AtomicU64,
    partial_opinions: AtomicU64,
    event_publish_failures: AtomicU64,
    quality_pushes: AtomicU64,
    dashboard_level_changes: AtomicU64,
    cross_vendor_fallbacks: AtomicU64,
}

/// 只读快照（Copy；供 CLI/TUI/测试断言）
///
/// 经 [`crate::Parliament::observability_snapshot`] 读取时，`critical_dropped` 与
/// `critical_no_subscriber` 取自 `EventBus` 实时计数；直接调用
/// [`ParliamentObservability::snapshot`] 时这两项为 0（内部计数器不持有 EventBus）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ParliamentObservabilitySnapshot {
    /// 审议入口调用总数（含缓存命中与 override）
    pub deliberations_total: u64,
    /// 缓存命中数（Skeptic 后查询）
    pub cache_hits: u64,
    /// 缓存未命中数（Skeptic 后查询）
    pub cache_misses: u64,
    /// FastPath 路径审议数
    pub fastpath_total: u64,
    /// Simplified 路径审议数
    pub simplified_total: u64,
    /// Full 路径审议数
    pub full_total: u64,
    /// override 路径（reopen_veto / deliberate_with_override）总数
    pub override_total: u64,
    /// Skeptic 否决短路次数
    pub vetoes: u64,
    /// 辩论超时次数
    pub timeouts: u64,
    /// 部分意见收集次数（超时且完成数 < 期望数）
    pub partial_opinions: u64,
    /// 事件发布失败次数（含 Critical 事件）
    pub event_publish_failures: u64,
    /// 质量趋势推送次数
    pub quality_pushes: u64,
    /// 悖论仪表盘风险等级变化次数
    pub dashboard_level_changes: u64,
    /// Critical 旁路通道满被采样丢弃的累计事件数（来自 `EventBus::critical_dropped_count`）
    pub critical_dropped: u64,
    /// Critical 事件无订阅者转投保底 sink 的累计次数（来自 `EventBus::critical_no_subscriber_total`）
    pub critical_no_subscriber: u64,
    /// 跨厂商辩论准备失败回退默认通道的次数
    pub cross_vendor_fallbacks: u64,
}

impl ParliamentObservability {
    /// 审议入口计数 +1
    pub(crate) fn inc_deliberation(&self) {
        self.deliberations_total.fetch_add(1, Ordering::Relaxed);
    }

    /// 缓存命中 +1
    pub(crate) fn inc_cache_hit(&self) {
        self.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// 缓存未命中 +1
    pub(crate) fn inc_cache_miss(&self) {
        self.cache_misses.fetch_add(1, Ordering::Relaxed);
    }

    /// 按实际生效策略计数（FastPath/Simplified/Full）
    pub(crate) fn inc_path(&self, strategy: ActivationStrategy) {
        match strategy {
            ActivationStrategy::FastPath => {
                self.fastpath_total.fetch_add(1, Ordering::Relaxed);
            }
            ActivationStrategy::Simplified => {
                self.simplified_total.fetch_add(1, Ordering::Relaxed);
            }
            ActivationStrategy::Full => {
                self.full_total.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// override 路径计数 +1（独立于 inc_path）
    pub(crate) fn inc_override(&self) {
        self.override_total.fetch_add(1, Ordering::Relaxed);
    }

    /// Skeptic 否决短路 +1
    pub(crate) fn inc_veto(&self) {
        self.vetoes.fetch_add(1, Ordering::Relaxed);
    }

    /// 辩论超时 +1
    pub(crate) fn inc_timeout(&self) {
        self.timeouts.fetch_add(1, Ordering::Relaxed);
    }

    /// 部分意见收集 +1
    pub(crate) fn inc_partial_opinion(&self) {
        self.partial_opinions.fetch_add(1, Ordering::Relaxed);
    }

    /// 事件发布失败 +1
    pub(crate) fn inc_event_publish_failure(&self) {
        self.event_publish_failures.fetch_add(1, Ordering::Relaxed);
    }

    /// 质量趋势推送 +1
    pub(crate) fn inc_quality_push(&self) {
        self.quality_pushes.fetch_add(1, Ordering::Relaxed);
    }

    /// 仪表盘风险等级变化 +1
    pub(crate) fn inc_dashboard_level_change(&self) {
        self.dashboard_level_changes.fetch_add(1, Ordering::Relaxed);
    }

    /// 跨厂商辩论准备失败回退 +1
    pub(crate) fn inc_cross_vendor_fallback(&self) {
        self.cross_vendor_fallbacks.fetch_add(1, Ordering::Relaxed);
    }

    /// 生成只读快照（弱一致：各字段独立 Relaxed 读；EventBus 健康字段为 0）
    pub fn snapshot(&self) -> ParliamentObservabilitySnapshot {
        ParliamentObservabilitySnapshot {
            deliberations_total: self.deliberations_total.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            cache_misses: self.cache_misses.load(Ordering::Relaxed),
            fastpath_total: self.fastpath_total.load(Ordering::Relaxed),
            simplified_total: self.simplified_total.load(Ordering::Relaxed),
            full_total: self.full_total.load(Ordering::Relaxed),
            override_total: self.override_total.load(Ordering::Relaxed),
            vetoes: self.vetoes.load(Ordering::Relaxed),
            timeouts: self.timeouts.load(Ordering::Relaxed),
            partial_opinions: self.partial_opinions.load(Ordering::Relaxed),
            event_publish_failures: self.event_publish_failures.load(Ordering::Relaxed),
            quality_pushes: self.quality_pushes.load(Ordering::Relaxed),
            dashboard_level_changes: self.dashboard_level_changes.load(Ordering::Relaxed),
            cross_vendor_fallbacks: self.cross_vendor_fallbacks.load(Ordering::Relaxed),
            critical_dropped: 0,
            critical_no_subscriber: 0,
        }
    }

    /// 生成附带 `EventBus` Critical 通道健康计数的只读快照
    pub(crate) fn snapshot_with_bus(
        &self,
        event_bus: &EventBus,
    ) -> ParliamentObservabilitySnapshot {
        ParliamentObservabilitySnapshot {
            critical_dropped: event_bus.critical_dropped_count(),
            critical_no_subscriber: event_bus.critical_no_subscriber_total(),
            ..self.snapshot()
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn observability_snapshot_default_zero() {
        let obs = ParliamentObservability::default();
        let snap = obs.snapshot();
        assert_eq!(snap, ParliamentObservabilitySnapshot::default());
    }

    #[test]
    fn observability_counters_increment() {
        let obs = ParliamentObservability::default();
        obs.inc_deliberation();
        obs.inc_cache_hit();
        obs.inc_cache_miss();
        obs.inc_path(ActivationStrategy::FastPath);
        obs.inc_path(ActivationStrategy::Simplified);
        obs.inc_path(ActivationStrategy::Full);
        obs.inc_override();
        obs.inc_veto();
        obs.inc_timeout();
        obs.inc_partial_opinion();
        obs.inc_event_publish_failure();
        obs.inc_quality_push();
        obs.inc_dashboard_level_change();
        obs.inc_cross_vendor_fallback();

        let snap = obs.snapshot();
        assert_eq!(snap.cross_vendor_fallbacks, 1);
        assert_eq!(snap.critical_dropped, 0);
        assert_eq!(snap.critical_no_subscriber, 0);
        assert_eq!(snap.deliberations_total, 1);
        assert_eq!(snap.cache_hits, 1);
        assert_eq!(snap.cache_misses, 1);
        assert_eq!(snap.fastpath_total, 1);
        assert_eq!(snap.simplified_total, 1);
        assert_eq!(snap.full_total, 1);
        assert_eq!(snap.override_total, 1);
        assert_eq!(snap.vetoes, 1);
        assert_eq!(snap.timeouts, 1);
        assert_eq!(snap.partial_opinions, 1);
        assert_eq!(snap.event_publish_failures, 1);
        assert_eq!(snap.quality_pushes, 1);
        assert_eq!(snap.dashboard_level_changes, 1);
    }
}
