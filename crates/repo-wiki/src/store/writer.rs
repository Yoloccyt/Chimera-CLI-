//! 专用写线程：串行提交 SQLite，并在同一提交点应用派生状态。

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};
use rusqlite::Connection;
use tokio::sync::mpsc::{error::TrySendError, Receiver, Sender};

use super::model::{WriteOp, WriteOutcome};
use crate::error::WikiError;
use crate::metrics::WikiMetrics;

/// 有界写队列的可观测快照；并发采样不构成事务快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriteQueueSnapshot {
    /// 已入队或正在等待队列空位的命令数。
    pub depth: usize,
    /// 配置的队列容量。
    pub capacity: usize,
    /// 成功入队但尚未开始的命令在队列中的累计等待纳秒。
    pub wait_total_ns: u64,
    /// 已观测到的最大排队等待纳秒。
    pub wait_max_ns: u64,
    /// 因调用方取消或写线程退出而未送达的完成通知数。
    pub cancelled: u64,
    /// 成功入队并开始执行的命令数。
    pub started: u64,
    /// 写线程终态 panic 次数；每次写线程最多累计一次。
    pub writer_failures: u64,
}

#[derive(Debug, Default)]
pub(crate) struct WriteQueueMetrics {
    depth: AtomicUsize,
    wait_total_ns: AtomicU64,
    wait_max_ns: AtomicU64,
    cancelled: AtomicU64,
    started: AtomicU64,
    writer_failures: AtomicU64,
    failed: AtomicBool,
}

impl WriteQueueMetrics {
    fn record_wait(&self, elapsed_ns: u64) {
        self.wait_total_ns.fetch_add(elapsed_ns, Ordering::Relaxed);
        let mut current = self.wait_max_ns.load(Ordering::Relaxed);
        while elapsed_ns > current {
            match self.wait_max_ns.compare_exchange_weak(
                current,
                elapsed_ns,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
    }

    pub(crate) fn snapshot(&self, capacity: usize) -> WriteQueueSnapshot {
        WriteQueueSnapshot {
            depth: self.depth.load(Ordering::Relaxed),
            capacity,
            wait_total_ns: self.wait_total_ns.load(Ordering::Relaxed),
            wait_max_ns: self.wait_max_ns.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
            started: self.started.load(Ordering::Relaxed),
            writer_failures: self.writer_failures.load(Ordering::Relaxed),
        }
    }

    fn mark_writer_failed(&self) {
        // 先发布终态再计数，后续 enqueue 不会因观察顺序误报普通通道关闭。
        self.failed.store(true, Ordering::Release);
        self.writer_failures.fetch_add(1, Ordering::Relaxed);
    }

    fn writer_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
}

pub(crate) struct QueuedWrite {
    pub op: WriteOp,
    pub enqueued_at: Instant,
}

struct PendingDepth<'a> {
    metrics: &'a WriteQueueMetrics,
    armed: bool,
}

impl Drop for PendingDepth<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.metrics.depth.fetch_sub(1, Ordering::Relaxed);
            if !self.metrics.writer_failed() {
                self.metrics.cancelled.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn write_channel_error(metrics: &WriteQueueMetrics) -> WikiError {
    if metrics.writer_failed() {
        WikiError::WriterPanicked
    } else {
        WikiError::WriteChannelClosed
    }
}

/// 先尝试立即入队，满时才让出执行权，保证显式背压且不静默丢命令。
pub(crate) async fn enqueue_write(
    tx: &Sender<QueuedWrite>,
    metrics: &WriteQueueMetrics,
    op: WriteOp,
) -> Result<(), WikiError> {
    if metrics.writer_failed() {
        return Err(WikiError::WriterPanicked);
    }
    let queued = QueuedWrite {
        op,
        enqueued_at: Instant::now(),
    };
    // 先占深度再投递：写线程可能在新命令可见前就取走它，后增会造成下溢。
    metrics.depth.fetch_add(1, Ordering::Relaxed);
    // 等待 reserve 时 future 被取消，也要释放这次深度占位。
    let mut pending = PendingDepth {
        metrics,
        armed: true,
    };
    let result = match tx.try_send(queued) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(queued)) => tx.reserve().await.map(|permit| permit.send(queued)),
        Err(TrySendError::Closed(_)) => {
            return Err(write_channel_error(metrics));
        }
    };
    match result {
        Ok(()) => {
            pending.armed = false;
            Ok(())
        }
        Err(_) => Err(write_channel_error(metrics)),
    }
}

