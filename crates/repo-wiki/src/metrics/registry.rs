//! L5 指标注册出口 —— 把存储面 / 工作流面 / 审计丢弃三组指标注册进**调用方**
//! 提供的 Prometheus `Registry`（spec §5.2.5）。
//!
//! 对应架构层:L5 Knowledge
//!
//! # WHY 需要本模块
//! `WikiMetrics`（`store.rs` 构造）与 `WorkflowTelemetry`（`WikiWorkflowPort` 自建）
//! 此前**没有任何生产注册调用**——指标只在进程内自增，永远进不了任何
//! Prometheus registry，运维侧恒为「零指标」。本模块是唯一注册出口。
//!
//! # 幂等（重复注册返回 `Err`，不 panic）
//! prometheus-client 0.22 的 `Registry::register` **既不去重也不 panic**
//! （`priv_register` 直接 push），重复注册会静默产出重复 `# TYPE` 行、
//! 抓取端解析失败。因此本函数在注册**之前**先编码传入 registry 提取已注册
//! 描述符名，与 [`L5_METRIC_NAMES`] 求交集，非空即 fail-closed 返回 `Err`。
//!
//! # 命名约定（注册名 vs 编码名）
//! prometheus-client 对 `Counter` 在文本编码时自动追加 `_total`
//! （见 `Registry::register` 文档）。因此 [`L5_METRIC_NAMES`] 登记的是
//! **注册名**：Counter 类指标注册名**不得**以 `_total` 结尾（否则编码成
//! `_total_total`）；其编码采样名 = 注册名 + `_total`。Gauge 类注册名与
//! 编码名一致。
//!
//! # WHY 存储面走 `Collector` 而非 `register`
//! `WikiMetrics` 的延迟/重建/丢弃计数是**自定义原子量**（`LatencyMetrics` /
//! `RebuildMetrics` / `AtomicU64`），不是 prometheus-client 的 `Metric`；
//! 审计丢弃计数更是调用方传入的 `Arc<AtomicU64>`。用 [`Collector`] 在每次
//! 抓取时读当前值，零状态复制、零额外原子量，也不会让指标实例与 store
//! 生命周期分叉。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use prometheus_client::collector::Collector;
use prometheus_client::encoding::text::encode_registry;
use prometheus_client::encoding::{DescriptorEncoder, EncodeMetric};
use prometheus_client::metrics::counter::ConstCounter;
use prometheus_client::metrics::gauge::ConstGauge;
use prometheus_client::registry::Registry;

use crate::error::WikiError;
use crate::metrics::{LatencySnapshot, WikiMetrics};
use crate::workflow::telemetry::WorkflowTelemetry;

/// L5 指标**注册名**清单（稳定清单，供门禁/测试断言）。
///
/// 语义见模块头「命名约定」：Counter 类注册名不带 `_total` 后缀，
/// 其 Prometheus 编码采样名 = 注册名 + `_total`；Gauge 类两者一致。
pub const L5_METRIC_NAMES: &[&str] = &[
    // —— 存储面 Gauge ——
    "wiki_entries_total",
    "wiki_write_queue_depth",
    // —— 存储面 Counter（编码名追加 `_total`）——
    "wiki_rebuilds",
    "wiki_rebuilds_initial_build",
    "wiki_rebuilds_stale_index",
    "wiki_rebuild_failures",
    "wiki_corrupt_rows",
    "wiki_write_queue_full",
    "wiki_write_receipt_dropped",
    // —— 存储面延迟三元组（calls 为 Counter；累计/最大耗时为 Gauge）——
    "wiki_sparse_latency_calls",
    "wiki_sparse_latency_total_ns",
    "wiki_sparse_latency_max_ns",
    "wiki_dense_latency_calls",
    "wiki_dense_latency_total_ns",
    "wiki_dense_latency_max_ns",
    "wiki_rrf_latency_calls",
    "wiki_rrf_latency_total_ns",
    "wiki_rrf_latency_max_ns",
    "wiki_get_many_latency_calls",
    "wiki_get_many_latency_total_ns",
    "wiki_get_many_latency_max_ns",
    "wiki_write_enqueue_calls",
    "wiki_write_enqueue_total_ns",
    "wiki_write_enqueue_max_ns",
    // —— 工作流面（由 `WorkflowTelemetry::register` 注册）——
    "wiki_workflow_runs_submitted",
    "wiki_workflow_runs_finished",
    "wiki_workflow_nodes_finished",
    "wiki_workflow_node_errors_by_code",
    "wiki_workflow_cancel_requests",
    "wiki_workflow_idempotent_hits",
    "wiki_workflow_permit_wait_ms",
    "wiki_workflow_retry_budget_exhausted",
    "wiki_workflow_breaker_rejections",
    // —— 审计丢弃面 ——
    "wiki_workflow_audit_dropped",
];

