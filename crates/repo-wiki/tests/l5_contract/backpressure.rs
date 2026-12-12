//! 主题五：背压 —— 三条拒绝路径的**零残留**与**分类归一**。
//!
//! # 与既有 target 的分工（不重复）
//! - `workflow_dag_contract::bounded_registry_rejects_under_backpressure`：只断言
//!   registry 满载拒绝返回 `Transient`、终态后可驱逐再提交；
//! - `audit_drop_observable`：锁审计通道满 ⇒ `dropped` 递增 + `flush` 显式 `Err`
//!   + 指标可见；
//! - `workflow_queue_wait_metrics`：锁资源门饱和 ⇒ 排队等待可观测。
//!
//! 三者各自成立，但**没有**锁「拒绝路径的零副作用」与「三条路径的分类归一」：
//!
//! 1. **拒绝零残留**（本模块的核心）：`RunRegistry::insert_with_key` 的文档明写
//!    两条强制不变量 —— 驱逐同步摘键、**拒绝不留残留**。既有测试只覆盖了**驱逐**
//!    （`evicted_run_no_longer_hits_its_idempotency_key`），**拒绝**路径的 `by_key`
//!    残留从未被验证。残留的后果是：后续同内容提交会命中一个**从未注册**的
//!    `run_id`，随后 `snapshot` / `cancel` 恒 `InvalidInput`。
//! 2. **拒绝零计数 / 零审计**：被拒提交不得递增 `runs_submitted`、不得写运行头审计行。
//! 3. **三条背压路径的分类归一**（跨 crate）：registry 满 / 写队列满 / 审计通道满
//!    三种拒绝信号**全部必须是可退避重试类**，不得有任何一条被判成 `Permanent`
//!    （那会让调度器把一次「下游忙」当成「确定性失败」永久放弃）。
//! 4. **背压信号的可观测载体在册**：写队列满的稳定码与 `L5_METRIC_NAMES` 中的
//!    注册名必须成对存在（拒绝 ⇒ 指标可查）。
//!
//! # 确定性
//! registry 满载由「首个运行挂起在闭合闸门上」构造 —— 未完成的运行不可驱逐，
//! 因此第二次提交**必然**被拒，不依赖时序。
//!
//! # 违反后果
//! 拒绝路径若在 `by_key` 留下残留，去重会返回一个不在注册表的 `run_id`：调用方
//! 拿到一个「看起来受理成功」的标识，随后所有观测与控制面全部 `InvalidInput`，
//! 而提交计数与审计面都看不出这次提交曾经失败过。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::sync::Arc;
use std::time::Duration;

use nexus_contracts::spec::l5_error::{ClassifiedError, RetryClass};
use nexus_contracts::workflow_contract::{
    ResourceClass, WorkflowError, WorkflowPort, WorkflowRunState,
};
use repo_wiki::metrics::registry::L5_METRIC_NAMES;
use repo_wiki::workflow::error_map::wiki_error_to_workflow;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use repo_wiki::WikiError;
use tokio::sync::Semaphore;

use crate::support::{node, starts_recorder, submission, wait_terminal, Behavior};

fn node_count_in_runs_table(db_path: &std::path::Path) -> i64 {
    let connection = rusqlite::Connection::open(db_path).expect("conn");
    connection
        .query_row("SELECT COUNT(*) FROM workflow_runs", [], |row| row.get(0))
        .expect("count workflow_runs")
}