pub(crate) struct WriterState {
    pub metrics: Arc<WikiMetrics>,
    pub entry_count: Arc<AtomicUsize>,
    pub hnsw_epoch: Arc<AtomicUsize>,
    /// HNSW 发布与写提交共用的短临界区；建图与读快照不持有此锁。
    pub hnsw_publish_lock: Arc<Mutex<()>>,
    /// Quest 生成器使用的持久化向量维度。
    pub vector_dim: usize,
    pub bus: Arc<RwLock<Option<EventBus>>>,
    pub queue_metrics: Arc<WriteQueueMetrics>,
    #[cfg(test)]
    pub(super) completion_panic_phase: Option<CompletionPanicPhase>,
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum CompletionPanicPhase {
    Effect,
    Event,
}

fn apply_count(entry_count: &AtomicUsize, delta: i64) {
    if delta == 0 {
        return;
    }
    let _ = entry_count.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
        i64::try_from(count)
            .ok()
            .and_then(|count| count.checked_add(delta))
            .and_then(|count| usize::try_from(count).ok())
    });
}

impl WriterState {
    fn apply_effect(&self, effect: &super::model::WriteEffect) {
        #[cfg(test)]
        if matches!(
            self.completion_panic_phase,
            Some(CompletionPanicPhase::Effect)
        ) {
            panic!("injected post-commit effect panic");
        }
        if effect.epoch_delta != 0 {
            self.hnsw_epoch
                .fetch_add(effect.epoch_delta, Ordering::Relaxed);
        }
        if effect.count_delta != 0 {
            apply_count(&self.entry_count, effect.count_delta);
            let count = self.entry_count.load(Ordering::Relaxed);
            self.metrics
                .set_entries(u32::try_from(count).unwrap_or(u32::MAX));
        }
        if let Some(hash) = &effect.wiki_hash {
            self.publish_wiki_updated(
                hash,
                u32::try_from(effect.count_delta.max(0)).unwrap_or(u32::MAX),
            );
        }
    }

    fn publish_wiki_updated(&self, wiki_hash: &str, delta: u32) {
        #[cfg(test)]
        if matches!(
            self.completion_panic_phase,
            Some(CompletionPanicPhase::Event)
        ) {
            panic!("injected post-commit event panic");
        }
        let Ok(bus) = self.bus.read() else { return };
        let Some(bus) = bus.as_ref() else { return };
        if let Err(error) = bus.publish_blocking(NexusEvent::WikiUpdated {
            metadata: EventMetadata::new("repo-wiki"),
            wiki_hash: wiki_hash.to_string(),
            delta,
        }) {
            tracing::warn!(error = %error, "发布 WikiUpdated 事件失败");
        }
    }

    fn complete<T>(
        &self,
        respond: &mut Option<tokio::sync::oneshot::Sender<Result<T, WikiError>>>,
        result: Result<WriteOutcome<T>, WikiError>,
    ) {
        let Some(sender) = respond.as_mut() else {
            return;
        };
        match result {
            Ok(outcome) => {
                // 提交后先更新派生状态，再唤醒调用方；调用方取消也不会跳过这一步。
                self.apply_effect(&outcome.effect);
                if sender.is_closed() {
                    self.queue_metrics.cancelled.fetch_add(1, Ordering::Relaxed);
                }
                let _ = respond
                    .take()
                    .map(|respond| respond.send(Ok(outcome.receipt)));
            }
            Err(error) => {
                if sender.is_closed() {
                    self.queue_metrics.cancelled.fetch_add(1, Ordering::Relaxed);
                }
                let _ = respond.take().map(|respond| respond.send(Err(error)));
            }
        }
    }

    fn complete_plain<T>(
        &self,
        respond: &mut Option<tokio::sync::oneshot::Sender<Result<T, WikiError>>>,
        result: Result<T, WikiError>,
    ) {
        let Some(sender) = respond.as_mut() else {
            return;
        };
        if sender.is_closed() {
            self.queue_metrics.cancelled.fetch_add(1, Ordering::Relaxed);
        }
        let _ = respond.take().map(|respond| respond.send(result));
    }

