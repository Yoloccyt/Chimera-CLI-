//! Repo Wiki 核心类型 — WikiEntry 与 WikiConfig
//!
//! 对应架构层:L5 Knowledge
//! 对应创新点:ISCM(Inter-Shared Cross Module,跨层共享索引)
//!
//! # 类型职责
//! - `WikiEntry`:Wiki 条目,含标题、内容、标签、嵌入向量、时间戳
//! - `WikiConfig`:Wiki 存储配置,含数据库路径、向量维度、WAL 开关

use serde::{Deserialize, Serialize};

pub use nexus_contracts::knowledge::WikiEntry;

use crate::error::WikiError;
use crate::search::HybridSearchConfig;

#[cfg(test)]
use chrono::Utc;

/// 只读连接池大小上界。
///
/// WHY 64:SQLite WAL 单写者模型下,更多读连接不会提升吞吐,只会放大文件
/// 句柄与内存开销;该值取连接数惯例的保守上界,同时为高并发读留出余量。
pub const MAX_READ_POOL_SIZE: usize = 64;

/// 有界写队列容量上界。
///
/// WHY 65_536:与同仓 `gsoe_evolution::config::MAX_ROLLOUT_COUNT` 的既有
/// 上界先例对齐,防止配置错误导致 mpsc 预分配失控(OOM)。
pub const MAX_WRITE_QUEUE_CAPACITY: usize = 65_536;

/// 嵌入向量维度上界。
///
/// WHY 4096:全仓现网已知维度为 CLV 512(`nexus_core::CLV::DIMENSION`)、
/// nmc-encoder TextPerceptor ONNX 路径 384、字节频率降级 `text_dim`(默认 256);
/// 4096 = 8 × CLV 维度,给未来更大编码器留出余量,同时把「配置笔误」挡在
/// 数量级之外。检索确认仓内**无既有维度上界常量**(`nexus-core` 只有
/// `CLV::DIMENSION = 512` 这一个定值,`nmc-encoder` 只校验 `text_dim > 0` 与
/// `clv_dim == 512`,`nexus-compute::HnswStore::with_dim` 接受任意 `usize`),
/// 故此处新建上界而非复用。
///
/// WHY 需要上界:HNSW 每个条目按 `dim × 4B(f32)` 落向量载荷,再叠加
/// 每层邻接表(约 `2 × M × 4B`)。在默认 `max_elements = 10_000` 下,4096 维
/// 约 164 MB 向量载荷 —— 已是本 crate 规模下的重配置;若维度被笔误写成
/// 5 万级(少打一位数字),同一索引的向量载荷会线性放大到 GB 级,把
/// 「配置写错」变成「建图期 OOM / 进程被系统杀掉」,且失效点远晚于配置
/// 加载,排障成本极高。上界把这类错误在 `validate()` 处 fail-closed 拦下。
pub const MAX_VECTOR_DIM: usize = 4096;

/// HNSW 每层最大连接数(M)上界。
///
/// WHY 64:`HnswConfig` 文档记论文推荐 M ∈ [16, 48],64 已是推荐区间的两倍
/// 上限;再大只会让邻接表内存与建图耗时非线性增长,而召回收益已被 ef 参数
/// 覆盖。WHY 私有:该上界只服务 `WikiConfig::validate`,不是配置面可调项,
/// 不应被外部当作契约常量引用。
const MAX_HNSW_MAX_NB_CONNECTION: usize = 64;

/// HNSW 最大层级上界。
///
/// WHY 64:层级数随 `max_elements` 的对数增长,默认 10_000 条目下理论层数
/// 远小于此;64 是「层级被笔误放大」的拦截线,不约束正常规模索引。
const MAX_HNSW_MAX_LAYER: usize = 64;

/// HNSW ef 参数(构建/搜索候选集宽度)上界。
///
/// WHY 4096:论文推荐 `ef_construction ∈ [100, 500]`、自适应 `ef_search` 三档
/// 为 50/100/200,4096 已是推荐上界的 8 倍;超出该量级时搜索退化为近似全表
/// 扫描(延迟线性上升),且候选集内存随 ef 线性增长。
const MAX_HNSW_EF: usize = 4096;

