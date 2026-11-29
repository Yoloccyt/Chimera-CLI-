//! Lock-free tool plane metrics.
//!
//! Deliberately atomics-only: the runtime hot path must not take a lock or
//! touch Prometheus label maps per invocation. Export/dashboarding can read
//! [`ToolMetrics::snapshot`] at any frequency without blocking calls.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use super::budget::ArbiterSnapshot;
use super::types::{CleanupState, ToolStatus};

const fn duration_bucket(us: u64) -> usize {
    if us < 100 {
        0
    } else if us < 500 {
        1
    } else if us < 1_000 {
        2
    } else if us < 5_000 {
        3
    } else if us < 10_000 {
        4
    } else if us < 50_000 {
        5
    } else if us < 100_000 {
        6
    } else {
        7
    }
}

/// Cumulative runtime counters.
#[derive(Debug, Default)]
pub struct ToolMetrics {
    invocations: AtomicU64,
    ok: AtomicU64,
    failed: AtomicU64,
    timeouts: AtomicU64,
    cancelled: AtomicU64,
    in_flight: AtomicU64,
    peak_in_flight: AtomicU64,
    total_duration_us: AtomicU64,
    /// 累计 scheduler 许可等待墙钟（微秒）——D-3 降级观测性：调度排队成本
    /// 此前只体现在单调用延迟里，无独立计数，慢 provider 拖垮全局车道的
    /// 征兆无法与执行耗时分离归因。
    wait_us_total: AtomicU64,
    /// 许可等待时长直方图（8 桶，纯原子计数，热路径零锁零堆分配）：
    /// `<100µs / <500µs / <1ms / <5ms / <10ms / <50ms / <100ms / ≥100ms`。
    /// 桶界用微秒常量表达，见 [`ToolMetrics::record_permit_wait`]。
    permit_wait_hist: [AtomicU64; 8],
    execution_duration_hist: [AtomicU64; 8],
    resource_wait_us_total: AtomicU64,
    resource_wait_hist: [AtomicU64; 8],
    cleanup_not_required: AtomicU64,
    cleanup_completed: AtomicU64,
    cleanup_unknown: AtomicU64,
    /// Odd while a multi-field metrics update is in progress.
    snapshot_seq: AtomicU32,
}

/// Point-in-time metrics view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolMetricsSnapshot {
    /// Total invocations started.
    pub invocations: u64,
    /// Successful invocations.
    pub ok: u64,
    /// Failed invocations (all non-timeout/non-cancel failures).
    pub failed: u64,
    /// Deadline-exceeded invocations.
    pub timeouts: u64,
    /// Cancelled invocations.
    pub cancelled: u64,
    /// Currently in-flight invocations.
    pub in_flight: u64,
    /// High-water mark of in-flight invocations.
    pub peak_in_flight: u64,
    /// Cumulative wall-clock duration (microseconds).
    pub total_duration_us: u64,
    /// 累计 scheduler 许可等待墙钟（微秒）。
    pub wait_us_total: u64,
    /// 许可等待时长直方图（8 桶，桶界同 [`ToolMetrics::permit_wait_hist`]）。
    pub permit_wait_hist: [u64; 8],
    /// Execution latency histogram; p95 is its nearest-rank upper-bound estimate.
    pub execution_duration_hist: [u64; 8],
    /// Cumulative resource-conflict wait (microseconds).
    pub resource_wait_us_total: u64,
    /// Resource-conflict wait histogram using the permit-wait bucket boundaries.
    pub resource_wait_hist: [u64; 8],
    /// Terminal outcomes that did not require cleanup.
    pub cleanup_not_required: u64,
    /// Terminal outcomes whose provider confirmed cleanup.
    pub cleanup_completed: u64,
    /// Terminal outcomes whose cleanup could not be confirmed.
    pub cleanup_unknown: u64,
    /// Internally consistent shared-budget view; `None` when no arbiter is installed.
    pub arbiter: Option<ArbiterSnapshot>,
}

impl ToolMetricsSnapshot {
    /// Nearest-rank p95 as the containing histogram bucket upper bound.
    #[must_use]
    pub fn execution_p95_us(&self) -> Option<u64> {
        let total = self
            .execution_duration_hist
            .iter()
            .fold(0u64, |total, count| total.saturating_add(*count));
        if total == 0 {
            return None;
        }
        let rank = total - total / 20;
        let mut cumulative = 0u64;
        for (bucket, count) in self.execution_duration_hist.iter().copied().enumerate() {
            cumulative = cumulative.saturating_add(count);
            if cumulative >= rank {
                return Some([100, 500, 1_000, 5_000, 10_000, 50_000, 100_000, u64::MAX][bucket]);
            }
        }
        Some(u64::MAX)
    }
}

impl ToolMetrics {
    /// Mark one invocation as started. The returned guard decrements in-flight on drop.
    pub(crate) fn record_start(&self) -> InFlightGuard<'_> {
        self.snapshot_write_begin();
        self.invocations.fetch_add(1, Ordering::Relaxed);
        let current = self.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        self.peak_in_flight.fetch_max(current, Ordering::Relaxed);
        self.snapshot_write_end();
        InFlightGuard { metrics: self }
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