/// L5 指标句柄 —— 组合根持有，用于注册与生命周期管理。
///
/// 三个字段与 `register_l5_metrics` 的入参**同源**（`Arc` 共享，非复制）：
/// 调用方据此在运行期读数，注册进 registry 的 `Collector` 读的是同一份原子量。
#[derive(Debug)]
pub struct L5MetricsHandle {
    /// 存储面指标（与 `WikiStore` 共享同一实例）
    pub store: Arc<WikiMetrics>,
    /// 工作流面遥测（与 `WikiWorkflowPort` 共享同一实例）
    pub workflow: Arc<WorkflowTelemetry>,
    /// 审计通道丢弃计数（与 `SqliteAuditWriter` 共享同一原子量）
    pub audit_dropped: Arc<AtomicU64>,
}

/// 把 L5 全部指标注册进调用方提供的 Prometheus `Registry`。
///
/// # 幂等
/// 同一 registry 上重复注册（同名指标已存在）返回 `Err(WikiError::InvalidInput)`，
/// **不 panic**、**不污染 registry**（冲突检测先于任何注册动作）。
///
/// # 错误
/// - 传入 registry 编码失败（提取已注册名以做冲突检测时）；
/// - 目标 registry 已含 [`L5_METRIC_NAMES`] 中的任一指标名。
pub fn register_l5_metrics(
    registry: &mut Registry,
    store: Arc<WikiMetrics>,
    workflow: Arc<WorkflowTelemetry>,
    audit_dropped: Arc<AtomicU64>,
) -> Result<L5MetricsHandle, WikiError> {
    let existing = registered_descriptor_names(registry)?;
    let conflicts: Vec<&str> = L5_METRIC_NAMES
        .iter()
        .copied()
        .filter(|name| existing.iter().any(|seen| seen == name))
        .collect();
    if !conflicts.is_empty() {
        return Err(WikiError::InvalidInput(format!(
            "L5 指标重复注册（幂等拒绝）: {conflicts:?}"
        )));
    }

    workflow.register(registry);
    registry.register_collector(Box::new(L5StoreCollector {
        store: Arc::clone(&store),
        audit_dropped: Arc::clone(&audit_dropped),
    }));

    Ok(L5MetricsHandle {
        store,
        workflow,
        audit_dropped,
    })
}

