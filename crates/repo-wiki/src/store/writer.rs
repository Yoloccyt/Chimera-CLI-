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

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use event_bus::EventBus;
use nexus_contracts::knowledge::IdempotencyKey;
use nexus_contracts::{TemporalMeta, TransitionType};
use nexus_events::{EventMetadata, NexusEvent};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::error::WikiError;
use crate::iscm::IscmAnchor;
use crate::metrics::WikiMetrics;
use crate::relation::EntryRelation;
use crate::row::EntryRow;
use crate::store::ingest::IngestSummary;
use crate::store::model::{WriteEffect, WriteOp, WriteOutcome};
use crate::store::{validate_idempotency_key, ArchiveReason, WikiStore, WriteReceipt};
use crate::types::WikiEntry;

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

/// 提交后路径的统一出口 — 先应用派生效应,再发回执。
///
/// WHY 先应用后发送(D-01):调用方拿到回执(或中途取消)的那一刻,
/// SQLite 提交对应的 epoch/计数/gauge/事件必须已经落地;若先发回执
/// 后应用效应,「回执先到、效应后到」会打开一个更窄但真实的竞态窗口。
/// 效应应用全部是原子操作,不存在部分失败。
///
/// 发送失败(调用方 future 已 drop)= 取消窗口命中:效应已应用,
/// 仅回执丢失——计数 `write_receipt_dropped` 让该情形可观测。
fn deliver<T>(
    respond: oneshot::Sender<Result<T, WikiError>>,
    outcome: Result<WriteOutcome<T>, WikiError>,
    ctx: &WriterContext,
) {
    let result = match outcome {
        Ok(WriteOutcome { value, effect }) => {
            apply_effect(ctx, &effect);
            Ok(value)
        }
        Err(err) => Err(err),
    };
    if respond.send(result).is_err() {
        ctx.metrics
            .write_receipt_dropped
            .fetch_add(1, Ordering::Relaxed);
    }
}

/// 提交后统一应用 `WriteEffect` — D-01 取消窗口的关闭点。
///
/// 运行在写线程内(禁止 `.await`),全部原子操作;任一写入的效应与其
/// SQLite 提交之间存在 happens-before(同线程程序序),调用方 future
/// 被取消不会波及此处。
fn apply_effect(ctx: &WriterContext, effect: &WriteEffect) {
    if effect.count_delta > 0 {
        ctx.entry_count
            .fetch_add(effect.count_delta as usize, Ordering::Relaxed);
    } else if effect.count_delta < 0 {
        ctx.entry_count.fetch_sub(
            effect.count_delta.unsigned_abs() as usize,
            Ordering::Relaxed,
        );
    }
    if effect.count_delta != 0 {
        let count = ctx.entry_count.load(Ordering::Relaxed) as u32;
        ctx.metrics.set_entries(count);
    }
    if effect.epoch_delta > 0 {
        // WHY Release(D13):与读侧 hnsw_epoch.load(Acquire) 配对,使
        // 「读者看到 epoch 前进」与「该次写入已提交」之间建立 happens-before。
        // 两侧皆 Relaxed 时,内存模型允许读者读到陈旧 epoch 而误判索引新鲜
        // ⇒ 跳过重建 ⇒ dense 召回静默漏条目(store.rs:161 的「失效信号不可能
        // 丢失」即依赖此配对)。
        ctx.hnsw_epoch
            .fetch_add(effect.epoch_delta, Ordering::Release);
    }
    if effect.publish {
        publish_wiki_updated(ctx, &effect.wiki_hash, effect.event_delta);
    }
}

