//! Repo Wiki 错误类型 — 库层 thiserror enum
//!
//! 遵循 §4.1:库层用自定义 thiserror enum,应用层才用 anyhow
//! 对应架构层:L5 Knowledge

use nexus_compute::VectorError;
use nexus_contracts::spec::l5_error::{ClassifiedError, RetryClass};
use thiserror::Error;

/// Repo Wiki 错误枚举 — 覆盖数据库、向量索引、条目生命周期、序列化与 IO
#[derive(Debug, Error)]
pub enum WikiError {
    /// 调用方输入非法 — 空幂等键等边界错误。
    #[error("invalid wiki input: {0}")]
    InvalidInput(String),

    /// 同一幂等键被用于不同条目或不同请求内容。
    #[error("idempotency key conflict: {0}")]
    IdempotencyConflict(String),

    /// SQLite 数据库错误 — 连接、查询、事务失败
    #[error("database error: {0}")]
    DatabaseError(#[from] rusqlite::Error),

    /// Schema 迁移失败 — 版本升级/DDL/迁移校验未通过。
    ///
    /// WHY 独立于 [`Self::DatabaseError`]（D10）：此前迁移错误被塞进
    /// `rusqlite::Error::InvalidParameterName`，排障时会被误判为 SQL 参数名
    /// 配置错误。迁移失败是**确定性**的：同一 DB 版本与二进制重放仍会失败，
    /// 不应按 SQLite 抖动归为可重试。
    #[error("wiki schema migration failed: {0}")]
    SchemaMigration(String),

    /// 条目数超出指标/计数缓存可表示范围 — 拒绝从截断值启动。
    #[error("entries count {count} exceeds u32; refusing to initialize metrics")]
    CountOverflow {
        /// 数据库中实际计数。
        count: i64,
    },

    /// v2.3 §(b.5): 写入敏感扫描拦截 — 知识条目含私钥/凭证/令牌类硬载荷,拒绝入库
    #[error("sensitive payload blocked at wiki write: {0}")]
    SensitiveContent(String),

    /// 向量索引错误 — 维度不匹配、KNN 检索失败、内部状态异常
    #[error("vector index error: {0}")]
    VectorIndexError(String),

    /// HNSW 重建被 fail-closed 拒绝 — 有界重试耗尽且索引从未成功构建。
    ///
    /// WHY 独立变体(ADR-359 D-15):此前该场景复用 `VectorIndexError`(字符串袋),
    /// 与「索引锁中毒/图损坏」等真实索引故障无法用类型区分,调用方只能靠解析
    /// 错误文本;工作流层因此把「写风暴竞争」与「索引本身故障」混为同一重试类别。
    #[error(
        "hnsw rebuild repeatedly raced with concurrent writes (exhausted {attempts} attempts)"
    )]
    HnswRebuildExhausted {
        /// 已耗尽的有界重建尝试次数
        attempts: usize,
    },
    /// 查询嵌入维度不匹配(P1-2 hybrid_query dense 通道)
    ///
    /// WHY:query_embedding 维度必须与 `WikiConfig.vector_dim` 一致,
    /// 否则 HNSW 索引检索将产生未定义行为。调用方传错维度是编程错误,
    /// 显式报错优于静默降级 sparse-only。
    #[error("embedding dimension mismatch: expected {expected}, got {actual}")]
    EmbeddingDimensionMismatch {
        /// 期望维度(= WikiConfig.vector_dim)
        expected: usize,
        /// 实际传入的查询向量维度
        actual: usize,
    },

    /// embedding 维度或数值不符合存储契约
    #[error("invalid embedding for {entry_id}: {reason}")]
    InvalidEmbedding {
        /// 条目 ID,查询向量使用 query 标识
        entry_id: String,
        /// 具体违约原因
        reason: String,
    },

    /// Historical/Transition 条目禁止离开归档态(INV-8 时间状态单调性)
    #[error("temporal state regression: entry {entry_id} cannot leave archived state")]
    TemporalStateRegression {
        /// 触发回归的条目 ID
        entry_id: String,
    },

    /// SQLite JSON1 不可用 — Current-only 过滤与时间状态触发器无法安全执行
    #[error("SQLite JSON1 is required for repo-wiki Current-only semantics: {reason}")]
    Json1Unavailable {
        /// JSON1 能力探测失败或返回异常的原因
        reason: String,
    },

    /// 条目不存在 — 按 entry_id 查找时未找到
    #[error("entry not found: {0}")]
    EntryNotFound(String),

    /// 锚点悬空 — 引用了不存在的条目(预留,Week 2 暂不触发)
    #[error("anchor dangling: {0}")]
    AnchorDangling(String),

    /// 持久化行损坏 — 字段无法按存储契约解码，查询必须显式失败。
    #[error("corrupt wiki entry {entry_id}: {reason}")]
    CorruptEntry {
        /// 损坏条目的标识。
        entry_id: String,
        /// 无法解码的字段及原因。
        reason: String,
    },

    /// 序列化/反序列化失败 — tags JSON 或 embedding BLOB 编解码错误
    #[error("serialization error: {0}")]
    SerializationError(String),

    /// IO 错误 — 文件读写等底层 IO 失败。
    ///
    /// 状态：**零生产构造点（GATED）**，仅保留 `From<std::io::Error>` 与
    /// 公共 API 兼容性；当前 SQLite/向量路径不直接产生 `std::io::Error`。
    /// 删除属破坏性 API 变更，须独立 ADR，不在缺陷修复波次顺手执行。
    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),

    /// spawn_blocking 任务 join 失败 — 阻塞线程池任务被取消或 panic
    ///
    /// WHY:所有 SQLite 操作通过 `tokio::task::spawn_blocking` 转移到阻塞线程池,
    /// 若该任务被取消或 panic,JoinError 需要传播给调用方(架构红线:无孤儿调用)
    #[error("spawn_blocking join error: {0}")]
    BlockingJoinError(#[from] tokio::task::JoinError),

    /// 写入通道已关闭 — 写入线程已退出,无法继续执行写操作
    ///
    /// WHY:写入线程在 `WikiStore` 被 Drop 时随 channel 关闭而退出;
    /// 若调用方仍持有旧 clone 并尝试写入,应得到明确错误而非 panic。
    #[error("write channel closed")]
    WriteChannelClosed,

    /// 写队列已满 — 有界写队列(D-04)的显式背压信号,调用方可退避重试
    ///
    /// WHY 与 `WriteChannelClosed` 分开:队列满是可恢复的瞬态背压(写线程
    /// 仍在消费),通道关闭是终态;两者对调用方的处置策略不同,错误文本
    /// 必须可区分。配套观测:`WikiMetrics::write_queue_full` 计数。
    #[error("write queue full (capacity {capacity}); back off and retry")]
    WriteQueueFull {
        /// 有界写队列的容量上限(`WikiConfig::write_queue_capacity`)
        capacity: usize,
    },

    /// 检索输入超过 Unicode 字符上限。
    #[error("search query too long: {actual} chars (max {max})")]
    SearchInputTooLong {
        /// 实际 Unicode 字符数。
        actual: usize,
        /// 允许的最大字符数。
        max: usize,
    },

    /// 检索 LIMIT 超过单次上限。
    #[error("search limit exceeded: {actual} (max {max})")]
    SearchLimitExceeded {
        /// 请求的 LIMIT。
        actual: usize,
        /// 允许的最大 LIMIT。
        max: usize,
    },

    /// 事件总线错误 — 发布 WikiUpdated 事件失败。
    ///
    /// 状态：**零生产构造点（GATED）**。当前写线程发布失败按旁路观测纪律
    /// `warn!` 记录，不回传写事务；保留变体与 `From` 以兼容既有公共匹配面。
    /// 若未来改为 fail-closed 发布，应先由生产者实际构造本变体。
    #[error("event bus error: {0}")]
    EventBusError(#[from] event_bus::EventBusError),

    /// 工作流审计存储错误 — 审计库打开/迁移/落盘失败(x-23 Task 9)
    ///
    /// WHY 独立于 DatabaseError:审计库与条目库同文件但版本键独立
    /// (`workflow_schema_version`),错误归因必须可区分,回滚排查时才
    /// 不会误动 entries 面。
    #[error("workflow storage error: {0}")]
    WorkflowStorage(String),
}

/// 从通用向量存储错误转换 — 保留 Wiki 边界既有错误变体。
impl From<VectorError> for WikiError {
    fn from(err: VectorError) -> Self {
        match err {
            VectorError::BlockingJoin(join) => Self::BlockingJoinError(join),
            other => Self::VectorIndexError(other.to_string()),
        }
    }
}

/// 从 serde_json 错误转换 — tags 序列化/反序列化失败
impl From<serde_json::Error> for WikiError {
    fn from(err: serde_json::Error) -> Self {
        Self::SerializationError(format!("json: {err}"))
    }
}

/// SQLite 忙/锁判定 —— `SQLITE_BUSY`(5) / `SQLITE_LOCKED`(6) 的类型化形态。
///
/// WHY 用 [`rusqlite::ErrorCode`] 而非比较魔数 5/6：libsqlite3-sys 的
/// `Error::new(result_code)` 先做 `result_code & 0xff` 再映射枚举，故**扩展码**
/// （如 `SQLITE_BUSY_SNAPSHOT` / `SQLITE_LOCKED_SHAREDCACHE`）也落进
/// `DatabaseBusy` / `DatabaseLocked`；直接比魔数会漏掉整族扩展码，把「另一个
/// 写者正持有锁」误判成不可重试的确定性损坏。
///
/// WHY 当前无调用点却保留：裁决后**全部** `DatabaseError`（含忙/锁）都判
/// `Transient`，与改动前 `wiki_workflow_error` 的既有信封一致，分类面因此不再
/// 需要按忙/锁分流。本函数保留为「按类型化 `ErrorCode` 判定」的唯一实现，供
/// 后续在独立 ADR 下恢复分流时复用；删除它或把它改成比较 5/6 魔数都会丢掉
/// 扩展码覆盖，故只标注、不删。
#[allow(dead_code)]
fn is_sqlite_busy(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// L5 错误分类契约（W-V7 P3 / spec §5.2.1）。
///
/// # WHY 分类基线以「改动前的既有信封」为权威
/// 本实现是**事后**收敛的分类面：改动前 `workflow/handler.rs` 的私有映射
/// `wiki_workflow_error` 已把每个变体钉死在一个 `WorkflowError` 信封上，并有
/// 既有测试断言（`workflow/handler.rs` 的
/// `wiki_workflow_error_classifies_deterministic_failures_as_non_retryable`，
/// 以及 `tests/hnsw_rebuild_invariants.rs` / `tests/hnsw_rebuild_scale.rs` 的
/// 「WHY 期望 `Permanent`（ADR-359 D-15）」段）。分类若与既有信封互斥，等于
/// 在没有 ADR 的情况下单方面改动 L5→L0 的可观察语义，故**以既有信封为准**：
///
/// - `HnswRebuildExhausted` → [`RetryClass::Permanent`]：变体 doc 明写「有界重试
///   耗尽且索引从未成功构建」；`tests/hnsw_rebuild_invariants.rs` 进一步写明
///   「内部 `MAX_REBUILD_ATTEMPTS` 有界重试已耗尽，外层再退避重试只是重放必然
///   失败的重建（应等写入静默后重新提交运行）」；`workflow/handler.rs` 的既有
///   测试断言其信封为 `WorkflowError::Permanent`（「重建 fail-closed 是闸门拒绝，
///   不是背压」）。判 Transient 会让 `RetryPolicy` 反复重放同一必然失败的重建。
/// - `DatabaseError`（**全部**，含忙/锁）/ `VectorIndexError` / `IoError` /
///   `EventBusError` → [`RetryClass::Transient`]：改动前 `wiki_workflow_error`
///   对这四个变体**无条件**走 `WorkflowError::Transient`。因此这里**不**按
///   [`is_sqlite_busy`] 分流——分流会把非忙/锁的 SQLite 失败从改动前的
///   `Transient` 翻成 `Permanent`，属语义变更。
/// - `WriteQueueFull` → [`RetryClass::Backpressure`]：有界写队列满而写线程**仍在
///   消费**，是显式背压信号；与 `WriteChannelClosed`（写线程已退出 = 终态）必须
///   分开，否则调用方会把终态当成可退避重试。
/// - `BlockingJoinError` → [`RetryClass::Transient`]：`spawn_blocking` 任务被取消
///   或 panic 属执行面抖动，换一次执行即可，与 SQLite 数据面无关。
/// - `WorkflowStorage` → [`RetryClass::Transient`]：审计库打开/迁移/落盘抖动，
///   与条目库错误归因独立（见变体 doc），可退避重试。
/// - 其余全部 → [`RetryClass::Permanent`]：语义/契约/数据类确定性失败，重放
///   必然同样被拒。零构造点的 `IoError` / `EventBusError` **保留分类但不删
///   变体**——删除属破坏性 API 变更，须独立 ADR。
///
/// # WHY `retry_class()` 不等于信封映射
/// [`RetryClass`] 只有五个分类，**无法表达 `WorkflowError::InvalidInput`**；而
/// `InvalidInput` / `SearchInputTooLong` / `SearchLimitExceeded` /
/// `EmbeddingDimensionMismatch` 四个变体的既有信封正是 `InvalidInput`。因此
/// `retry_class()` 只提供**调度重试建议**，信封映射的唯一真值源是
/// `workflow/error_map.rs::wiki_error_to_workflow`（逐变体保留旧信封）。
///
/// # WHY `error_code()` 是逐变体字面量
/// 审计/指标聚合按错误码分桶；用 `format!` 动态生成会让码随文案演进漂移，
/// 历史面板静默断链。故每个变体一个 `&'static str` 字面量，编译期固定。
impl ClassifiedError for WikiError {
    fn retry_class(&self) -> RetryClass {
        match self {
            Self::WriteQueueFull { .. } => RetryClass::Backpressure,
            // 存储/执行抖动：与改动前 `wiki_workflow_error` 的 `Transient` 信封一致
            Self::BlockingJoinError(_)
            | Self::DatabaseError(_)
            | Self::VectorIndexError(_)
            | Self::IoError(_)
            | Self::EventBusError(_)
            | Self::WorkflowStorage(_) => RetryClass::Transient,
            Self::InvalidInput(_)
            | Self::IdempotencyConflict(_)
            | Self::SchemaMigration(_)
            | Self::CountOverflow { .. }
            | Self::SensitiveContent(_)
            | Self::HnswRebuildExhausted { .. }
            | Self::EmbeddingDimensionMismatch { .. }
            | Self::InvalidEmbedding { .. }
            | Self::TemporalStateRegression { .. }
            | Self::Json1Unavailable { .. }
            | Self::EntryNotFound(_)
            | Self::AnchorDangling(_)
            | Self::CorruptEntry { .. }
            | Self::SerializationError(_)
            | Self::WriteChannelClosed
            | Self::SearchInputTooLong { .. }
            | Self::SearchLimitExceeded { .. } => RetryClass::Permanent,
        }
    }

    fn error_code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "wiki.invalid_input",
            Self::IdempotencyConflict(_) => "wiki.idempotency_conflict",
            Self::DatabaseError(_) => "wiki.database_error",
            Self::SchemaMigration(_) => "wiki.schema_migration",
            Self::CountOverflow { .. } => "wiki.count_overflow",
            Self::SensitiveContent(_) => "wiki.sensitive_content",
            Self::VectorIndexError(_) => "wiki.vector_index_error",
            Self::HnswRebuildExhausted { .. } => "wiki.hnsw_rebuild_exhausted",
            Self::EmbeddingDimensionMismatch { .. } => "wiki.embedding_dimension_mismatch",
            Self::InvalidEmbedding { .. } => "wiki.invalid_embedding",
            Self::TemporalStateRegression { .. } => "wiki.temporal_state_regression",
            Self::Json1Unavailable { .. } => "wiki.json1_unavailable",
            Self::EntryNotFound(_) => "wiki.entry_not_found",
            Self::AnchorDangling(_) => "wiki.anchor_dangling",
            Self::CorruptEntry { .. } => "wiki.corrupt_entry",
            Self::SerializationError(_) => "wiki.serialization_error",
            Self::IoError(_) => "wiki.io_error",
            Self::BlockingJoinError(_) => "wiki.blocking_join_error",
            Self::WriteChannelClosed => "wiki.write_channel_closed",
            Self::WriteQueueFull { .. } => "wiki.write_queue_full",
            Self::SearchInputTooLong { .. } => "wiki.search_input_too_long",
            Self::SearchLimitExceeded { .. } => "wiki.search_limit_exceeded",
            Self::EventBusError(_) => "wiki.event_bus_error",
            Self::WorkflowStorage(_) => "wiki.workflow_storage",
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_database_error_display() {
        let io_err = rusqlite::Error::InvalidParameterName("bad".into());
        let wiki_err: WikiError = io_err.into();
        assert!(wiki_err.to_string().contains("database error"));
    }

    #[test]
    fn test_vector_index_error_display() {
        let e = WikiError::VectorIndexError("dim mismatch".into());
        assert!(e.to_string().contains("dim mismatch"));
    }

    #[test]
    fn test_entry_not_found_display() {
        let e = WikiError::EntryNotFound("e-123".into());
        assert!(e.to_string().contains("e-123"));
    }

    #[test]
    fn test_serialization_error_from_json() {
        let json_err = serde_json::from_str::<Vec<String>>("not json").unwrap_err();
        let wiki_err: WikiError = json_err.into();
        assert!(matches!(wiki_err, WikiError::SerializationError(_)));
    }

    #[test]
    fn test_io_error_from() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        let wiki_err: WikiError = io_err.into();
        assert!(matches!(wiki_err, WikiError::IoError(_)));
    }
}
