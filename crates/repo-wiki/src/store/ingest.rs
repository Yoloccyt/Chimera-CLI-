//! Quest 原子沉淀：条目、FTS、锚点与业务回执在同一写事务内提交。

use std::collections::BTreeSet;

use chrono::Utc;
use nexus_contracts::Quest;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::contradiction::ContradictionDetector;
use crate::error::WikiError;
use crate::generator::WikiGenerator;
use crate::iscm::{IscmAnchor, Layer};
use crate::row::EntryRow;
use crate::types::WikiEntry;

use super::model::{WriteEffect, WriteOutcome};

const INGEST_ANCHOR_CRATE: &str = "chimera-cli";

/// Quest 原子沉淀回执；计数只包含本次真实新增或更新的条目与锚点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestSummary {
    /// 被沉淀的 Quest ID，同时也是 Quest 摘要条目的 `entry_id`。
    pub quest_id: String,
    /// 本次真实新增或更新的 Quest 摘要与 Completed Task 条目数。
    pub entries_written: usize,
    /// 本次真实新增或恢复的 Quest/Completed Task 锚点数。
    pub anchors_written: usize,
}

/// 在入队前校验领域边界，避免空 ID 或重复 Task ID 产生歧义条目与锚点。
pub(super) fn validate_quest(quest: &Quest) -> Result<(), WikiError> {
    if quest.quest_id.trim().is_empty() {
        return Err(WikiError::InvalidInput("quest id must not be empty".into()));
    }
    let mut task_ids = BTreeSet::new();
    for task in &quest.tasks {
        if task.task_id.trim().is_empty() {
            return Err(WikiError::InvalidInput("task id must not be empty".into()));
        }
        if !task_ids.insert(task.task_id.as_str()) {
            return Err(WikiError::InvalidInput(format!(
                "duplicate task id '{}' in quest '{}'",
                task.task_id, quest.quest_id
            )));
        }
    }
    Ok(())
}

/// 由最终生成的条目集合派生锚点，避免在 generator 与 ingest 两处重复过滤 Task 状态。
fn anchors_for_entries(quest_id: &str, entries: &[WikiEntry]) -> Vec<IscmAnchor> {
    entries
        .iter()
        .map(|entry| {
            let layer = if entry.entry_id == quest_id {
                Layer::L9_Quest
            } else {
                Layer::L7_Execution
            };
            IscmAnchor::new(layer, INGEST_ANCHOR_CRATE, entry.entry_id.clone())
        })
        .collect()
}

/// 旧 CLI 曾为所有 Task 创建裸 `task_id` 的 L7 锚点，无法可靠反查所属 Quest。
///
/// 这里只做兼容隔离：保留原审计行并标悬空，不把裸 ID 自动映射到任何新条目。
fn writer_isolate_legacy_task_anchors(conn: &Connection) -> Result<(), WikiError> {
    conn.execute(
        "UPDATE anchors
         SET is_dangling = 1, updated_at = ?1
         WHERE crate_name = ?2
           AND layer = ?3
           AND instr(entity_id, '::') = 0
           AND is_dangling = 0;",
        params![
            Utc::now().to_rfc3339(),
            INGEST_ANCHOR_CRATE,
            Layer::L7_Execution.as_str()
        ],
    )?;
    Ok(())
}

/// 写线程专用：一个 IngestQuest 命令对应一个 SQLite 事务。
pub(super) fn writer_ingest_quest(
    conn: &mut Connection,
    quest: &Quest,
    vector_dim: usize,
) -> Result<WriteOutcome<IngestSummary>, WikiError> {
    let entries = WikiGenerator::new()
        .with_vector_dim(vector_dim)
        .generate_from_quest(quest);
    for entry in &entries {
        super::validate_entry_for_write(entry, vector_dim)?;
    }
    let anchors = anchors_for_entries(&quest.quest_id, &entries);
    let wiki_hash =
        super::WikiStore::wiki_update_hash(entries.iter().map(|entry| entry.entry_id.as_str()));

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut entries_written = 0usize;
    let mut entries_created = 0usize;
    for entry in entries {
        let (created, changed) = writer_ingest_entry(&tx, entry, vector_dim)?;
        if changed {
            entries_written += 1;
            entries_created += usize::from(created);
        }
    }

    writer_isolate_legacy_task_anchors(&tx)?;
    let mut anchors_written = 0usize;
    for anchor in anchors {
        anchors_written += usize::from(writer_ingest_anchor(&tx, &anchor)?);
    }
    tx.commit()?;

    let entries_changed = entries_written != 0;
    Ok(WriteOutcome {
        receipt: IngestSummary {
            quest_id: quest.quest_id.clone(),
            entries_written,
            anchors_written,
        },
        effect: WriteEffect {
            epoch_delta: usize::from(entries_changed),
            count_delta: i64::try_from(entries_created).unwrap_or(i64::MAX),
            wiki_hash: entries_changed.then_some(wiki_hash),
        },
    })
}

/// 相同领域内容重复 ingest 时跳过写入，避免刷新时间戳、FTS 与派生状态。
///
/// 新增/更新条目时在同一个 IMMEDIATE 事务内查 Current 候选并执行矛盾检测，
/// 保持旧 CLI 的“新条目 → 旧条目 Historical → Contradicts 关系”语义。
fn writer_ingest_entry(
    tx: &Transaction,
    entry: WikiEntry,
    vector_dim: usize,
) -> Result<(bool, bool), WikiError> {
    let incoming = EntryRow::from_entry(&entry)?;
    let existing = tx
        .query_row(
            "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
             FROM entries WHERE entry_id = ?1;",
            [&entry.entry_id],
            EntryRow::from_row,
        )
        .optional()?;
    if let Some(existing) = existing {
        if existing.title == incoming.title
            && existing.content == incoming.content
            && existing.tags_json == incoming.tags_json
            && existing.embedding_blob == incoming.embedding_blob
            && existing.temporal_meta_json == incoming.temporal_meta_json
        {
            return Ok((false, false));
        }
    }

    let candidates = super::reads::read_current_entries(tx, vector_dim)?;
    let contradictions = ContradictionDetector::new().detect(&entry, &candidates);
    let target_ids: Vec<String> = contradictions
        .iter()
        .map(|relation| relation.target_id.clone())
        .collect();
    let created = super::writes::writer_insert_with_contradiction_check_in_tx(
        tx,
        entry,
        &target_ids,
        &contradictions,
    )?;
    Ok((created, true))
}

/// 无 schema 变更的幂等锚点写入；已悬空锚点在条目恢复时同步复活。
fn writer_ingest_anchor(conn: &Connection, anchor: &IscmAnchor) -> Result<bool, WikiError> {
    let existing: Option<(String, i64)> = conn
        .query_row(
            "SELECT anchor_id, is_dangling FROM anchors
             WHERE layer = ?1 AND crate_name = ?2 AND entity_id = ?3
             ORDER BY created_at ASC LIMIT 1;",
            params![anchor.layer.as_str(), anchor.crate_name, anchor.entity_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    match existing {
        None => {
            super::writes::writer_create_anchor(conn, anchor.clone())?;
            Ok(true)
        }
        Some((anchor_id, is_dangling)) if is_dangling != 0 => {
            conn.execute(
                "UPDATE anchors SET is_dangling = 0, updated_at = ?1 WHERE anchor_id = ?2;",
                params![anchor.updated_at.to_rfc3339(), anchor_id],
            )?;
            Ok(true)
        }
        Some(_) => Ok(false),
    }
}
