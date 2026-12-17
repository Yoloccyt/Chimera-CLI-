//! Wiki 监控指标模块 — Prometheus 指标暴露
//!
//! 对应架构层:L5 Knowledge
//!
//! 暴露 Prometheus 指标供外部采集(M1 触发条件监控):
//! - `wiki_entries_total`:Gauge,当前 Wiki 条目总数
//!
//! # M1 触发条件
//! M1 向量索引升级的触发条件为:Wiki entries > 1000 且 KNN p95 > 10ms。
//! 本模块暴露 `wiki_entries_total` gauge,为该触发条件提供数据支撑。
//! 运维可通过 Prometheus 查询 `wiki_entries_total > 1000` 监控是否接近阈值。
//!
//! # 类型选择说明
//! `Gauge` 使用默认泛型参数 `Gauge<i64, AtomicI64>`(prometheus-client 0.22 默认),
//! 而非 `f64`。WHY:条目数是整数计数场景,`i64` 足够表达且语义更精确;
//! 默认类型避免显式指定泛型参数,代码更简洁。Prometheus 文本格式对 i64 gauge
//! 编码正确,运维查询 `wiki_entries_total > 1000` 语义无歧义。
//!
//! # 使用方式
//! `WikiStore` 内部持有 `Arc<WikiMetrics>`。自写线程统一维护条目计数后，
//! insert/delete 成功路径直接更新 gauge，**不再调用** `refresh_metrics`；
//! 该方法只保留给调用方主动全量校准。外部通过
//! `store.metrics().entries_total.get()` 读取当前值，或通过 Prometheus
//! Registry 采集（需上层注册）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use prometheus_client::metrics::gauge::Gauge;

/// L5 指标注册出口（`register_l5_metrics` / `L5MetricsHandle` / `L5_METRIC_NAMES`）。
///
/// WHY 独立子模块而非塞进本文件：本文件是**指标状态**的定义面，注册出口是
/// **对外装配契约**（依赖 `workflow::telemetry` 与调用方传入的 registry），
/// 二者依赖方向不同；Rust 2018+ 允许 `src/metrics.rs` + `src/metrics/registry.rs`
/// 并存，无需改成 `metrics/mod.rs`。
pub mod registry;

/// M1 触发条件中的条目数阈值(entries > 1000 时触发向量索引升级评估)
pub const M1_TRIGGER_THRESHOLD: u32 = 1000;

/// 预警阈值:达到触发阈值的 80% 时发出 WARN 日志
///
/// WHY 80%:预留 20% 缓冲期(800 → 1000 = 200 条目增长空间),
/// 让运维团队在触发前有时间规划升级,避免突发触发措手不及。
pub const WARN_THRESHOLD: u32 = 800;

/// 单阶段延迟的低开销累计观测。
///
/// 只保存调用数、总耗时与最大单次耗时；不保存样本、不计算百分位、不打印日志。
/// 快路径为三次原子操作，采集端可自行计算均值，最大值用于发现毛刺。
#[derive(Debug, Default)]
pub struct LatencyMetrics {
    calls: AtomicU64,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
}

/// 延迟快照。并发采样时三个字段不构成同一时刻的事务快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LatencySnapshot {
    /// 已完成调用的累计次数。
    pub calls: u64,
    /// 已完成调用的累计耗时，单位为纳秒。
    pub total_ns: u64,
    /// 已观测到的最大单次耗时，单位为纳秒。
    pub max_ns: u64,
}

impl LatencyMetrics {
    /// 记录一次已测得的阶段耗时。
    pub fn record(&self, elapsed: Duration) {
        let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.total_ns.fetch_add(nanos, Ordering::Relaxed);
        let mut current = self.max_ns.load(Ordering::Relaxed);
        while nanos > current {
            match self.max_ns.compare_exchange_weak(
                current,
                nanos,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
    }

    /// 获取累计快照。
    pub fn snapshot(&self) -> LatencySnapshot {
        LatencySnapshot {
            calls: self.calls.load(Ordering::Relaxed),
            total_ns: self.total_ns.load(Ordering::Relaxed),
            max_ns: self.max_ns.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn timer(&self) -> LatencyTimer<'_> {
        LatencyTimer {
            metrics: self,
            started: Instant::now(),
        }
    }
}

/// RAII 计时器：正常返回与提前返回/失败都记录一次阶段耗时。
pub(crate) struct LatencyTimer<'a> {
    metrics: &'a LatencyMetrics,
    started: Instant,
}

impl Drop for LatencyTimer<'_> {
    fn drop(&mut self) {
        self.metrics.record(self.started.elapsed());
    }
}

/// dense 索引重建原因；与单飞闸内实际开始的重建一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexRebuildReason {
    /// 索引从未构建，由首次 dense 查询触发。
    InitialBuild,
    /// 已有索引的数据版本落后于当前存储。
    StaleIndex,
}