    fn complete_caught<T>(
        &self,
        respond: tokio::sync::oneshot::Sender<Result<T, WikiError>>,
        result: Result<Result<WriteOutcome<T>, WikiError>, Box<dyn std::any::Any + Send>>,
    ) -> bool {
        let mut respond = Some(respond);
        match result {
            Ok(result) => {
                let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.complete(&mut respond, result);
                }))
                .is_err();
                if panicked {
                    // catch_unwind 已消费 panic，不能靠 Drop/thread::panicking 推断。
                    // complete 在发送前 take，补发因此不会重复唤醒当前命令。
                    self.complete_plain(&mut respond, Err(WikiError::WriterPanicked));
                }
                panicked
            }
            Err(_) => {
                self.complete_plain(&mut respond, Err(WikiError::WriterPanicked));
                true
            }
        }
    }

    fn complete_plain_caught<T>(
        &self,
        respond: tokio::sync::oneshot::Sender<Result<T, WikiError>>,
        result: Result<Result<T, WikiError>, Box<dyn std::any::Any + Send>>,
    ) -> bool {
        let mut respond = Some(respond);
        match result {
            Ok(result) => {
                let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.complete_plain(&mut respond, result);
                }))
                .is_err();
                if panicked {
                    self.complete_plain(&mut respond, Err(WikiError::WriterPanicked));
                }
                panicked
            }
            Err(_) => {
                self.complete_plain(&mut respond, Err(WikiError::WriterPanicked));
                true
            }
        }
    }

    fn fail_op(&self, op: WriteOp) {
        if !op.send_error(WikiError::WriterPanicked) {
            self.queue_metrics.cancelled.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn fail_writer(&self, rx: &mut Receiver<QueuedWrite>) {
        self.queue_metrics.mark_writer_failed();
        // 先关闭接收端唤醒 reserve 等待者，再排空已接收命令并逐一显式失败。
        rx.close();
        while let Some(queued) = rx.blocking_recv() {
            self.queue_metrics.depth.fetch_sub(1, Ordering::Relaxed);
            self.fail_op(queued.op);
        }
    }
}

pub(crate) fn run_writer(mut conn: Connection, mut rx: Receiver<QueuedWrite>, state: WriterState) {
    while let Some(queued) = rx.blocking_recv() {
        state.queue_metrics.depth.fetch_sub(1, Ordering::Relaxed);
        let wait_ns = u64::try_from(queued.enqueued_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
        state.queue_metrics.record_wait(wait_ns);
        state.queue_metrics.started.fetch_add(1, Ordering::Relaxed);
        // 写事务提交与 epoch 推进必须和 HNSW 发布互斥，避免提交后、epoch 前发布旧图。
        let publish_guard = match state.hnsw_publish_lock.lock() {
            Ok(guard) => guard,
            Err(_) => {
                state.queue_metrics.mark_writer_failed();
                state.fail_op(queued.op);
                state.fail_writer(&mut rx);
                return;
            }
        };
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            execute_write(&mut conn, &state, queued.op)
        }))
        .unwrap_or(true);
        drop(publish_guard);
        if panicked {
            state.fail_writer(&mut rx);
            return;
        }
    }
}

