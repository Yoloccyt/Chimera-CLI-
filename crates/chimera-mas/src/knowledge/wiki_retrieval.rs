//! WikiRetriever — 基于 L0 知识端口的混合检索器。
//!
//! 架构层归属:L9 Quest。检索与编码实现由组合根注入,本模块不依赖 L5/L2 具体 crate。
//!
//! # GATED
//!
//! 当前没有真实生产消费者构造 `WikiRetriever` 或 `KnowledgeChain`;L10 仅提供装配能力,
//! 不得据此宣称生产检索闭环已启用。
//!
//! # 风险阈值(§18.7)
//!
//! 条目数超过阈值时返回 [`KnowledgeRisk::High`];计数失败同样 fail-closed 为 High。

use std::sync::Arc;

use nexus_contracts::knowledge::{
    KnowledgeError, KnowledgeQuery, KnowledgeSearchPort, SearchLimit, TextEmbeddingPort, WikiEntry,
    WikiEntryId,
};

use crate::error::{MasError, Result};

/// 默认风险阈值 — Wiki 条目超过此值登记 High(§18.7)。
pub const DEFAULT_WIKI_RISK_THRESHOLD: usize = 10000;

/// MAS 知识检索风险;与上下文稀疏化的 L6 风险类型相互独立。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnowledgeRisk {
    /// 条目数未超过阈值。
    Low,
    /// 条目数超过阈值,或计数失败。
    High,
}

/// 端口化 Wiki 检索器 — 查询编码、混合检索与批量回取均由 L0 端口承担。
#[derive(Clone)]
pub struct WikiRetriever {
    search: Arc<dyn KnowledgeSearchPort>,
    embedder: Arc<dyn TextEmbeddingPort>,
    risk_threshold: usize,
}

impl WikiRetriever {
    /// 构造检索器;两个端口由 L10 组合根注入。
    pub fn new(
        search: Arc<dyn KnowledgeSearchPort>,
        embedder: Arc<dyn TextEmbeddingPort>,
        risk_threshold: usize,
    ) -> Self {
        Self {
            search,
            embedder,
            risk_threshold,
        }
    }

    /// 使用默认风险阈值构造检索器。
    pub fn with_default_threshold(
        search: Arc<dyn KnowledgeSearchPort>,
        embedder: Arc<dyn TextEmbeddingPort>,
    ) -> Self {
        Self::new(search, embedder, DEFAULT_WIKI_RISK_THRESHOLD)
    }

    /// 执行混合检索,并按融合排名顺序批量回取条目。
    ///
    /// 编码失败或嵌入维度不匹配时降级 sparse-only;维度错误仅无嵌入重试一次。
    /// 其他端口错误映射为 [`MasError::KnowledgeRetrievalFailed`]。
    pub async fn search(&self, query: &str, top_k: usize) -> Result<Vec<WikiEntry>> {
        let limit = SearchLimit::new(top_k).map_err(retrieval_error)?;
        if limit.get() == 0 {
            return Ok(Vec::new());
        }

        let query_embedding = match self.embedder.embed(query).await {
            Ok(embedding) => Some(embedding),
            Err(error) => {
                tracing::warn!(%error, "知识查询编码失败,降级 sparse-only");
                None
            }
        };
        let knowledge_query = KnowledgeQuery {
            text: query.to_string(),
            limit,
        };
        let had_embedding = query_embedding.is_some();
        let hits = match self
            .search
            .search(knowledge_query.clone(), query_embedding)
            .await
        {
            Ok(hits) => hits,
            Err(KnowledgeError::InvalidEmbedding { reason }) if had_embedding => {
                tracing::warn!(%reason, "查询嵌入契约不匹配,降级 sparse-only");
                self.search
                    .search(knowledge_query, None)
                    .await
                    .map_err(retrieval_error)?
            }
            Err(error) => return Err(retrieval_error(error)),
        };

        if hits.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<WikiEntryId> = hits.into_iter().map(|hit| hit.entry_id).collect();
        self.search.get_many(&ids).await.map_err(retrieval_error)
    }

    /// 检查知识条目规模风险;计数失败时保守返回 High。
    pub async fn check_risk(&self) -> KnowledgeRisk {
        match self.search.count().await {
            Ok(count) if count > self.risk_threshold => KnowledgeRisk::High,
            Ok(_) => KnowledgeRisk::Low,
            Err(error) => {
                tracing::warn!(%error, "知识条目计数失败,按 High 风险处理");
                KnowledgeRisk::High
            }
        }
    }

    /// 获取当前风险阈值。
    #[must_use]
    pub const fn risk_threshold(&self) -> usize {
        self.risk_threshold
    }
}

fn retrieval_error(error: KnowledgeError) -> MasError {
    MasError::KnowledgeRetrievalFailed {
        reason: format!("knowledge port failed: {error}"),
    }
}

impl std::fmt::Debug for WikiRetriever {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WikiRetriever")
            .field("search", &"<KnowledgeSearchPort>")
            .field("embedder", &"<TextEmbeddingPort>")
            .field("risk_threshold", &self.risk_threshold)
            .finish()
    }
}