/// Wiki 存储配置 — 控制数据库路径、向量维度、WAL 模式与读连接池
///
/// 默认配置:
/// - `db_path`: "wiki.db"(当前目录)
/// - `vector_dim`: 512(与 CLV 对齐)
/// - `wal_enabled`: true(WAL 模式提升并发读写性能)
/// - `read_pool_size`: 2(只读连接池默认大小,配合 WAL 实现并发读)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiConfig {
    /// SQLite 数据库文件路径
    pub db_path: std::path::PathBuf,
    /// 嵌入向量维度(默认 512,与 nexus_core::CLV::DIMENSION 对齐)
    ///
    /// WHY(P1-1):接入 NMC 语义编码后,条目嵌入可能为 384 维(ONNX)或
    /// text_dim 维(字节频率降级)。`vector_dim` 必须与条目生成路径的
    /// 嵌入维度一致,否则 HNSW 索引维度不匹配。
    pub vector_dim: usize,
    /// 是否启用 WAL 模式(默认 true)
    pub wal_enabled: bool,
    /// 只读连接池大小(默认 2)
    ///
    /// WHY:SQLite WAL 允许一个写入者与多个读取者并发;
    /// 独立的只读 Connection 绕过 `Mutex` 串行,使读查询真正并行。
    #[serde(default = "default_read_pool_size")]
    pub read_pool_size: usize,

    /// 是否启用 FTS5 全文索引(默认 true)
    ///
    /// WHY:FTS5 提供 O(log n) 全文检索,在大规模文档库(1000+)场景下
    /// 显著优于 LIKE 全表扫描。某些环境(嵌入式平台、旧版 SQLite)可能
    /// 不支持 FTS5,此时 `init_fts_table` 检测失败后自动降级到 LIKE,
    /// 保证功能可用性。显式设为 false 可强制走 LIKE 路径(兼容性/测试)。
    #[serde(default = "default_fts_enabled")]
    pub fts_enabled: bool,

    /// HNSW 索引参数(P2-5 配置化,默认使用 HnswConfig::default)
    ///
    /// WHY:原 HNSW 参数(M/ef_construction/ef_search 等)硬编码为常量,
    /// 无法通过配置调优。P2-5 提升为可配置项,支持不同规模/精度需求的场景。
    #[serde(default)]
    pub hnsw: HnswConfig,

    /// RAG 混合检索融合配置(v2.9.0-omega,Task 3)
    ///
    /// 控制 HNSW(dense)与 FTS5(sparse)检索结果的 RRF 融合参数。
    /// 默认使用 `HybridSearchConfig::default()`(rrf_k=60,dense/sparse 等权)。
    ///
    /// WHY `#[serde(default)]`:旧配置文件(无 hybrid_search 段)反序列化为
    /// 默认值,不破坏现有持久化数据与测试。
    #[serde(default)]
    pub hybrid_search: HybridSearchConfig,

    /// 写队列容量(L5 重构计划 Task 1,D-04 有界写通道;默认 1024)
    ///
    /// WHY:旧实现用无界 `std::sync::mpsc`,写入快于写线程消费时命令无限
    /// 堆积,内存不可控。有界队列 + 满显式拒绝(`WikiError::WriteQueueFull`)
    /// 把背压变成可观测、可调的错误信号。
    ///
    /// WHY 默认值 1024:初版估值(写线程单事务微秒级,1024 深度足以吸收
    /// 突发),**待基准校准(Task 12 收口时定稿)**。
    #[serde(default = "default_write_queue_capacity")]
    pub write_queue_capacity: usize,
}

/// 默认读连接池大小 — 与 `WikiConfig::default` 保持一致
const fn default_read_pool_size() -> usize {
    2
}

/// 默认 FTS5 启用状态 — 与 `WikiConfig::default` 保持一致
const fn default_fts_enabled() -> bool {
    true
}

/// 默认写队列容量 — 初版估值,待基准校准(Task 12 收口时定稿)
const fn default_write_queue_capacity() -> usize {
    1024
}

