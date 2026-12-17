//! Wiki 存储层 — SQLite 持久化与结构化检索(`WikiStore` 公开门面)
//!
//! 对应架构层:L5 Knowledge
//!
//! # 子模块划分(L5 重构计划 Task 4 拆分映射)
//! - [`store::reads`](reads.rs):读路径 — 精确读取、`list_*` 有界检索、
//!   全文检索(单 SQL Current-only 物化,D-12)、混合检索编排
//!   (sparse/dense `tokio::join!` 并行,D-11;RRF 权重 fail-closed)。
//! - [`store::writes`](writes.rs):写路径门面 — 入口校验、变更集指纹、
//!   有界队列入队、await 回执(写事务与提交后效应在 `store::writer`)。
//! - [`store::hnsw`](hnsw.rs):HNSW 惰性 dense 索引 — 行快照(释放读连接,
//!   D-10)→ 阻塞线程建图 → 取消哨兵/epoch 校验/单调 CAS 三重闸门发布。
//! - [`store::model`](model.rs) / [`store::writer`](writer.rs) /
//!   [`store::ingest`](ingest.rs):Task 1/2/3 已落地的写通道模型、
//!   写线程内核与 Quest 原子沉淀(本任务原样保留)。
//!
//! # 设计要点
//! - **写线程分离**:所有写操作(insert/delete/anchor 变更)通过**有界**
//!   `tokio::sync::mpsc`(容量 = `WikiConfig::write_queue_capacity`)发送到
//!   专用 `std::thread` 持有的单一 `Connection`,由该线程串行执行。
//!   这样消除了写操作之间的锁竞争,并保证写顺序;队列满时显式拒绝
//!   (`WikiError::WriteQueueFull`,D-04 背压可观测),绝不无界堆积。
//! - **提交边界同一性(D-01,L5 重构计划 Task 1 / ADR-349 DEC-L5-09 决策 4)**:
//!   SQLite 事务提交与其派生状态(HNSW epoch、条目计数 gauge、
//!   `WikiUpdated` 事件)由写线程在**同一提交后路径**内应用——先效应、
//!   后回执;调用方 future 不再触碰任何派生状态,取消最多导致「结果未知」,
//!   DB 与派生状态永不分叉。实现见 `store::writer` 模块,
//!   `store::model` 定义 `WriteOp`/`WriteEffect`/`WriteOutcome`。
//! - **读连接池并发**:配置 `read_pool_size` 个独立只读 `Connection`,用
//!   `Arc<AtomicUsize>` round-robin 选取(池级共享计数器：所有 clone 共用同一份),
//!   再在 `spawn_blocking` 中上锁查询。
//! - **spawn_blocking 包装所有 SQLite 读操作**(C-01 修复):
//!   SQLite 查询是同步阻塞 I/O,直接在 async 上下文中调用会阻塞 Tokio
//!   runtime 的工作线程。`spawn_blocking` 将阻塞操作转移到专用阻塞线程池,
//!   async runtime 可继续调度其他任务。
//! - WAL 模式:提升并发读写性能,适合"读多写少"的 Wiki 场景。
//! - tags 存储:JSON 字符串序列化,读取时反序列化。
//! - embedding 存储:BLOB(小端序 f32),读取时反序列化。
//! - 时间戳:ISO 8601 字符串,可读且可排序。
//!
//! # Schema
//! ```sql
//! CREATE TABLE IF NOT EXISTS entries (
//!     entry_id   TEXT PRIMARY KEY,
//!     title      TEXT NOT NULL,
//!     content    TEXT NOT NULL,
//!     tags       TEXT NOT NULL,       -- JSON 数组
//!     embedding  BLOB NOT NULL,       -- 512 * 4 字节(f32 LE)
//!     created_at TEXT NOT NULL,       -- ISO 8601
//!     updated_at TEXT NOT NULL
//! );
//! ```

use event_bus::EventBus;
use nexus_compute::HnswStore;
#[cfg(test)]
use rusqlite::params;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::mpsc;

