//! 只读路径：有界物化、Current 快照与读连接池。

use std::borrow::Borrow;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use nexus_contracts::knowledge::{SearchLimit, WikiEntryId};
use rusqlite::{params, Connection, OptionalExtension};
use tokio::task::spawn_blocking;

use super::{
    observe_corrupt_read, validate_search_input, WikiStore, CURRENT_ONLY_PREDICATE,
    MAX_SEARCH_LIMIT,
};
use crate::error::WikiError;
use crate::fts::{self, FtsCapability};
use crate::iscm::{IscmAnchor, Layer};
use crate::row::{collect_entries, EntryRow};
use crate::types::WikiEntry;

impl WikiStore {
    /// 异步查询当前 journal_mode(用于验证 WAL 是否启用)。
    pub async fn journal_mode(&self) -> Result<String, WikiError> {
        self.with_read_conn(|conn| {
            let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
            Ok(mode)
        })
        .await
    }

    /// 异步按 entry_id 精确查找；显式生命周期查询保留归档态。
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

    /// 一次 SQL 按给定 ID 顺序回取 Current 条目，保留重复 ID，跳过不存在或归档行。
    ///
    /// 旧 API 无显式 limit，因此使用共享最大限额；超限显式失败，避免静默丢 ID。
    pub async fn get_many<I>(&self, ids: I) -> Result<Vec<WikiEntry>, WikiError>
    where
        I: IntoIterator,
        I::Item: std::borrow::Borrow<WikiEntryId>,
    {
        let mut bounded = Vec::with_capacity(MAX_SEARCH_LIMIT + 1);
        for id in ids.into_iter().take(MAX_SEARCH_LIMIT + 1) {
            bounded.push(id.borrow().to_string());
        }
        if bounded.len() > MAX_SEARCH_LIMIT {
            return Err(WikiError::SearchLimitExceeded {
                actual: bounded.len(),
                max: MAX_SEARCH_LIMIT,
            });
        }
        self.get_many_bounded(bounded).await
    }

    /// 按输入 ID 序列分页回取 Current 条目；offset/limit 作用于请求序列而非结果集。
    pub async fn get_many_page<I>(
        &self,
        ids: I,
        offset: usize,
        limit: SearchLimit,
    ) -> Result<Vec<WikiEntry>, WikiError>
    where
        I: IntoIterator,
        I::Item: std::borrow::Borrow<WikiEntryId>,
    {
        let ids: Vec<String> = ids
            .into_iter()
            .skip(offset)
            .take(limit.get())
            .map(|id| id.borrow().to_string())
            .collect();
        self.get_many_bounded(ids).await
    }

