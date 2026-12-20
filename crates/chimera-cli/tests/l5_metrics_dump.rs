//! W-V8 P5 / ADR-372：L5 指标导出闭环行为锁（D-17 残留）
//!
//! # 锁什么
//! 既有 `CHIMERA_METRICS_DUMP_PATH` 落盘路径（`experience_loop` 每 5s 写
//! `bus.logger().render_metrics()`）在 W-V7 之后只编码 **BusLogger** 那份
//! registry，L5 指标面（`WikiWorkflowPlane::l5_registry`）注册了却**永不被
//! 编码** ⇒ 运维侧抓到的 dump 文件里 L5 指标恒缺席（D-17 残留）。本套件钉住
//! 四条判据：
//! 1. 设 `CHIMERA_METRICS_DUMP_PATH` 后，导出文件**同时**含 BusLogger 指标与
//!    `L5_METRIC_NAMES` 的**每一个**注册名（逐名断言）；
//! 2. 重复 dump **不产生重复 `# TYPE` 行**（每次整文件覆写 + 每份 registry
//!    只编码一次）；
//! 3. `l5_registry` 未初始化（`WorkflowPlane::get()` 未调用）时 dump **不 panic**
//!    —— 走**显式降级**（文件内含显式标记行），不得静默产出「看起来完整」的
//!    不完整文件；
//! 4. 编码失败 ⇒ **显式上抛**（`Result::Err`，零 `let _ =`）。
//!
//! # 落点裁决
//! `dump_metrics_once` / `compose_metrics_dump` 是 `experience_loop` 的**生产**
//! 导出函数（周期任务与本套件调用同一段代码），非测试替身。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};
use tokio::sync::{Mutex, MutexGuard};

use chimera_cli::composition::build;
use chimera_cli::experience_loop::{
    compose_metrics_dump, compose_metrics_dump_with_scheduler, dump_metrics_once, MetricsDumpError,
    L5_SECTION_UNAVAILABLE_MARKER,
};
use chimera_cli::ChimeraConfig;
use repo_wiki::metrics::registry::L5_METRIC_NAMES;

/// 进程内 env 串行闸：本套件三个用例都要写 `CHIMERA_METRICS_DUMP_PATH`，
/// 而 cargo 默认并行跑同一 binary 的用例 ⇒ 不串行会互相看到对方的落盘路径。
///
/// WHY `tokio::sync::Mutex` 而非 `std::sync::Mutex`：本闸门必须**跨 `.await`
/// 持有**（串行区间覆盖整个异步用例体），`std::sync::MutexGuard` 跨 await 会被
/// `clippy::await_holding_lock` 判红，且在 async 上下文阻塞 runtime 属反模式
/// （nuxus规则 §4.4）。异步感知锁的串行语义与原同步锁逐字等价。
async fn env_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(())).lock().await
}

/// 文本内全部 `# TYPE <name> <type>` 描述符名（多重集，保序无关）。
fn descriptor_names(text: &str) -> HashMap<String, usize> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("# TYPE ") else {
            continue;
        };
        let Some(name) = rest.split_whitespace().next() else {
            continue;
        };
        *out.entry(name.to_string()).or_insert(0) += 1;
    }
    out
}

/// 组合根 + 临时 wiki 库（不触碰用户 HOME 下的知识库）。
fn build_ctx(dir: &std::path::Path) -> chimera_cli::composition::AppContext {
    let mut cfg = ChimeraConfig::default();
    cfg.repo_wiki.db_path = dir.join("wiki.db").to_string_lossy().to_string();
    build(&cfg).expect("组合根装配应成功")
}

