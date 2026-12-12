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

use chrono::{DateTime, Utc};
use event_bus::EventBus;
use nexus_compute::HnswStore;
use nexus_contracts::knowledge::IdempotencyKey;
#[cfg(test)]
use rusqlite::params;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::error::WikiError;
use crate::fts::{self, FtsCapability};
use crate::iscm::IscmAnchor;
use crate::metrics::WikiMetrics;
use crate::store::model::WriteOp;
use crate::store::writer::{run_writer, WriterContext};
use crate::types::{WikiConfig, WikiEntry};

mod hnsw;
mod ingest;
mod model;
mod ports_impl;
mod reads;
mod writer;
mod writes;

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

fn observe_corrupt_read(metrics: &WikiMetrics, error: WikiError) -> WikiError {
    if matches!(
        error,
        WikiError::CorruptEntry { .. } | WikiError::InvalidEmbedding { .. }
    ) {
        metrics.record_corrupt_row();
    }
    error
}

pub(crate) fn validate_search_input(query: &str, limit: usize) -> Result<(), WikiError> {
    if query.chars().count() > MAX_SEARCH_QUERY_CHARS {
        return Err(WikiError::SearchInputTooLong {
            actual: query.chars().count(),
            max: MAX_SEARCH_QUERY_CHARS,
        });
    }
    if limit > MAX_SEARCH_LIMIT {
        return Err(WikiError::SearchLimitExceeded {
            actual: limit,
            max: MAX_SEARCH_LIMIT,
        });
    }
    Ok(())
}

// v2.3 §(b.5) 写入敏感扫描策略(单点定义)。
//
// WHY 抽取：写入口(insert / insert_batch /
// insert_with_contradiction_check,见 `store::writes`)必须共用同一
// 判定;内联字面量复制多份会让“只改一处策略”成为可能——与抽取前语义
// 逐字等价(同一 ScanPolicy 字面量)。与 `cmt-tiering/src/ice.rs:78-82`
// 保持同口径。
fn wiki_scan_policy() -> nexus_contracts::sensitive::ScanPolicy {
    nexus_contracts::sensitive::ScanPolicy {
        on_high_entropy: nexus_contracts::sensitive::SensitiveDisposition::Pass,
        on_secret_kv: nexus_contracts::sensitive::SensitiveDisposition::Pass,
        ..Default::default()
    }
}

fn validate_entry_for_write(entry: &WikiEntry, expected_dim: usize) -> Result<(), WikiError> {
    validate_embedding(entry, expected_dim)?;
    if nexus_contracts::sensitive::scan(
        &format!("{}\n{}", entry.title, entry.content),
        &wiki_scan_policy(),
    )
    .is_blocked()
    {
        return Err(WikiError::SensitiveContent(entry.entry_id.clone()));
    }
    Ok(())
}

pub(crate) fn validate_idempotency_key(key: &IdempotencyKey) -> Result<(), WikiError> {
    if key.as_str().trim().is_empty() || key.as_str().len() > 256 {
        return Err(WikiError::InvalidInput(
            "idempotency key must contain 1..=256 bytes".into(),
        ));
    }
    Ok(())
}

impl WikiStore {
    /// 使用默认配置打开/创建数据库
    ///
    /// 等价于 `open_with_config(WikiConfig { db_path, ..default() })`。
    /// 自动启用 WAL 模式并创建 `entries` 表(若不存在)。
    pub fn open(path: &Path) -> Result<Self, WikiError> {
        let config = WikiConfig {
            db_path: path.to_path_buf(),
            ..Default::default()
        };
        Self::open_with_config(config)
    }

