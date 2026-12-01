//! 读路径 — 精确读取、list 检索、全文检索与混合检索编排
//!
//! 对应架构层:L5 Knowledge(L5 重构计划 Task 4 从 `store.rs` 按职责迁入)
//!
//! # 本模块承载的硬化(D-11 / D-12 / D-13)
//! - **D-13(list 无上限)**:`get_many` 超上限 fail-closed;`list_all` /
//!   `list_by_tag` 保留旧签名但内部走默认有界路径(`DEFAULT_LIST_LIMIT`),
//!   新增 `list_all_page`(分页)、`list_all_current` / `list_by_tag_current`
//!   (Current-only 有界)变体取回更多/更精确的数据。
//! - **D-12(search_fulltext 两阶段读)**:`search_fulltext` 改为**单条 SQL**
//!   同时完成 FTS5/LIKE 排名与条目物化(`fts::search_fts_entries` /
//!   `fts::search_like_entries`),一条 SELECT 一个 WAL 读快照,消除
//!   「先取 id 再回取」两阶段之间归档/写入穿插造成的 Current-only 中间态。
//! - **D-11(sparse/dense 串行)**:`hybrid_query_core` 用 `tokio::join!`
//!   并行调度两路检索,总延迟 = max(两路) 而非 sum;dense 重建不再阻塞
//!   sparse 通道。
//! - **RRF 权重 fail-closed**:融合前经 `validate_rrf_weights` 拒绝
//!   NaN/Inf/负值权重(配置来自 TOML,属系统边界)。

use std::borrow::Borrow;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use nexus_contracts::knowledge::{
    EmbeddingSpec, EncoderId, KnowledgeHit, KnowledgeQuery, QueryEmbedding, SearchLimit,
    WikiEntryId,
};
use rusqlite::{params, Connection, OptionalExtension};
use tokio::task::spawn_blocking;

use crate::error::WikiError;
use crate::fts::{self, FtsCapability};
use crate::iscm::{IscmAnchor, Layer};
use crate::row::{collect_entries, EntryRow};
use crate::search::{rrf_fuse, validate_rrf_weights, HybridSearchResult};
use crate::store::{
    invalid_temporal_entry, observe_corrupt_read, row_to_anchor, validate_embedding_values,
    validate_search_input, WikiStore, CURRENT_ONLY_PREDICATE, MAX_SEARCH_LIMIT,
};
use crate::types::WikiEntry;

/// list 类查询的默认物化上限(D-13)。
///
/// WHY:旧 `list_all` / `list_by_tag` 无界物化,大库下一次读回全表。
/// 取与单次检索相同的上限(现网与全部既有测试的调用规模 ≤ 10 条,
/// 默认上限对行为无可见变化);确需更多数据时走 `list_all_page` 分页
/// 或 `*_current` 有界变体。
pub const DEFAULT_LIST_LIMIT: usize = MAX_SEARCH_LIMIT;

