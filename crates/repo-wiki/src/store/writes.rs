//! 写路径：公开写 API 与写线程内的 SQLite 事务实现。

use chrono::Utc;
use nexus_contracts::{
    knowledge::{IdempotencyKey, WikiEntryId},
    Quest, TemporalMeta, TransitionType,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::model::{WriteEffect, WriteOp, WriteOutcome};
use super::writer::enqueue_write;
use super::{validate_entry_for_write, validate_idempotency_key, WikiStore};
use crate::contradiction::ContradictionDetector;
use crate::error::WikiError;
use crate::iscm::{IscmAnchor, Layer};
use crate::relation::EntryRelation;
use crate::row::EntryRow;
use crate::types::WikiEntry;

impl WikiStore {
    /// 异步插入或更新 Wiki 条目(UPSERT 语义)。
    pub async fn insert(&self, entry: WikiEntry) -> Result<(), WikiError> {
        self.insert_inner(entry).await.map(|_| ())
    }

    async fn insert_inner(&self, entry: WikiEntry) -> Result<bool, WikiError> {
        validate_entry_for_write(&entry, self.config.vector_dim)?;
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::Insert(entry, wiki_hash, tx),
        )
        .await?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 只接受 Current 条目的幂等 UPSERT；归档态及其复活意图显式拒绝。
    pub async fn upsert_current(
        &self,
        entry: WikiEntry,
        idempotency_key: IdempotencyKey,
    ) -> Result<super::model::WriteReceipt, WikiError> {
        if !entry.is_current() {
            return Err(WikiError::TemporalStateRegression {
                entry_id: entry.entry_id,
            });
        }
        validate_entry_for_write(&entry, self.config.vector_dim)?;
        validate_idempotency_key(&idempotency_key)?;
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::UpsertCurrent(entry, idempotency_key, wiki_hash, tx),
        )
        .await?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 异步批量插入或更新 Wiki 条目(UPSERT 语义)。
    pub async fn insert_batch(&self, entries: Vec<WikiEntry>) -> Result<(), WikiError> {
        if entries.is_empty() {
            return Ok(());
        }
        for entry in &entries {
            super::validate_embedding(entry, self.config.vector_dim)?;
        }
        let scan_policy = super::wiki_scan_policy();
        if let Some(bad) = entries.iter().find(|e| {
            nexus_contracts::sensitive::scan(&format!("{}\n{}", e.title, e.content), &scan_policy)
                .is_blocked()
        }) {
            return Err(WikiError::SensitiveContent(bad.entry_id.clone()));
        }
        let wiki_hash = Self::wiki_update_hash(entries.iter().map(|e| e.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::InsertBatch(entries, wiki_hash, tx),
        )
        .await?;
        rx.await
            .map_err(|_| WikiError::WriteChannelClosed)?
            .map(|_| ())
    }

    /// 原子沉淀一个 Quest：摘要、Completed Task 条目、FTS、矛盾关系、锚点与回执同事务提交。
    pub async fn ingest_quest(
        &self,
        quest: &Quest,
    ) -> Result<super::ingest::IngestSummary, WikiError> {
        super::ingest::validate_quest(quest)?;
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::IngestQuest {
                quest: quest.clone(),
                respond: tx,
            },
        )
        .await?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 带矛盾检测的插入；候选读取与事务内复验共同保留 Task 3 的原子语义。
    pub async fn insert_with_contradiction_check(
        &self,
        entry: WikiEntry,
    ) -> Result<crate::contradiction::ContradictionResult, WikiError> {
        super::validate_embedding(&entry, self.config.vector_dim)?;
        let scan_policy = super::wiki_scan_policy();
        if nexus_contracts::sensitive::scan(
            &format!("{}\n{}", entry.title, entry.content),
            &scan_policy,
        )
        .is_blocked()
        {
            return Err(WikiError::SensitiveContent(entry.entry_id.clone()));
        }

        let candidates = self.find_contradiction_candidates().await?;
        let detector = ContradictionDetector::new();
        let contradictions = detector.detect(&entry, &candidates);
        let target_ids: Vec<String> = contradictions.iter().map(|r| r.target_id.clone()).collect();
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::InsertWithContradictionCheck {
                entry,
                target_ids,
                relations: contradictions.clone(),
                wiki_hash,
                respond: tx,
            },
        )
        .await?;
        let is_new = rx.await.map_err(|_| WikiError::WriteChannelClosed)??;
        Ok(crate::contradiction::ContradictionResult {
            inserted: is_new,
            contradictions,
        })
    }

    /// 异步删除条目并联动标记悬空锚点。
    pub async fn delete(&self, entry_id: String) -> Result<(), WikiError> {
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::Delete(entry_id, tx),
        )
        .await?;
        rx.await
            .map_err(|_| WikiError::WriteChannelClosed)?
            .map(|_| ())
    }

    /// 显式归档条目，保留物理行并将 Current/Transition 转为 Historical。
    pub async fn archive(
        &self,
        entry_id: WikiEntryId,
        reason: super::ArchiveReason,
    ) -> Result<super::WriteReceipt, WikiError> {
        let entry_id = entry_id.to_string();
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::Archive(entry_id, reason.clone(), wiki_hash, tx),
        )
        .await?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 异步创建跨层共享锚点。
    pub async fn create_anchor(
        &self,
        layer: Layer,
        crate_name: String,
        entity_id: String,
    ) -> Result<IscmAnchor, WikiError> {
        let anchor = IscmAnchor::new(layer, crate_name, entity_id);
        let anchor_for_writer = anchor.clone();
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::CreateAnchor {
                anchor: anchor_for_writer,
                respond: tx,
            },
        )
        .await?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)??;
        Ok(anchor)
    }

    /// 异步解析锚点，返回其指向的 Wiki 条目。
    pub async fn resolve_anchor(&self, anchor_id: Uuid) -> Result<WikiEntry, WikiError> {
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::ResolveAnchor(anchor_id, tx),
        )
        .await?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 异步标记锚点为悬空。
    pub async fn mark_dangling(&self, anchor_id: Uuid) -> Result<(), WikiError> {
        let (tx, rx) = oneshot::channel();
        enqueue_write(
            &self.write_tx,
            &self.writer_state.queue_metrics,
            WriteOp::MarkDangling(anchor_id, tx),
        )
        .await?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }
}

