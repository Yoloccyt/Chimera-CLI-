//! 调度控制面统计状态段 — TUI 状态栏追加段（`SchedulerStatsProvider` 注入）。
//!
//! chimera-tui 不依赖 mas-sched（D-1 依赖倒置）：组合根适配器把
//! `SimplePeerScheduler::stats_snapshot()` 映射为本模块自足结构。

use std::fmt::Debug;

/// 调度统计快照 — TUI 展示的自足类型。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedulerMetrics {
    /// 成功授予 claim 数。
    pub claims_granted: u64,
    /// 被拒绝 claim 总数。
    pub claims_denied: u64,
    /// 因配额拒绝数。
    pub denied_quota_exceeded: u64,
    /// 因频率护栏拒绝数。
    pub denied_rate_limited: u64,
    /// 过期回收租约数。
    pub expired_reaped: u64,
    /// 成功 handoff 数。
    pub handoffs_ok: u64,
    /// 当前活跃租约数。
    pub active_leases: usize,
    /// 当前租约表总数。
    pub total_leases: usize,
    /// 已声明 peer 上限条目数。
    pub declared_peer_limits: usize,
}

/// 调度统计提供者 — 组合根注入点。
pub trait SchedulerStatsProvider: Send + Sync + Debug {
    /// 采集当前调度统计快照。
    fn scheduler_stats(&self) -> SchedulerMetrics;
}

/// 状态栏调度段文本（追加在 hook 段之后；无 provider 时不渲染）。
#[must_use]
pub fn status_segment(stats: SchedulerMetrics) -> String {
    format!(
        " | {}: G{} D{} Q{} R{} E{} H{} L{}/{}",
        crate::t!("status.scheduler"),
        stats.claims_granted,
        stats.claims_denied,
        stats.denied_quota_exceeded,
        stats.denied_rate_limited,
        stats.expired_reaped,
        stats.handoffs_ok,
        stats.active_leases,
        stats.total_leases
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Debug)]
    struct FixedProvider(SchedulerMetrics);

    impl SchedulerStatsProvider for FixedProvider {
        fn scheduler_stats(&self) -> SchedulerMetrics {
            self.0
        }
    }

    #[test]
    fn segment_contains_core_counters() {
        let text = status_segment(SchedulerMetrics {
            claims_granted: 9,
            claims_denied: 3,
            denied_quota_exceeded: 2,
            denied_rate_limited: 1,
            expired_reaped: 4,
            handoffs_ok: 5,
            active_leases: 2,
            total_leases: 6,
            declared_peer_limits: 7,
        });
        assert!(text.contains("G9"), "granted 在状态段内: {text}");
        assert!(text.contains("D3"), "denied 在状态段内: {text}");
        assert!(
            text.contains("L2/6"),
            "active/total leases 在状态段内: {text}"
        );
    }

    #[test]
    fn provider_trait_object_dispatches() {
        let provider: Arc<dyn SchedulerStatsProvider> = Arc::new(FixedProvider(SchedulerMetrics {
            claims_granted: 11,
            ..Default::default()
        }));
        assert_eq!(provider.scheduler_stats().claims_granted, 11);
    }
}