use crate::fts::FtsCapability;
use crate::metrics::WikiMetrics;
use crate::store::model::WriteOp;
use crate::types::WikiConfig;

mod embed;
mod hnsw;
mod ingest;
mod model;
mod open;
mod ports_impl;
mod reads;
mod row;
mod validate;
mod writer;
mod writes;

pub(crate) use embed::{blob_to_embedding, decode_embedding_blob, embedding_to_blob};
use open::invalid_temporal_entry;
#[cfg(test)]
use open::{count_to_u32, ensure_json1_available};
pub(crate) use open::{CURRENT_ONLY_PREDICATE, TEMPORAL_TRIGGER_SQL};
use row::row_to_anchor;
use validate::{
    observe_corrupt_read, validate_embedding, validate_embedding_values, validate_entry_for_write,
    wiki_scan_policy,
};
pub(crate) use validate::{validate_idempotency_key, validate_search_input};

/// loom 模型检验专用受控出口 —— **仅 `RUSTFLAGS="--cfg loom"` 构建存在**，非 loom 构建零痕迹。
///
/// # 为什么需要它
/// `hnsw` 是 `store` 的**私有**子模块，`publish_protocol` / `PublishCounter` /
/// `PublishSlot` 在非 loom 构建下因此**外部不可达**（公开面零变化）。而发布协议的
/// 交错模型检验需要从 `tests/` 集成测试（独立 crate）复用**生产同一段**协议代码
/// （ADR-226 D1：模型与生产共用同一段实现，模型绿而生产红的鉴别力归零风险不允许）。
/// 本模块把同一组条目以 `#[cfg(loom)]` 门控再导出，**不复制协议、不改生产语义**。
///
/// # 为什么不在 `tests/` 重写协议副本
/// 副本会与生产实现分叉 ⇒ 模型证的是副本不是生产（ADR-226 D1 明确禁止）。
///
/// # 公开面
/// 非 loom 构建下本模块**不参与编译**；`store::hnsw` 保持私有 ⇒ 可达公开面零变化。
#[cfg(loom)]
#[doc(hidden)]
pub mod loom_api {
    pub use super::hnsw::{publish_protocol, PublishCounter, PublishSlot};
}

/// 显式归档原因 — 仅描述本次操作意图，不改变 Historical 的存储语义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveReason {
    /// 调用方显式归档。
    Explicit,
    /// 条目被后续条目取代。
    Superseded,
    /// 矛盾检测判定条目不再有效。
    Contradicted,
    /// 条目有效期结束。
    Expired,
    /// Current 条目写入或更新。
    Upsert,
}

/// 单次写入回执 — `changed=false` 表示幂等操作未改变存储状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteReceipt {
    /// 被写入的条目 ID。
    pub entry_id: String,
    /// 是否实际改变存储状态。
    pub changed: bool,
    /// 是否新建条目；更新已有条目时为 false。
    pub created: bool,
    /// 是否命中同一幂等键的历史回执；命中时不再次发布事件。
    pub replayed: bool,
    /// 本次操作原因。
    pub reason: ArchiveReason,
}