    /// Record one terminal outcome atomically for snapshot consumers.
    pub(crate) fn record_terminal(
        &self,
        status: ToolStatus,
        duration: Duration,
        cleanup: CleanupState,
    ) {
        self.snapshot_write_begin();
        self.record_status_inner(status);
        self.record_duration_inner(duration);
        self.record_cleanup_inner(cleanup);
        self.snapshot_write_end();
    }

    fn record_status_inner(&self, status: ToolStatus) {
        match status {
            ToolStatus::Ok => {
                self.ok.fetch_add(1, Ordering::Relaxed);
            }
            ToolStatus::Timeout => {
                self.timeouts.fetch_add(1, Ordering::Relaxed);
            }
            ToolStatus::Cancelled => {
                self.cancelled.fetch_add(1, Ordering::Relaxed);
            }
            _ => {
                self.failed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Record the wall-clock duration of one invocation.
    #[cfg(test)]
    pub(crate) fn record_duration(&self, duration: Duration) {
        self.snapshot_write_begin();
        self.record_duration_inner(duration);
        self.snapshot_write_end();
    }

    fn record_duration_inner(&self, duration: Duration) {
        let us = duration.as_micros().min(u128::from(u64::MAX)) as u64;
        self.total_duration_us.fetch_add(us, Ordering::Relaxed);
        self.execution_duration_hist[duration_bucket(us)].fetch_add(1, Ordering::Relaxed);
    }

    /// Record one scheduler permit wait (D-3 降级观测性)。
    ///
    /// 纯原子操作（两发 `fetch_add`），对齐本文件头「纯 atomics」纪律：
    /// 调用点在 `ToolRuntime::invoke` 的 acquire 成功臂，属每次工具调用的
    /// 必经热路径，不得引入锁或堆分配（`Instant::elapsed` 是栈上减法）。
    pub(crate) fn record_permit_wait(&self, waited: Duration) {
        self.snapshot_write_begin();
        let us = waited.as_micros().min(u128::from(u64::MAX)) as u64;
        self.wait_us_total.fetch_add(us, Ordering::Relaxed);
        // 桶界（微秒）：<100 / <500 / <1ms / <5ms / <10ms / <50ms / <100ms / ≥100ms
        let bucket = duration_bucket(us);
        self.permit_wait_hist[bucket].fetch_add(1, Ordering::Relaxed);
        self.snapshot_write_end();
    }

    pub(crate) fn record_resource_wait(&self, waited: Duration) {
        self.snapshot_write_begin();
        let us = waited.as_micros().min(u128::from(u64::MAX)) as u64;
        self.resource_wait_us_total.fetch_add(us, Ordering::Relaxed);
        self.resource_wait_hist[duration_bucket(us)].fetch_add(1, Ordering::Relaxed);
        self.snapshot_write_end();
    }

    #[cfg(test)]
    pub(crate) fn record_cleanup(&self, state: CleanupState) {
        self.snapshot_write_begin();
        self.record_cleanup_inner(state);
        self.snapshot_write_end();
    }

    fn record_cleanup_inner(&self, state: CleanupState) {
        let counter = match state {
            CleanupState::NotRequired => &self.cleanup_not_required,
            CleanupState::Completed => &self.cleanup_completed,
            CleanupState::Unknown => &self.cleanup_unknown,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Read a seqlock-consistent snapshot without taking a hot-path lock.
    #[must_use]
    pub fn snapshot(&self) -> ToolMetricsSnapshot {
        loop {
            let before = self.snapshot_seq.load(Ordering::Acquire);
            if before & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let snapshot = ToolMetricsSnapshot {
                invocations: self.invocations.load(Ordering::Relaxed),
                ok: self.ok.load(Ordering::Relaxed),
                failed: self.failed.load(Ordering::Relaxed),
                timeouts: self.timeouts.load(Ordering::Relaxed),
                cancelled: self.cancelled.load(Ordering::Relaxed),
                in_flight: self.in_flight.load(Ordering::Relaxed),
                peak_in_flight: self.peak_in_flight.load(Ordering::Relaxed),
                total_duration_us: self.total_duration_us.load(Ordering::Relaxed),
                wait_us_total: self.wait_us_total.load(Ordering::Relaxed),
                permit_wait_hist: std::array::from_fn(|i| {
                    self.permit_wait_hist[i].load(Ordering::Relaxed)
                }),
                execution_duration_hist: std::array::from_fn(|i| {
                    self.execution_duration_hist[i].load(Ordering::Relaxed)
                }),
                resource_wait_us_total: self.resource_wait_us_total.load(Ordering::Relaxed),
                resource_wait_hist: std::array::from_fn(|i| {
                    self.resource_wait_hist[i].load(Ordering::Relaxed)
                }),
                cleanup_not_required: self.cleanup_not_required.load(Ordering::Relaxed),
                cleanup_completed: self.cleanup_completed.load(Ordering::Relaxed),
                cleanup_unknown: self.cleanup_unknown.load(Ordering::Relaxed),
                arbiter: None,
            };
            std::sync::atomic::fence(Ordering::Acquire);
            if before == self.snapshot_seq.load(Ordering::Relaxed) {
                return snapshot;
            }
        }
    }
}

/// RAII in-flight counter.
pub(crate) struct InFlightGuard<'a> {
    metrics: &'a ToolMetrics,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.metrics.snapshot_write_begin();
        self.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
        self.metrics.snapshot_write_end();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::super::types::CleanupState;
    use super::*;
    use std::sync::Arc;

    #[test]
    fn execution_duration_histogram_exposes_nearest_rank_p95() {
        let metrics = ToolMetrics::default();
        assert_eq!(metrics.snapshot().execution_p95_us(), None);
        for _ in 0..19 {
            metrics.record_duration(Duration::from_millis(2));
        }
        metrics.record_duration(Duration::from_micros(50));
        let snap = metrics.snapshot();
        assert_eq!(snap.execution_duration_hist.iter().sum::<u64>(), 20);
        assert_eq!(snap.execution_p95_us(), Some(5_000));
    }

    #[test]
    fn concurrent_snapshots_keep_terminal_counters_conserved() {
        let metrics = Arc::new(ToolMetrics::default());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let metrics = Arc::clone(&metrics);
                scope.spawn(move || {
                    for _ in 0..500 {
                        metrics.record_terminal(
                            ToolStatus::Ok,
                            Duration::from_micros(7),
                            CleanupState::NotRequired,
                        );
                    }
                });
            }
            for _ in 0..100 {
                let snap = metrics.snapshot();
                assert_eq!(snap.ok, snap.execution_duration_hist.iter().sum::<u64>());
                assert_eq!(snap.ok, snap.cleanup_not_required);
            }
        });
        let snap = metrics.snapshot();
        assert_eq!(snap.ok, 2_000);
        assert_eq!(snap.execution_duration_hist.iter().sum::<u64>(), 2_000);
        assert_eq!(snap.cleanup_not_required, 2_000);
    }

    #[test]
    fn resource_wait_and_cleanup_states_roundtrip() {
        let metrics = ToolMetrics::default();
        metrics.record_resource_wait(Duration::from_millis(7));
        metrics.record_cleanup(CleanupState::NotRequired);
        metrics.record_cleanup(CleanupState::Completed);
        metrics.record_cleanup(CleanupState::Unknown);
        let snap = metrics.snapshot();
        assert_eq!(snap.resource_wait_us_total, 7_000);
        assert_eq!(snap.resource_wait_hist.iter().sum::<u64>(), 1);
        assert_eq!(
            (
                snap.cleanup_not_required,
                snap.cleanup_completed,
                snap.cleanup_unknown
            ),
            (1, 1, 1)
        );
    }

    /// D-3：record_permit_wait → snapshot 往返——等待总量与 8 桶直方图必须
    /// 逐值可读回（新字段的契约面就是快照本身，此测试是字段漂移锁）。
    #[test]
    fn record_permit_wait_roundtrips_through_snapshot() {
        let metrics = ToolMetrics::default();
        // 每桶各投一票：50µs(0) / 300µs(1) / 700µs(2) / 2ms(3) / 7ms(4) / 20ms(5) / 80ms(6) / 250ms(7)
        let waits = [
            Duration::from_micros(50),
            Duration::from_micros(300),
            Duration::from_micros(700),
            Duration::from_millis(2),
            Duration::from_millis(7),
            Duration::from_millis(20),
            Duration::from_millis(80),
            Duration::from_millis(250),
        ];
        let expected_total_us: u64 = waits.iter().map(|d| d.as_micros() as u64).sum();
        for waited in waits {
            metrics.record_permit_wait(waited);
        }

        let snap = metrics.snapshot();
        assert_eq!(
            snap.wait_us_total, expected_total_us,
            "等待总量必须逐值累计"
        );
        assert_eq!(
            snap.permit_wait_hist,
            [1, 1, 1, 1, 1, 1, 1, 1],
            "每桶恰一票：桶界映射必须逐桶正确"
        );
    }

    /// 桶界紧邻值不得跨桶（500µs 属桶 1 而非桶 2；100ms 整属桶 7 而非桶 6）。
    #[test]
    fn permit_wait_bucket_boundaries_are_exclusive() {
        let metrics = ToolMetrics::default();
        metrics.record_permit_wait(Duration::from_micros(499));
        metrics.record_permit_wait(Duration::from_micros(500));
        metrics.record_permit_wait(Duration::from_micros(99_999));
        metrics.record_permit_wait(Duration::from_millis(100));

        let snap = metrics.snapshot();
        assert_eq!(snap.permit_wait_hist[1], 1, "499µs → 桶 1");
        assert_eq!(snap.permit_wait_hist[2], 1, "500µs → 桶 2（<1ms）");
        assert_eq!(snap.permit_wait_hist[6], 1, "99_999µs → 桶 6");
        assert_eq!(snap.permit_wait_hist[7], 1, "100ms 整 → 桶 7（≥100ms）");
    }
}
