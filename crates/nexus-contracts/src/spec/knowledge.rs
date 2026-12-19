//! 知识检索跨层契约 — 纯类型、受控纯逻辑与对象安全端口。
//!
//! 对应架构层:L0-A Contracts。实现归 L5 repo-wiki,组合装配归 L10。

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use chrono::{DateTime, Utc};
use nexus_contracts_core::core_domain::temporal::{TemporalMeta, TransitionType};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 写入幂等键；同一键重复提交必须返回同一操作的回执。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// 构造幂等键；空值由存储边界拒绝。
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 读取稳定字符串标识。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Wiki 条目唯一标识。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WikiEntryId(String);

impl WikiEntryId {
    /// 构造条目标识。
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 读取标识文本。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WikiEntryId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// 单次检索结果上限。
pub const MAX_SEARCH_LIMIT: usize = 1000;

/// 强类型检索上限;0 表示空结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "usize", into = "usize")]
pub struct SearchLimit(usize);

impl SearchLimit {
    /// 协议允许的最大结果数。
    pub const MAX: usize = MAX_SEARCH_LIMIT;

    /// 校验并构造检索上限。
    pub fn new(value: usize) -> Result<Self, KnowledgeError> {
        Self::try_from(value)
    }

    /// 读取底层数值。
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

impl TryFrom<usize> for SearchLimit {
    type Error = KnowledgeError;

    fn try_from(value: usize) -> Result<Self, Self::Error> {
        if value > Self::MAX {
            return Err(KnowledgeError::InvalidInput {
                reason: format!("search limit {value} exceeds maximum {}", Self::MAX),
            });
        }
        Ok(Self(value))
    }
}

impl From<SearchLimit> for usize {
    fn from(value: SearchLimit) -> Self {
        value.0
    }
}

/// 嵌入生成器标识。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EncoderId(String);

impl EncoderId {
    /// 构造编码器标识。
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 读取编码器标识文本。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 嵌入向量契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingSpec {
    /// 向量维度,必须大于 0。
    pub dim: usize,
    /// 生成向量的编码器。
    pub encoder: EncoderId,
}

impl EmbeddingSpec {
    /// 校验并构造嵌入契约。
    pub fn new(dim: usize, encoder: impl Into<String>) -> Result<Self, KnowledgeError> {
        if dim == 0 {
            return Err(KnowledgeError::InvalidInput {
                reason: "embedding dimension must be greater than zero".into(),
            });
        }
        Ok(Self {
            dim,
            encoder: EncoderId::new(encoder),
        })
    }
}

/// 查询向量及其维度契约。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryEmbedding {
    /// 向量契约。
    pub spec: EmbeddingSpec,
    /// 向量值;端口实现必须拒绝 NaN/Inf。
    pub values: Vec<f32>,
}

/// 知识检索查询。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeQuery {
    /// 关键词查询文本。
    pub text: String,
    /// 结果上限。
    pub limit: SearchLimit,
}

/// 融合检索命中。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnowledgeHit {
    /// 条目标识。
    pub entry_id: WikiEntryId,
    /// RRF 融合分数。
    pub rrf_score: f32,
    /// sparse 排名,从 1 开始。
    pub sparse_rank: Option<u32>,
    /// dense 排名,从 1 开始。
    pub dense_rank: Option<u32>,
}

/// Wiki 条目 — 知识沉淀的最小单元。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WikiEntry {
    /// 条目唯一标识。
    pub entry_id: String,
    /// 条目标题。
    pub title: String,
    /// 条目正文。
    pub content: String,
    /// 标签列表。
    pub tags: Vec<String>,
    /// 嵌入向量。
    pub embedding: Vec<f32>,
    /// 创建时间。
    pub created_at: DateTime<Utc>,
    /// 更新时间。
    pub updated_at: DateTime<Utc>,
    /// 时间元数据;None 视为 Current。
    #[serde(default)]
    pub temporal_meta: Option<TemporalMeta>,
}