/// Wiki 存储器 — 封装 SQLite Connection,提供线程安全的条目 CRUD
///
/// 写操作通过专用写入线程序列化,读操作通过连接池并发执行。
/// `Clone` 共享同一个写入线程和读连接池,而不是创建新连接。
///
/// # 线程安全
/// - 写入线程:`std::thread` 持有单一 `Connection`,通过 `mpsc` 接收写命令。
/// - 读连接池:`Arc<Vec<Mutex<Connection>>>` 支持跨任务共享,
///   每个查询在 `spawn_blocking` 中短暂持锁。
/// - 所有 async fn 满足 `Send + 'static` 约束(架构红线)。
pub struct WikiStore {
    /// 写入命令发送端(有界 `tokio::sync::mpsc`,容量 =
    /// `WikiConfig::write_queue_capacity`;D-04)
    write_tx: mpsc::Sender<WriteOp>,
    /// 写入线程句柄 — 仅在最后一个 Clone 被 Drop 时才 join,
    /// 确保 SQLite 连接在线程退出前关闭,避免 Windows 上临时目录清理失败。
    writer_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    /// 只读连接池
    read_conns: Arc<Vec<Mutex<Connection>>>,
    /// 下一个使用的读连接索引(round-robin)
    /// 下一个使用的读连接索引(round-robin)——`Arc` 共享计数器
    ///
    /// WHY Arc 共享(ADR-359 D-8):`WikiStore::clone` 共享同一读连接池,若每个
    /// clone 各持独立计数器,N 个 clone 初始全部命中同一读连接,池级
    /// round-robin 不成立。此字段曾是 `WikiStore` 中唯一未用 Arc 共享的可变状态。
    next_reader: Arc<AtomicUsize>,
    /// 存储配置(运行时只读)
    config: WikiConfig,
    /// FTS5 全文索引可用性(运行时检测,决定 search_fulltext 查询路径)
    ///
    /// WHY:open 时检测一次,后续查询据此选择 MATCH 或 LIKE 路径。
    /// `Copy` 语义,clone 时复制;运行时不变。检测一次避免每次查询重复
    /// 探测虚拟表开销。若运行中 FTS5 表被外部删除,查询会显式返回数据库错误;
    /// 仅 tokenizer 能力缺失与 MATCH 语法不兼容才降级 LIKE。
    fts_capability: FtsCapability,
    /// Prometheus 监控指标(通过 Arc 在所有 clone 间共享)
    ///
    /// WHY Arc 共享:WikiStore::clone 共享同一写线程与读连接池,
    /// 指标也必须共享同一实例,否则不同 clone 的 gauge 值会不一致。
    metrics: Arc<WikiMetrics>,
    /// 惰性 HNSW dense 索引(P1-2 hybrid_query dense 通道)
    ///
    /// WHY RwLock<Option<Arc<...>>>:索引首次 dense 检索时才构建(惰性),
    /// 避免 open 时全量加载 embedding 的开销;`None` 表示尚未构建。
    /// 构建分「行快照(读连接)→ 阻塞线程建图」两段,见 `store::hnsw`。
    hnsw: Arc<RwLock<Option<Arc<HnswStore>>>>,
    /// HNSW 索引数据版本 — 写操作(insert/delete)后由写线程在提交后路径 `fetch_add(1)`
    ///
    /// WHY epoch 版本计数替代布尔脏标记(W0-F3,修复 lost-update):
    /// 旧实现的重建收尾"无条件 dirty=false"与并发写(store(true))竞争时,
    /// 会丢失该次写入的失效信号(dense 召回静默漏条目)。epoch 语义下,
    /// 重建只把"已构建版本号"推进到构建启动时观测到的版本;构建期间
    /// 新增的写入使版本号继续前移,下一次检索必然检测到
    /// `hnsw_epoch != hnsw_built_epoch` 而再次重建——失效信号不可能丢失。
    ///
    /// WHY 该断言成立:写侧前移用 `Release`、读侧读取用 `Acquire` 配对
    /// (writer.rs 的 `apply_effect` ↔ store/hnsw.rs 的快路径),使「读者看到
    /// epoch 前进」与「该次写入已提交」之间存在 happens-before。两侧皆
    /// `Relaxed` 时内存模型允许读到陈旧 epoch,失效信号会真的丢失。
    hnsw_epoch: Arc<AtomicUsize>,
    /// 内存索引最近一次重建所对应的数据版本(只增不减,`usize::MAX` = 从未构建)
    ///
    /// 发布经 epoch CAS 单调写入(见 `store::hnsw::publish_hnsw`):
    /// 已被更高版本占据即丢弃,杜绝旧图覆盖新状态。
    hnsw_built_epoch: Arc<AtomicUsize>,
    /// dense 索引重建单飞闸 — 并发 `hybrid_query` 只允许一个重建者
    ///
    /// WHY tokio::sync::Mutex(而非 std):锁需跨 `spawn_blocking` 的 await
    /// 持有(重建全程单飞),std::sync::MutexGuard 跨 await 违反 §4.4 反模式 1。
    hnsw_rebuild_lock: Arc<tokio::sync::Mutex<()>>,
    /// 可选事件总线插槽 — 写线程在提交后路径发布 `WikiUpdated` 前即时读取。
    ///
    /// WHY `Arc<Mutex<..>>` 插槽而非按值字段:发布已随 D-01 移入写线程,
    /// 而 `with_event_bus` 在 `open_with_config` 之后注入,写线程必须即时可见;
    /// 短临界区(克隆出一个 `EventBus` 句柄)不跨 `.await`,无 §4.4 反模式 1 风险。
    bus: Arc<Mutex<Option<EventBus>>>,
}

