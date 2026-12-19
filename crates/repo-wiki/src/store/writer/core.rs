use nexus_contracts::TemporalMeta;
use rusqlite::{params, Connection, OptionalExtension};

use crate::error::WikiError;
use crate::row::EntryRow;
use crate::types::WikiEntry;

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

/// 在写入前检查时间状态单调性,检查与 UPSERT 共用同一事务
pub(super) fn ensure_no_temporal_regression(
    conn: &Connection,
    entry: &WikiEntry,
) -> Result<(), WikiError> {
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