fn execute_write(conn: &mut Connection, state: &WriterState, op: WriteOp) -> bool {
    match op {
        WriteOp::Insert(entry, wiki_hash, respond) => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_insert(conn, entry).map(|mut outcome| {
                    outcome.effect.wiki_hash = Some(wiki_hash);
                    outcome
                })
            }));
            state.complete_caught(respond, result)
        }
        WriteOp::UpsertCurrent(entry, key, wiki_hash, respond) => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_upsert_current(conn, entry, key).map(|mut outcome| {
                    if !outcome.receipt.replayed {
                        outcome.effect.wiki_hash = Some(wiki_hash);
                    }
                    outcome
                })
            }));
            state.complete_caught(respond, result)
        }
        WriteOp::Delete(entry_id, respond) => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_delete(conn, entry_id)
            }));
            state.complete_caught(respond, result)
        }
        WriteOp::Archive(entry_id, reason, wiki_hash, respond) => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_archive(conn, entry_id, reason).map(|mut outcome| {
                    outcome.effect.wiki_hash = Some(wiki_hash);
                    outcome
                })
            }));
            state.complete_caught(respond, result)
        }
        WriteOp::InsertBatch(entries, wiki_hash, respond) => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_insert_batch(conn, entries).map(|mut outcome| {
                    outcome.effect.wiki_hash = Some(wiki_hash);
                    outcome
                })
            }));
            state.complete_caught(respond, result)
        }
        WriteOp::IngestQuest { quest, respond } => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::ingest::writer_ingest_quest(conn, &quest, state.vector_dim)
            }));
            state.complete_caught(respond, result)
        }
        WriteOp::CreateAnchor { anchor, respond } => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_create_anchor(conn, anchor)
            }));
            state.complete_plain_caught(respond, result)
        }
        WriteOp::ResolveAnchor(anchor_id, respond) => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_resolve_anchor(conn, anchor_id)
            }));
            state.complete_plain_caught(respond, result)
        }
        WriteOp::MarkDangling(anchor_id, respond) => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_mark_dangling(conn, anchor_id)
            }));
            state.complete_plain_caught(respond, result)
        }
        WriteOp::InsertWithContradictionCheck {
            entry,
            target_ids,
            relations,
            wiki_hash,
            respond,
        } => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_insert_with_contradiction_check(
                    conn, entry, target_ids, relations,
                )
                .map(|mut outcome| {
                    outcome.effect.wiki_hash = Some(wiki_hash);
                    outcome
                })
            }));
            state.complete_caught(respond, result)
        }
        #[cfg(test)]
        WriteOp::Panic {
            started,
            release,
            respond,
        } => {
            let result = std::panic::catch_unwind(|| {
                started.store(true, Ordering::Release);
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while !release.load(Ordering::Acquire) {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "panic hook release timed out"
                    );
                    std::thread::yield_now();
                }
                panic!("injected writer panic");
            });
            state.complete_plain_caught(respond, result)
        }
        #[cfg(test)]
        WriteOp::PanicAfterCommit {
            entry,
            wiki_hash,
            respond,
        } => {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::writes::writer_insert(conn, entry).map(|mut outcome| {
                    outcome.effect.wiki_hash = Some(wiki_hash);
                    outcome
                })
            }));
            state.complete_caught(respond, result)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::metrics::WikiMetrics;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};

    fn writer_state(queue_metrics: Arc<WriteQueueMetrics>) -> WriterState {
        WriterState {
            metrics: Arc::new(WikiMetrics::new()),
            entry_count: Arc::new(AtomicUsize::new(0)),
            hnsw_epoch: Arc::new(AtomicUsize::new(0)),
            hnsw_publish_lock: Arc::new(Mutex::new(())),
            vector_dim: 512,
            bus: Arc::new(RwLock::new(None)),
            queue_metrics,
            completion_panic_phase: None,
        }
    }

    #[tokio::test]
    async fn post_commit_effect_and_event_panics_reach_waiter_and_fail_writer() {
        for phase in [CompletionPanicPhase::Effect, CompletionPanicPhase::Event] {
            let tmp = tempfile::tempdir().unwrap();
            let db_path = tmp.path().join("post-commit-panic.db");
            let conn = Connection::open(&db_path).unwrap();
            super::super::init_schema(&conn).unwrap();
            let queue_metrics = Arc::new(WriteQueueMetrics::default());
            let (tx, rx) = mpsc::channel(1);
            let state = WriterState {
                completion_panic_phase: Some(phase),
                ..writer_state(Arc::clone(&queue_metrics))
            };
            let entry_count = Arc::clone(&state.entry_count);
            let hnsw_epoch = Arc::clone(&state.hnsw_epoch);
            let writer = std::thread::spawn(move || run_writer(conn, rx, state));
            let (respond, response) = oneshot::channel();
            let entry = crate::types::WikiEntry::new(
                "committed-before-panic",
                "committed before panic",
                "the transaction is durable before completion panics",
                vec![],
                vec![0.0; 512],
            );
            enqueue_write(
                &tx,
                &queue_metrics,
                WriteOp::PanicAfterCommit {
                    entry,
                    wiki_hash: "post-commit-hash".into(),
                    respond,
                },
            )
            .await
            .unwrap();

            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(5), response)
                    .await
                    .expect("panic 后当前命令仍在等待回执")
                    .expect("panic 后回执通道被丢弃"),
                Err(WikiError::WriterPanicked)
            ));
            tokio::task::spawn_blocking(move || writer.join().unwrap())
                .await
                .unwrap();

            // 独立连接证明 writer_insert 已真实提交，而不是在 SQL 阶段失败。
            let committed = Connection::open(&db_path)
                .unwrap()
                .query_row(
                    "SELECT COUNT(*) FROM entries WHERE entry_id = 'committed-before-panic'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap();
            assert_eq!(committed, 1, "panic 前的 SQLite 提交必须保留");
            let expected_applied = matches!(phase, CompletionPanicPhase::Event);
            assert_eq!(
                entry_count.load(Ordering::Relaxed),
                usize::from(expected_applied)
            );
            assert_eq!(
                hnsw_epoch.load(Ordering::Relaxed),
                usize::from(expected_applied)
            );
            let snapshot = queue_metrics.snapshot(1);
            assert_eq!(snapshot.depth, 0);
            assert_eq!(snapshot.started, 1);
            assert_eq!(snapshot.writer_failures, 1);
            assert_eq!(snapshot.cancelled, 0);
            let (later_tx, _later_rx) = oneshot::channel();
            assert!(matches!(
                enqueue_write(
                    &tx,
                    &queue_metrics,
                    WriteOp::Delete("later".into(), later_tx),
                )
                .await,
                Err(WikiError::WriterPanicked)
            ));
        }
    }

    #[tokio::test]
    async fn writer_panic_fails_current_queued_and_waiting_commands_then_exits() {
        let tmp = tempfile::tempdir().unwrap();
        let conn = Connection::open(tmp.path().join("writer-panic.db")).unwrap();
        super::super::init_schema(&conn).unwrap();
        let queue_metrics = Arc::new(WriteQueueMetrics::default());
        let (tx, rx) = mpsc::channel(1);
        let writer = std::thread::spawn({
            let state = writer_state(Arc::clone(&queue_metrics));
            move || run_writer(conn, rx, state)
        });

        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let (current_tx, current_rx) = oneshot::channel();
        enqueue_write(
            &tx,
            &queue_metrics,
            WriteOp::Panic {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
                respond: current_tx,
            },
        )
        .await
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !started.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "writer did not enter panic hook"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        let (queued_tx, queued_rx) = oneshot::channel();
        enqueue_write(
            &tx,
            &queue_metrics,
            WriteOp::Delete("queued".into(), queued_tx),
        )
        .await
        .unwrap();
        let waiting = tokio::spawn({
            let tx = tx.clone();
            let queue_metrics = Arc::clone(&queue_metrics);
            async move {
                let (respond, rx) = oneshot::channel();
                enqueue_write(
                    &tx,
                    &queue_metrics,
                    WriteOp::Delete("waiting".into(), respond),
                )
                .await?;
                rx.await.map_err(|_| WikiError::WriteChannelClosed)
            }
        });
        while queue_metrics.snapshot(1).depth != 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "waiting command did not reserve depth"
            );
            tokio::time::sleep(Duration::from_millis(1)).await;
        }

        release.store(true, Ordering::Release);
        let timeout = Duration::from_secs(5);
        assert!(matches!(
            tokio::time::timeout(timeout, current_rx)
                .await
                .unwrap()
                .unwrap(),
            Err(WikiError::WriterPanicked)
        ));
        assert!(matches!(
            tokio::time::timeout(timeout, queued_rx)
                .await
                .unwrap()
                .unwrap(),
            Err(WikiError::WriterPanicked)
        ));
        let waiting_result = tokio::time::timeout(timeout, waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(
                waiting_result,
                Ok(Err(WikiError::WriterPanicked)) | Err(WikiError::WriterPanicked)
            ),
            "等待空位的命令也必须在入队或等待回执阶段显式失败: {waiting_result:?}"
        );
        tokio::task::spawn_blocking(move || writer.join().unwrap())
            .await
            .unwrap();

        let snapshot = queue_metrics.snapshot(1);
        assert_eq!(snapshot.depth, 0);
        assert_eq!(snapshot.started, 1);
        assert_eq!(snapshot.cancelled, 0);
        assert_eq!(snapshot.writer_failures, 1);
        let (later_tx, _later_rx) = oneshot::channel();
        assert!(matches!(
            enqueue_write(
                &tx,
                &queue_metrics,
                WriteOp::Delete("later".into(), later_tx),
            )
            .await,
            Err(WikiError::WriterPanicked)
        ));
    }
}