    /// 使用指定配置打开/创建数据库
    ///
    /// 1. 打开初始化用连接,启用 WAL(若配置允许),创建 schema。
    /// 2. 启动专用写入线程,持有该初始化连接。
    /// 3. 创建 `read_pool_size` 个只读连接,供并发查询使用。
    pub fn open_with_config(config: WikiConfig) -> Result<Self, WikiError> {
        // A4/DEC-L5-19:先校验资源边界,再打开任何连接或创建写线程。
        // 非法值显式失败,禁止后续 `.max(1)`/clamp 静默修正配置。
        config.validate()?;

        let db_path = config.db_path.to_string_lossy();

        // WHY:SQLite `:memory:` 数据库每个 Connection 是独立实例,
        // 读连接池无法看到写线程连接的数据。因此彻底拒绝 `:memory:`,
        // 强制使用文件数据库以保证读写一致性。
        if db_path == ":memory:" {
            return Err(WikiError::DatabaseError(
                rusqlite::Error::InvalidParameterName(
                    ":memory: is not supported; use a file path".into(),
                ),
            ));
        }

        let mut writer_conn = Connection::open(&config.db_path)?;

        // 启用 WAL 模式(若配置允许)并应用一致的并发调优 PRAGMA。
        // WHY:WAL(Write-Ahead Logging)模式允许读写并发;
        // `synchronous=NORMAL` 在 WAL 下仍保证一致性但减少 fsync 开销;
        // `wal_autocheckpoint=1000` 防止 WAL 文件在持续写入时无限膨胀。
        if config.wal_enabled {
            writer_conn.pragma_update(None, "journal_mode", "WAL")?;
            writer_conn.pragma_update(None, "synchronous", "NORMAL")?;
            writer_conn.pragma_update(None, "wal_autocheckpoint", "1000")?;
        }

        init_schema(&writer_conn)?;

        // 检测 FTS5 可用性并初始化虚拟表(若配置启用)。
        // WHY:FTS5 通过 .cargo/config.toml [env] SQLITE_ENABLE_FTS5 = "1"
        // 在 bundled SQLite 编译时启用。此处运行时检测保证跨平台/非 bundled
        // 场景降级到 LIKE 而非硬失败。config.fts_enabled = false 可强制禁用。
        let fts_capability = if config.fts_enabled {
            fts::init_fts_table(&mut writer_conn)?
        } else {
            FtsCapability::Unavailable
        };

        // 同步查询当前条目数,用于初始化计数缓存与 Prometheus gauge。
        // WHY:在 writer_conn 被移入写入线程之前完成,避免 open 后首次 insert
        // 再执行一次 SELECT COUNT(*),且已有数据库的 gauge 能从启动就反映真实状态。
        let initial_count: u32 = {
            let count: i64 =
                writer_conn.query_row("SELECT COUNT(*) FROM entries;", [], |row| row.get(0))?;
            // WHY fail-closed（D11）：查询失败或计数超过 u32 时若静默归零，
            // gauge 与写线程的 entry_count 会从一个错误基线开始，后续每次
            // 插入都在错值上累加；open 直接失败比监控静默失真更可诊断。
            count_to_u32(count)?
        };

        // 有界写队列(D-04):容量来自配置,已经 `WikiConfig::validate` 校验
        // 为 1..=MAX_WRITE_QUEUE_CAPACITY,不再静默 clamp。
        let (tx, rx) = mpsc::channel(config.write_queue_capacity);

        // 指标与派生状态原子量必须先于写线程创建:WriterContext 与门面
        // 共享同一组 Arc(条目计数缓存自 Task 1 起由写线程独占维护,
        // 门面不再持有 entry_count)。
        let metrics = Arc::new(WikiMetrics::new());
        metrics.set_entries(initial_count);
        let hnsw_epoch = Arc::new(AtomicUsize::new(0));
        let bus = Arc::new(Mutex::new(None));
        let ctx = WriterContext {
            entry_count: Arc::new(AtomicUsize::new(initial_count as usize)),
            metrics: Arc::clone(&metrics),
            hnsw_epoch: Arc::clone(&hnsw_epoch),
            bus: Arc::clone(&bus),
        };
        let handle = std::thread::spawn(move || run_writer(writer_conn, rx, ctx));

        // 读连接池大小由 `WikiConfig::validate` 保证 ≥ 1,无需 `.max(1)` 兜底。
        let pool_size = config.read_pool_size;
        let mut read_conns = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            let conn = Connection::open(&config.db_path)?;
            // 每个读连接也要显式启用 WAL 并应用相同 PRAGMA,
            // 确保读写连接看到的 journal_mode 一致,WAL 文件自动检查点行为相同。
            if config.wal_enabled {
                conn.pragma_update(None, "journal_mode", "WAL")?;
                conn.pragma_update(None, "synchronous", "NORMAL")?;
                conn.pragma_update(None, "wal_autocheckpoint", "1000")?;
            }
            // 只读边界(D-02 关闭,L5 Task 2 / ADR-349):读池连接打开即钉死
            // query_only=ON,SQLite 引擎层拒绝一切直接写/DDL 语句。这是
            // 防呆闸而非对抗安全边界——query_only 可被同连接
            // `query_only=OFF` 关闭,入口契约见 `with_read_conn_sync` 的
            // 双保险与「合法写一律走写队列」的架构约束。写线程持有的写
            // 连接不得设置本 PRAGMA(写会全挂);迁移走写连接的独立可写
            // 路径,不受影响。
            conn.pragma_update(None, "query_only", true)?;
            read_conns.push(Mutex::new(conn));
        }

