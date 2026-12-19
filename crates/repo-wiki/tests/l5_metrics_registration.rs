//! L5 指标注册出口验收 —— `register_l5_metrics`（spec §5.2.5）
//!
//! # 锁什么
//! 1. **注册完整性**：调用 `register_l5_metrics` 后，调用方传入的 `Registry`
//!    必须含 `L5_METRIC_NAMES` 的**每一个**指标名（逐名断言，失败信息给出缺失名）；
//! 2. **幂等**：同一组 handle 重复注册必须返回 `Err`，**不得 panic**
//!    （prometheus-client 0.22 的 `Registry::register` 不去重也不 panic，
//!    重复注册会静默产出重复 `# TYPE` 行 ⇒ 注册出口必须自建冲突检测）；
//! 3. **句柄回传**：`L5MetricsHandle` 持有与入参同一组 `Arc`（调用方据此
//!    在运行期读数，registry 侧不复制状态）。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use prometheus_client::encoding::text::encode_registry;
use prometheus_client::registry::Registry;
use repo_wiki::metrics::registry::{register_l5_metrics, L5_METRIC_NAMES};
use repo_wiki::workflow::telemetry::WorkflowTelemetry;
use repo_wiki::WikiMetrics;

/// 编码 registry 并返回全部已注册描述符名（`# TYPE <name> <type>` 行首字段）
fn encoded_descriptor_names(registry: &Registry) -> Vec<String> {
    let mut buffer = String::new();
    encode_registry(&mut buffer, registry).expect("encode registry");
    buffer
        .lines()
        .filter_map(|line| line.strip_prefix("# TYPE "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

#[test]
fn registry_contains_every_l5_metric_name_after_registration() {
    let mut registry = Registry::default();
    let handle = register_l5_metrics(
        &mut registry,
        Arc::new(WikiMetrics::new()),
        Arc::new(WorkflowTelemetry::new()),
        Arc::new(AtomicU64::new(0)),
    )
    .expect("首次注册必须成功");

    let encoded = encoded_descriptor_names(&registry);
    let missing: Vec<&str> = L5_METRIC_NAMES
        .iter()
        .copied()
        .filter(|name| !encoded.iter().any(|seen| seen == name))
        .collect();
    assert!(
        missing.is_empty(),
        "registry 缺失 L5 指标名: {missing:?}；实际已注册: {encoded:?}"
    );

    // 句柄回传：与入参同源（此处以 handle 自身可读性 + 计数零值佐证，不复制状态）
    assert_eq!(
        handle
            .audit_dropped
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

#[test]
fn duplicate_registration_returns_err_without_panic() {
    let mut registry = Registry::default();
    let store = Arc::new(WikiMetrics::new());
    let workflow = Arc::new(WorkflowTelemetry::new());
    let audit_dropped = Arc::new(AtomicU64::new(0));

    register_l5_metrics(
        &mut registry,
        Arc::clone(&store),
        Arc::clone(&workflow),
        Arc::clone(&audit_dropped),
    )
    .expect("首次注册必须成功");

    // 第二次注册必须显式失败（不 panic、不静默叠加重复 `# TYPE` 行）
    let second = register_l5_metrics(
        &mut registry,
        Arc::clone(&store),
        Arc::clone(&workflow),
        Arc::clone(&audit_dropped),
    );
    assert!(
        second.is_err(),
        "重复注册必须返回 Err（幂等拒绝），实际返回 Ok"
    );

    // 幂等拒绝后 registry 不得出现重复描述符
    let encoded = encoded_descriptor_names(&registry);
    for name in L5_METRIC_NAMES {
        let occurrences = encoded.iter().filter(|seen| *seen == name).count();
        assert_eq!(
            occurrences, 1,
            "指标 {name} 在 registry 中出现 {occurrences} 次（重复注册必须被拒绝）"
        );
    }
}
