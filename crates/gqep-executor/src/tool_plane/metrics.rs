//! Lock-free tool plane metrics.
//!
//! Deliberately atomics-only: the runtime hot path must not take a lock or
//! touch Prometheus label maps per invocation. Export/dashboarding can read
//! [`ToolMetrics::snapshot`] at any frequency without blocking calls.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use super::types::ToolStatus;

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
}

impl ToolMetrics {
    /// Mark one invocation as started. The returned guard decrements in-flight on drop.
    pub(crate) fn record_start(&self) -> InFlightGuard<'_> {
        self.invocations.fetch_add(1, Ordering::Relaxed);
        let current = self.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        self.peak_in_flight.fetch_max(current, Ordering::Relaxed);
        InFlightGuard { metrics: self }
    }

    /// Record a terminal status.
    pub(crate) fn record_status(&self, status: ToolStatus) {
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
    pub(crate) fn record_duration(&self, duration: Duration) {
        self.total_duration_us.fetch_add(
            duration.as_micros().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
    }

    /// Record one scheduler permit wait (D-3 降级观测性)。
    ///
    /// 纯原子操作（两发 `fetch_add`），对齐本文件头「纯 atomics」纪律：
    /// 调用点在 `ToolRuntime::invoke` 的 acquire 成功臂，属每次工具调用的
    /// 必经热路径，不得引入锁或堆分配（`Instant::elapsed` 是栈上减法）。
    pub(crate) fn record_permit_wait(&self, waited: Duration) {
        let us = waited.as_micros().min(u128::from(u64::MAX)) as u64;
        self.wait_us_total.fetch_add(us, Ordering::Relaxed);
        // 桶界（微秒）：<100 / <500 / <1ms / <5ms / <10ms / <50ms / <100ms / ≥100ms
        let bucket = if us < 100 {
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
        };
        self.permit_wait_hist[bucket].fetch_add(1, Ordering::Relaxed);
    }

    /// Read a consistent-enough snapshot (individual fields are relaxed).
    #[must_use]
    pub fn snapshot(&self) -> ToolMetricsSnapshot {
        ToolMetricsSnapshot {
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
        }
    }
}

/// RAII in-flight counter.
pub(crate) struct InFlightGuard<'a> {
    metrics: &'a ToolMetrics,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.metrics.in_flight.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;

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
