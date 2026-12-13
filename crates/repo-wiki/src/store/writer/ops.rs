use chrono::Utc;
use nexus_contracts::knowledge::IdempotencyKey;
use nexus_contracts::{TemporalMeta, TransitionType};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use uuid::Uuid;

use crate::error::WikiError;
use crate::iscm::IscmAnchor;
use crate::relation::EntryRelation;
use crate::row::EntryRow;
use crate::store::ingest::IngestSummary;
use crate::store::model::{WriteEffect, WriteOutcome};
use crate::store::{validate_idempotency_key, ArchiveReason, WikiStore, WriteReceipt};
use crate::types::WikiEntry;

use super::core::{ensure_no_temporal_regression, writer_insert_core};
use super::receipt::{hex_digest, read_write_receipt, receipt_request_digest};
use super::verify_contradiction_targets;

/// 幂等 Current UPSERT:请求摘要、条目与回执在同一 IMMEDIATE 事务内提交。
pub(super) fn writer_upsert_current(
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

/// 写入线程:在单事务中执行 entries 与 FTS5 写入
///
/// 返回 `true` 表示真实新增条目,`false` 表示仅为 UPSERT 替换。
pub(super) fn writer_insert(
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
pub(super) fn writer_insert_with_contradiction_check(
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
pub(super) fn writer_archive(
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
pub(super) fn writer_insert_batch(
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
pub(super) fn writer_ingest_quest(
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

/// 写入线程:解析锚点,必要时懒标记悬空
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

/// 写入线程:标记锚点悬空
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
