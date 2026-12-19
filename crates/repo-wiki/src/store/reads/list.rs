use std::sync::Arc;

use rusqlite::params;

use crate::error::WikiError;
use crate::row::{collect_entries, EntryRow};
use crate::store::{observe_corrupt_read, WikiStore, CURRENT_ONLY_PREDICATE};
use crate::types::WikiEntry;

use super::{validate_list_limit, DEFAULT_LIST_LIMIT};

impl WikiStore {
    /// 异步按 tag 过滤(精确匹配 tags JSON 数组中的某个元素)
    ///
    /// WHY:tags 存储为 JSON 数组字符串(如 `["a","b"]`),
    /// 用 `"%"tag"%"` 匹配 JSON 元素边界,避免误匹配子串。
    ///
    /// # 上限(D-13)
    /// 旧签名保留;内部走 `DEFAULT_LIST_LIMIT` 有界路径(含 Historical)。
    /// 需要更多/更精确的数据时用 `list_by_tag_bounded` / `list_by_tag_current`。
    pub async fn list_by_tag(&self, tag: String) -> Result<Vec<WikiEntry>, WikiError> {
        self.list_by_tag_bounded(tag, DEFAULT_LIST_LIMIT).await
    }

    /// 有界版 `list_by_tag`(D-13):同 LIKE 语义,物化上限显式传入。
    pub async fn list_by_tag_bounded(
        &self,
        tag: String,
        limit: usize,
    ) -> Result<Vec<WikiEntry>, WikiError> {
        validate_list_limit(limit)?;
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let pattern = format!("%\"{tag}\"%");
            let mut stmt = conn.prepare(
                "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
                 FROM entries WHERE tags LIKE ?1
                 ORDER BY created_at ASC
                 LIMIT ?2;",
            )?;
            let entries = collect_entries(
                stmt.query_map(
                    params![pattern, i64::try_from(limit).unwrap_or(i64::MAX)],
                    EntryRow::from_row,
                )?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            Ok(entries)
        })
        .await
    }

    /// Current-only 有界版 `list_by_tag`(D-13):仅物化 Current 条目,
    /// 归档(Historical/Transition)行不进入结果。
    pub async fn list_by_tag_current(
        &self,
        tag: String,
        limit: usize,
    ) -> Result<Vec<WikiEntry>, WikiError> {
        validate_list_limit(limit)?;
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let pattern = format!("%\"{tag}\"%");
            let sql = format!(
                "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
                 FROM entries
                 WHERE tags LIKE ?1 AND ({CURRENT_ONLY_PREDICATE})
                 ORDER BY created_at ASC
                 LIMIT ?2;"
            );
            let mut stmt = conn.prepare(&sql)?;
            let entries = collect_entries(
                stmt.query_map(
                    params![pattern, i64::try_from(limit).unwrap_or(i64::MAX)],
                    EntryRow::from_row,
                )?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            Ok(entries)
        })
        .await
    }

    /// 异步列出所有条目(按 created_at 升序)
    ///
    /// # 上限(D-13)
    /// 旧签名保留;内部走 `DEFAULT_LIST_LIMIT` 有界路径(含 Historical)。
    /// 分页取全部数据用 `list_all_page`;只要 Current 条目用 `list_all_current`。
    pub async fn list_all(&self) -> Result<Vec<WikiEntry>, WikiError> {
        self.list_all_page(DEFAULT_LIST_LIMIT, 0).await
    }

    /// 分页列出条目(D-13):按 created_at 升序的 LIMIT/OFFSET 窗口,
    /// 含 Historical(审计语义与旧 `list_all` 一致)。limit 超过
    /// `MAX_SEARCH_LIMIT` 显式拒绝(fail-closed,不静默截断)。
    pub async fn list_all_page(
        &self,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<WikiEntry>, WikiError> {
        validate_list_limit(limit)?;
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
                 FROM entries ORDER BY created_at ASC LIMIT ?1 OFFSET ?2;",
            )?;
            let entries = collect_entries(
                stmt.query_map(
                    params![
                        i64::try_from(limit).unwrap_or(i64::MAX),
                        i64::try_from(offset).unwrap_or(i64::MAX)
                    ],
                    EntryRow::from_row,
                )?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            Ok(entries)
        })
        .await
    }

    /// Current-only 有界列出(D-13):仅物化 Current 条目
    /// (旧库 temporal_meta=NULL 视同 Current),归档行不进入结果;
    /// 按 created_at 升序,limit 超过 `MAX_SEARCH_LIMIT` 显式拒绝。
    pub async fn list_all_current(&self, limit: usize) -> Result<Vec<WikiEntry>, WikiError> {
        validate_list_limit(limit)?;
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let sql = format!(
                "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
                 FROM entries WHERE ({CURRENT_ONLY_PREDICATE})
                 ORDER BY created_at ASC
                 LIMIT ?1;"
            );
            let mut stmt = conn.prepare(&sql)?;
            let entries = collect_entries(
                stmt.query_map(
                    params![i64::try_from(limit).unwrap_or(i64::MAX)],
                    EntryRow::from_row,
                )?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            Ok(entries)
        })
        .await
    }
}