    async fn get_many_bounded(&self, ids: Vec<String>) -> Result<Vec<WikiEntry>, WikiError> {
        let _timer = self.metrics.get_many_latency.timer();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let tx = conn.unchecked_transaction()?;
            ensure_valid_temporal(&tx, &metrics)?;
            let requested = serde_json::to_string(&ids)?;
            let limit = i64::try_from(ids.len()).map_err(|_| {
                WikiError::DatabaseError(rusqlite::Error::InvalidParameterName(
                    "materialization ID count exceeds SQLite LIMIT".into(),
                ))
            })?;
            let mut stmt = tx.prepare(&format!(
                "SELECT e.entry_id, e.title, e.content, e.tags, e.embedding, e.created_at, e.updated_at, e.temporal_meta
                 FROM json_each(?1) requested
                 JOIN entries e ON e.entry_id = requested.value
                 WHERE ({CURRENT_ONLY_PREDICATE}) AND requested.key < ?2
                 ORDER BY requested.key LIMIT ?2;"
            ))?;
            let entries = collect_entries(
                stmt.query_map(params![requested, limit], EntryRow::from_row)?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            drop(stmt);
            tx.commit()?;
            Ok(entries)
        })
        .await
    }

    /// 异步按 tag 精确过滤 Current 条目，默认最多返回共享上限。
    pub async fn list_by_tag(&self, tag: String) -> Result<Vec<WikiEntry>, WikiError> {
        self.list_by_tag_page(tag, 0, max_search_limit()?).await
    }

    /// 按 tag 精确过滤 Current 条目并分页；顺序为 `(created_at, entry_id)`。
    pub async fn list_by_tag_page(
        &self,
        tag: String,
        offset: usize,
        limit: SearchLimit,
    ) -> Result<Vec<WikiEntry>, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let tx = conn.unchecked_transaction()?;
            ensure_valid_temporal(&tx, &metrics)?;
            let mut stmt = tx.prepare(&format!(
                "SELECT e.entry_id, e.title, e.content, e.tags, e.embedding, e.created_at, e.updated_at, e.temporal_meta
                 FROM entries e
                 WHERE ({CURRENT_ONLY_PREDICATE})
                   AND EXISTS (SELECT 1 FROM json_each(e.tags) tag WHERE tag.value = ?1)
                 ORDER BY e.created_at ASC, e.entry_id ASC
                 LIMIT ?2 OFFSET ?3;"
            ))?;
            let entries = collect_entries(
                stmt.query_map(
                    params![tag, sqlite_limit(limit)?, sqlite_offset(offset)?],
                    EntryRow::from_row,
                )?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            drop(stmt);
            tx.commit()?;
            Ok(entries)
        })
        .await
    }

    /// 异步全文检索；FTS/LIKE 直接在一条 SQL 中物化 Current 快照。
    pub async fn search_fulltext(&self, query: String) -> Result<Vec<WikiEntry>, WikiError> {
        let _timer = self.metrics.sparse_latency.timer();
        validate_search_input(&query, MAX_SEARCH_LIMIT)?;
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let capability = self.fts_capability;
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let tx = conn.unchecked_transaction()?;
            ensure_valid_temporal(&tx, &metrics)?;
            let limit = MAX_SEARCH_LIMIT as i64;
            match capability {
                FtsCapability::AvailableTrigram if query.chars().count() >= 3 => {
                    match fts::search_fts_entries(&tx, &query, limit, Some(dim)) {
                        Ok(entries) => return Ok(entries),
                        Err(error) if fts::is_compatible_fts_error(&error) => {
                            tracing::warn!(error = %error, query = %query, "trigram MATCH failed, falling back to LIKE");
                        }
                        Err(error) => return Err(error),
                    }
                }
                FtsCapability::AvailableUnicode61 => {
                    match fts::search_fts_entries(&tx, &query, limit, Some(dim)) {
                        Ok(entries) if !entries.is_empty() => return Ok(entries),
                        Ok(_) => {}
                        Err(error) if fts::is_compatible_fts_error(&error) => {
                            tracing::warn!(error = %error, query = %query, "unicode61 MATCH failed, falling back to LIKE");
                        }
                        Err(error) => return Err(error),
                    }
                }
                _ => {}
            }
            fts::search_like_entries(&tx, &query, limit, Some(dim))
        })
        .await
    }

    /// 返回按相关度排序的稀疏 ID，并在 SQL 层应用 LIMIT，不物化正文与向量。
    pub async fn search_fulltext_ids(
        &self,
        query: String,
        limit: usize,
    ) -> Result<Vec<String>, WikiError> {
        let _timer = self.metrics.sparse_latency.timer();
        validate_search_input(&query, limit)?;
        if limit == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let capability = self.fts_capability;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let tx = conn.unchecked_transaction()?;
            ensure_valid_temporal(&tx, &metrics)?;
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            match capability {
                FtsCapability::AvailableTrigram if query.chars().count() >= 3 => {
                    match fts::search_fts_ids(&tx, &query, limit) {
                        Ok(ids) => return Ok(ids),
                        Err(error) if fts::is_compatible_fts_error(&error) => {
                            tracing::warn!(error = %error, query = %query, "trigram MATCH failed, falling back to LIKE");
                        }
                        Err(error) => return Err(error),
                    }
                }
                FtsCapability::AvailableUnicode61 => match fts::search_fts_ids(&tx, &query, limit) {
                    Ok(ids) if !ids.is_empty() => return Ok(ids),
                    Ok(_) => {}
                    Err(error) if fts::is_compatible_fts_error(&error) => {
                        tracing::warn!(error = %error, query = %query, "unicode61 MATCH failed, falling back to LIKE");
                    }
                    Err(error) => return Err(error),
                },
                _ => {}
            }
            fts::search_like_ids(&tx, &query, limit)
        })
        .await
    }

    /// 异步列出 Current 条目，默认最多返回共享上限。
    pub async fn list_all(&self) -> Result<Vec<WikiEntry>, WikiError> {
        self.list_all_page(0, max_search_limit()?).await
    }

    /// 分页列出 Current 条目；顺序为 `(created_at, entry_id)`。
    pub async fn list_all_page(
        &self,
        offset: usize,
        limit: SearchLimit,
    ) -> Result<Vec<WikiEntry>, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let tx = conn.unchecked_transaction()?;
            ensure_valid_temporal(&tx, &metrics)?;
            let mut stmt = tx.prepare(&format!(
                "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
                 FROM entries
                 WHERE ({CURRENT_ONLY_PREDICATE})
                 ORDER BY created_at ASC, entry_id ASC
                 LIMIT ?1 OFFSET ?2;"
            ))?;
            let entries = collect_entries(
                stmt.query_map(
                    params![sqlite_limit(limit)?, sqlite_offset(offset)?],
                    EntryRow::from_row,
                )?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            drop(stmt);
            tx.commit()?;
            Ok(entries)
        })
        .await
    }

    /// 异步计算物理条目总数，包含归档态。
    pub async fn count(&self) -> Result<u32, WikiError> {
        self.with_read_conn(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM entries;", [], |row| row.get(0))?;
            Ok(u32::try_from(count).unwrap_or(0))
        })
        .await
    }

    /// 返回 Prometheus 监控指标引用。
    pub fn metrics(&self) -> &crate::metrics::WikiMetrics {
        &self.metrics
    }

    /// 按数据库当前计数刷新 Prometheus gauge。
    pub async fn refresh_metrics(&self) -> Result<(), WikiError> {
        let count = self.count().await?;
        self.metrics.set_entries(count);
        Ok(())
    }

    /// 异步列出指定实体的所有锚点。
    pub async fn list_anchors_by_entity(
        &self,
        entity_id: String,
    ) -> Result<Vec<IscmAnchor>, WikiError> {
        self.with_read_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling
                 FROM anchors WHERE entity_id = ?1 ORDER BY created_at ASC;",
            )?;
            let rows = stmt.query_map(params![entity_id], row_to_anchor)?;
            let mut anchors = Vec::new();
            for row in rows {
                anchors.push(row?);
            }
            Ok(anchors)
        })
        .await
    }

    /// 异步列出指定层的所有锚点。
    pub async fn list_anchors_by_layer(&self, layer: Layer) -> Result<Vec<IscmAnchor>, WikiError> {
        let layer_str = layer.as_str();
        self.with_read_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling
                 FROM anchors WHERE layer = ?1 ORDER BY created_at ASC;",
            )?;
            let rows = stmt.query_map(params![layer_str], row_to_anchor)?;
            let mut anchors = Vec::new();
            for row in rows {
                anchors.push(row?);
            }
            Ok(anchors)
        })
        .await
    }

    /// 在只读连接池上执行同步查询，锁内不跨 `.await`。
    pub(crate) async fn with_read_conn<F, R>(&self, f: F) -> Result<R, WikiError>
    where
        F: FnOnce(&Connection) -> Result<R, WikiError> + Send + 'static,
        R: Send + 'static,
    {
        let pool = Arc::clone(&self.read_conns);
        let len = pool.len();
        let idx = self.next_reader.fetch_add(1, Ordering::Relaxed) % len;
        spawn_blocking(move || {
            let conn = pool[idx]
                .lock()
                .map_err(|e| WikiError::VectorIndexError(format!("mutex poisoned: {e}")))?;
            f(&conn)
        })
        .await
        .map_err(WikiError::BlockingJoinError)?
    }

    /// 同步读连接访问；连接由 `SQLITE_OPEN_READ_ONLY` 不可撤销地打开。
    pub fn with_read_conn_sync<F, R>(&self, f: F) -> Result<R, WikiError>
    where
        F: FnOnce(&Connection) -> Result<R, WikiError>,
    {
        let pool = Arc::clone(&self.read_conns);
        let len = pool.len();
        let idx = self.next_reader.fetch_add(1, Ordering::Relaxed) % len;
        let conn = pool[idx]
            .lock()
            .map_err(|e| WikiError::VectorIndexError(format!("mutex poisoned: {e}")))?;
        f(&conn)
    }

    pub(crate) async fn find_contradiction_candidates(&self) -> Result<Vec<WikiEntry>, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            read_current_entries(conn, dim).map_err(|error| observe_corrupt_read(&metrics, error))
        })
        .await
    }
}