/// 索引重建计数；失败重试会作为下一次尝试重新计数。
#[derive(Debug, Default)]
pub struct RebuildMetrics {
    total: AtomicU64,
    initial_build: AtomicU64,
    stale_index: AtomicU64,
    failures: AtomicU64,
}

/// 重建计数快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RebuildSnapshot {
    /// 实际开始的重建尝试总数。
    pub total: u64,
    /// 初始构建次数。
    pub initial_build: u64,
    /// 过期索引重建次数。
    pub stale_index: u64,
    /// 重建失败次数。
    pub failures: u64,
}

impl RebuildMetrics {
    /// 获取重建计数快照。
    pub fn snapshot(&self) -> RebuildSnapshot {
        RebuildSnapshot {
            total: self.total.load(Ordering::Relaxed),
            initial_build: self.initial_build.load(Ordering::Relaxed),
            stale_index: self.stale_index.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
        }
    }
}

/// Wiki 监控指标集合
///
/// WHY `Arc<WikiMetrics>` 共享:`WikiStore` 实现 `Clone`(共享写线程与读连接池),
/// 多个 clone 实例必须看到一致的指标视图,因此用 `Arc` 共享同一份 `WikiMetrics`。
#[derive(Debug, Default)]
pub struct WikiMetrics {
    /// Wiki 条目总数(Gauge:可增可减,非单调递增)
    ///
    /// WHY Gauge 而非 Counter:Wiki entries 可因 delete 减少,
    /// Counter 只能单调递增,不适用于本场景。Gauge 支持任意 set/inc/dec。
    pub entries_total: Gauge,
    /// sparse 检索端到端耗时（含连接池等待与 SQLite 读取）。
    pub sparse_latency: LatencyMetrics,
    /// dense 索引可用性检查与 Top-K 查询端到端耗时。
    pub dense_latency: LatencyMetrics,
    /// 纯 RRF 融合耗时。
    pub rrf_latency: LatencyMetrics,
    /// `get_many` 端到端耗时（含空 ID 列表）。
    pub get_many_latency: LatencyMetrics,
    /// dense 索引重建次数/原因/失败次数。
    pub rebuilds: RebuildMetrics,
    /// 读取时确认损坏的行事件数；同一行重复读取会重复计数。
    pub corrupt_rows: AtomicU64,
    /// 写队列当前深度(有界通道入队成功后刷新;瞬时观测值,非事务快照)。
    ///
    /// WHY(D-04):旧无界通道的堆积不可见;有界化后深度是最直接的
    /// 「写线程是否跟得上」信号,满前可预警。
    pub write_queue_depth: Gauge,
    /// 写操作入队耗时(`try_send` 路径,含满拒绝分支)。
    ///
    /// WHY:背压行为必须可观测(Task 1 背压语义);调用数与耗时
    /// 暴露入队侧开销,满拒绝时同样记录一次。
    pub write_enqueue: LatencyMetrics,
    /// 队列满拒绝次数 — 显式背压(`WikiError::WriteQueueFull`)触发计数。
    pub write_queue_full: AtomicU64,
    /// 回执丢失(已提交未送达)次数 — 调用方 future 在写线程发送
    /// oneshot 前被取消时 +1。D-01 取消窗口的可观测计数器:
    /// 提交与派生状态已由写线程保证一致,仅结果未送达。
    pub write_receipt_dropped: AtomicU64,
}