/// HNSW 索引参数配置 — 控制 ANN 检索的精度/速度/内存权衡
///
/// P2-5: 将原硬编码常量提升为可配置项,支持通过 WikiConfig 调参。
///
/// # 参数说明(参考 HNSW 论文 Malkov & Yashunin 2016)
/// - `max_nb_connection`(M):每层最大连接数,控制图连通性。M↑ → 召回率↑ 内存↑。
///   论文推荐 M ∈ [16, 48],默认 16。
/// - `max_elements`:预分配容量提示(非硬性限制),仅优化内存分配。默认 10000。
/// - `max_layer`:最大层级,控制层次结构深度。默认 16。
/// - `ef_construction`:构建时 ef 参数,控制索引构建质量。ef↑ → 精度↑ 构建耗时↑。
///   论文推荐 ef_construction ∈ [100, 500],默认 200。
/// - `ef_search`:搜索时 ef 参数,控制搜索宽度,必须 > k。ef↑ → 召回率↑ 延迟↑。
///   **自适应模式**(`None`,默认):根据索引规模动态调整
///   (<10K → 50 / 10K-100K → 100 / >100K → 200),保证 >95% 召回率。
///   **显式模式**(`Some(n)`):用户指定固定值,适用于已知规模的调优。
///
/// # 向后兼容
/// 所有字段使用 `#[serde(default)]`,旧配置文件(无 hnsw 段)反序列化为默认值。
/// `ef_search` 字段为 `Option<usize>`:
/// - 旧配置文件中 `ef_search: 50` 反序列化为 `Some(50)`(显式模式)
/// - 缺失字段反序列化为 `None`(自适应模式,与 Default 一致)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HnswConfig {
    /// 每层最大连接数(M 参数),控制图连通性
    pub max_nb_connection: usize,
    /// 预分配容量提示(非硬性限制,仅优化分配)
    pub max_elements: usize,
    /// 最大层级,控制层次结构深度
    pub max_layer: usize,
    /// 构建时 ef 参数,控制索引构建质量
    pub ef_construction: usize,
    /// 搜索时 ef 参数,控制搜索宽度(必须 > k)
    ///
    /// WHY Option<usize>(v2.9.0-omega 自适应):
    /// - `None`(默认)= 自适应模式,根据索引规模动态调整 ef_search,
    ///   解决 100K+ 规模下固定 ef=50 召回率 <95% 的问题
    /// - `Some(n)` = 用户显式指定,适用于已知规模的调优场景
    ///
    /// 自适应档位见 `nexus-compute` 的 `adaptive_ef_search`（`HnswStore` 内部）:
    /// <10K → 50 / 10K-100K → 100 / ≥100K → 200。该函数是计算面私有实现细节，
    /// 此处只描述可观察档位，不把它当作 repo-wiki 可调用的公开 API。
    #[serde(default)]
    pub ef_search: Option<usize>,
}

impl Default for HnswConfig {
    fn default() -> Self {
        Self {
            max_nb_connection: 16,
            max_elements: 10_000,
            max_layer: 16,
            ef_construction: 200,
            // WHY None(自适应模式):默认根据索引规模动态调整 ef_search,
            // <10K 时返回 50,与原固定值 50 行为一致(向后兼容)
            ef_search: None,
        }
    }
}

impl HnswConfig {
    /// 创建自定义 HNSW 参数配置
    ///
    /// `ef_search` 参数内部转为 `Some(ef_search)`(显式模式)。
    /// 若需自适应模式,使用 `HnswConfig::default()` 后修改其他字段,
    /// 或直接构造结构体字面量 `ef_search: None`。
    pub fn new(
        max_nb_connection: usize,
        max_elements: usize,
        max_layer: usize,
        ef_construction: usize,
        ef_search: usize,
    ) -> Self {
        Self {
            max_nb_connection,
            max_elements,
            max_layer,
            ef_construction,
            // WHY 转 Some:保留 usize 签名向后兼容现有调用方,
            // 显式指定的 ef_search 不走自适应路径
            ef_search: Some(ef_search),
        }
    }
}