/// list 类有界变体的上限校验(D-13,fail-closed):超过单次上限显式拒绝,
/// 绝不静默截断——调用方要更多数据应显式分页。
fn validate_list_limit(limit: usize) -> Result<(), WikiError> {
    if limit > MAX_SEARCH_LIMIT {
        return Err(WikiError::SearchLimitExceeded {
            actual: limit,
            max: MAX_SEARCH_LIMIT,
        });
    }
    Ok(())
}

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

    /// 异步全文检索 — v1.3.0 三级降级链(trigram > unicode61 > LIKE)。
    ///
    /// # Current-only 单快照物化(D-12,L5 Task 4)
    /// 实现为**单条 SQL**:`fts::search_fts_entries` / `fts::search_like_entries`
    /// 在一条 SELECT 内完成 FTS5/LIKE 排名、`CURRENT_ONLY_PREDICATE` 过滤与
    /// 条目物化。单条语句 = 单个 WAL 读快照,消除旧「`search_fulltext_ids`
    /// 取 id → `get_many` 回取」两阶段之间归档/写入穿插造成的中间态
    /// (id 阶段命中 Current、物化阶段已归档,陈旧条目泄漏进检索结果)。
    ///
    /// # 引擎选择(根据 `FtsCapability`)
    /// - `AvailableTrigram`:CJK 三字以上子串走 trigram MATCH(直接命中);
    ///   短查询(< 3 字符)trigram 无优势,直接降级 LIKE;
    ///   MATCH 报错(特殊字符)降级 LIKE
    /// - `AvailableUnicode61`:走 unicode61 MATCH,空结果降级 LIKE
    ///   (v1.2.0 行为 — unicode61 将连续 CJK 视为单 token,子串不命中)
    /// - `Unavailable`:直接 LIKE 全表扫描(v1.2.0 行为)
    ///
    /// # WHY trigram 空结果不降级 LIKE(与 unicode61 不同)
    /// trigram 对 CJK 三字以上子串应能命中(生成对应 trigram token)。若 trigram
    /// MATCH 返回空 Vec,说明文档确实不含该子串(trigram 工作正常),返回空 Vec
    /// 是正确语义。若降级 LIKE,会引入子串匹配的"部分命中"语义(LIKE %query%
    /// 可能匹配更多结果),破坏 trigram 的精确匹配语义。
    ///
    /// 而 unicode61 对 CJK 子串有不命中问题(整体 token),空结果可能是
    /// tokenizer 局限而非真的无匹配,故需降级 LIKE 保证召回率。
    ///
    /// # WHY 短查询(< 3 字符)直接降级 LIKE
    /// trigram 按 3 字符滑窗分词,1-2 字符查询无法生成有效 trigram token,
    /// 继续走 trigram MATCH 会空结果(误判为无匹配)。直接降级 LIKE 更高效
    /// (LIKE 对短查询性能足够,子串扫描开销小),且语义更宽松(子串匹配)。
    ///
    /// # WHY 降级而非硬失败
    /// FTS5 的 MATCH 对特殊字符(如不平衡引号)会报语法错误。直接返回 Err 会
    /// 暴露底层引擎细节给调用方。降级到 LIKE 保证:即使 query 无法用 FTS5 表达,
    /// 仍能通过子串匹配召回结果(语义降级,功能不丢失)。
    pub async fn search_fulltext(&self, query: String) -> Result<Vec<WikiEntry>, WikiError> {
        validate_search_input(&query, MAX_SEARCH_LIMIT)?;
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let dim = self.config.vector_dim;
        let capability = self.fts_capability;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            // 非法 temporal JSON 不能被 Current 谓词静默过滤成「无命中」(fail-closed)。
            if let Some(entry_id) = invalid_temporal_entry(conn)? {
                metrics.record_corrupt_row();
                return Err(WikiError::CorruptEntry {
                    entry_id,
                    reason: "temporal_meta JSON is invalid".into(),
                });
            }
            // 单条 SQL 物化:排名、Current 过滤、行解码在同一读快照内完成(D-12)。
            // 行解码错误(损坏行/非法 embedding)按旧 get_many 物化路径同一
            // 口径计入 corrupt-row 观测。
            let result = match capability {
                FtsCapability::AvailableTrigram if query.chars().count() >= 3 => {
                    match fts::search_fts_entries(conn, &query, MAX_SEARCH_LIMIT as i64, Some(dim)) {
                        Ok(entries) => Ok(entries),
                        Err(e) if fts::is_compatible_fts_error(&e) => {
                            tracing::warn!(error = %e, query = %query, "trigram MATCH failed, falling back to LIKE");
                            fts::search_like_entries(conn, &query, MAX_SEARCH_LIMIT as i64, Some(dim))
                        }
                        Err(e) => Err(e),
                    }
                }
                FtsCapability::AvailableUnicode61 => {
                    match fts::search_fts_entries(conn, &query, MAX_SEARCH_LIMIT as i64, Some(dim)) {
                        Ok(entries) if !entries.is_empty() => Ok(entries),
                        Ok(_) => {
                            fts::search_like_entries(conn, &query, MAX_SEARCH_LIMIT as i64, Some(dim))
                        }
                        Err(e) if fts::is_compatible_fts_error(&e) => {
                            tracing::warn!(error = %e, query = %query, "unicode61 MATCH failed, falling back to LIKE");
                            fts::search_like_entries(conn, &query, MAX_SEARCH_LIMIT as i64, Some(dim))
                        }
                        Err(e) => Err(e),
                    }
                }
                _ => fts::search_like_entries(conn, &query, MAX_SEARCH_LIMIT as i64, Some(dim)),
            };
            result.map_err(|error| observe_corrupt_read(&metrics, error))
        })
        .await
    }

    /// 返回按相关度排序的稀疏 ID,并在 SQL 层应用 LIMIT,不物化正文与向量。
    ///
    /// 输入上限为 1024 个 Unicode 标量值,单次结果上限为 1000,防止超长
    /// tokenizer 输入与无界 LIKE/FTS 物化。trigram 短查询和 MATCH 语法失败
    /// 保持既有 LIKE 降级语义。
    ///
    /// 注:本方法是 hybrid sparse 通道的 id-only 路径,返回后由 RRF 融合、
    /// 调用方按需物化;`search_fulltext` 已改单 SQL 物化,不再经此两阶段。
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
            // 非法 temporal JSON 不能被 Current 谓词静默过滤成「无命中」。
            if let Some(entry_id) = invalid_temporal_entry(conn)? {
                metrics.record_corrupt_row();
                return Err(WikiError::CorruptEntry {
                    entry_id,
                    reason: "temporal_meta JSON is invalid".into(),
                });
            }
            let limit = i64::try_from(limit).unwrap_or(i64::MAX);
            match capability {
                FtsCapability::AvailableTrigram if query.chars().count() >= 3 => {
                    match fts::search_fts_ids(conn, &query, limit) {
                        Ok(ids) => return Ok(ids),
                        Err(e) if fts::is_compatible_fts_error(&e) => tracing::warn!(error = %e, query = %query, "trigram MATCH failed, falling back to LIKE"),
                        Err(e) => return Err(e),
                    }
                }
                FtsCapability::AvailableUnicode61 => match fts::search_fts_ids(conn, &query, limit) {
                    Ok(ids) if !ids.is_empty() => return Ok(ids),
                    Ok(_) => {}
                    Err(e) if fts::is_compatible_fts_error(&e) => tracing::warn!(error = %e, query = %query, "unicode61 MATCH failed, falling back to LIKE"),
                    Err(e) => return Err(e),
                },
                _ => {}
            }
            fts::search_like_ids(conn, &query, limit)
        })
        .await
    }

    /// 异步混合检索 — HNSW dense + FTS5 sparse + RRF 融合(P1-2)
    ///
    /// 将语义召回(dense,需提供查询嵌入)与关键词召回(sparse,FTS5 三级降级链)
    /// 通过 RRF 融合为单一相关度排序,是知识检索的推荐入口。
    ///
    /// # 参数
    /// - `query`:关键词查询字符串(sparse 通道)
    /// - `query_embedding`:查询向量(dense 通道);`None` 时退化 sparse-only
    ///   (dense_rank 全部为 None,融合分数仅由 sparse 排名贡献)
    /// - `top_k`:返回结果上限
    ///
    /// # 错误
    /// - `EmbeddingDimensionMismatch`:查询向量维度 ≠ `WikiConfig.vector_dim`
    /// - 其余错误与 `search_fulltext` 一致(数据库/序列化/阻塞池)
    ///
    /// # 惰性索引(WHY)
    /// dense 索引首次检索时从 DB 全量构建;写操作置脏后下次检索前重建。
    /// 避免 open 时全量加载与写热路径上的索引同步开销。
    #[deprecated(note = "use typed search(KnowledgeQuery, Option<QueryEmbedding>) instead")]
    pub async fn hybrid_query(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        top_k: usize,
    ) -> Result<Vec<HybridSearchResult>, WikiError> {
        let limit = SearchLimit::new(top_k).map_err(|_| WikiError::SearchLimitExceeded {
            actual: top_k,
            max: MAX_SEARCH_LIMIT,
        })?;
        let query_embedding = query_embedding
            .map(|values| {
                if values.len() != self.config.vector_dim {
                    return Err(WikiError::EmbeddingDimensionMismatch {
                        expected: self.config.vector_dim,
                        actual: values.len(),
                    });
                }
                Ok(QueryEmbedding {
                    spec: EmbeddingSpec {
                        dim: values.len(),
                        encoder: EncoderId::new("legacy-hybrid-query"),
                    },
                    values: values.to_vec(),
                })
            })
            .transpose()?;
        let hits = self
            .search(
                KnowledgeQuery {
                    text: query.to_string(),
                    limit,
                },
                query_embedding,
            )
            .await?;
        Ok(hits
            .into_iter()
            .map(|hit| HybridSearchResult {
                doc_id: hit.entry_id.to_string(),
                rrf_score: hit.rrf_score,
                dense_rank: hit.dense_rank.map(|rank| rank as usize),
                sparse_rank: hit.sparse_rank.map(|rank| rank as usize),
            })
            .collect())
    }

    /// 执行强类型混合检索;空查询或零上限明确返回空结果。
    pub async fn search(
        &self,
        query: KnowledgeQuery,
        query_embedding: Option<QueryEmbedding>,
    ) -> Result<Vec<KnowledgeHit>, WikiError> {
        let limit = query.limit.get();
        validate_search_input(&query.text, limit)?;
        let values = query_embedding
            .as_ref()
            .map(|embedding| embedding.values.as_slice());
        if let Some(embedding) = &query_embedding {
            if embedding.spec.dim != self.config.vector_dim {
                return Err(WikiError::InvalidEmbedding {
                    entry_id: "query".into(),
                    reason: format!(
                        "dimension mismatch: expected {}, got {}",
                        self.config.vector_dim, embedding.spec.dim
                    ),
                });
            }
            validate_embedding_values("query", &embedding.values, self.config.vector_dim)?;
        }
        if limit == 0 || query.text.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.hybrid_query_core(&query.text, values, limit)
            .await
            .map(|results| {
                results
                    .into_iter()
                    .map(|result| KnowledgeHit {
                        entry_id: WikiEntryId::new(result.doc_id),
                        rrf_score: result.rrf_score,
                        sparse_rank: result.sparse_rank.map(|rank| rank as u32),
                        dense_rank: result.dense_rank.map(|rank| rank as u32),
                    })
                    .collect()
            })
    }

    async fn hybrid_query_core(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        top_k: usize,
    ) -> Result<Vec<HybridSearchResult>, WikiError> {
        if top_k == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        // RRF 权重 fail-closed 校验:配置来自 TOML(系统边界),NaN/Inf/负值
        // 权重会让融合分数失去确定性全序,显式拒绝而非静默产出无序结果。
        validate_rrf_weights(&self.config.hybrid_search)?;

        // D-11:sparse 与 dense 两路 `tokio::join!` 并行 —— 总延迟 = max(两路)
        // 而非 sum;dense 侧等待单飞闸重建时 sparse 照常服务(读连接只在
        // 重建快照阶段短暂占用,见 `store::hnsw`)。
        let (sparse_ids, dense_ids) = tokio::join!(
            self.search_fulltext_ids(query.to_string(), top_k),
            self.dense_top_k_ids(query_embedding, top_k),
        );
        let sparse_ids = sparse_ids?;
        let dense_ids = dense_ids?;

        // RRF 融合两路排名
        let _timer = self.metrics.rrf_latency.timer();
        Ok(rrf_fuse(
            &dense_ids,
            &sparse_ids,
            &self.config.hybrid_search,
            top_k,
        ))
    }

    /// dense 通道:确保索引未过期后经 HNSW Top-K 近邻取回 doc_id。
    async fn dense_top_k_ids(
        &self,
        query_embedding: Option<&[f32]>,
        top_k: usize,
    ) -> Result<Vec<String>, WikiError> {
        match query_embedding {
            None => Ok(Vec::new()),
            Some(qe) => {
                let _timer = self.metrics.dense_latency.timer();
                // 惰性构建:版本过期(写入后)或从未构建时,经单飞闸重建
                self.ensure_hnsw_index().await?;
                let index = {
                    let guard = self.hnsw.read().map_err(|e| {
                        WikiError::VectorIndexError(format!("hnsw lock poisoned: {e}"))
                    })?;
                    let index = guard.as_ref().ok_or_else(|| {
                        WikiError::VectorIndexError("hnsw index not built".to_string())
                    })?;
                    Arc::clone(index)
                };
                let hits = index.top_k_blocking(qe.to_vec(), top_k).await?;
                Ok(hits.iter().map(|h| h.id.clone()).collect())
            }
        }
    }

    /// 查找矛盾候选 — 用读连接池查询所有 Current 状态条目(P3-W11.2)
    ///
    /// WHY:MVP 方案用 O(n) 全表扫描,适用于 ≤1000 entry 规模。
    /// P4 学习层可替换为 HnswStore 近似最近邻搜索(O(log n))。
    ///
    /// 只查询 Current 状态条目(temporal_meta 为 NULL 或 transition_type = Current),
    /// 跳过已归档(Historical)的条目,避免对已归档条目重复标记矛盾。
    pub(crate) async fn find_contradiction_candidates(&self) -> Result<Vec<WikiEntry>, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT e.entry_id, e.title, e.content, e.tags, e.embedding, e.created_at, e.updated_at, e.temporal_meta
                 FROM entries e WHERE (e.temporal_meta IS NULL
                     OR (json_valid(e.temporal_meta)
                         AND json_extract(e.temporal_meta, '$.transition_type') = 'Current'));",
            )?;
            let entries = collect_entries(stmt.query_map([], EntryRow::from_row)?, Some(dim))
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

    /// 异步计算条目总数
    pub async fn count(&self) -> Result<u32, WikiError> {
        self.with_read_conn(|conn| {
            let count: i64 =
                conn.query_row("SELECT COUNT(*) FROM entries;", [], |row| row.get(0))?;
            Ok(u32::try_from(count).unwrap_or(0))
        })
        .await
    }

    /// 异步列出指定实体的所有锚点(跨层引用查询)
    ///
    /// 用于审计:查看某知识实体被哪些层、哪些 crate 引用。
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

    /// 异步列出指定层的所有锚点(层内审计)
    ///
    /// 用于层内自检:查看某层引用了哪些知识实体。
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

    /// 在读连接上执行查询的通用包装
    ///
    /// WHY:所有读操作共用同一模式(round-robin 选连接 + spawn_blocking + 上锁),
    /// 抽成 helper 避免重复,并确保 `MutexGuard` 不会跨越 `.await`。
    ///
    /// D-10 相关约定:闭包必须**短命**——行快照物化后即返回,把 CPU 密集
    /// 后续工作(HNSW 建图)留给 `store::hnsw` 的无连接阶段;长时间持锁
    /// 会饿死 pool=1 下的并发读。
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

    /// 同步读连接访问（Milestone B-5）— 供同步库 API（如 AgentGrep::search）
    ///
    /// 只读契约（D-02 关闭,L5 Task 2 / ADR-349）：交付给闭包的是
    /// `&Connection` 且连接处于 `PRAGMA query_only=ON` 状态,INSERT /
    /// UPDATE / DELETE / DDL 一律被 SQLite 拒绝。公开 API 不再暴露任何
    /// `&mut Connection` 可写读连接路径;合法写需求一律经有界写队列
    /// （`enqueue`）进入专用写线程。
    ///
    /// # 约束（§4.4 红线 2）
    /// 本方法为同步（锁内执行闭包）；async 上下文调用方必须用 `spawn_blocking`
    /// 包裹本方法本身（CLI grep 命令即如此）。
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
        // 入口双保险(D-02):读池创建时已钉死 query_only=ON,此处每次进入
        // 同步读路径再设置一次——若连接曾被池外逻辑重置(如未来维护者重开
        // 替换池内连接),入口仍能保证只读契约不被静默削弱。
        conn.pragma_update(None, "query_only", true)?;
        f(&conn)
    }
}