impl Clone for WikiStore {
    fn clone(&self) -> Self {
        Self {
            write_tx: self.write_tx.clone(),
            writer_handle: Arc::clone(&self.writer_handle),
            read_conns: Arc::clone(&self.read_conns),
            next_reader: Arc::clone(&self.next_reader),
            config: self.config.clone(),
            fts_capability: self.fts_capability,
            metrics: Arc::clone(&self.metrics),
            hnsw: Arc::clone(&self.hnsw),
            hnsw_epoch: Arc::clone(&self.hnsw_epoch),
            hnsw_built_epoch: Arc::clone(&self.hnsw_built_epoch),
            hnsw_rebuild_lock: Arc::clone(&self.hnsw_rebuild_lock),
            bus: Arc::clone(&self.bus),
        }
    }
}

impl Drop for WikiStore {
    fn drop(&mut self) {
        // 关闭发送端,写入线程的 blocking_recv 会返回 None,从而退出循环。
        // 用一个一次性 dummy 发送端替换原发送端(tokio Sender 无空构造)。
        let (dummy_tx, _dummy_rx) = mpsc::channel(1);
        drop(std::mem::replace(&mut self.write_tx, dummy_tx));

        // 只有当前是最后一个持有 store 的实例(包括所有 clone)时才 join 线程,
        // 避免 clone 仍存活时提前关闭底层 Connection。
        if Arc::strong_count(&self.writer_handle) == 1 {
            if let Ok(mut guard) = self.writer_handle.lock() {
                if let Some(handle) = guard.take() {
                    let _ = handle.join();
                }
            }
        }
    }
}

/// Quest 原子沉淀回执(Task 3 / §3.6)— 真实写入的条目数与锚点数。
pub use ingest::IngestSummary;
/// 单次稀疏检索的默认物化上限；与 L0 知识契约共享同一常量。
pub use nexus_contracts::knowledge::MAX_SEARCH_LIMIT;
/// 稀疏查询输入上限(Unicode 标量值)。
pub const MAX_SEARCH_QUERY_CHARS: usize = 1024;

