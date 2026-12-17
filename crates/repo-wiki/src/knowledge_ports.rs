//! L0 知识端口的 repo-wiki 适配。
//!
//! 对应架构层:L5 Knowledge；对应任务:A5 typed API 与端口适配。
//! 检索仍由 `WikiStore` 的 SQLite/HNSW 实现承担,文本编码在线程池中执行。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use nexus_contracts::knowledge::{
    EmbeddingError, EmbeddingSpec, EncoderId, KnowledgeError, KnowledgeHit, KnowledgeQuery,
    KnowledgeSearchPort, QueryEmbedding, TextEmbeddingPort, WikiEntryId,
};
use tokio::task::spawn_blocking;

use crate::error::WikiError;
use crate::generator::WikiGenerator;
use crate::store::WikiStore;

/// 将 repo-wiki 错误映射到跨层知识端口错误。
fn knowledge_error(error: WikiError) -> KnowledgeError {
    match error {
        WikiError::InvalidEmbedding { reason, .. } => KnowledgeError::InvalidEmbedding { reason },
        WikiError::EmbeddingDimensionMismatch { expected, actual } => {
            KnowledgeError::InvalidEmbedding {
                reason: format!("dimension mismatch: expected {expected}, got {actual}"),
            }
        }
        WikiError::SearchInputTooLong { actual, max }
        | WikiError::SearchLimitExceeded { actual, max } => KnowledgeError::InvalidInput {
            reason: format!("search bound exceeded: actual {actual}, max {max}"),
        },
        WikiError::InvalidInput(reason) | WikiError::IdempotencyConflict(reason) => {
            KnowledgeError::InvalidInput { reason }
        }
        WikiError::TemporalStateRegression { entry_id } => {
            KnowledgeError::StateRegression { entry_id }
        }
        WikiError::CorruptEntry { entry_id, reason } => {
            KnowledgeError::CorruptEntry { entry_id, reason }
        }
        other => KnowledgeError::Backend(other.to_string()),
    }
}

impl KnowledgeSearchPort for WikiStore {
    fn search<'a>(
        &'a self,
        query: KnowledgeQuery,
        embedding: Option<QueryEmbedding>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<KnowledgeHit>, KnowledgeError>> + Send + 'a>> {
        // WHY 显式 `WikiStore::search`(N-04):同名 trait 方法与固有方法并存时,
        // `self.search(..)` 依赖「固有方法优先于 trait 方法」的隐式解析;显式路径
        // 把「这里转发的是固有实现」在编译期钉死,与下方 `get_many` 的写法一致。
        Box::pin(async move {
            WikiStore::search(self, query, embedding)
                .await
                .map_err(knowledge_error)
        })
    }

    fn get_many<'a>(
        &'a self,
        ids: &'a [WikiEntryId],
    ) -> Pin<
        Box<
            dyn Future<Output = Result<Vec<nexus_contracts::knowledge::WikiEntry>, KnowledgeError>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            WikiStore::get_many(self, ids.iter().cloned())
                .await
                .map_err(knowledge_error)
        })
    }

    fn count<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<usize, KnowledgeError>> + Send + 'a>> {
        Box::pin(async move {
            self.count()
                .await
                .map(|count| count as usize)
                .map_err(knowledge_error)
        })
    }
}

/// 文本嵌入端口适配器;默认使用与 `WikiGenerator` 相同的确定性占位向量。
#[derive(Clone)]
pub struct WikiTextEmbedder {
    generator: Arc<WikiGenerator>,
    dim: usize,
    encoder: EncoderId,
}

impl WikiTextEmbedder {
    /// 创建指定维度的占位文本编码器。
    #[must_use]
    pub fn new(dim: usize) -> Self {
        Self::with_generator(
            Arc::new(WikiGenerator::new().with_vector_dim(dim)),
            dim,
            "wiki-placeholder-sha256",
        )
    }

    /// 适配已有生成器;编码器标识由调用方声明,避免把占位向量误称为语义模型。
    pub fn with_generator(
        generator: Arc<WikiGenerator>,
        dim: usize,
        encoder: impl Into<String>,
    ) -> Self {
        Self {
            generator,
            dim,
            encoder: EncoderId::new(encoder),
        }
    }

    /// 返回编码器标识。
    #[must_use]
    pub fn encoder_id(&self) -> &EncoderId {
        &self.encoder
    }
}

impl TextEmbeddingPort for WikiTextEmbedder {
    fn embed<'a>(
        &'a self,
        text: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<QueryEmbedding, EmbeddingError>> + Send + 'a>> {
        Box::pin(async move {
            if self.dim == 0 {
                return Err(EmbeddingError::Failed(
                    "embedding dimension must be greater than zero".into(),
                ));
            }
            let generator = Arc::clone(&self.generator);
            let text = text.to_string();
            let values = spawn_blocking(move || generator.embed(&text))
                .await
                .map_err(|error| EmbeddingError::Failed(error.to_string()))?;
            if values.len() != self.dim || values.iter().any(|value| !value.is_finite()) {
                return Err(EmbeddingError::Failed(format!(
                    "encoder produced an invalid {}-dimensional finite vector",
                    self.dim
                )));
            }
            let spec = EmbeddingSpec {
                dim: self.dim,
                encoder: self.encoder.clone(),
            };
            Ok(QueryEmbedding { spec, values })
        })
    }
}