/// 旧 API 与 ingest 共用同一状态谓词，避免检测面漂移。
pub(crate) fn read_current_entries(
    conn: &Connection,
    vector_dim: usize,
) -> Result<Vec<WikiEntry>, WikiError> {
    let sql = format!(
        "SELECT e.entry_id, e.title, e.content, e.tags, e.embedding, e.created_at, e.updated_at, e.temporal_meta
         FROM entries e WHERE ({CURRENT_ONLY_PREDICATE});"
    );
    let mut stmt = conn.prepare(&sql)?;
    let entries = collect_entries(stmt.query_map([], EntryRow::from_row)?, Some(vector_dim))?;
    Ok(entries)
}

/// 非法 temporal JSON 不能被 Current 谓词静默过滤成「无命中」。
pub(crate) fn ensure_valid_temporal(
    conn: &Connection,
    metrics: &crate::metrics::WikiMetrics,
) -> Result<(), WikiError> {
    if let Some(entry_id) = invalid_temporal_entry(conn)? {
        metrics.record_corrupt_row();
        return Err(WikiError::CorruptEntry {
            entry_id,
            reason: "temporal_meta JSON is invalid".into(),
        });
    }
    Ok(())
}

pub(crate) fn invalid_temporal_entry(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT entry_id FROM entries
         WHERE temporal_meta IS NOT NULL AND NOT json_valid(temporal_meta)
         LIMIT 1;",
        [],
        |row| row.get(0),
    )
    .optional()
}