impl WikiEntry {
    /// 创建新条目,时间戳取当前 UTC。
    #[must_use]
    pub fn new(
        entry_id: impl Into<String>,
        title: impl Into<String>,
        content: impl Into<String>,
        tags: Vec<String>,
        embedding: Vec<f32>,
    ) -> Self {
        let now = Utc::now();
        Self {
            entry_id: entry_id.into(),
            title: title.into(),
            content: content.into(),
            tags,
            embedding,
            created_at: now,
            updated_at: now,
            temporal_meta: None,
        }
    }

    /// 附加时间元数据。
    #[must_use]
    pub fn with_temporal_meta(mut self, meta: TemporalMeta) -> Self {
        self.temporal_meta = Some(meta);
        self
    }

    /// 是否为 Current;None 为兼容老数据视为 Current。
    #[must_use]
    pub fn is_current(&self) -> bool {
        match &self.temporal_meta {
            None => true,
            Some(meta) => meta.transition_type.is_current(),
        }
    }

    /// 是否为 Historical。
    #[must_use]
    pub fn is_historical(&self) -> bool {
        matches!(
            &self.temporal_meta,
            Some(TemporalMeta {
                transition_type: TransitionType::Historical,
                ..
            })
        )
    }

    /// 是否为已归档状态(Historical 或 Transition)。
    #[must_use]
    pub fn is_archived(&self) -> bool {
        match &self.temporal_meta {
            None => false,
            Some(meta) => meta.transition_type.is_archived(),
        }
    }

    /// 标记为 Historical;已归档时保持幂等。
    pub fn mark_historical(&mut self) {
        let now = Utc::now().timestamp();
        let meta = self
            .temporal_meta
            .take()
            .unwrap_or_else(|| TemporalMeta::new(now, 1.0));
        if meta.transition_type != TransitionType::Historical {
            self.temporal_meta = Some(TemporalMeta {
                transition_type: TransitionType::Historical,
                ..meta
            });
        } else {
            self.temporal_meta = Some(meta);
        }
    }

    /// 读取时间元数据。
    #[must_use]
    pub const fn temporal_meta(&self) -> Option<&TemporalMeta> {
        self.temporal_meta.as_ref()
    }
}

/// 知识端口错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum KnowledgeError {
    /// 调用方输入非法。
    #[error("invalid knowledge input: {reason}")]
    InvalidInput {
        /// 失败原因。
        reason: String,
    },
    /// 嵌入契约非法。
    #[error("invalid embedding: {reason}")]
    InvalidEmbedding {
        /// 失败原因。
        reason: String,
    },
    /// 条目试图从 Historical/Transition 回到 Current。
    #[error("knowledge state regression: {entry_id}")]
    StateRegression {
        /// 触发状态逆转的条目。
        entry_id: String,
    },
    /// 持久化条目损坏；调用方不得降级为空值或默认值。
    #[error("corrupt knowledge entry {entry_id}: {reason}")]
    CorruptEntry {
        /// 损坏条目标识。
        entry_id: String,
        /// 损坏字段与原因。
        reason: String,
    },
    /// 后端存储或索引失败。
    #[error("knowledge backend failed: {0}")]
    Backend(String),
}

/// 对象安全知识检索端口;返回 boxed future 以避免 L0 引入 async-trait。
pub trait KnowledgeSearchPort: Send + Sync {
    /// 执行混合检索。
    fn search<'a>(
        &'a self,
        query: KnowledgeQuery,
        embedding: Option<QueryEmbedding>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<KnowledgeHit>, KnowledgeError>> + Send + 'a>>;

    /// 按输入顺序批量回取条目。
    fn get_many<'a>(
        &'a self,
        ids: &'a [WikiEntryId],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WikiEntry>, KnowledgeError>> + Send + 'a>>;

    /// 返回知识条目总数,供规模风险判定使用。
    fn count<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<usize, KnowledgeError>> + Send + 'a>>;
}

/// 文本嵌入端口错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EmbeddingError {
    /// 编码器不可用或输入非法。
    #[error("embedding failed: {0}")]
    Failed(String),
}

/// 对象安全文本嵌入端口。
pub trait TextEmbeddingPort: Send + Sync {
    /// 将文本编码为查询向量。
    fn embed<'a>(
        &'a self,
        text: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<QueryEmbedding, EmbeddingError>> + Send + 'a>>;
}