/// 1. 导出文件同时含 BusLogger 指标与 `L5_METRIC_NAMES` 全部注册名（逐名断言）。
#[tokio::test]
async fn dump_file_contains_bus_logger_and_every_l5_metric_name() {
    let _env = env_guard().await;
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let dump = dir.path().join("metrics.txt");
    std::env::set_var("CHIMERA_METRICS_DUMP_PATH", &dump);

    let ctx = build_ctx(dir.path());
    // 打开惰性平面 ⇒ `WorkflowPlane::get()` 注册 L5 指标（生产接线点）。
    let _plane = ctx
        .workflow
        .get()
        .await
        .expect("工作流平面（生产 store + port 持有者）应可打开");
    let source = ctx.workflow.l5_registry_source();
    assert!(
        source.registry().is_some(),
        "get() 之后 L5 registry 必须已装配"
    );

    let wrote = dump_metrics_once(&ctx.bus, Some(&source))
        .await
        .expect("dump 应成功（编码 + 落盘均显式上抛）");
    assert!(wrote, "已设 CHIMERA_METRICS_DUMP_PATH ⇒ 必须落盘");

    let text = std::fs::read_to_string(&dump).expect("dump 文件应存在");
    let names = descriptor_names(&text);

    // BusLogger 面（组合根 set_logger 装配的三个自带指标族之一）
    assert!(
        names.contains_key("nexus_event"),
        "导出文件必须含 BusLogger 指标 nexus_event；实际描述符: {:?}",
        names.keys().collect::<Vec<_>>()
    );
    // L5 面：逐名断言（不是「至少一个」）
    for name in L5_METRIC_NAMES {
        assert!(
            names.contains_key(*name),
            "导出文件缺失 L5 指标名 {name}；实际描述符: {:?}",
            names.keys().collect::<Vec<_>>()
        );
    }

    std::env::remove_var("CHIMERA_METRICS_DUMP_PATH");
}

/// 2. 重复 dump 不产生重复 `# TYPE` 行（整文件覆写 + 每份 registry 只编码一次）。
#[tokio::test]
async fn repeated_dump_does_not_duplicate_type_lines() {
    let _env = env_guard().await;
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let dump = dir.path().join("metrics.txt");
    std::env::set_var("CHIMERA_METRICS_DUMP_PATH", &dump);

    let ctx = build_ctx(dir.path());
    let _plane = ctx.workflow.get().await.expect("工作流平面应可打开");
    let source = ctx.workflow.l5_registry_source();

    for round in 0..3 {
        let wrote = dump_metrics_once(&ctx.bus, Some(&source))
            .await
            .expect("每轮 dump 应成功");
        assert!(wrote, "第 {round} 轮必须落盘");
    }

    let text = std::fs::read_to_string(&dump).expect("dump 文件应存在");
    let names = descriptor_names(&text);
    assert!(
        !names.is_empty(),
        "dump 文本必须至少含一个描述符（否则本断言恒真空转）"
    );
    let duplicated: Vec<(&String, &usize)> = names.iter().filter(|(_, n)| **n > 1).collect();
    assert!(
        duplicated.is_empty(),
        "重复 dump 产生重复 # TYPE 行: {duplicated:?}"
    );
    // 每轮都整文件覆写 ⇒ 三轮后 L5 名仍各恰好一次
    for name in L5_METRIC_NAMES {
        assert_eq!(
            names.get(*name).copied().unwrap_or(0),
            1,
            "L5 指标 {name} 在重复 dump 后必须恰好出现一次"
        );
    }

    std::env::remove_var("CHIMERA_METRICS_DUMP_PATH");
}

/// 3. `l5_registry` 未初始化（`WorkflowPlane::get()` 未调用）⇒ dump 不 panic，
///    且**显式降级**（文件含显式标记行），不得静默产出不完整文件。
#[tokio::test]
async fn uninitialized_l5_registry_degrades_explicitly_without_panic() {
    let _env = env_guard().await;
    let dir = tempfile::tempdir().expect("创建临时目录失败");
    let dump = dir.path().join("metrics.txt");
    std::env::set_var("CHIMERA_METRICS_DUMP_PATH", &dump);

    let ctx = build_ctx(dir.path());
    // 刻意**不**调用 `ctx.workflow.get()`：惰性平面保持未初始化。
    assert!(
        ctx.workflow.l5_registry().is_none(),
        "get() 未调用时只读出口必须为 None（且不得触发惰性打开）"
    );
    let source = ctx.workflow.l5_registry_source();
    assert!(source.registry().is_none(), "句柄同样必须为 None");

    let wrote = dump_metrics_once(&ctx.bus, Some(&source))
        .await
        .expect("未初始化 L5 registry 不得 panic / 不得报错");
    assert!(wrote, "BusLogger 面仍应落盘（既有行为不变）");

    let text = std::fs::read_to_string(&dump).expect("dump 文件应存在");
    assert!(
        text.contains(L5_SECTION_UNAVAILABLE_MARKER),
        "未初始化时必须写显式降级标记（不得静默产出不完整文件）；实际文本:\n{text}"
    );
    let names = descriptor_names(&text);
    assert!(
        names.contains_key("nexus_event"),
        "显式降级不得丢掉 BusLogger 面；实际描述符: {:?}",
        names.keys().collect::<Vec<_>>()
    );
    for name in L5_METRIC_NAMES {
        assert!(
            !names.contains_key(*name),
            "未初始化时 L5 指标 {name} 不得凭空出现（诚实缺省）"
        );
    }

    std::env::remove_var("CHIMERA_METRICS_DUMP_PATH");
}