        Ok(Self {
            write_tx: tx,
            writer_handle: Arc::new(Mutex::new(Some(handle))),
            read_conns: Arc::new(read_conns),
            next_reader: Arc::new(AtomicUsize::new(0)),
            config,
            fts_capability,
            metrics,
            // P1-2:惰性 HNSW 索引初始未构建(版本 0、未构建哨兵 usize::MAX),
            // 首次 dense 检索时重建
            hnsw: Arc::new(RwLock::new(None)),
            hnsw_epoch,
            hnsw_built_epoch: Arc::new(AtomicUsize::new(usize::MAX)),
            hnsw_rebuild_lock: Arc::new(tokio::sync::Mutex::new(())),
            bus,
        })
    }

    /// 注入事件总线(不消费 self) — `WikiLifecyclePort::with_event_bus` 的实现底座。
    ///
    /// WHY 需要不消费 self 的变体:端口面要求 `&self`(L10 持有
    /// `Arc<dyn WikiLifecyclePort>` 时无法按值消费);语义与消费版
    /// [`Self::with_event_bus`] 完全一致 —— 覆盖插槽、锁中毒时保留旧值。
    pub(crate) fn set_event_bus(&self, bus: EventBus) {
        if let Ok(mut slot) = self.bus.lock() {
            *slot = Some(bus);
        }
    }

    /// 链式注入事件总线 — 写线程在提交后路径发布 `WikiUpdated` 的注入点。
    ///
    /// WHY 插槽写入而非按值字段:发布动作已随 D-01 移入写线程,
    /// 而本方法在 `open_with_config` 之后调用,写线程必须即时看到新总线。
    /// 锁中毒时保留旧值 —— 与「发布失败仅 warn」的旁路观测面纪律一致。
    #[must_use]
    pub fn with_event_bus(self, bus: EventBus) -> Self {
        self.set_event_bus(bus);
        self
    }

    /// 返回配置的引用
    pub fn config(&self) -> &WikiConfig {
        &self.config
    }

    /// 返回 FTS5 tokenizer 能力状态 — open 时检测一次的结果(v1.3.0 三值)。
    ///
    /// 调用方可据此感知底层全文检索引擎:
    /// - `AvailableTrigram` / `AvailableUnicode61` 走 FTS5 MATCH(O(log n))
    /// - `Unavailable` 走 LIKE(O(n) 全表扫描)
    ///
    /// 通常无需调用方关心,`search_fulltext` 已内部处理三级降级链;
    /// 此方法仅供监控/测试/上层决策感知(如选择是否启用 FTS5 MATCH 查询)。
    pub fn fts_capability(&self) -> FtsCapability {
        self.fts_capability
    }

    /// 返回 Prometheus 监控指标引用
    ///
    /// 调用方可通过 `store.metrics().entries_total.get()` 读取当前条目数,
    /// 或将 `WikiMetrics` 注册到 Prometheus Registry 供 /metrics 端点采集。
    ///
    /// WHY 返回 &WikiMetrics 而非 Arc<WikiMetrics>:避免调用方意外长期持有
    /// Arc 副本导致指标实例生命周期与 store 解耦。引用绑定到 store 生命周期,
    /// 保证指标在 store 存活期间可用。
    pub fn metrics(&self) -> &WikiMetrics {
        &self.metrics
    }

    /// 返回与 [`Self::metrics`] **同一份** `Arc<WikiMetrics>`（注册出口用）。
    ///
    /// # WHY 额外出口而非改 `metrics()` 签名
    /// [`crate::metrics::registry::register_l5_metrics`] 需要 `Arc<WikiMetrics>`
    /// 才能把存储面指标以 `Collector` 形态挂进调用方的 Prometheus registry；
    /// `metrics()` 返回的是借用，调用方无法交出同一份实例。本方法只克隆 `Arc`
    /// 句柄——与所有 `WikiStore::clone` 共享同一份原子量，不新建、不复制状态，
    /// `metrics()` 的签名与语义零变更。
    #[must_use]
    pub fn metrics_arc(&self) -> Arc<WikiMetrics> {
        Arc::clone(&self.metrics)
    }

    /// 从数据库全量重读并刷新 Prometheus 条目 gauge（主动校准入口）。
    ///
    /// 自写线程统一维护计数后，insert/delete 成功路径已直接更新 gauge，
    /// **不会**再调用本方法；`open_with_config` 也已在打开时用 initial_count
    /// 初始化。仅当外部直接改库、怀疑计数漂移或运维需要强制校准时调用。
    /// `count()` 走读连接池的 `SELECT COUNT(*)`，在 `spawn_blocking` 中执行。
    pub async fn refresh_metrics(&self) -> Result<(), WikiError> {
        let count = self.count().await?;
        self.metrics.set_entries(count);
        Ok(())
    }
}

