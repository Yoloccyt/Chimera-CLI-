use std::borrow::Borrow;
use std::sync::Arc;

use nexus_contracts::knowledge::WikiEntryId;
use rusqlite::{params, OptionalExtension};

use crate::error::WikiError;
use crate::row::{collect_entries, EntryRow};
use crate::store::{observe_corrupt_read, WikiStore, MAX_SEARCH_LIMIT};
use crate::types::WikiEntry;

impl WikiStore {
    /// 异步查询当前 journal_mode(用于验证 WAL 是否启用)
    pub async fn journal_mode(&self) -> Result<String, WikiError> {
        self.with_read_conn(|conn| {
            let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
            Ok(mode)
        })
        .await
    }

    /// 异步按 entry_id 精确查找
    ///
    /// 返回 `None` 表示条目不存在。
    pub async fn get(&self, entry_id: String) -> Result<Option<WikiEntry>, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let row = conn
                .query_row(
                    "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
                     FROM entries WHERE entry_id = ?1;",
                    params![entry_id],
                    EntryRow::from_row,
                )
                .optional()?;
            row.map(|row| row.into_entry(Some(dim)))
                .transpose()
                .map_err(|error| observe_corrupt_read(&metrics, error))
        })
        .await
    }

    /// 一次 SQL 查询按给定 ID 顺序回取条目,保留重复 ID,跳过不存在的行。
    ///
    /// JSON 表值函数同时提供顺序与重复语义,避免动态 IN 列表的 SQLite 参数上限。
    ///
    /// # 上限(D-13,fail-closed)
    /// 单次请求 ID 数超过 `MAX_SEARCH_LIMIT` 显式拒绝
    /// (`WikiError::SearchLimitExceeded`),绝不静默截断——调用方应分批或收紧检索。
    pub async fn get_many<I>(&self, ids: I) -> Result<Vec<WikiEntry>, WikiError>
    where
        I: IntoIterator,
        I::Item: Borrow<WikiEntryId>,
    {
        let _timer = self.metrics.get_many_latency.timer();
        let ids: Vec<String> = ids.into_iter().map(|id| id.borrow().to_string()).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if ids.len() > MAX_SEARCH_LIMIT {
            return Err(WikiError::SearchLimitExceeded {
                actual: ids.len(),
                max: MAX_SEARCH_LIMIT,
            });
        }
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let requested = serde_json::to_string(&ids)?;
            let mut stmt = conn.prepare(
                "SELECT e.entry_id, e.title, e.content, e.tags, e.embedding, e.created_at, e.updated_at, e.temporal_meta
                 FROM json_each(?1) requested
                 JOIN entries e ON e.entry_id = requested.value
                 ORDER BY requested.key;",
            )?;
            let entries = collect_entries(
                stmt.query_map(params![requested], EntryRow::from_row)?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            Ok(entries)
        })
        .await
    }

    /// 异步计算条目总数
    pub async fn count(&self) -> Result<u32, WikiError> {
        self.with_read_conn(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM entries;", [], |row| row.get(0))?;
            Ok(u32::try_from(count).unwrap_or(0))
        })
        .await
    }
}
