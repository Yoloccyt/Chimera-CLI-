//! 专用写线程：串行提交 SQLite，并在同一提交点应用派生状态。

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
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
}

#[derive(Debug, Default)]
pub(crate) struct WriteQueueMetrics {
    depth: AtomicUsize,
    wait_total_ns: AtomicU64,
    wait_max_ns: AtomicU64,
    cancelled: AtomicU64,
    started: AtomicU64,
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
        }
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
            self.metrics.cancelled.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// 先尝试立即入队，满时才让出执行权，保证显式背压且不静默丢命令。
pub(crate) async fn enqueue_write(
    tx: &Sender<QueuedWrite>,
    metrics: &WriteQueueMetrics,
    op: WriteOp,
) -> Result<(), WikiError> {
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
            return Err(WikiError::WriteChannelClosed);
        }
    };
    match result {
        Ok(()) => {
            pending.armed = false;
            Ok(())
        }
        Err(_) => Err(WikiError::WriteChannelClosed),
    }
}

pub(crate) struct WriterState {
    pub metrics: Arc<WikiMetrics>,
    pub entry_count: Arc<AtomicUsize>,
    pub hnsw_epoch: Arc<AtomicUsize>,
    pub bus: Arc<RwLock<Option<EventBus>>>,
    pub queue_metrics: Arc<WriteQueueMetrics>,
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
        respond: tokio::sync::oneshot::Sender<Result<T, WikiError>>,
        result: Result<WriteOutcome<T>, WikiError>,
    ) {
        match result {
            Ok(outcome) => {
                // 提交后先更新派生状态，再唤醒调用方；调用方取消也不会跳过这一步。
                self.apply_effect(&outcome.effect);
                if respond.is_closed() {
                    self.queue_metrics.cancelled.fetch_add(1, Ordering::Relaxed);
                }
                let _ = respond.send(Ok(outcome.receipt));
            }
            Err(error) => {
                if respond.is_closed() {
                    self.queue_metrics.cancelled.fetch_add(1, Ordering::Relaxed);
                }
                let _ = respond.send(Err(error));
            }
        }
    }

    fn complete_plain<T>(
        &self,
        respond: tokio::sync::oneshot::Sender<Result<T, WikiError>>,
        result: Result<T, WikiError>,
    ) {
        if respond.is_closed() {
            self.queue_metrics.cancelled.fetch_add(1, Ordering::Relaxed);
        }
        let _ = respond.send(result);
    }
}

pub(crate) fn run_writer(mut conn: Connection, mut rx: Receiver<QueuedWrite>, state: WriterState) {
    while let Some(queued) = rx.blocking_recv() {
        state.queue_metrics.depth.fetch_sub(1, Ordering::Relaxed);
        let wait_ns = u64::try_from(queued.enqueued_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
        state.queue_metrics.record_wait(wait_ns);
        state.queue_metrics.started.fetch_add(1, Ordering::Relaxed);
        let op = queued.op;
        match op {
            WriteOp::Insert(entry, wiki_hash, respond) => {
                let result = super::writer_insert(&mut conn, entry).map(|mut outcome| {
                    outcome.effect.wiki_hash = Some(wiki_hash);
                    outcome
                });
                state.complete(respond, result);
            }
            WriteOp::UpsertCurrent(entry, key, wiki_hash, respond) => {
                let result =
                    super::writer_upsert_current(&mut conn, entry, key).map(|mut outcome| {
                        if !outcome.receipt.replayed {
                            outcome.effect.wiki_hash = Some(wiki_hash);
                        }
                        outcome
                    });
                state.complete(respond, result);
            }
            WriteOp::Delete(entry_id, respond) => {
                let result = super::writer_delete(&mut conn, entry_id);
                state.complete(respond, result);
            }
            WriteOp::Archive(entry_id, reason, wiki_hash, respond) => {
                let result =
                    super::writer_archive(&mut conn, entry_id, reason).map(|mut outcome| {
                        outcome.effect.wiki_hash = Some(wiki_hash);
                        outcome
                    });
                state.complete(respond, result);
            }
            WriteOp::InsertBatch(entries, wiki_hash, respond) => {
                let result = super::writer_insert_batch(&mut conn, entries).map(|mut outcome| {
                    outcome.effect.wiki_hash = Some(wiki_hash);
                    outcome
                });
                state.complete(respond, result);
            }
            WriteOp::CreateAnchor { anchor, respond } => {
                state.complete_plain(respond, super::writer_create_anchor(&conn, anchor));
            }
            WriteOp::ResolveAnchor(anchor_id, respond) => {
                state.complete_plain(respond, super::writer_resolve_anchor(&conn, anchor_id));
            }
            WriteOp::MarkDangling(anchor_id, respond) => {
                state.complete_plain(respond, super::writer_mark_dangling(&conn, anchor_id));
            }
            WriteOp::InsertWithContradictionCheck {
                entry,
                target_ids,
                relations,
                wiki_hash,
                respond,
            } => {
                let result = super::writer_insert_with_contradiction_check(
                    &mut conn, entry, target_ids, relations,
                )
                .map(|mut outcome| {
                    outcome.effect.wiki_hash = Some(wiki_hash);
                    outcome
                });
                state.complete(respond, result);
            }
        }
    }
}