impl WikiMetrics {
    /// 创建空指标集合(所有指标初始化为默认值)
    ///
    /// 注意:`Gauge::default()` 的 `get()` 返回 `0`(AtomicI64 默认值),
    /// 无需额外初始化即可表示"空 store"状态。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一次实际开始的索引重建尝试。
    ///
    /// # 参数
    /// - reason:重建原因(初始构建 / 过期索引)。
    /// - succeeded:本次尝试是否**成功发布**索引。
    ///
    /// WHY 成功与失败同源计数:成功路径记 total + 原因计数;失败路径额外记 failures。
    /// 「良性丢弃」**不走本方法**(见 record_rebuild_discarded)。
    pub fn record_rebuild(&self, reason: IndexRebuildReason, succeeded: bool) {
        self.rebuilds.total.fetch_add(1, Ordering::Relaxed);
        match reason {
            IndexRebuildReason::InitialBuild => {
                self.rebuilds.initial_build.fetch_add(1, Ordering::Relaxed);
            }
            IndexRebuildReason::StaleIndex => {
                self.rebuilds.stale_index.fetch_add(1, Ordering::Relaxed);
            }
        }
        if !succeeded {
            self.rebuilds.failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 记录一次**良性丢弃**的重建尝试(ADR-359 D-06)。
    ///
    /// # WHY 独立于 record_rebuild(reason, false)
    /// 良性丢弃 = 构建期间到达了新写入(epoch 前移)或重建被取消 ⇒ 本次结果
    /// **被主动丢弃**,调用方会基于最新 epoch 重试。这既不是错误,也不是失败:
    /// 旧实现把它记入 failures,使失败率指标把「正常的写并发」记成「重建出错」。
    ///
    /// # 口径
    /// - `total` +1:本次尝试确实发生过(与旧实现同)。
    /// - `stale_index` +1:丢弃是**专属**信号——本次尝试因「数据版本已前移」而被否,
    ///   既不是成功发布(不入 initial_build)也不是错误(不入 failures),只有 stale_index
    ///   能把它与「成功发布」区分开。这是「丢弃」唯一可观测的载体。
    /// - `failures` **不动**:失败计数只留给真正的错误分支。
    /// - `initial_build` **不动**:它计数「已成功发布的初始构建」,未发布的尝试不该计入,
    ///   否则「从未构建成功」与「构建成功 1 次」不可区分。
    pub fn record_rebuild_discarded(&self) {
        self.rebuilds.total.fetch_add(1, Ordering::Relaxed);
        self.rebuilds.stale_index.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录一次读取发现的损坏行事件，不改变原有 fail-closed 错误。
    pub fn record_corrupt_row(&self) {
        self.corrupt_rows.fetch_add(1, Ordering::Relaxed);
    }

    /// 设置条目总数,并在接近 M1 触发阈值时发出 WARN 预警
    ///
    /// WHY 预警阈值 800:触发阈值 1000 的 80%,预留评估缓冲期,
    /// 让运维团队在触发前有时间规划升级。
    ///
    /// WHY 每次 set 都检查阈值(而非仅在跨越时):持续提醒运维
    /// entries 已接近危险区,避免单次提醒被日志洪流淹没。
    pub fn set_entries(&self, count: u32) {
        self.entries_total.set(count as i64);
        if count >= WARN_THRESHOLD {
            tracing::warn!(
                count,
                warn_threshold = WARN_THRESHOLD,
                trigger_threshold = M1_TRIGGER_THRESHOLD,
                "Wiki entries approaching M1 vector index upgrade trigger"
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_new_returns_default() {
        let metrics = WikiMetrics::new();
        // 默认 Gauge 值为 0(AtomicI64::default() = 0)
        assert_eq!(metrics.entries_total.get(), 0);
    }

    #[test]
    fn test_set_entries_below_threshold() {
        let metrics = WikiMetrics::new();
        metrics.set_entries(100);
        assert_eq!(metrics.entries_total.get(), 100);
    }

    #[test]
    fn test_set_entries_at_threshold() {
        let metrics = WikiMetrics::new();
        // 恰好 800:达到预警阈值(边界值,>= 800 触发)
        metrics.set_entries(WARN_THRESHOLD);
        assert_eq!(metrics.entries_total.get(), WARN_THRESHOLD as i64);
    }

    #[test]
    fn test_set_entries_decreases() {
        // 验证 Gauge 可减(与 Counter 的关键区别)
        let metrics = WikiMetrics::new();
        metrics.set_entries(500);
        assert_eq!(metrics.entries_total.get(), 500);
        metrics.set_entries(100);
        assert_eq!(metrics.entries_total.get(), 100);
        metrics.set_entries(0);
        assert_eq!(metrics.entries_total.get(), 0);
    }
    /// D-06:良性丢弃必须记 `stale_index`,且**不动** `failures` 与 `initial_build`
    ///
    /// WHY 这条不变量值得钉住:ADR-359 D-06 修的正是「`Ok(false)`(epoch 被超越 /
    /// 被取消)被记成重建失败」。三个计数器的分工是:
    /// - `total` = 重建尝试总数;
    /// - `initial_build` = **已成功发布**的初始构建数(未发布的尝试不计入,否则
    ///   「从未构建成功」与「构建成功 1 次」不可区分);
    /// - `stale_index` = 过期/丢弃信号数——丢弃是**专属**信号,只有它能把「被丢弃」
    ///   与「成功发布」区分开(否则调用方无法识别 epoch 闸门是否触发);
    /// - `failures` = 真正的错误数。
    #[test]
    fn discarded_rebuild_is_counted_as_stale_not_as_failure() {
        let metrics = WikiMetrics::new();
        metrics.record_rebuild_discarded();
        metrics.record_rebuild_discarded();
        let discarded = metrics.rebuilds.snapshot();
        assert_eq!(discarded.total, 2, "每次尝试都计入 total");
        assert_eq!(discarded.stale_index, 2, "良性丢弃记 stale_index");
        assert_eq!(
            discarded.initial_build, 0,
            "未发布的尝试不计入 initial_build"
        );
        assert_eq!(discarded.failures, 0, "良性丢弃不是失败");

        metrics.record_rebuild(IndexRebuildReason::InitialBuild, true);
        let published = metrics.rebuilds.snapshot();
        assert_eq!(published.total, 3);
        assert_eq!(
            published.initial_build, 1,
            "只有成功发布的初始构建才计入 initial_build"
        );
        assert_eq!(published.stale_index, 2, "stale_index 不受成功发布影响");
        assert_eq!(published.failures, 0);
    }
}