/// 将 SQLite `COUNT(*)` 的 i64 转为指标/计数缓存使用的 u32。
///
/// 负数（不可能由 COUNT 产生，出现即说明查询/绑定异常）与 >u32::MAX 一律
/// fail-closed（D11），绝不截断为 0。
fn count_to_u32(count: i64) -> Result<u32, WikiError> {
    u32::try_from(count).map_err(|_| WikiError::CountOverflow { count })
}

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

/// 初始化 schema — 由 L1 迁移框架执行连续版本迁移。
fn init_schema(conn: &Connection) -> Result<(), WikiError> {
    ensure_json1_available(conn)?;
    let migration = crate::schema_migration::WikiMigrationConnection::new(conn);
    nexus_core::run_migrations(&migration, crate::schema_migration::REPO_WIKI_MIGRATIONS)
        .map_err(|error| WikiError::SchemaMigration(error.to_string()))?;
    Ok(())
}

/// JSON1 是 Current 谓词、回归触发器与有序批量读取的共同前提。
///
/// WHY fail-closed:降级为不过滤状态会把 Historical/Transition 重新召回，
/// 属于静默破坏 Current-only 语义，因此打开数据库时显式拒绝。
pub(crate) const CURRENT_ONLY_PREDICATE: &str =
    "temporal_meta IS NULL OR (json_valid(temporal_meta) AND json_extract(temporal_meta, '$.transition_type') = 'Current')";

/// 非法 temporal JSON 显式失败；部分索引使正常库只需探测损坏行集合。
fn invalid_temporal_entry(conn: &Connection) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT entry_id FROM entries
         WHERE temporal_meta IS NOT NULL AND NOT json_valid(temporal_meta)
         LIMIT 1;",
        [],
        |row| row.get(0),
    )
    .optional()
}

pub(crate) fn ensure_json1_available(conn: &Connection) -> Result<(), WikiError> {
    let value: String = conn
        .query_row(
            "SELECT json_extract('{\"transition_type\":\"Current\"}', '$.transition_type');",
            [],
            |row| row.get(0),
        )
        .map_err(|err| WikiError::Json1Unavailable {
            reason: err.to_string(),
        })?;
    if value != "Current" {
        return Err(WikiError::Json1Unavailable {
            reason: format!("unexpected json_extract result: {value}"),
        });
    }
    Ok(())
}

/// archived→Current/NULL 回归保护 trigger 的唯一 SQL 真值源。
pub(crate) const TEMPORAL_TRIGGER_SQL: &str = "CREATE TRIGGER entries_temporal_no_regression
         BEFORE UPDATE OF temporal_meta ON entries
         WHEN OLD.temporal_meta IS NOT NULL
          AND json_valid(OLD.temporal_meta)
          AND COALESCE(json_extract(OLD.temporal_meta, '$.transition_type'), '')
              IN ('Historical', 'Transition')
          AND (NEW.temporal_meta IS NULL OR
               NOT json_valid(NEW.temporal_meta) OR
               COALESCE(json_extract(NEW.temporal_meta, '$.transition_type'), '')
                   NOT IN ('Historical', 'Transition'))
         BEGIN
             SELECT RAISE(ABORT, 'temporal state regression: archived entry cannot become Current');
         END";