impl WikiConfig {
    /// 校验资源边界 — 非法值显式拒绝(fail-closed),不做静默 clamp。
    ///
    /// WHY:读池为 0 会导致读路径无连接可用,写队列容量为 0 会使 tokio
    /// mpsc 退化为 rendezvous 语义;两者又都可能因配置笔误变成超大值,
    /// 造成连接句柄耗尽或队列预分配 OOM。`WikiStore::open_with_config`
    /// 在打开任何连接前调用本方法,保证所有 open 路径都无法绕过。
    ///
    /// WHY 校验 `vector_dim`:0 维向量会让 HNSW 建图与余弦相似度计算失去
    /// 定义(除零/空集),表现为建图期 panic 或全零相似度;超大维度则是
    /// 配置笔误放大 HNSW 内存的主通道(见 [`MAX_VECTOR_DIM`])。两者都
    /// 必须在打开任何连接前显式拒绝。
    ///
    /// WHY 校验 `hnsw`:M/层级为 0 会让图退化为孤立点(召回恒空),ef 为 0
    /// 会让构建/搜索候选集为空;超大 M/ef 则把建图耗时与内存推离可预期
    /// 区间。`ef_search = None` 是**自适应模式**(既有合法语义),不校验。
    ///
    /// WHY **不**校验 `hnsw.max_elements`:该字段语义是「预分配容量提示,
    /// 非硬性限制」(见 `HnswConfig` 字段文档),加界会把超范围行为变更
    /// 引入本批次,超出 spec 授权面。
    pub fn validate(&self) -> Result<(), WikiError> {
        if !(1..=MAX_READ_POOL_SIZE).contains(&self.read_pool_size) {
            return Err(WikiError::InvalidInput(format!(
                "read_pool_size 必须在 1..={MAX_READ_POOL_SIZE} 范围内,实际为 {}",
                self.read_pool_size
            )));
        }
        if !(1..=MAX_WRITE_QUEUE_CAPACITY).contains(&self.write_queue_capacity) {
            return Err(WikiError::InvalidInput(format!(
                "write_queue_capacity 必须在 1..={MAX_WRITE_QUEUE_CAPACITY} 范围内,实际为 {}",
                self.write_queue_capacity
            )));
        }
        if !(1..=MAX_VECTOR_DIM).contains(&self.vector_dim) {
            return Err(WikiError::InvalidInput(format!(
                "vector_dim 必须在 1..={MAX_VECTOR_DIM} 范围内,实际为 {}",
                self.vector_dim
            )));
        }
        let hnsw = &self.hnsw;
        if !(1..=MAX_HNSW_MAX_NB_CONNECTION).contains(&hnsw.max_nb_connection) {
            return Err(WikiError::InvalidInput(format!(
                "hnsw.max_nb_connection 必须在 1..={MAX_HNSW_MAX_NB_CONNECTION} 范围内,实际为 {}",
                hnsw.max_nb_connection
            )));
        }
        if !(1..=MAX_HNSW_MAX_LAYER).contains(&hnsw.max_layer) {
            return Err(WikiError::InvalidInput(format!(
                "hnsw.max_layer 必须在 1..={MAX_HNSW_MAX_LAYER} 范围内,实际为 {}",
                hnsw.max_layer
            )));
        }
        if !(1..=MAX_HNSW_EF).contains(&hnsw.ef_construction) {
            return Err(WikiError::InvalidInput(format!(
                "hnsw.ef_construction 必须在 1..={MAX_HNSW_EF} 范围内,实际为 {}",
                hnsw.ef_construction
            )));
        }
        // WHY 只校验 Some 分支:`None` = 自适应模式,由索引规模动态定档
        // (`HnswConfig::ef_search` 字段文档),是既有合法语义,不得拒绝。
        if let Some(ef_search) = hnsw.ef_search {
            if !(1..=MAX_HNSW_EF).contains(&ef_search) {
                return Err(WikiError::InvalidInput(format!(
                    "hnsw.ef_search 必须在 1..={MAX_HNSW_EF} 范围内(或置 None 走自适应),实际为 {ef_search}"
                )));
            }
        }
        Ok(())
    }
}

