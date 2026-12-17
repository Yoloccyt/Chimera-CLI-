//! L5 指标**生产组合根**接线验收（W-V7 P2 SubTask 2.4 / 缺口 D-17 / checklist C6，方案 A）
//!
//! # 锁什么
//! 1. **生产路径真的注册了**（不是测试替身）：经 `composition::build` →
//!    `AppContext::workflow.get()` 这条**生产装配链**拿到的平面，其 L5 registry
//!    编码后必须含 `L5_METRIC_NAMES` 的**每一个**注册名（逐名断言）；
//! 2. **L1 出口可用且不破坏既有 Counter**：`BusLogger::registry_mut()` 能拿到
//!    `&mut Registry` 注册非 Counter 指标，且 `register_counter` 注册的计数器
//!    与 `new()` 自带的三个指标原样保留；
//! 3. **L5 出口与 `metrics()` 同源**：`WikiStore::metrics_arc()` 与
//!    `WikiStore::metrics()` 指向**同一份** `WikiMetrics`（改一处两处都变）；
//! 4. **失败路径 fail-closed**：同一 registry 二次注册必须让组合根接线函数
//!    显式失败（`Err`），不得静默吞掉、不得叠加重复 `# TYPE` 行。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use chimera_cli::composition::{build, wire_l5_metrics};
use chimera_cli::ChimeraConfig;
use event_bus::logging::BusLogger;
use prometheus_client::encoding::text::encode_registry;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;
use repo_wiki::metrics::registry::L5_METRIC_NAMES;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use repo_wiki::WikiStore;

/// 编码 registry 并返回全部已注册描述符名（`# TYPE <name> <type>` 行首字段）。
fn descriptor_names(registry: &Registry) -> Vec<String> {
    let mut buffer = String::new();
    encode_registry(&mut buffer, registry).expect("编码 registry");
    buffer
        .lines()
        .filter_map(|line| line.strip_prefix("# TYPE "))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

/// 1. 生产组合根（`build` → `workflow.get()`）产出的平面必须已完成 L5 注册。
#[tokio::test]
async fn production_composition_root_registers_every_l5_metric() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let mut config = ChimeraConfig::default();
    // WHY 改写 db_path：生产 store 必须落在临时目录，不得触碰用户 HOME 下的知识库。
    config.repo_wiki.db_path = tmp.path().join("wiki.db").to_string_lossy().to_string();

    let ctx = build(&config).expect("组合根装配应成功");
    let plane = ctx
        .workflow
        .get()
        .await
        .expect("工作流平面（生产 store + port 持有者）应可打开");

    let encoded = descriptor_names(&plane.l5_registry);
    let missing: Vec<&str> = L5_METRIC_NAMES
        .iter()
        .copied()
        .filter(|name| !encoded.iter().any(|seen| seen == name))
        .collect();
    assert!(
        missing.is_empty(),
        "生产组合根 registry 缺失 L5 指标名: {missing:?}；实际已注册: {encoded:?}"
    );

    // 每个注册名恰好一次（重复注册会产出重复 `# TYPE` 行 ⇒ 抓取端解析失败）。
    for name in L5_METRIC_NAMES {
        let occurrences = encoded.iter().filter(|seen| *seen == name).count();
        assert_eq!(
            occurrences, 1,
            "指标 {name} 在生产 registry 中出现 {occurrences} 次"
        );
    }

    // 句柄与平面同源（注册进 registry 的 Collector 读的就是平面持有的那份原子量）。
    assert_eq!(
        plane.l5_metrics.store.entries_total.get(),
        0,
        "生产平面句柄应持有 store 侧同一份指标（新建库条目数为 0）"
    );
}

/// 2. `BusLogger::registry_mut()` 可用，且不破坏既有 Counter 注册。
#[test]
fn bus_logger_registry_mut_registers_without_breaking_existing_counters() {
    let mut logger = BusLogger::new("l5-metrics-composition-root");
    let counter = logger.register_counter("chimera_l5_test_counter", "测试计数器");
    counter.inc();

    let before = logger.render_metrics();
    assert!(
        before.contains("chimera_l5_test_counter_total 1"),
        "既有 register_counter 注册的计数器必须可渲染: {before}"
    );

    // registry_mut 出口：注册 register_counter 不支持的 Gauge 类型。
    let gauge: Gauge = Gauge::default();
    logger
        .registry_mut()
        .register("chimera_l5_test_gauge", "测试 gauge", gauge.clone());
    gauge.set(7);

    let after = logger.render_metrics();
    assert!(
        after.contains("chimera_l5_test_gauge 7"),
        "registry_mut 注册的 gauge 必须可渲染: {after}"
    );
    assert!(
        after.contains("chimera_l5_test_counter_total 1"),
        "registry_mut 不得破坏既有 Counter 注册: {after}"
    );
    // WHY 断言 `# TYPE` 描述符而非采样行：`nexus_event` 是 `Family`，无标签集时
    // 编码不出采样行（`nexus_event_total{topic=...}` 需先发布事件才出现），
    // 描述符行才是「注册仍在」的不变证据。
    for builtin in [
        "# TYPE nexus_event counter",
        "# TYPE nexus_critical_event counter",
        "# TYPE nexus_event_publish_duration_seconds histogram",
    ] {
        assert!(
            after.contains(builtin),
            "BusLogger::new 自带指标 {builtin} 必须仍在: {after}"
        );
    }
}

/// 3. `WikiStore::metrics_arc()` 与 `metrics()` 指向同一份状态。
#[tokio::test]
async fn wiki_store_metrics_arc_shares_state_with_metrics() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("wiki.db")).expect("打开 WikiStore 失败");

    let arc = store.metrics_arc();
    assert_eq!(
        arc.entries_total.get(),
        store.metrics().entries_total.get(),
        "两个出口必须读到同一份 gauge"
    );

    arc.set_entries(42);
    assert_eq!(
        store.metrics().entries_total.get(),
        42,
        "改 Arc 出口必须改到 metrics() 看到的那一份"
    );

    store.metrics().set_entries(7);
    assert_eq!(
        arc.entries_total.get(),
        7,
        "改 metrics() 必须改到 Arc 出口看到的那一份"
    );
}

/// 4. 重复注册 ⇒ 组合根接线函数显式失败（不静默、不叠加重复描述符）。
#[test]
fn duplicate_registration_fails_closed_at_composition_root() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("wiki.db")).expect("打开 WikiStore 失败");
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());

    let mut registry = Registry::default();
    wire_l5_metrics(&mut registry, &store, &port).expect("首次注册必须成功");

    let second = wire_l5_metrics(&mut registry, &store, &port);
    assert!(
        second.is_err(),
        "重复注册必须显式失败（fail-closed），不得静默吞掉"
    );

    let encoded = descriptor_names(&registry);
    for name in L5_METRIC_NAMES {
        let occurrences = encoded.iter().filter(|seen| *seen == name).count();
        assert_eq!(
            occurrences, 1,
            "指标 {name} 在 registry 中出现 {occurrences} 次（重复注册必须被拒绝）"
        );
    }
}
