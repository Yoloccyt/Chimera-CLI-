//! 写线程内核 — `run_writer` 主循环 + writer_* 执行体 + 提交后效应应用
//!
//! 对应架构层:L5 Knowledge(L5 重构计划 Task 1;ADR-349 DEC-L5-09 决策 4)
//!
//! # 提交边界同一性(D-01 关闭点)
//!
//! 每个 writer_* 函数在 SQLite 事务**提交成功之后**、返回之前构造
//! `WriteOutcome { value, effect }`;`run_writer` 的 `deliver` 统一出口
//! **先应用 `WriteEffect`(epoch/计数/gauge/事件),再发送 oneshot 回执**。
//!
//! ```text
//! 写线程(单线程,禁止 .await):
//!   blocking_recv(op) → writer_*(事务 COMMIT) → 构造 effect
//!   → apply_effect(epoch→计数→gauge→事件) → oneshot.send(value)
//!                                              ^^^^^^^^^^
//!                       调用方取消只可能发生在 send 之后(或之前丢回执),
//!                       两种情形派生状态都已与提交一致
//! ```
//!
//! 调用方 future 在 `rx.await` 处被取消时,SQLite 提交与其派生状态
//! 已在写线程内同生共死——「结果未知」但「永不分叉」。
//!
//! # 有界队列(D-04)
//!
//! 接收端为 `tokio::sync::mpsc::Receiver`,`blocking_recv` 消费;
//! 发送侧(门面)以 `try_send` 入队,队列满显式拒绝(`WikiError::WriteQueueFull`),
//! 绝不无界堆积。

use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

use event_bus::EventBus;
use nexus_contracts::TemporalMeta;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use tokio::sync::mpsc;

use crate::error::WikiError;
use crate::metrics::WikiMetrics;
use crate::store::model::{WriteEffect, WriteOp, WriteOutcome};

mod core;
mod effect;
mod ops;
mod receipt;

use effect::deliver;
use ops::{
    writer_archive, writer_create_anchor, writer_delete, writer_ingest_quest, writer_insert,
    writer_insert_batch, writer_insert_with_contradiction_check, writer_mark_dangling,
    writer_resolve_anchor, writer_upsert_current,
};

/// 写线程持有的共享派生状态句柄 — 由 `WikiStore::open_with_config` 注入,
/// 与所有 clone 共享同一组 `Arc`,保证 gauge/epoch/计数跨 clone 一致
/// (与门面侧 `hnsw_*`/`metrics` 是同一份原子/指标实例)。
pub(crate) struct WriterContext {
    /// 条目数缓存(写线程返回的真实影响结果驱动,与 DB 一致)
    pub entry_count: Arc<AtomicUsize>,
    /// Prometheus 监控指标(Arc 与门面共享)
    pub metrics: Arc<WikiMetrics>,
    /// HNSW 惰性索引数据版本(W0-F3 epoch 失效信号)
    pub hnsw_epoch: Arc<AtomicUsize>,
    /// 事件总线插槽 — `with_event_bus` 在 open 后注入,写线程发布前即时读取
    pub bus: Arc<Mutex<Option<EventBus>>>,
}

/// 写入线程主循环 — 持有单一 `Connection` 串行执行写操作
///
/// 有界队列消费:`blocking_recv` 在 channel 关闭(所有发送端 drop)时
/// 返回 `None`,线程退出循环并随连接一并关闭。
pub(crate) fn run_writer(
    mut conn: Connection,
    mut rx: mpsc::Receiver<WriteOp>,
    ctx: WriterContext,
) {
    while let Some(op) = rx.blocking_recv() {
        match op {
            WriteOp::Insert {
                entry,
                wiki_hash,
                respond,
            } => {
                deliver(respond, writer_insert(&mut conn, entry, wiki_hash), &ctx);
            }
            WriteOp::UpsertCurrent {
                entry,
                key,
                wiki_hash,
                respond,
            } => {
                deliver(
                    respond,
                    writer_upsert_current(&mut conn, entry, key, wiki_hash),
                    &ctx,
                );
            }
            WriteOp::Delete { entry_id, respond } => {
                deliver(respond, writer_delete(&mut conn, entry_id), &ctx);
            }
            WriteOp::Archive {
                entry_id,
                reason,
                wiki_hash,
                respond,
            } => {
                deliver(
                    respond,
                    writer_archive(&mut conn, entry_id, reason, wiki_hash),
                    &ctx,
                );
            }
            WriteOp::InsertBatch {
                entries,
                wiki_hash,
                respond,
            } => {
                deliver(
                    respond,
                    writer_insert_batch(&mut conn, entries, wiki_hash),
                    &ctx,
                );
            }
            WriteOp::CreateAnchor { anchor, respond } => {
                deliver(
                    respond,
                    writer_create_anchor(&conn, anchor)
                        .map(|()| WriteOutcome::new((), WriteEffect::none())),
                    &ctx,
                );
            }
            WriteOp::ResolveAnchor { anchor_id, respond } => {
                deliver(
                    respond,
                    writer_resolve_anchor(&conn, anchor_id)
                        .map(|entry| WriteOutcome::new(entry, WriteEffect::none())),
                    &ctx,
                );
            }
            WriteOp::MarkDangling { anchor_id, respond } => {
                deliver(
                    respond,
                    writer_mark_dangling(&conn, anchor_id)
                        .map(|()| WriteOutcome::new((), WriteEffect::none())),
                    &ctx,
                );
            }
            // P3-W11.2: 带矛盾检测的插入 — 事务内原子执行
            WriteOp::InsertWithContradictionCheck {
                entry,
                target_ids,
                relations,
                wiki_hash,
                respond,
            } => {
                deliver(
                    respond,
                    writer_insert_with_contradiction_check(
                        &mut conn, entry, target_ids, relations, wiki_hash,
                    ),
                    &ctx,
                );
            }
            // Task 3 / §3.6: Quest 原子沉淀 — 条目 + FTS5 + 锚点单事务
            WriteOp::IngestQuest {
                quest_id,
                entries,
                anchors,
                wiki_hash,
                respond,
            } => {
                deliver(
                    respond,
                    writer_ingest_quest(&mut conn, quest_id, entries, anchors, wiki_hash),
                    &ctx,
                );
            }
        }
    }
}

/// 写锁内复验候选仍存在且为 Current;状态变化或损坏均使整批回滚。
pub(crate) fn verify_contradiction_targets(
    tx: &Transaction,
    target_ids: &[String],
) -> Result<(), WikiError> {
    for target_id in target_ids {
        let stored: Option<Option<String>> = tx
            .query_row(
                "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
                params![target_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?;
        let Some(stored) = stored else {
            return Err(WikiError::EntryNotFound(target_id.clone()));
        };
        if let Some(json) = stored {
            let meta: TemporalMeta =
                serde_json::from_str(&json).map_err(|error| WikiError::CorruptEntry {
                    entry_id: target_id.clone(),
                    reason: format!("temporal_meta JSON is invalid: {error}"),
                })?;
            if !meta.transition_type.is_current() {
                return Err(WikiError::TemporalStateRegression {
                    entry_id: target_id.clone(),
                });
            }
        }
    }
    Ok(())
}