/// 校验条目 embedding 与配置维度一致且每个值均为有限数
fn validate_embedding(entry: &WikiEntry, expected_dim: usize) -> Result<(), WikiError> {
    validate_embedding_values(&entry.entry_id, &entry.embedding, expected_dim)
}

/// 校验 embedding 的维度与有限性,写入口和查询入口共用
fn validate_embedding_values(
    entry_id: &str,
    embedding: &[f32],
    expected_dim: usize,
) -> Result<(), WikiError> {
    if embedding.len() != expected_dim {
        return Err(WikiError::InvalidEmbedding {
            entry_id: entry_id.to_string(),
            reason: format!(
                "dimension mismatch: expected {expected_dim}, got {}",
                embedding.len()
            ),
        });
    }
    if embedding.iter().any(|value| !value.is_finite()) {
        return Err(WikiError::InvalidEmbedding {
            entry_id: entry_id.to_string(),
            reason: "contains NaN or infinity".to_string(),
        });
    }
    Ok(())
}

/// 将 f32 向量序列化为小端序 BLOB
pub(crate) fn embedding_to_blob(embedding: &[f32]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(embedding.len() * 4);
    for &v in embedding {
        blob.extend_from_slice(&v.to_le_bytes());
    }
    blob
}

/// 将小端序 BLOB 反序列化为 f32 向量
pub(crate) fn blob_to_embedding(blob: &[u8]) -> Vec<f32> {
    if !blob.len().is_multiple_of(4) {
        return Vec::new();
    }
    let (chunks, _) = blob.as_chunks::<4>();
    chunks
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect()
}

/// 严格解码持久化 embedding,拒绝坏长度、错维度及非有限数值
pub(crate) fn decode_embedding_blob(
    entry_id: &str,
    blob: &[u8],
    expected_dim: usize,
) -> Result<Vec<f32>, WikiError> {
    let Some(expected_bytes) = expected_dim.checked_mul(4) else {
        return Err(WikiError::InvalidEmbedding {
            entry_id: entry_id.to_string(),
            reason: "configured dimension overflows BLOB byte length".to_string(),
        });
    };
    if blob.len() != expected_bytes {
        return Err(WikiError::InvalidEmbedding {
            entry_id: entry_id.to_string(),
            reason: format!(
                "BLOB length mismatch: expected {expected_bytes} bytes for {expected_dim} dimensions, got {}",
                blob.len()
            ),
        });
    }
    let embedding = blob_to_embedding(blob);
    validate_embedding_values(entry_id, &embedding, expected_dim)?;
    Ok(embedding)
}

/// 将 SQLite 行映射为 IscmAnchor
///
/// 字段顺序与 `SELECT anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling` 对齐。
/// 时间戳与 layer 解析失败时降级处理(不阻断查询),保证审计查询的健壮性。
fn row_to_anchor(row: &rusqlite::Row<'_>) -> rusqlite::Result<IscmAnchor> {
    let anchor_id_str: String = row.get(0)?;
    let layer_str: String = row.get(1)?;
    let crate_name: String = row.get(2)?;
    let entity_id: String = row.get(3)?;
    let created_iso: String = row.get(4)?;
    let updated_iso: String = row.get(5)?;
    let is_dangling_i: i64 = row.get(6)?;

    // UUID 解析,失败时返回错误(锚点 ID 损坏属于数据完整性问题,不应静默降级)
    let anchor_id = Uuid::parse_str(&anchor_id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;

    // layer 解析,失败时降级为 L5_Knowledge(默认知识层,保证查询不阻断)
    let layer =
        crate::iscm::Layer::from_str(&layer_str).unwrap_or(crate::iscm::Layer::L5_Knowledge);

    // 时间戳解析,失败时降级为当前时间
    let created_at = DateTime::parse_from_rfc3339(&created_iso)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let updated_at = DateTime::parse_from_rfc3339(&updated_iso)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(IscmAnchor {
        anchor_id,
        layer,
        crate_name,
        entity_id,
        created_at,
        updated_at,
        is_dangling: is_dangling_i != 0,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, deprecated)]
mod tests {
    use super::*;
    use crate::store::writer;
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