/// 4. 编码失败 ⇒ 显式上抛（`Err`，零 `let _ =`）。
#[test]
fn encode_failure_is_propagated_not_swallowed() {
    /// 写入即失败的 `fmt::Write`（prometheus-client 编码器经它上抛 `fmt::Error`）。
    struct FailingWriter;
    impl std::fmt::Write for FailingWriter {
        fn write_str(&mut self, _s: &str) -> std::fmt::Result {
            Err(std::fmt::Error)
        }
    }

    let mut registry = prometheus_client::registry::Registry::default();
    repo_wiki::metrics::registry::register_l5_metrics(
        &mut registry,
        Arc::new(repo_wiki::metrics::WikiMetrics::new()),
        Arc::new(repo_wiki::workflow::telemetry::WorkflowTelemetry::new()),
        Arc::new(AtomicU64::new(0)),
    )
    .expect("L5 指标注册应成功");

    let mut failing = FailingWriter;
    let error = compose_metrics_dump(
        &mut failing,
        Some(&registry),
        "# TYPE nexus_event counter\n# EOF\n",
    )
    .expect_err("编码失败必须显式上抛（不得 let _ = 吞掉）");
    assert!(
        matches!(error, MetricsDumpError::Encode(_)),
        "编码失败必须映射为 MetricsDumpError::Encode，实得 {error:?}"
    );

    // 对照：可写目标必须成功（证明失败来自 writer 而非编码逻辑本身）
    let mut ok = String::new();
    compose_metrics_dump(
        &mut ok,
        Some(&registry),
        "# TYPE nexus_event counter\n# EOF\n",
    )
    .expect("可写目标必须编码成功");
    assert!(
        ok.contains("wiki_entries_total"),
        "成功路径必须含 L5 指标段；实际:\n{ok}"
    );
    assert!(
        ok.trim_end().ends_with("# EOF"),
        "组合文本必须以 BusLogger 的 EOF 收尾（L5 段在前，避免 EOF 居中）"
    );

    // 显式降级路径同样不得吞错
    let mut failing_degrade = FailingWriter;
    let degrade_error = compose_metrics_dump(&mut failing_degrade, None, "# EOF\n")
        .expect_err("显式降级标记写入失败同样必须上抛");
    assert!(
        matches!(degrade_error, MetricsDumpError::Encode(_)),
        "降级标记写入失败必须上抛，实得 {degrade_error:?}"
    );
}

#[test]
fn metrics_dump_includes_scheduler_stats_before_eof() {
    let stats = mas_sched::SchedulerStats {
        claims_granted: 7,
        claims_denied: 2,
        denied_quota_exceeded: 1,
        active_leases: 3,
        total_leases: 4,
        ..Default::default()
    };
    let mut out = String::new();
    compose_metrics_dump_with_scheduler(
        &mut out,
        None,
        Some(&stats),
        "# TYPE nexus_event counter\nnexus_event_total 1\n# EOF\n",
    )
    .expect("调度指标组合应成功");
    assert!(
        out.contains("nexus_mas_sched_claims_granted_total 7"),
        "必须包含调度 granted 指标:\n{out}"
    );
    assert!(
        out.contains("nexus_mas_sched_denied_quota_exceeded_total 1"),
        "必须包含调度配额拒绝指标:\n{out}"
    );
    assert!(out.trim_end().ends_with("# EOF"), "EOF 必须仍在末尾");
    let sched_pos = out
        .find("nexus_mas_sched_claims_granted_total")
        .expect("调度段存在");
    let eof_pos = out.find("# EOF").expect("EOF 存在");
    assert!(sched_pos < eof_pos, "调度段必须在 EOF 之前");
}
