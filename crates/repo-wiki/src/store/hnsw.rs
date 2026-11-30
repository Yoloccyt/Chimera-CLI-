//! HNSW 生命周期：快照重建、epoch 发布闸与 sparse/dense 并行检索。

use std::sync::atomic::Ordering;
use std::sync::Arc;

use nexus_compute::HnswStore;
use nexus_contracts::{
    knowledge::{
        EmbeddingSpec, EncoderId, KnowledgeHit, KnowledgeQuery, QueryEmbedding, SearchLimit,
        WikiEntryId,
    },
    VectorStore,
};
use tokio::task::spawn_blocking;

use super::reads::ensure_valid_temporal;
use super::{
    decode_embedding_blob, observe_corrupt_read, WikiStore, CURRENT_ONLY_PREDICATE,
    MAX_SEARCH_LIMIT,
};
use crate::error::WikiError;
use crate::metrics::IndexRebuildReason;
use crate::search::{rrf_fuse_checked, HybridSearchResult};

impl WikiStore {
    /// 执行强类型混合检索；空查询或零上限明确返回空结果。
    pub async fn search(
        &self,
        query: KnowledgeQuery,
        query_embedding: Option<QueryEmbedding>,
    ) -> Result<Vec<KnowledgeHit>, WikiError> {
        let limit = query.limit.get();
        super::validate_search_input(&query.text, limit)?;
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
            super::validate_embedding_values("query", &embedding.values, self.config.vector_dim)?;
        }
        if limit == 0 || query.text.trim().is_empty() {
            return Ok(Vec::new());
        }
        self.hybrid_query_core(&query.text, values, limit)
            .await?
            .into_iter()
            .map(|result| {
                Ok(KnowledgeHit {
                    entry_id: WikiEntryId::new(result.doc_id),
                    rrf_score: result.rrf_score,
                    sparse_rank: result.sparse_rank.map(|rank| rank as u32),
                    dense_rank: result.dense_rank.map(|rank| rank as u32),
                })
            })
            .collect()
    }

    /// 旧混合检索入口；公开签名保持不变，typed `search` 为推荐入口。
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

    async fn hybrid_query_core(
        &self,
        query: &str,
        query_embedding: Option<&[f32]>,
        top_k: usize,
    ) -> Result<Vec<HybridSearchResult>, WikiError> {
        if top_k == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        // 两路独立：dense 重建只短暂占用读连接，建图期间 sparse 可继续查询。
        let (sparse_result, dense_result) = tokio::join!(
            self.search_fulltext_ids(query.to_string(), top_k),
            self.dense_search_ids(query_embedding, top_k)
        );
        let sparse_ids = sparse_result?;
        let dense_ids = dense_result?;
        let _timer = self.metrics.rrf_latency.timer();
        rrf_fuse_checked(&dense_ids, &sparse_ids, &self.config.hybrid_search, top_k)
    }

    async fn dense_search_ids(
        &self,
        query_embedding: Option<&[f32]>,
        top_k: usize,
    ) -> Result<Vec<String>, WikiError> {
        let Some(query_embedding) = query_embedding else {
            return Ok(Vec::new());
        };
        let _timer = self.metrics.dense_latency.timer();
        self.ensure_hnsw_index().await?;
        let index = {
            let guard = self
                .hnsw
                .read()
                .map_err(|e| WikiError::VectorIndexError(format!("hnsw lock poisoned: {e}")))?;
            let index = guard
                .as_ref()
                .ok_or_else(|| WikiError::VectorIndexError("hnsw index not built".to_string()))?;
            Arc::clone(index)
        };
        let hits = index
            .top_k_blocking(query_embedding.to_vec(), top_k)
            .await?;
        Ok(hits.into_iter().map(|hit| hit.id).collect())
    }

    /// 确保 dense 索引可用且未过期（单飞闸 + 双重校验）。
    pub(super) async fn ensure_hnsw_index(&self) -> Result<(), WikiError> {
        if self.hnsw_is_fresh()? {
            return Ok(());
        }

        // Tokio Mutex 允许跨 await；所有 SQLite/std 锁均在各自阻塞闭包内释放。
        let _guard = self.hnsw_rebuild_lock.lock().await;
        let observed_epoch = self.hnsw_epoch.load(Ordering::Acquire);
        if self.hnsw_is_fresh()? {
            return Ok(());
        }
        let index_missing = self
            .hnsw
            .read()
            .map_err(|e| WikiError::VectorIndexError(format!("hnsw lock poisoned: {e}")))?
            .is_none();
        let reason = if self.hnsw_built_epoch.load(Ordering::Acquire) == usize::MAX || index_missing
        {
            IndexRebuildReason::InitialBuild
        } else {
            IndexRebuildReason::StaleIndex
        };
        let published = self.rebuild_hnsw_snapshot(observed_epoch).await;
        let success = matches!(published, Ok(true));
        self.metrics.record_rebuild(reason, success);
        if published? {
            Ok(())
        } else {
            Err(WikiError::VectorIndexError(
                "hnsw index changed during rebuild; retry search".into(),
            ))
        }
    }

    /// 先读取 Current 行快照并释放读连接，再在阻塞线程建图；发布前校验 epoch。
    ///
    /// 返回 `false` 表示构建期间数据版本已变化，结果被丢弃且不会覆盖现有索引。
    pub(super) async fn rebuild_hnsw_snapshot(
        &self,
        build_epoch: usize,
    ) -> Result<bool, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        let entries = self
            .with_read_conn(move |conn| {
                let tx = conn.unchecked_transaction()?;
                ensure_valid_temporal(&tx, &metrics)?;
                let mut stmt = tx.prepare(&format!(
                    "SELECT entry_id, embedding FROM entries
                     WHERE ({CURRENT_ONLY_PREDICATE})
                     ORDER BY entry_id ASC;"
                ))?;
                let rows = stmt.query_map([], |row| {
                    let id: String = row.get(0)?;
                    let blob: Vec<u8> = row.get(1)?;
                    Ok((id, blob))
                })?;
                let mut entries: Vec<(String, Vec<f32>)> = Vec::new();
                for row in rows {
                    let (id, blob) = row?;
                    let embedding = decode_embedding_blob(&id, &blob, dim)?;
                    entries.push((id, embedding));
                }
                drop(stmt);
                tx.commit()?;
                Ok(entries)
            })
            .await
            .map_err(|error| observe_corrupt_read(&self.metrics, error))?;

        let hnsw_config = self.config.hnsw.clone();
        let index = spawn_blocking(move || -> Result<HnswStore, WikiError> {
            let index = HnswStore::with_config(dim, &hnsw_config);
            for (id, embedding) in &entries {
                index
                    .upsert(id, embedding, ())
                    .map_err(|e| WikiError::VectorIndexError(format!("hnsw upsert {id}: {e}")))?;
            }
            Ok(index)
        })
        .await
        .map_err(WikiError::BlockingJoinError)??;

        self.publish_hnsw_snapshot(build_epoch, index)
    }

    /// epoch 校验与索引替换在同一发布临界区内完成；写线程在提交后更新 epoch。
    fn publish_hnsw_snapshot(
        &self,
        build_epoch: usize,
        index: HnswStore,
    ) -> Result<bool, WikiError> {
        let _guard = self
            .hnsw_publish_lock
            .lock()
            .map_err(|e| WikiError::VectorIndexError(format!("hnsw publish lock poisoned: {e}")))?;
        if self.hnsw_epoch.load(Ordering::Acquire) != build_epoch {
            return Ok(false);
        }
        let built_epoch = self.hnsw_built_epoch.load(Ordering::Acquire);
        if built_epoch != usize::MAX && build_epoch < built_epoch {
            return Ok(false);
        }
        let mut slot = self
            .hnsw
            .write()
            .map_err(|e| WikiError::VectorIndexError(format!("hnsw lock poisoned: {e}")))?;
        *slot = Some(Arc::new(index));
        drop(slot);
        // Release：索引替换先于版本推进对读者可见。
        self.hnsw_built_epoch.store(build_epoch, Ordering::Release);
        Ok(true)
    }

    fn hnsw_is_fresh(&self) -> Result<bool, WikiError> {
        let built_epoch = self.hnsw_built_epoch.load(Ordering::Acquire);
        if built_epoch == usize::MAX || built_epoch != self.hnsw_epoch.load(Ordering::Acquire) {
            return Ok(false);
        }
        self.hnsw
            .read()
            .map(|guard| guard.is_some())
            .map_err(|e| WikiError::VectorIndexError(format!("hnsw lock poisoned: {e}")))
    }
}