/// list 类查询的默认物化上限(D-13);读路径有界变体的默认档。
pub use reads::DEFAULT_LIST_LIMIT;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod count_conversion_tests {
    use super::count_to_u32;
    use crate::WikiError;

    #[test]
    fn count_conversion_preserves_normal_values() {
        assert_eq!(count_to_u32(0).unwrap(), 0);
        assert_eq!(count_to_u32(100_000).unwrap(), 100_000);
        assert_eq!(count_to_u32(u32::MAX as i64).unwrap(), u32::MAX);
    }

    #[test]
    fn count_conversion_rejects_negative_and_overflow_without_truncation() {
        for count in [-1, u32::MAX as i64 + 1] {
            let error = count_to_u32(count).unwrap_err();
            assert!(
                matches!(error, WikiError::CountOverflow { count: actual } if actual == count),
                "必须保留原始计数用于诊断；实测 {error:?}"
            );
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, deprecated)]
mod tests {
    use super::*;
    use crate::error::WikiError;
    use crate::store::writer;
    use crate::types::WikiEntry;
    use nexus_contracts::{TemporalMeta, TransitionType};
    use rusqlite::TransactionBehavior;
    use std::sync::atomic::Ordering;

    #[test]
    fn a3_json1_unavailable_is_an_explicit_error() {
        use rusqlite::hooks::{AuthAction, Authorization};

        let mut conn = Connection::open_in_memory().unwrap();
        conn.authorizer(Some(
            |context: rusqlite::hooks::AuthContext<'_>| match context.action {
                AuthAction::Function { function_name }
                    if function_name.eq_ignore_ascii_case("json_extract") =>
                {
                    Authorization::Deny
                }
                _ => Authorization::Allow,
            },
        ))
        .unwrap();

        let err = ensure_json1_available(&conn).unwrap_err();
        assert!(
            matches!(err, WikiError::Json1Unavailable { ref reason } if reason.contains("not authorized")),
            "JSON1 缺失必须返回显式错误: {err:?}"
        );
    }

    #[test]
    fn a5_write_lock_revalidation_rejects_changed_or_corrupt_targets() {
        fn verify(entry_id: &str, temporal_meta: Option<&str>) -> Result<(), WikiError> {
            let mut conn = Connection::open_in_memory().unwrap();
            conn.execute_batch(
                "CREATE TABLE entries(entry_id TEXT PRIMARY KEY, temporal_meta TEXT);",
            )
            .unwrap();
            if temporal_meta.is_some() || entry_id != "missing" {
                conn.execute(
                    "INSERT INTO entries(entry_id, temporal_meta) VALUES (?1, ?2)",
                    params![entry_id, temporal_meta],
                )
                .unwrap();
            }
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .unwrap();
            writer::verify_contradiction_targets(&tx, &[entry_id.to_string()])
        }

        verify("current", None).unwrap();
        let current = TemporalMeta::new(1, 0.75);
        verify("current", Some(&serde_json::to_string(&current).unwrap())).unwrap();
        assert!(matches!(
            verify("missing", None),
            Err(WikiError::EntryNotFound(id)) if id == "missing"
        ));

        let archived = TemporalMeta {
            transition_type: TransitionType::Historical,
            ..current
        };
        assert!(matches!(
            verify("archived", Some(&serde_json::to_string(&archived).unwrap())),
            Err(WikiError::TemporalStateRegression { entry_id }) if entry_id == "archived"
        ));
        assert!(matches!(
            verify("corrupt", Some("not-json")),
            Err(WikiError::CorruptEntry { entry_id, .. }) if entry_id == "corrupt"
        ));
    }

    #[test]
    fn zero_write_queue_capacity_is_rejected_by_config_validation() {
        // A4/DEC-L5-19:容量 0 不再被 clamp 为 1,open 在触碰数据库前显式失败。
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let result = WikiStore::open_with_config(
            WikiConfig::with_path(dir.path().join("wiki.db")).write_queue_capacity(0),
        );
        match result {
            Err(WikiError::InvalidInput(message)) => {
                assert!(
                    message.contains("1..="),
                    "错误消息必须给出合法区间: {message}"
                );
            }
            Err(other) => panic!("容量 0 应返回 InvalidInput,实得: {other}"),
            Ok(_) => panic!("容量 0 必须被拒绝,不得成功打开"),
        }
    }

    #[tokio::test]
    async fn a7_rebuild_preserves_configured_hnsw_parameters() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = WikiConfig::with_path(dir.path().join("config.db"));
        config.hnsw = crate::types::HnswConfig::new(32, 500, 12, 150, 80);
        let store = WikiStore::open_with_config(config).unwrap();
        store.insert(wiki_entry("configured")).await.unwrap();
        store
            .hybrid_query("missing", Some(&[0.5; 512]), 1)
            .await
            .unwrap();
        let index = store.hnsw.read().unwrap();
        let index = index.as_ref().unwrap();
        let index_config = index.config_snapshot();
        assert_eq!(index_config.max_nb_connection, 32);
        assert_eq!(index_config.max_elements, 500);
        assert_eq!(index_config.max_layer, 12);
        assert_eq!(index_config.ef_construction, 150);
        assert_eq!(index_config.ef_search, Some(80));
    }

    #[test]
    fn test_embedding_blob_roundtrip() {
        let original: Vec<f32> = (0..512).map(|i| i as f32 * 0.1).collect();
        let blob = embedding_to_blob(&original);
        assert_eq!(blob.len(), 512 * 4);
        let restored = blob_to_embedding(&blob);
        assert_eq!(restored.len(), 512);
        for (a, b) in original.iter().zip(restored.iter()) {
            assert!((a - b).abs() < 1e-6);
        }
    }

    #[test]
    fn test_blob_to_embedding_invalid_length() {
        // 长度不是 4 的倍数,返回空向量(不 panic)
        let blob = vec![0u8, 1, 2];
        let result = blob_to_embedding(&blob);
        assert!(result.is_empty());
    }

    // ── B4′:`WikiUpdated` 生产端接线 ───────────────────────────────────────
    //
    // 盯的是同一个"账面-事实脱钩":`lib.rs` 自述"发布 WikiUpdated 事件通知上层",
    // 而 G-67(`check_event_ownership.py`)实测 `prod_ctor=0`。消费方
    // `efficiency-monitor/src/auditor.rs` 把 `count("WikiUpdated")` 计入"经验沉淀"
    // 维度分子 —— 无生产者不是崩溃,是**度量与被度量对象断开**。

    use proptest::prelude::*;

    /// 取总线上第一条 `WikiUpdated` 载荷。
    ///
    /// WHY `try_recv_matching`:同一 store 仍可能发其他事件(如未知亲和字段),
    // 逐条 `try_recv` 会把无关事件误当失败。
    fn recv_wiki_updated(rx: &mut event_bus::EventReceiver) -> (String, u32) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Ok(Some(nexus_events::NexusEvent::WikiUpdated {
                wiki_hash, delta, ..
            })) =
                rx.try_recv_matching(|e| matches!(e, nexus_events::NexusEvent::WikiUpdated { .. }))
            {
                return (wiki_hash, delta);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "2s 内未收到 WikiUpdated:`publish_blocking` 是同步投递,收不到即未发布"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// 建带总线的临时 store(tempdir 生命周期由调用方持有)。
    fn store_with_bus(dir: &tempfile::TempDir, bus: EventBus) -> WikiStore {
        WikiStore::open(&dir.path().join("wiki.db"))
            .expect("打开 WikiStore")
            .with_event_bus(bus)
    }

    fn wiki_entry(id: &str) -> WikiEntry {
        WikiEntry::new(
            id,
            format!("title-{id}"),
            format!("content of {id}"),
            vec!["b4-prime".to_string()],
            vec![0.0; 512],
        )
    }

    // =========================================================
    // v2.3 §(b.5) 写入敏感插桩——四个 `pub` 写入口逐一正向证据
    // (W5-1 R-1)。私钥 PEM 属 `Block` 类扫描面,任何写入口都不得落库。
    // =========================================================

    /// 敏感样本:私钥 PEM 起始行（命中 `PRIVATE_KEY_MARKERS` = `Block`）。
    const SENSITIVE_PEM: &str = "参考如下密钥 -----BEGIN PRIVATE KEY-----\nMIIEvQIBADAN\n结束";

    fn sensitive_wiki_entry(id: &str) -> WikiEntry {
        WikiEntry::new(
            id,
            format!("title-{id}"),
            SENSITIVE_PEM.to_string(),
            vec!["b4-prime".to_string()],
            vec![0.0; 512],
        )
    }

    #[tokio::test]
    async fn insert_blocks_sensitive_entry() {
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = WikiStore::open(&dir.path().join("wiki.db")).expect("打开 WikiStore");

        let err = store
            .insert(sensitive_wiki_entry("sec-1"))
            .await
            .expect_err("含私钥 PEM 的条目必须拒绝入库");
        assert!(
            matches!(err, WikiError::SensitiveContent(ref id) if id == "sec-1"),
            "应报 SensitiveContent 且携带条目 ID,实测 {err:?}"
        );
        assert_eq!(store.count().await.expect("计数"), 0, "被拒条目不得落库");
    }

    #[tokio::test]
    async fn insert_batch_blocks_whole_batch_on_one_sensitive_entry() {
        // 批量入口与事务原子性同口径:任一条命中即整批拒绝。
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = WikiStore::open(&dir.path().join("wiki.db")).expect("打开 WikiStore");

        let err = store
            .insert_batch(vec![wiki_entry("ok-1"), sensitive_wiki_entry("sec-2")])
            .await
            .expect_err("批内含敏感条目应整批拒绝");
        assert!(
            matches!(err, WikiError::SensitiveContent(ref id) if id == "sec-2"),
            "应报污染条目的 ID,实测 {err:?}"
        );
        assert_eq!(
            store.count().await.expect("计数"),
            0,
            "整批拒绝:benign 条目也不得落库"
        );
    }

    #[tokio::test]
    async fn insert_with_contradiction_check_blocks_sensitive_entry() {
        // W5-1 R-1 入口级补齐:本入口原未插桩——修复前本测试会因写入成功而翻红。
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = WikiStore::open(&dir.path().join("wiki.db")).expect("打开 WikiStore");

        let err = store
            .insert_with_contradiction_check(sensitive_wiki_entry("con-sec"))
            .await
            .expect_err("矛盾检测入口与 insert 写同一文本,必须同口径拦截");
        assert!(
            matches!(err, WikiError::SensitiveContent(ref id) if id == "con-sec"),
            "实测 {err:?}"
        );
        assert_eq!(store.count().await.expect("计数"), 0);
        // 牙齿探针的反向对照:同入口对 benign 条目仍正常写入
        let ok = store
            .insert_with_contradiction_check(wiki_entry("con-ok"))
            .await
            .expect("benign 条目不得被误拦");
        assert!(ok.inserted, "首次写入应记为真实新增");
        assert_eq!(store.count().await.expect("计数"), 1);
    }

    #[tokio::test]
    async fn insert_publishes_wiki_updated_with_new_entry_delta() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = store_with_bus(&dir, bus);

        store
            .insert(wiki_entry("e-one"))
            .await
            .expect("insert 应成功");

        let (hash, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 1, "首次写入应记 1 条真实新增");
        assert_eq!(hash.len(), 64, "wiki_hash 定为 SHA-256 hex(64 字符)");
        assert!(
            hash.chars().all(|c| c.is_ascii_hexdigit()),
            "wiki_hash 应为 hex,实测 {hash}"
        );
    }

    #[tokio::test]
    async fn upsert_of_existing_entry_publishes_zero_delta() {
        // delta 语义 = "真实新增条数",不是"写入调用次数":UPSERT 命中已存在
        // entry_id 时条目总量不涨,记 1 会让"经验沉淀率"虚高。
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = store_with_bus(&dir, bus);

        store
            .insert(wiki_entry("e-dup"))
            .await
            .expect("首次 insert");
        let (_first_hash, first_delta) = recv_wiki_updated(&mut rx);
        assert_eq!(first_delta, 1);

        store.insert(wiki_entry("e-dup")).await.expect("同 id 再写");
        let (_, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 0, "UPSERT 命中已存在条目不得计新增");
    }

    #[tokio::test]
    async fn insert_batch_publishes_one_event_with_new_only_delta() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = store_with_bus(&dir, bus);

        store.insert(wiki_entry("b-0")).await.expect("预置条目");
        recv_wiki_updated(&mut rx);

        store
            .insert_batch(vec![
                wiki_entry("b-0"),
                wiki_entry("b-1"),
                wiki_entry("b-2"),
            ])
            .await
            .expect("批量写入应成功");

        let (hash, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 2, "3 条中 1 条是 UPSERT 更新 ⇒ 新增 2");
        assert_eq!(hash.len(), 64);
        let extra = rx.try_recv();
        assert!(
            matches!(extra, Ok(None) | Err(_)),
            "一次批量写入只应发一条事件,实测仍有 {extra:?}"
        );
    }

    #[tokio::test]
    async fn contradiction_check_insert_publishes_wiki_updated() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = store_with_bus(&dir, bus);

        store
            .insert_with_contradiction_check(wiki_entry("c-1"))
            .await
            .expect("矛盾检测写入应成功");

        let (hash, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 1);
        assert_eq!(hash.len(), 64);
    }

    #[tokio::test]
    async fn contradiction_check_upsert_of_existing_publishes_zero_delta() {
        // 三条写路径各自有一行 delta 实现;此处钉住矛盾检测路径的"命中已存在 ⇒ 0"。
        // 缺它则该行的 `u32::from(is_new)` 退化为常量 1 时,全套测试无人可变红。
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = store_with_bus(&dir, bus);

        store
            .insert_with_contradiction_check(wiki_entry("cc-dup"))
            .await
            .expect("首次矛盾检测写入应成功");
        let (_, first_delta) = recv_wiki_updated(&mut rx);
        assert_eq!(first_delta, 1, "首次写入应记 1 条新增");

        // WHY 同 entry_id 二次调用不会引入第二个变量:检测器按 entry_id 过滤掉自身
        // (contradiction.rs `detect` 的自反跳过),故不会把该条改判 Historical,
        // 事件里唯一变化的就是 is_new
        store
            .insert_with_contradiction_check(wiki_entry("cc-dup"))
            .await
            .expect("重复矛盾检测写入应成功");
        let (_, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 0, "矛盾检测路径命中已存在条目不得计新增");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// `wiki_hash` 必须是"**哪些**条目变了"这个集合的函数,而不是写入顺序的函数;
        /// 且必须带分隔符 —— 否则 `["ab","c"]` 与 `["a","bc"]` 会同哈希,
        /// 两个不同的变更集在消费方看起来完全相同(假同一)。
        #[test]
        fn wiki_hash_is_set_function_and_unambiguous(
            ids in prop::collection::vec("[a-z0-9]{1,6}", 2..5)
        ) {
            let mut reversed = ids.clone();
            reversed.reverse();
            let a = WikiStore::wiki_update_hash(ids.iter().map(|s| s.as_str()));
            let b = WikiStore::wiki_update_hash(reversed.iter().map(|s| s.as_str()));
            prop_assert_eq!(a, b, "同一变更集不同顺序应同哈希");

            let ab_c = WikiStore::wiki_update_hash(["ab", "c"].iter().copied());
            let a_bc = WikiStore::wiki_update_hash(["a", "bc"].iter().copied());
            prop_assert_ne!(ab_c, a_bc, "缺分隔符会造成拼接歧义");
        }
    }
    /// D-8:clone 必须共享同一读连接池 round-robin 计数器
    ///
    /// WHY:若每个 clone 各持独立计数器,N 个 clone 初始全部命中同一读连接,
    /// 池级 round-robin 不成立(此字段曾是 `WikiStore` 中唯一未用 Arc 共享的
    /// 可变状态)。
    #[test]
    fn cloned_stores_share_the_read_pool_round_robin_counter() {
        let dir = tempfile::TempDir::new().expect("创建临时目录");
        let store = WikiStore::open(&dir.path().join("wiki.db")).expect("打开 store");
        let cloned = store.clone();
        assert!(
            Arc::ptr_eq(&store.next_reader, &cloned.next_reader),
            "clone 必须共享同一 round-robin 计数器"
        );
        // 共享 ⇒ 在 clone 上自增会推进原计数器的读序列
        let before = store.next_reader.load(Ordering::Relaxed);
        cloned.next_reader.fetch_add(1, Ordering::Relaxed);
        assert_eq!(
            store.next_reader.load(Ordering::Relaxed),
            before + 1,
            "clone 上的自增必须对原 store 可见"
        );
    }
}
