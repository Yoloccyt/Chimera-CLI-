//! 审计队列丢弃可观测 + flush 显式化验收（spec §5.2.5 / P2-3）
//!
//! # 锁什么
//! 1. **丢弃可观测**：审计通道满时 `dropped()` 递增，且该计数经
//!    `register_l5_metrics` 注册后**在 Prometheus 文本编码中可见**
//!    （旧实现：队列满静默丢事件、`dropped` 计数无任何消费者）；
//! 2. **flush 显式失败**：队列满时 `flush()` 必须**立即返回 `Err`**，
//!    不得再静默丢弃 ack（旧实现：`try_send` 失败后 ack 被 drop，
//!    调用方拿到的 `rx` 只会收到 `Err`，而 `flush_audit` 用 `let _ =` 吞掉）。
//!
//! # 队列满的确定性构造
//! `SqliteAuditWriter` 的消费线程会把事件写进 SQLite。本测试用**第二个连接**
//! 持 `BEGIN IMMEDIATE` 写锁：消费线程的首个 `INSERT` 命中 `busy_timeout`
//! 而阻塞 ⇒ 通道（容量 `AUDIT_QUEUE_CAPACITY`）必然被填满，后续 `try_send`
//! 确定性失败。不依赖 sleep/时序。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::atomic::Ordering;
use std::sync::Arc;

use prometheus_client::encoding::text::encode_registry;
use prometheus_client::registry::Registry;
use repo_wiki::metrics::registry::register_l5_metrics;
use repo_wiki::workflow::audit::{
    node_record, AuditEvent, SqliteAuditWriter, WorkflowAuditWriter, AUDIT_QUEUE_CAPACITY,
};
use repo_wiki::workflow::telemetry::WorkflowTelemetry;
use repo_wiki::WikiMetrics;
use rusqlite::Connection;

#[test]
fn queue_full_increments_dropped_and_flush_returns_explicit_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("wiki.db");
    let writer = SqliteAuditWriter::open(&path).expect("open audit writer");

    // 持写锁阻塞消费线程 ⇒ 通道必然填满（确定性，非时序依赖）
    let blocker = Connection::open(&path).expect("blocker conn");
    blocker
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("acquire write lock");

    let dropped_counter = writer.dropped_counter();
    for index in 0..(AUDIT_QUEUE_CAPACITY * 4) {
        writer.submit(AuditEvent::Node(node_record(
            "run-drop",
            &format!("n{index}"),
            "wiki_ingest",
            "succeeded",
            1,
            "sha256:abc",
            None,
            None,
            None,
            None,
            None,
        )));
    }

    let dropped = writer.dropped();
    assert!(
        dropped > 0,
        "队列满必须递增 dropped 计数（容量 {AUDIT_QUEUE_CAPACITY}，已提交 {} 条）",
        AUDIT_QUEUE_CAPACITY * 4
    );

    // flush 在队列满时必须显式失败（不得静默丢 ack）
    let flush = writer.flush();
    assert!(
        flush.is_err(),
        "队列满时 flush() 必须返回显式 Err（不得静默成功/丢 ack）"
    );

    // 丢弃计数必须经 register_l5_metrics 注册的指标可观测
    let mut registry = Registry::default();
    let handle = register_l5_metrics(
        &mut registry,
        Arc::new(WikiMetrics::new()),
        Arc::new(WorkflowTelemetry::new()),
        Arc::clone(&dropped_counter),
    )
    .expect("注册 L5 指标");
    let mut buffer = String::new();
    encode_registry(&mut buffer, &registry).expect("encode registry");
    let observed = handle.audit_dropped.load(Ordering::Relaxed);
    assert!(
        observed > 0,
        "注册句柄必须持有同一 dropped 计数（实际 {observed}）"
    );
    assert!(
        buffer.contains(&format!("wiki_workflow_audit_dropped_total {observed}")),
        "Prometheus 编码必须暴露审计丢弃计数；实际编码:\n{buffer}"
    );

    // 释放写锁，让消费线程排空（避免线程在测试结束时仍被 busy_timeout 挂住）
    blocker.execute_batch("ROLLBACK;").expect("release lock");
}