/// 提取 registry 中已注册的**描述符名**（`# TYPE <name> <type>` 行首字段）。
///
/// WHY 走编码而非内部 API：`Registry` 的 `metrics` 字段是私有的，0.22 未提供
/// 「已注册名」查询面；文本编码是唯一只读且覆盖 `register` 与
/// `register_collector` 两条注册路径的公开手段。
fn registered_descriptor_names(registry: &Registry) -> Result<Vec<String>, WikiError> {
    let mut buffer = String::new();
    encode_registry(&mut buffer, registry).map_err(|error| {
        WikiError::InvalidInput(format!("L5 指标注册前编码 registry 失败: {error}"))
    })?;
    Ok(buffer
        .lines()
        .filter_map(|line| line.strip_prefix("# TYPE "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(str::to_string)
        .collect())
}

/// 存储面 + 审计丢弃面的抓取期采集器。
///
/// WHY `Collector`：`WikiMetrics` 的延迟/重建/丢弃计数是自定义原子量、
/// 审计丢弃计数是调用方传入的 `Arc<AtomicU64>`，均非 prometheus-client
/// `Metric`；抓取期读当前值可避免复制状态与生命周期分叉。
#[derive(Debug)]
struct L5StoreCollector {
    store: Arc<WikiMetrics>,
    audit_dropped: Arc<AtomicU64>,
}

impl Collector for L5StoreCollector {
    fn encode(&self, mut encoder: DescriptorEncoder<'_>) -> Result<(), std::fmt::Error> {
        encode_gauge(
            &mut encoder,
            "wiki_entries_total",
            "当前 Wiki 条目总数（可增可减）",
            self.store.entries_total.get(),
        )?;
        encode_gauge(
            &mut encoder,
            "wiki_write_queue_depth",
            "写队列当前深度（瞬时观测值）",
            self.store.write_queue_depth.get(),
        )?;

        let rebuilds = self.store.rebuilds.snapshot();
        encode_counter(
            &mut encoder,
            "wiki_rebuilds",
            "实际开始的 dense 索引重建尝试总数",
            rebuilds.total,
        )?;
        encode_counter(
            &mut encoder,
            "wiki_rebuilds_initial_build",
            "已成功发布的初始构建次数",
            rebuilds.initial_build,
        )?;
        encode_counter(
            &mut encoder,
            "wiki_rebuilds_stale_index",
            "过期索引重建/良性丢弃次数",
            rebuilds.stale_index,
        )?;
        encode_counter(
            &mut encoder,
            "wiki_rebuild_failures",
            "重建失败次数（不含良性丢弃）",
            rebuilds.failures,
        )?;
        encode_counter(
            &mut encoder,
            "wiki_corrupt_rows",
            "读取时确认损坏的行事件数",
            self.store.corrupt_rows.load(Ordering::Relaxed),
        )?;
        encode_counter(
            &mut encoder,
            "wiki_write_queue_full",
            "写队列满拒绝次数（显式背压）",
            self.store.write_queue_full.load(Ordering::Relaxed),
        )?;
        encode_counter(
            &mut encoder,
            "wiki_write_receipt_dropped",
            "写回执丢失次数（提交已落库、结果未送达）",
            self.store.write_receipt_dropped.load(Ordering::Relaxed),
        )?;

        encode_latency(
            &mut encoder,
            "wiki_sparse_latency_calls",
            "wiki_sparse_latency_total_ns",
            "wiki_sparse_latency_max_ns",
            self.store.sparse_latency.snapshot(),
        )?;
        encode_latency(
            &mut encoder,
            "wiki_dense_latency_calls",
            "wiki_dense_latency_total_ns",
            "wiki_dense_latency_max_ns",
            self.store.dense_latency.snapshot(),
        )?;
        encode_latency(
            &mut encoder,
            "wiki_rrf_latency_calls",
            "wiki_rrf_latency_total_ns",
            "wiki_rrf_latency_max_ns",
            self.store.rrf_latency.snapshot(),
        )?;
        encode_latency(
            &mut encoder,
            "wiki_get_many_latency_calls",
            "wiki_get_many_latency_total_ns",
            "wiki_get_many_latency_max_ns",
            self.store.get_many_latency.snapshot(),
        )?;
        encode_latency(
            &mut encoder,
            "wiki_write_enqueue_calls",
            "wiki_write_enqueue_total_ns",
            "wiki_write_enqueue_max_ns",
            self.store.write_enqueue.snapshot(),
        )?;

        encode_counter(
            &mut encoder,
            "wiki_workflow_audit_dropped",
            "审计通道满被丢弃的事件数（含 flush 请求未入队）",
            self.audit_dropped.load(Ordering::Relaxed),
        )
    }
}

/// 编码一个抓取期常量 Counter。
fn encode_counter(
    encoder: &mut DescriptorEncoder<'_>,
    name: &'static str,
    help: &'static str,
    value: u64,
) -> Result<(), std::fmt::Error> {
    let metric = ConstCounter::new(value);
    let metric_encoder = encoder.encode_descriptor(name, help, None, metric.metric_type())?;
    metric.encode(metric_encoder)
}

/// 编码一个抓取期常量 Gauge。
fn encode_gauge(
    encoder: &mut DescriptorEncoder<'_>,
    name: &'static str,
    help: &'static str,
    value: i64,
) -> Result<(), std::fmt::Error> {
    let metric = ConstGauge::new(value);
    let metric_encoder = encoder.encode_descriptor(name, help, None, metric.metric_type())?;
    metric.encode(metric_encoder)
}

/// 编码一次阶段延迟的三元组（调用数 / 累计耗时 / 最大单次耗时）。
///
/// WHY 累计与最大耗时用 Gauge 而非 Counter：注册名已含 `total_ns`/`max_ns`
/// 语义后缀，Counter 会被编码器再追加 `_total`（`..._total_ns_total`），
/// 破坏指标名可读性；两者均为单调不减的累计观测，Gauge 语义足够。
fn encode_latency(
    encoder: &mut DescriptorEncoder<'_>,
    calls_name: &'static str,
    total_name: &'static str,
    max_name: &'static str,
    snapshot: LatencySnapshot,
) -> Result<(), std::fmt::Error> {
    encode_counter(encoder, calls_name, "已完成调用次数", snapshot.calls)?;
    encode_gauge(
        encoder,
        total_name,
        "已完成调用累计耗时（纳秒）",
        i64::try_from(snapshot.total_ns).unwrap_or(i64::MAX),
    )?;
    encode_gauge(
        encoder,
        max_name,
        "已观测最大单次耗时（纳秒）",
        i64::try_from(snapshot.max_ns).unwrap_or(i64::MAX),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom
mod tests {
    use super::*;

    #[test]
    fn metric_names_cover_workflow_telemetry_names() {
        // 防漂移：`WorkflowTelemetry::metric_names()` 与稳定清单必须同源
        for name in WorkflowTelemetry::metric_names() {
            assert!(
                L5_METRIC_NAMES.contains(name),
                "WorkflowTelemetry 指标名 {name} 未登记进 L5_METRIC_NAMES"
            );
        }
    }

    #[test]
    fn registration_emits_every_declared_name_exactly_once() {
        let mut registry = Registry::default();
        register_l5_metrics(
            &mut registry,
            Arc::new(WikiMetrics::new()),
            Arc::new(WorkflowTelemetry::new()),
            Arc::new(AtomicU64::new(0)),
        )
        .expect("首次注册");
        let names = registered_descriptor_names(&registry).expect("encode");
        for name in L5_METRIC_NAMES {
            assert_eq!(
                names.iter().filter(|seen| *seen == name).count(),
                1,
                "指标 {name} 必须恰好注册一次"
            );
        }
    }
}