use tokio::sync::oneshot;

/// 写入线程：执行 entries 表写入(INSERT OR IGNORE + UPDATE)，返回是否真实新增。
pub(super) fn writer_insert_core(conn: &Connection, entry: WikiEntry) -> Result<bool, WikiError> {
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

/// 幂等 Current UPSERT：请求摘要、条目与回执在同一 IMMEDIATE 事务内提交。
pub(super) fn writer_upsert_current(
    conn: &mut Connection,
    entry: WikiEntry,
    idempotency_key: IdempotencyKey,
) -> Result<WriteOutcome<super::WriteReceipt>, WikiError> {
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
        return Ok(WriteOutcome {
            receipt,
            effect: WriteEffect {
                epoch_delta: 0,
                count_delta: 0,
                wiki_hash: None,
            },
        });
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
    let receipt = super::WriteReceipt {
        entry_id: entry.entry_id,
        changed,
        created,
        replayed: false,
        reason: super::ArchiveReason::Upsert,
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
    Ok(WriteOutcome {
        effect: WriteEffect {
            epoch_delta: usize::from(changed),
            count_delta: i64::from(created),
            wiki_hash: None,
        },
        receipt,
    })
}

fn read_write_receipt(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<super::WriteReceipt>, WikiError> {
    conn.query_row(
        "SELECT entry_id, created, changed, reason FROM wiki_write_receipts
         WHERE idempotency_key = ?1;",
        [key.as_str()],
        |row| {
            Ok(super::WriteReceipt {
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

/// 写入线程：在单事务中执行 entries 与 FTS5 写入。
pub(super) fn writer_insert(
    conn: &mut Connection,
    entry: WikiEntry,
) -> Result<WriteOutcome<bool>, WikiError> {
    let tx = conn.transaction()?;
    let is_new = writer_insert_core(&tx, entry)?;
    tx.commit()?;
    Ok(WriteOutcome {
        receipt: is_new,
        effect: WriteEffect {
            epoch_delta: 1,
            count_delta: i64::from(is_new),
            wiki_hash: None,
        },
    })
}

/// 在写入前检查时间状态单调性，检查与 UPSERT 共用同一事务。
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

/// 写入线程：带矛盾检测的插入，事务内原子执行。
pub(super) fn writer_insert_with_contradiction_check(
    conn: &mut Connection,
    entry: WikiEntry,
    target_ids: Vec<String>,
    relations: Vec<EntryRelation>,
) -> Result<WriteOutcome<bool>, WikiError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let is_new = writer_insert_with_contradiction_check_in_tx(&tx, entry, &target_ids, &relations)?;
    tx.commit()?;
    Ok(WriteOutcome {
        receipt: is_new,
        effect: WriteEffect {
            epoch_delta: 1,
            count_delta: i64::from(is_new),
            wiki_hash: None,
        },
    })
}

/// 矛盾写入的事务内 helper：旧 API 与 Quest ingest 共用。
pub(super) fn writer_insert_with_contradiction_check_in_tx(
    tx: &Transaction,
    entry: WikiEntry,
    target_ids: &[String],
    relations: &[EntryRelation],
) -> Result<bool, WikiError> {
    verify_contradiction_targets(tx, target_ids)?;
    let is_new = writer_insert_core(tx, entry)?;
    for target_id in target_ids {
        mark_entry_historical(tx, target_id)?;
    }
    for rel in relations {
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
    Ok(is_new)
}

/// 写锁内复验候选仍存在且为 Current；状态变化或损坏均使整批回滚。
pub(super) fn verify_contradiction_targets(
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

/// 在事务内标记条目为 Historical，保持 INV-8 单向降级与幂等性。
fn mark_entry_historical(tx: &Transaction, entry_id: &str) -> Result<(), WikiError> {
    let current_meta_json: Option<String> = tx
        .query_row(
            "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
            params![entry_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let now_ts = Utc::now().timestamp();
    let new_meta = match current_meta_json {
        Some(json) => {
            let mut meta: TemporalMeta =
                serde_json::from_str(&json).map_err(|error| WikiError::CorruptEntry {
                    entry_id: entry_id.to_string(),
                    reason: format!("temporal_meta JSON is invalid: {error}"),
                })?;
            if meta.transition_type != TransitionType::Historical {
                meta.transition_type = TransitionType::Historical;
            }
            meta
        }
        None => TemporalMeta {
            valid_from: now_ts,
            valid_until: Some(now_ts),
            transition_type: TransitionType::Historical,
            confidence: 0.5,
        },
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

/// 写入线程：显式归档并返回是否实际改变状态。
pub(super) fn writer_archive(
    conn: &mut Connection,
    entry_id: String,
    reason: super::ArchiveReason,
) -> Result<WriteOutcome<super::WriteReceipt>, WikiError> {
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
    Ok(WriteOutcome {
        effect: WriteEffect {
            epoch_delta: usize::from(changed),
            count_delta: 0,
            wiki_hash: None,
        },
        receipt: super::WriteReceipt {
            entry_id,
            changed,
            created: false,
            replayed: false,
            reason,
        },
    })
}

/// 写入线程：执行 delete 并联动标记悬空锚点。
pub(super) fn writer_delete(
    conn: &mut Connection,
    entry_id: String,
) -> Result<WriteOutcome<bool>, WikiError> {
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
    Ok(WriteOutcome {
        receipt: deleted,
        effect: WriteEffect {
            epoch_delta: 1,
            count_delta: -i64::from(deleted),
            wiki_hash: None,
        },
    })
}

/// 写入线程：批量 insert，在单一 SQLite 事务中提交。
pub(super) fn writer_insert_batch(
    conn: &mut Connection,
    entries: Vec<WikiEntry>,
) -> Result<WriteOutcome<usize>, WikiError> {
    let tx = conn.transaction()?;
    let mut newly_inserted: usize = 0;
    for entry in entries {
        if writer_insert_core(&tx, entry)? {
            newly_inserted += 1;
        }
    }
    tx.commit()?;
    Ok(WriteOutcome {
        receipt: newly_inserted,
        effect: WriteEffect {
            epoch_delta: 1,
            count_delta: i64::try_from(newly_inserted).unwrap_or(i64::MAX),
            wiki_hash: None,
        },
    })
}

/// 写入线程：创建锚点。
pub(super) fn writer_create_anchor(conn: &Connection, anchor: IscmAnchor) -> Result<(), WikiError> {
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

/// 写入线程：解析锚点，必要时懒标记悬空。
pub(super) fn writer_resolve_anchor(
    conn: &Connection,
    anchor_id: Uuid,
) -> Result<WikiEntry, WikiError> {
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

/// 写入线程：标记锚点悬空。
pub(super) fn writer_mark_dangling(conn: &Connection, anchor_id: Uuid) -> Result<(), WikiError> {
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