impl Default for WikiConfig {
    fn default() -> Self {
        Self {
            db_path: std::path::PathBuf::from("wiki.db"),
            vector_dim: 512,
            wal_enabled: true,
            read_pool_size: default_read_pool_size(),
            fts_enabled: default_fts_enabled(),
            hnsw: HnswConfig::default(),
            hybrid_search: HybridSearchConfig::default(),
            write_queue_capacity: default_write_queue_capacity(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_wiki_entry_new_auto_timestamps() {
        let before = Utc::now();
        let entry = WikiEntry::new("e-1", "标题", "内容", vec!["t".into()], vec![0.0; 512]);
        let after = Utc::now();
        assert_eq!(entry.entry_id, "e-1");
        assert_eq!(entry.title, "标题");
        assert_eq!(entry.content, "内容");
        assert_eq!(entry.tags, vec!["t".to_string()]);
        assert_eq!(entry.embedding.len(), 512);
        assert!(entry.created_at >= before);
        assert!(entry.created_at <= after);
        assert_eq!(entry.created_at, entry.updated_at);
    }

    #[test]
    fn test_wiki_config_default() {
        let config = WikiConfig::default();
        assert_eq!(config.db_path, std::path::PathBuf::from("wiki.db"));
        assert_eq!(config.vector_dim, 512);
        assert!(config.wal_enabled);
        assert_eq!(config.read_pool_size, 2);
    }

    #[test]
    fn test_write_queue_capacity_default_and_backward_compat() {
        // 默认值 1024(初版估值,待基准校准;Task 12 收口时定稿)
        assert_eq!(WikiConfig::default().write_queue_capacity, 1024);
        assert_eq!(WikiConfig::with_path("wiki.db").write_queue_capacity, 1024);
        // 旧配置文件(无 write_queue_capacity 段)反序列化为默认值
        let old_json = r#"{
            "db_path": "wiki.db",
            "vector_dim": 512,
            "wal_enabled": true,
            "read_pool_size": 2,
            "fts_enabled": true
        }"#;
        let config: WikiConfig = serde_json::from_str(old_json).unwrap();
        assert_eq!(config.write_queue_capacity, 1024);
    }

    #[test]
    fn test_hnsw_config_default_ef_search_is_none() {
        assert_eq!(HnswConfig::default().ef_search, None);
    }

    #[test]
    fn test_hnsw_config_new_ef_search_is_some() {
        let config = HnswConfig::new(16, 10_000, 16, 200, 150);
        assert_eq!(config.ef_search, Some(150));
    }

    #[test]
    fn test_ef_search_serde_roundtrip() {
        let config_some = HnswConfig::new(16, 10_000, 16, 200, 120);
        let json = serde_json::to_string(&config_some).unwrap();
        let restored: HnswConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.ef_search, Some(120));

        let config_none = HnswConfig::default();
        let json = serde_json::to_string(&config_none).unwrap();
        let restored: HnswConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.ef_search, None);
    }

    #[test]
    fn test_ef_search_backward_compatibility_with_int() {
        let old_json = r#"{
            "max_nb_connection": 16,
            "max_elements": 10000,
            "max_layer": 16,
            "ef_construction": 200,
            "ef_search": 50
        }"#;
        let config: HnswConfig = serde_json::from_str(old_json).unwrap();
        assert_eq!(config.ef_search, Some(50));
    }

    #[test]
    fn test_ef_search_missing_field_defaults_to_none() {
        let json = r#"{
            "max_nb_connection": 16,
            "max_elements": 10000,
            "max_layer": 16,
            "ef_construction": 200
        }"#;
        let config: HnswConfig = serde_json::from_str(json).unwrap();
        assert_eq!(config.ef_search, None);
    }

    #[test]
    fn test_wiki_entry_serde_roundtrip() {
        let entry = WikiEntry::new(
            "e-1",
            "标题",
            "内容",
            vec!["t1".into(), "t2".into()],
            vec![0.5; 512],
        );
        let json = serde_json::to_string(&entry).unwrap();
        let restored: WikiEntry = serde_json::from_str(&json).unwrap();
        assert_eq!(entry, restored);
    }
}