/// registry 满载拒绝 ⇒ 零计数、零运行头审计、**零幂等键残留**。
///
/// # 步骤
/// ① `max_runs = 1` + 幂等开启，提交内容 A（挂起在闭合闸门 ⇒ 永不完成、不可驱逐）；
/// ② 提交**不同**内容 B ⇒ 必然被拒（`Transient`）；
/// ③ 断言 `runs_submitted` 未递增、`idempotent_hits` 为 0、`workflow_runs` 仍 1 行；
/// ④ 取消 A 并等其终态 ⇒ 注册表可驱逐；
/// ⑤ **重新提交 B** ⇒ 必须受理为**新**运行，且其 `snapshot` 可读。
///
/// # ⑤ 为什么能抓住 `by_key` 残留
/// 若被拒提交在 `by_key` 留下了指向未注册 `run_id` 的条目，⑤ 会命中该幽灵键并返回
/// 一个不在注册表的 `run_id` ⇒ `snapshot` 必然 `InvalidInput`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rejected_submission_leaves_no_idempotency_residue() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("wiki.db");
    let port = WikiWorkflowPort::open(
        &db_path,
        WorkflowPortConfig {
            max_runs: 1,
            idempotency_enabled: true,
            ..WorkflowPortConfig::default()
        },
    )
    .expect("open");
    let starts = starts_recorder();
    let gate = Arc::new(Semaphore::new(0));
    let long = Duration::from_secs(30);

    let first = port
        .submit(submission(
            "backpressure-dag",
            vec![node("a", &[], ResourceClass::DbRead, 1, long)],
            vec![("a", vec![Behavior::Gate(Arc::clone(&gate))])],
            &starts,
        ))
        .await
        .expect("首提交受理");

    // ② 内容不同 ⇒ 幂等键不同 ⇒ 不命中去重，直面 registry 满载
    let rejected = port
        .submit(submission(
            "backpressure-dag",
            vec![node("b", &[], ResourceClass::Io, 1, long)],
            vec![("b", vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect_err("registry 满载必须拒绝");
    assert!(
        matches!(rejected, WorkflowError::Transient(_)),
        "满载拒绝必须是 Transient（可退避重试），实得 {rejected:?}"
    );

    // ③ 零计数 / 零运行头审计
    assert_eq!(
        port.telemetry().runs_submitted.get(),
        1,
        "被拒提交不得递增 runs_submitted"
    );
    assert_eq!(
        port.telemetry().idempotent_hits.get(),
        0,
        "被拒提交不得计为幂等命中"
    );
    port.flush_audit().await.expect("audit flush");
    assert_eq!(
        node_count_in_runs_table(&db_path),
        1,
        "被拒提交不得写运行头审计行"
    );

    // ④ 让 A 收敛（取消 ⇒ 内核 drop 在飞 future，无需放行闸门）
    port.cancel(first.clone()).await.expect("cancel 受理");
    assert_eq!(
        wait_terminal(&port, first.clone()).await,
        WorkflowRunState::Cancelled
    );

    // ⑤ 重新提交被拒内容 ⇒ 必须受理为新运行且可观测
    let resubmitted = port
        .submit(submission(
            "backpressure-dag",
            vec![node("b", &[], ResourceClass::Io, 1, long)],
            vec![("b", vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect("驱逐已完成运行后重新提交必须受理");
    assert_ne!(
        resubmitted, first,
        "重新提交必须产生新运行（不得命中被拒时残留的幽灵键）"
    );
    port.snapshot(resubmitted.clone())
        .await
        .expect("新运行的 snapshot 必须可读（幽灵键会让它恒 InvalidInput）");
    assert_eq!(
        port.telemetry().idempotent_hits.get(),
        0,
        "重新提交不得命中任何幂等键"
    );
    assert_eq!(
        wait_terminal(&port, resubmitted).await,
        WorkflowRunState::Succeeded
    );

    gate.add_permits(8);
}

/// 三条背压路径的拒绝信号**全部可退避重试**（跨 crate 分类归一）。
///
/// # 三条路径
/// | 路径 | 拒绝信号 | 期望分类 |
/// |---|---|---|
/// | `RunRegistry` 满 | `WorkflowError::Transient` | 可退避重试 |
/// | 有界写队列满 | `WikiError::WriteQueueFull` | `RetryClass::Backpressure` |
/// | 审计通道满 | `WikiError::WorkflowStorage`（`flush` 显式 `Err`） | `RetryClass::Transient` |
///
/// # 违反后果
/// 任一条被判成 `Permanent`，调度器会把「下游忙」当成「确定性失败」永久放弃 ——
/// 背压退化成不可恢复的拒绝，而三条路径各自的单测只看得到自己那一条。
#[test]
fn every_backpressure_rejection_is_retryable_not_permanent() {
    // 写队列满：分类 + 信封（`backpressure:` 前缀）+ 稳定码
    let queue_full = WikiError::WriteQueueFull { capacity: 8 };
    assert_eq!(
        queue_full.retry_class(),
        RetryClass::Backpressure,
        "写队列满必须判为 Backpressure"
    );
    assert_eq!(
        queue_full.error_code(),
        "wiki.write_queue_full",
        "写队列满的稳定码必须与指标注册名成对"
    );
    assert!(
        matches!(
            wiki_error_to_workflow(queue_full),
            WorkflowError::Transient(_)
        ),
        "写队列满的信封必须是 Transient（可退避重试）"
    );

    // 审计通道满：`flush()` 显式上抛的 `WorkflowStorage`
    let audit_full = WikiError::WorkflowStorage("审计通道已满".to_string());
    assert_eq!(
        audit_full.retry_class(),
        RetryClass::Transient,
        "审计通道满必须判为 Transient（可退避重试）"
    );
    assert!(
        matches!(
            wiki_error_to_workflow(audit_full),
            WorkflowError::Transient(_)
        ),
        "审计通道满的信封必须是 Transient"
    );

    // 三条路径都不得是 Permanent
    for (label, class) in [
        ("write_queue_full", RetryClass::Backpressure),
        ("audit_channel_full", RetryClass::Transient),
    ] {
        assert_ne!(
            class,
            RetryClass::Permanent,
            "{label}: 背压拒绝不得被判为 Permanent"
        );
    }
}

/// 背压信号的可观测载体必须**在册**（拒绝 ⇒ 指标可查）。
///
/// # 锁什么
/// 写队列满的稳定码 `wiki.write_queue_full` 与 `L5_METRIC_NAMES` 中的注册名
/// `wiki_write_queue_full` 必须同时存在；审计丢弃的 `wiki_workflow_audit_dropped`
/// 同理。既有 `l5_metrics_registration` 只断言「注册后 registry 含全部注册名」，
/// **没有**把「某个错误码 ⇔ 某个指标注册名」这条**背压可观测闭环**钉住。
#[test]
fn backpressure_signals_have_a_registered_metric_carrier() {
    assert!(
        L5_METRIC_NAMES.contains(&"wiki_write_queue_full"),
        "写队列满必须有已注册的指标载体；实得清单 {L5_METRIC_NAMES:?}"
    );
    assert!(
        L5_METRIC_NAMES.contains(&"wiki_workflow_audit_dropped"),
        "审计丢弃必须有已注册的指标载体；实得清单 {L5_METRIC_NAMES:?}"
    );
    assert!(
        L5_METRIC_NAMES.contains(&"wiki_write_queue_depth"),
        "写队列深度必须可观测（满前预警）；实得清单 {L5_METRIC_NAMES:?}"
    );

    // 稳定码与注册名必须同源（域段 `wiki.` ⇔ 注册名前缀 `wiki_`）
    let code = WikiError::WriteQueueFull { capacity: 1 }.error_code();
    let suffix = code
        .split_once('.')
        .map(|(_, suffix)| suffix)
        .expect("稳定码必须含域段");
    let expected_metric = format!("wiki_{suffix}");
    assert!(
        L5_METRIC_NAMES.contains(&expected_metric.as_str()),
        "稳定码 {code} 必须有同名指标载体 {expected_metric}"
    );
}