/// 发布 `WikiUpdated` — Wiki 内容发生写入后的留痕(B4′ 事件接线)。
///
/// 载荷语义:`wiki_hash` = 本次变更 entry_id 集合的指纹;`delta` = **真实新增**
/// 条目数,`0` 表示本次只更新既有条目(UPSERT 命中)。
/// `efficiency-monitor/src/auditor.rs` 存在 `count("WikiUpdated")` 计数点,
/// 但只有装配面为 WikiStore 注入 bus 时才会产生真实投递;未注入时本函数静默
/// 跳过,该计数只能观测已接线的写入面。delta 把"更新"算成"新增"会让沉淀率
/// 虚高,这是本函数唯一的硬语义。
///
/// 发布失败仅 warn —— 条目已落库,通知是旁路观测面,
/// 不得因广播通道满而把成功的写入报成失败(广播类事件的同款投递纪律)。
/// WHY 同步 + `publish_blocking`(§4.4 反模式 8):写线程是同步上下文。
fn publish_wiki_updated(ctx: &WriterContext, wiki_hash: &str, delta: u32) {
    let Ok(guard) = ctx.bus.lock() else {
        return;
    };
    let Some(bus) = guard.clone() else {
        return;
    };
    drop(guard);
    let event = NexusEvent::WikiUpdated {
        metadata: EventMetadata::new("repo-wiki"),
        wiki_hash: wiki_hash.to_string(),
        delta,
    };
    if let Err(e) = bus.publish_blocking(event) {
        tracing::warn!(error = %e, "发布 WikiUpdated 事件失败");
    }
}