fn max_search_limit() -> Result<SearchLimit, WikiError> {
    SearchLimit::new(MAX_SEARCH_LIMIT)
        .map_err(|error| WikiError::InvalidInput(format!("invalid default read limit: {error}")))
}

fn sqlite_limit(limit: SearchLimit) -> Result<i64, WikiError> {
    i64::try_from(limit.get())
        .map_err(|_| WikiError::InvalidInput("read limit exceeds SQLite range".into()))
}

fn sqlite_offset(offset: usize) -> Result<i64, WikiError> {
    i64::try_from(offset)
        .map_err(|_| WikiError::InvalidInput("read offset exceeds SQLite range".into()))
}

fn row_to_anchor(row: &rusqlite::Row<'_>) -> rusqlite::Result<IscmAnchor> {
    let anchor_id_str: String = row.get(0)?;
    let layer_str: String = row.get(1)?;
    let crate_name: String = row.get(2)?;
    let entity_id: String = row.get(3)?;
    let created_iso: String = row.get(4)?;
    let updated_iso: String = row.get(5)?;
    let is_dangling_i: i64 = row.get(6)?;

    let anchor_id = uuid::Uuid::parse_str(&anchor_id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let layer = Layer::from_str(&layer_str).unwrap_or(Layer::L5_Knowledge);
    let created_at = chrono::DateTime::parse_from_rfc3339(&created_iso)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now());
    let updated_at = chrono::DateTime::parse_from_rfc3339(&updated_iso)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now());

    Ok(IscmAnchor {
        anchor_id,
        layer,
        crate_name,
        entity_id,
        created_at,
        updated_at,
        is_dangling: is_dangling_i != 0,
    })
}
