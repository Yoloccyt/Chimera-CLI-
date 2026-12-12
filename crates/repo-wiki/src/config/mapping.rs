//! L5 配置映射面 —— 由纯数据入参构造 `WikiConfig` 并 fail-closed 校验。
//!
//! 对应架构层:L5 Knowledge
//!
//! # 为什么存在
//! 外部装配面(L10)需要把自身的配置段翻译成 `WikiConfig`,但 L5 **不得**依赖
//! L10 类型(§2.2 依赖铁律:向上依赖绝对禁止)。`WikiConfigParts` 是这条边界的
//! 纯数据载体:字段与 `WikiConfig` 一一对应,零 L10 类型、零 IO、零环境读取,
//! 因此映射与校验可以被纯函数地单测,也可以被任意上层复用。
//!
//! # 为什么不直接暴露 `WikiConfig` 字段
//! `WikiConfig` 的字段全公开,调用方可以绕过 `validate()` 直接构造再交给
//! `WikiStore::open_with_config`(该路径会兜底校验)。`from_parts` 把「构造 +
//! 校验」绑成一步,让映射点自身就是 fail-closed 的,不必依赖下游记得调用
//! `validate()`。

use std::path::PathBuf;

use crate::error::WikiError;
use crate::search::HybridSearchConfig;
use crate::types::{HnswConfig, WikiConfig};

/// L5 配置映射入参 —— 纯数据载体,不含任何 L10 类型。
///
/// 字段与 [`WikiConfig`] 逐项对应;`from_parts` 只做「搬运 + 校验」,不做任何
/// 默认值补全或静默修正 —— 入参即结果,非法入参一律显式失败。
///
/// # WHY 用具名结构而非 8 个位置参数
/// ① 8 个位置参数会触发 `clippy::too_many_arguments`(默认阈值 7);
/// ② 位置参数顺序写错在编译期不可见,而 `wal_enabled` 与 `fts_enabled` 同型、
/// `read_pool_size` 与 `write_queue_capacity` 同型,顺序错位是**静默**的语义错;
/// 具名字段把该类风险降到 0。
#[derive(Debug, Clone)]
pub struct WikiConfigParts {
    /// SQLite 数据库文件路径(原样落地,不做 `~` 展开等路径语义处理)。
    pub db_path: PathBuf,
    /// 嵌入向量维度,必须落在 `1..=MAX_VECTOR_DIM`(由 `validate()` 裁决)。
    pub vector_dim: usize,
    /// 是否启用 SQLite WAL 模式。
    pub wal_enabled: bool,
    /// 只读连接池大小,必须落在 `1..=MAX_READ_POOL_SIZE`。
    pub read_pool_size: usize,
    /// 是否启用 FTS5 全文索引(`false` 强制走 LIKE 降级路径)。
    pub fts_enabled: bool,
    /// HNSW 索引参数(M / 层级 / ef_construction / ef_search)。
    pub hnsw: HnswConfig,
    /// RAG 混合检索的 RRF 融合参数。
    pub hybrid_search: HybridSearchConfig,
    /// 有界写队列容量,必须落在 `1..=MAX_WRITE_QUEUE_CAPACITY`。
    pub write_queue_capacity: usize,
}

impl WikiConfig {
    /// 由入参构造配置并执行 fail-closed 校验(**必须**调用 `validate()`,不得绕过)。
    ///
    /// # 参数
    /// `parts` —— 已由调用方完成类型转换的配置入参(见 [`WikiConfigParts`])。
    ///
    /// # 返回
    /// - `Ok(config)`:入参全部合法,`config` 与 `parts` 逐字段相等。
    /// - `Err(WikiError::InvalidInput)`:任一边界越界。错误文案含实际值与允许
    ///   范围,便于直接定位到配置项。
    ///
    /// # 错误语义
    /// 纯函数:不读环境变量、不做 IO、不 panic。**不做静默 clamp** —— 越界值
    /// 不会被修正成边界值返回,一律显式失败。这是与重构前「`.max(1)` 静默降级」
    /// 行为的根本区别:配置写错必须看得见,而不是被悄悄改成另一个值后继续跑。
    pub fn from_parts(parts: WikiConfigParts) -> Result<WikiConfig, WikiError> {
        let config = WikiConfig {
            db_path: parts.db_path,
            vector_dim: parts.vector_dim,
            wal_enabled: parts.wal_enabled,
            read_pool_size: parts.read_pool_size,
            fts_enabled: parts.fts_enabled,
            hnsw: parts.hnsw,
            hybrid_search: parts.hybrid_search,
            write_queue_capacity: parts.write_queue_capacity,
        };
        config.validate()?;
        Ok(config)
    }
}