/// 写入线程:执行 entries 表写入(INSERT OR IGNORE + UPDATE),返回是否真实新增。
///
/// entries 的 INSERT/UPDATE/DELETE 由数据库触发器在同一写事务内维护 FTS5;
/// 触发器失败会使整个写入事务回滚。
///
/// 实现采用 `INSERT OR IGNORE` + `UPDATE` 而非 `INSERT OR REPLACE`:
/// - 新条目:一次 INSERT 完成,避免 REPLACE 的"先删后插"带来的索引抖动;
/// - 已存在条目:INSERT 被忽略,再执行 UPDATE 覆盖字段,仍保持 UPSERT 语义。
///
/// 这显著降低高频唯一写入场景下的累积性能退化。
fn writer_insert_core(conn: &Connection, entry: WikiEntry) -> Result<bool, WikiError> {
    ensure_no_temporal_regression(conn, &entry)?;
    let EntryRow {
        entry_id,
        title,
        content,
        tags_json,
        embedding_blob,
        created_at: created_iso,
        updated_at: updated_iso,
        temporal_meta_json,
    } = EntryRow::try_from(entry)?;

    // 第一步:尝试插入;若 entry_id 已存在则静默忽略。
    conn.execute(
        "INSERT OR IGNORE INTO entries
            (entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
        params![
            &entry_id,
            &title,
            &content,
            &tags_json,
            &embedding_blob,
            &created_iso,
            &updated_iso,
            &temporal_meta_json,
        ],
    )?;
    let is_new = conn.changes() > 0;

    // 第二步:仅当为 UPSERT 时执行 UPDATE,覆盖除 entry_id/created_at 外的字段。
    if !is_new {
        conn.execute(
            "UPDATE entries
             SET title = ?2,
                 content = ?3,
                 tags = ?4,
                 embedding = ?5,
                 updated_at = ?6,
                 temporal_meta = ?7
             WHERE entry_id = ?1;",
            params![
                &entry_id,
                &title,
                &content,
                &tags_json,
                &embedding_blob,
                &updated_iso,
                &temporal_meta_json,
            ],
        )?;
    }

    Ok(is_new)
}

/// 幂等 Current UPSERT:请求摘要、条目与回执在同一 IMMEDIATE 事务内提交。
fn writer_upsert_current(
    conn: &mut Connection,
    entry: WikiEntry,
    idempotency_key: IdempotencyKey,
    wiki_hash: String,
) -> Result<WriteOutcome<WriteReceipt>, WikiError> {
    validate_idempotency_key(&idempotency_key)?;
    let request_digest = hex_digest(&serde_json::to_vec(&entry)?);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(mut receipt) = read_write_receipt(&tx, &idempotency_key)? {
        if receipt.entry_id != entry.entry_id {
            return Err(WikiError::IdempotencyConflict(format!(
                "key '{}' 已用于条目 '{}'",
                idempotency_key.as_str(),
                receipt.entry_id
            )));
        }
        if receipt_request_digest(&tx, &idempotency_key)? != request_digest {
            return Err(WikiError::IdempotencyConflict(format!(
                "key '{}' 的请求内容已变化",
                idempotency_key.as_str()
            )));
        }
        receipt.replayed = true;
        tx.commit()?;
        // 幂等重放:零副作用(不重复发布事件、不重复前移 epoch/计数)
        return Ok(WriteOutcome::new(receipt, WriteEffect::none()));
    }

    ensure_no_temporal_regression(&tx, &entry)?;
    let existing = tx
        .query_row(
            "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
             FROM entries WHERE entry_id = ?1;",
            [&entry.entry_id],
            EntryRow::from_row,
        )
        .optional()?;
    let created = existing.is_none();
    let changed = match existing {
        Some(row) => row.into_entry(None)? != entry,
        None => true,
    };
    if changed {
        writer_insert_core(&tx, entry.clone())?;
    }
    let receipt = WriteReceipt {
        entry_id: entry.entry_id,
        changed,
        created,
        replayed: false,
        reason: ArchiveReason::Upsert,
    };
    tx.execute(
        "INSERT INTO wiki_write_receipts
         (idempotency_key, entry_id, request_digest, created, changed, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            idempotency_key.as_str(),
            receipt.entry_id,
            request_digest,
            i64::from(receipt.created),
            i64::from(receipt.changed),
            serde_json::to_string(&receipt.reason)?,
        ],
    )?;
    tx.commit()?;
    // 先用 Copy 的局部标志构造 effect,再 move receipt(避免 use-after-move)
    let effect = WriteEffect {
        epoch_delta: usize::from(changed),
        count_delta: i64::from(created),
        wiki_hash,
        publish: true,
        event_delta: u32::from(created),
    };
    Ok(WriteOutcome::new(receipt, effect))
}

fn read_write_receipt(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<WriteReceipt>, WikiError> {
    conn.query_row(
        "SELECT entry_id, created, changed, reason FROM wiki_write_receipts
         WHERE idempotency_key = ?1;",
        [key.as_str()],
        |row| {
            Ok(WriteReceipt {
                entry_id: row.get(0)?,
                created: row.get::<_, i64>(1)? != 0,
                changed: row.get::<_, i64>(2)? != 0,
                replayed: false,
                reason: serde_json::from_str(&row.get::<_, String>(3)?).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
            })
        },
    )
    .optional()
    .map_err(WikiError::from)
}

fn receipt_request_digest(conn: &Connection, key: &IdempotencyKey) -> Result<String, WikiError> {
    conn.query_row(
        "SELECT request_digest FROM wiki_write_receipts WHERE idempotency_key = ?1;",
        [key.as_str()],
        |row| row.get(0),
    )
    .map_err(WikiError::from)
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 写入线程:在单事务中执行 entries 与 FTS5 写入
///
/// 返回 `true` 表示真实新增条目,`false` 表示仅为 UPSERT 替换。
fn writer_insert(
    conn: &mut Connection,
    entry: WikiEntry,
    wiki_hash: String,
) -> Result<WriteOutcome<bool>, WikiError> {
    let tx = conn.transaction()?;
    let is_new = writer_insert_core(&tx, entry)?;
    tx.commit()?;
    Ok(WriteOutcome::new(
        is_new,
        WriteEffect {
            epoch_delta: 1,
            count_delta: i64::from(is_new),
            wiki_hash,
            publish: true,
            event_delta: u32::from(is_new),
        },
    ))
}

/// 在写入前检查时间状态单调性,检查与 UPSERT 共用同一事务
fn ensure_no_temporal_regression(conn: &Connection, entry: &WikiEntry) -> Result<(), WikiError> {
    let stored_meta: Option<String> = conn
        .query_row(
            "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
            params![entry.entry_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let Some(stored_meta) = stored_meta else {
        return Ok(());
    };
    let meta: TemporalMeta =
        serde_json::from_str(&stored_meta).map_err(|error| WikiError::CorruptEntry {
            entry_id: entry.entry_id.clone(),
            reason: format!("temporal_meta JSON is invalid: {error}"),
        })?;
    if meta.transition_type.is_archived() && !entry.is_archived() {
        return Err(WikiError::TemporalStateRegression {
            entry_id: entry.entry_id.clone(),
        });
    }
    Ok(())
}

/// 写入线程:带矛盾检测的插入(P3-W11.2)— 事务内原子执行
///
/// 操作序列(单事务,保证原子性):
/// 1. 写入新条目(entry,保持 Current,复用 `writer_insert_core`)
/// 2. 标记旧条目(target_ids)为 Historical(更新 temporal_meta,INV-8 单调性)
/// 3. 写入矛盾关系(relations)到 `entry_relations` 表
///
/// entries 写入及随后对旧条目的 UPDATE 均由 AFTER INSERT/UPDATE 触发器
/// 在本事务内同步 FTS5;任一步失败都会回滚主表与索引。
///
/// WHY 事务:避免 TOCTOU + 保证原子性(部分失败回滚,谱系完整性)
///
/// # INV-8 归档单调性
///
/// 标记 Historical 是单向降级(Current → Historical),不可逆向。
/// `mark_entry_historical` 对已是 Historical 的条目为 no-op,保证幂等。
///
/// 返回 `true` 表示新条目真实新增(UPSERT 已存在条目时返回 false)
fn writer_insert_with_contradiction_check(
    conn: &mut Connection,
    entry: WikiEntry,
    target_ids: Vec<String>,
    relations: Vec<EntryRelation>,
    wiki_hash: String,
) -> Result<WriteOutcome<bool>, WikiError> {
    // 先取得 SQLite 写锁,再复验读池快照中的目标,消除候选检测到提交之间的 TOCTOU。
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    verify_contradiction_targets(&tx, &target_ids)?;

    // 1. 写入新条目(保持 Current,复用 writer_insert_core)
    //
    // WHY 先写新条目(P3-W11.2.4 修复):
    // entry_relations 表有 FOREIGN KEY 约束引用 entries(entry_id),
    // 矛盾关系的 source_id(新条目)必须先存在于 entries 表才能写入关系记录。
    // 原顺序(先标记 Historical → 写关系 → 写新条目)导致 source_id 尚未存在,
    // 触发 "FOREIGN KEY constraint failed"(SQLite extended_code 787)。
    // 调整为:先写新条目 → 标记旧条目 Historical → 写矛盾关系,确保 FK 完整性。
    // Transaction: Deref<Target=Connection>,&tx 自动解引用为 &Connection
    let is_new = writer_insert_core(&tx, entry)?;

    // 2. 标记旧条目为 Historical(P3-W11.2 INV-8 单调性)
    for target_id in &target_ids {
        mark_entry_historical(&tx, target_id)?;
    }

    // 3. 写入矛盾关系到 entry_relations 表(INSERT OR REPLACE 保证幂等)
    //
    // WHY 此时写入:新条目(步骤 1)与旧条目(步骤 2 标记 Historical 但仍存在于 entries 表)
    // 均已存在,FOREIGN KEY 约束(source_id/target_id → entries.entry_id)可满足。
    for rel in &relations {
        tx.execute(
            "INSERT OR REPLACE INTO entry_relations
                (relation_id, source_id, target_id, kind, evidence, confidence, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
            params![
                &rel.relation_id,
                &rel.source_id,
                &rel.target_id,
                rel.kind.as_str(),
                &rel.evidence,
                rel.confidence,
                rel.created_at.to_rfc3339(),
            ],
        )?;
    }

    tx.commit()?;
    Ok(WriteOutcome::new(
        is_new,
        WriteEffect {
            epoch_delta: 1,
            count_delta: i64::from(is_new),
            wiki_hash,
            publish: true,
            event_delta: u32::from(is_new),
        },
    ))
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

/// 在事务内标记条目为 Historical(P3-W11.2 INV-8 单调性)
///
/// 逻辑(与 `WikiEntry::mark_historical` 一致,作用于数据库行):
/// - 现有 temporal_meta 存在 → 保留 `valid_from`/`confidence`,仅改 `transition_type = Historical`
/// - 现有 temporal_meta 为 None → 创建新的 Historical meta(`valid_from=now`, `confidence=0.5`)
///
/// WHY confidence=0.5:被矛盾的旧条目置信度降低,但保留谱系(不删除,INV-8)
///
/// # 幂等性
///
/// 对已是 Historical 的条目为 no-op(`transition_type` 不变),保证幂等。
///
/// # 参数
///
/// - `tx`:事务引用(确保在事务内执行,避免部分更新)
/// - `entry_id`:待标记的条目 ID
fn mark_entry_historical(tx: &Transaction, entry_id: &str) -> Result<(), WikiError> {
    // 读取现有 temporal_meta(Option<String>,NULL → None)
    //
    // WHY 用 Option<String> 而非 String 读取(P3-W11.2.4 修复):
    // `row.get::<_, String>(0)` 对 NULL 值返回 `Err(InvalidColumnType)`,
    // 而 `.optional()` 只处理 `QueryReturnedNoRows`,不处理 `InvalidColumnType`,
    // 导致老条目(temporal_meta=NULL)的矛盾检测写入失败。
    // 用 `Option<String>` 让 NULL 返回 `Ok(None)`,`.flatten()` 展平 `Option<Option<String>>`。
    let current_meta_json: Option<String> = tx
        .query_row(
            "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
            params![entry_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();

    // 构造 Historical 状态的 temporal_meta
    let now_ts = Utc::now().timestamp();
    let new_meta = match current_meta_json {
        Some(json) => {
            let mut meta: TemporalMeta =
                serde_json::from_str(&json).map_err(|error| WikiError::CorruptEntry {
                    entry_id: entry_id.to_string(),
                    reason: format!("temporal_meta JSON is invalid: {error}"),
                })?;
            // INV-8 单调性:已是 Historical 则 no-op;否则改 transition_type
            if meta.transition_type != TransitionType::Historical {
                meta.transition_type = TransitionType::Historical;
            }
            meta
        }
        None => {
            // 老条目无 temporal_meta,创建 Historical meta
            // WHY confidence=0.5:被矛盾的旧条目置信度降低(从默认 1.0 降级)
            TemporalMeta {
                valid_from: now_ts,
                valid_until: Some(now_ts),
                transition_type: TransitionType::Historical,
                confidence: 0.5,
            }
        }
    };
    let new_meta_json = serde_json::to_string(&new_meta)?;

    let updated = tx.execute(
        "UPDATE entries SET temporal_meta = ?2 WHERE entry_id = ?1;",
        params![entry_id, &new_meta_json],
    )?;
    if updated == 0 {
        return Err(WikiError::EntryNotFound(entry_id.to_string()));
    }
    Ok(())
}

/// 写入线程:显式归档并返回是否实际改变状态。
fn writer_archive(
    conn: &mut Connection,
    entry_id: String,
    reason: ArchiveReason,
    wiki_hash: String,
) -> Result<WriteOutcome<WriteReceipt>, WikiError> {
    let tx = conn.transaction()?;
    let stored_meta: Option<Option<String>> = tx
        .query_row(
            "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
            params![entry_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?;
    let Some(stored_meta) = stored_meta else {
        return Err(WikiError::EntryNotFound(entry_id));
    };
    let changed = match stored_meta {
        Some(json) => {
            let meta: TemporalMeta =
                serde_json::from_str(&json).map_err(|error| WikiError::CorruptEntry {
                    entry_id: entry_id.clone(),
                    reason: format!("temporal_meta JSON is invalid: {error}"),
                })?;
            meta.transition_type != TransitionType::Historical
        }
        None => true,
    };
    if changed {
        mark_entry_historical(&tx, &entry_id)?;
        tx.execute(
            "UPDATE entries SET updated_at = ?1 WHERE entry_id = ?2;",
            params![Utc::now().to_rfc3339(), entry_id],
        )?;
    }
    tx.commit()?;
    tracing::info!(entry_id, reason = ?reason, changed, "wiki entry archive completed");
    Ok(WriteOutcome::new(
        WriteReceipt {
            entry_id,
            changed,
            created: false,
            replayed: false,
            reason,
        },
        WriteEffect {
            epoch_delta: usize::from(changed),
            count_delta: 0,
            wiki_hash,
            publish: true,
            event_delta: 0,
        },
    ))
}

/// 写入线程:执行 delete 并联动标记悬空锚点
///
/// entries 的 DELETE 触发器在同一事务内清除 FTS5 索引,随后再联动标记悬空锚点。
///
/// 返回 `true` 表示真实删除条目,`false` 表示条目不存在(幂等删除)。
fn writer_delete(conn: &mut Connection, entry_id: String) -> Result<WriteOutcome<bool>, WikiError> {
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM entries WHERE entry_id = ?1;",
        params![&entry_id],
    )?;
    let deleted = tx.changes() > 0;

    let now_iso = Utc::now().to_rfc3339();
    tx.execute(
        "UPDATE anchors SET is_dangling = 1, updated_at = ?1 WHERE entity_id = ?2;",
        params![now_iso, entry_id],
    )?;

    tx.commit()?;
    // WHY 删除也发布 WikiUpdated(ADR-359 D-12):条目消失是知识库内容变更,
    // 订阅方(如 auditor 的经验沉淀率)需要看到它。此前 publish=false ⇒
    // 删除不上报,条目静默消失无任何通知。
    // WHY epoch 仅在真实删除时前移:幂等删除(条目不存在)不改变任何数据,
    // 若仍前移 epoch,会让 dense 索引白白失效并触发一次全量重建。
    // WHY wiki_hash 非空:publish=true 时事件载荷要求指纹;此处用被删条目的
    // entry_id 指纹(与其它写路径同口径),使事件与「本次变更了哪些条目」一致。
    let wiki_hash = WikiStore::wiki_update_hash(std::iter::once(entry_id.as_str()));
    Ok(WriteOutcome::new(
        deleted,
        WriteEffect {
            epoch_delta: usize::from(deleted),
            count_delta: -i64::from(deleted),
            wiki_hash,
            publish: true,
            event_delta: 0,
        },
    ))
}

/// 写入线程:批量 insert
///
/// 在单一 SQLite 事务中执行所有条目写入,只提交一次,降低事务开销。
/// 返回本次真实新增的条目数(UPSERT 已存在的条目不计入)。
///
/// 所有 entries 写入通过数据库触发器在本事务内同步 FTS5,无需按新增或
/// UPSERT 选择不同的应用层索引策略。
fn writer_insert_batch(
    conn: &mut Connection,
    entries: Vec<WikiEntry>,
    wiki_hash: String,
) -> Result<WriteOutcome<usize>, WikiError> {
    let tx = conn.transaction()?;
    let mut newly_inserted: usize = 0;
    for entry in entries {
        let is_new = writer_insert_core(&tx, entry)?;
        if is_new {
            newly_inserted += 1;
        }
    }
    tx.commit()?;
    Ok(WriteOutcome::new(
        newly_inserted,
        WriteEffect {
            epoch_delta: 1,
            count_delta: newly_inserted as i64,
            wiki_hash,
            publish: true,
            event_delta: newly_inserted as u32,
        },
    ))
}

/// 写入线程:Quest 原子沉淀(Task 3 / §3.6)— 条目 + FTS5 + 锚点单事务
///
/// 操作序列(单一 IMMEDIATE 事务,任一步失败整体回滚):
/// 1. 逐条 UPSERT ingest 条目(摘要 + Completed Task;触发器同步 FTS5)
/// 2. 逐个创建锚点 — **写锁内复验** entity 是否已有锚点行:门面预检到本事务
///    提交之间可能有并发 ingest 抢先创建同名锚点,复验消除该 TOCTOU
///    (anchors 表 entity_id 只有非唯一索引,幂等必须由应用层保证)
///
/// WHY 先条目后锚点:`resolve_anchor` 按 entity_id 精确解析 entries 行,
/// 锚点先于条目提交会留下「锚点存在但解析必悬空」的中间态(虽然同事务内
/// 不可见,但顺序表达依赖方向更利于阅读与后续维护)。
///
/// 锚点对齐(§3.6):Quest 锚点 `entity_id = quest_id` → 摘要条目
/// (`entry_id = quest_id`);Task 锚点 `entity_id = {quest_id}::{task_id}`
/// → 任务条目。本函数不重建锚点载荷,只信任门面构造好的对齐关系。
///
/// 返回 `IngestSummary`:本次**真实写入**的条目数(UPSERT 命中不计)与
/// 锚点数(复验已存在跳过不计)——重复 ingest 同 Quest 返回全零计数。
fn writer_ingest_quest(
    conn: &mut Connection,
    quest_id: String,
    entries: Vec<WikiEntry>,
    anchors: Vec<IscmAnchor>,
    wiki_hash: String,
) -> Result<WriteOutcome<IngestSummary>, WikiError> {
    // WHY Immediate:条目写入与锚点存在性复验必须持锁串行,否则两个并发
    // ingest 可互相穿透预检,各建一条同 entity 锚点(幂等破窗)。
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let mut entries_written = 0usize;
    for entry in entries {
        if writer_insert_core(&tx, entry)? {
            entries_written += 1;
        }
    }

    let mut anchors_written = 0usize;
    for anchor in anchors {
        // 写锁内复验:entity 已有锚点行则跳过(幂等,不报错)
        let existing: i64 = tx.query_row(
            "SELECT COUNT(*) FROM anchors WHERE entity_id = ?1;",
            params![&anchor.entity_id],
            |row| row.get(0),
        )?;
        if existing > 0 {
            continue;
        }
        tx.execute(
            "INSERT INTO anchors
                (anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
            params![
                anchor.anchor_id.to_string(),
                anchor.layer.as_str(),
                anchor.crate_name,
                anchor.entity_id,
                anchor.created_at.to_rfc3339(),
                anchor.updated_at.to_rfc3339(),
                anchor.is_dangling as i64,
            ],
        )?;
        anchors_written += 1;
    }

    tx.commit()?;
    Ok(WriteOutcome::new(
        IngestSummary {
            quest_id,
            entries_written,
            anchors_written,
        },
        WriteEffect {
            epoch_delta: 1,
            count_delta: entries_written as i64,
            wiki_hash,
            publish: true,
            event_delta: entries_written as u32,
        },
    ))
}

/// 写入线程:创建锚点
fn writer_create_anchor(conn: &Connection, anchor: IscmAnchor) -> Result<(), WikiError> {
    conn.execute(
        "INSERT INTO anchors
            (anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
        params![
            anchor.anchor_id.to_string(),
            anchor.layer.as_str(),
            anchor.crate_name,
            anchor.entity_id,
            anchor.created_at.to_rfc3339(),
            anchor.updated_at.to_rfc3339(),
            anchor.is_dangling as i64,
        ],
    )?;
    Ok(())
}

/// 写入线程:解析锚点,必要时懒标记悬空
fn writer_resolve_anchor(conn: &Connection, anchor_id: Uuid) -> Result<WikiEntry, WikiError> {
    let anchor_row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT entity_id, layer, is_dangling FROM anchors WHERE anchor_id = ?1;",
            params![anchor_id.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;

    let (entity_id, _layer_str, is_dangling) =
        anchor_row.ok_or_else(|| WikiError::EntryNotFound(format!("anchor {anchor_id}")))?;

    if is_dangling != 0 {
        return Err(WikiError::AnchorDangling(format!(
            "anchor {anchor_id} marked dangling"
        )));
    }

    let entry_result = conn
        .query_row(
            "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
             FROM entries WHERE entry_id = ?1;",
            params![entity_id],
            EntryRow::from_row,
        )
        .optional()?;
    let entry_result = entry_result.map(|row| row.into_entry(None)).transpose()?;

    match entry_result {
        Some(entry) => Ok(entry),
        None => {
            let now_iso = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE anchors SET is_dangling = 1, updated_at = ?1
                 WHERE anchor_id = ?2;",
                params![now_iso, anchor_id.to_string()],
            )?;
            Err(WikiError::AnchorDangling(format!(
                "anchor {anchor_id} entity {entity_id} missing"
            )))
        }
    }
}

/// 写入线程:标记锚点悬空
fn writer_mark_dangling(conn: &Connection, anchor_id: Uuid) -> Result<(), WikiError> {
    let now_iso = Utc::now().to_rfc3339();
    let affected = conn.execute(
        "UPDATE anchors SET is_dangling = 1, updated_at = ?1 WHERE anchor_id = ?2;",
        params![now_iso, anchor_id.to_string()],
    )?;
    if affected == 0 {
        return Err(WikiError::EntryNotFound(format!("anchor {anchor_id}")));
    }
    Ok(())
}
