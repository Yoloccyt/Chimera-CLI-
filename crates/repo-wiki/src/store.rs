//! Wiki 存储层 — SQLite 持久化与结构化检索
//!
//! 对应架构层:L5 Knowledge
//!
//! # 设计要点
//! - **写线程分离**:所有写操作(insert/delete/anchor 变更)通过 `mpsc` 发送到
//!   专用 `std::thread` 持有的单一 `Connection`,由该线程串行执行。
//!   这样消除了写操作之间的锁竞争,并保证写顺序。
//! - **读连接池并发**:配置 `read_pool_size` 个独立只读 `Connection`,用
//!   `AtomicUsize` round-robin 选取,再在 `spawn_blocking` 中上锁查询。
//!   配合 WAL 模式,读操作可与写操作真正并发。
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
use nexus_contracts::{
    knowledge::{
        EmbeddingSpec, EncoderId, IdempotencyKey, KnowledgeHit, KnowledgeQuery, QueryEmbedding,
        SearchLimit, WikiEntryId,
    },
    TemporalMeta, TransitionType, VectorStore,
};
use nexus_events::{EventMetadata, NexusEvent};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Borrow;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, RwLock};
use tokio::sync::oneshot;
use tokio::task::spawn_blocking;
use uuid::Uuid;

use crate::contradiction::ContradictionDetector;
use crate::error::WikiError;
use crate::fts::{self, FtsCapability};
use crate::iscm::{IscmAnchor, Layer};
use crate::metrics::{IndexRebuildReason, WikiMetrics};
use crate::relation::EntryRelation;
use crate::row::{collect_entries, EntryRow};
use crate::search::rrf_fuse;
use crate::types::{WikiConfig, WikiEntry};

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

/// 写入线程接收的操作。
///
/// 每个变体携带 `oneshot::Sender`,写入线程执行完毕后通过它返回结果。
/// 这种"命令 + 响应"模式让 async 调用方既能 await 结果,
/// 又不必在写入线程里处理 async runtime。
enum WriteOp {
    /// 插入或替换 Wiki 条目
    /// bool 表示是否真实新增(UPSERT 已存在条目时返回 false)
    Insert(WikiEntry, oneshot::Sender<Result<bool, WikiError>>),
    /// 带幂等键的 Current UPSERT，条目与回执在同一事务提交。
    UpsertCurrent(
        WikiEntry,
        IdempotencyKey,
        oneshot::Sender<Result<WriteReceipt, WikiError>>,
    ),
    /// 删除条目并联动标记悬空锚点
    /// bool 表示是否真实删除(幂等删除不存在条目时返回 false)
    Delete(String, oneshot::Sender<Result<bool, WikiError>>),
    /// 显式归档条目，保留物理行并返回写入回执
    Archive(
        String,
        ArchiveReason,
        oneshot::Sender<Result<WriteReceipt, WikiError>>,
    ),
    /// 批量插入或替换 Wiki 条目
    /// usize 表示本次真实新增的条目数
    InsertBatch(Vec<WikiEntry>, oneshot::Sender<Result<usize, WikiError>>),
    /// 创建 ISCM 锚点
    CreateAnchor {
        anchor: IscmAnchor,
        respond: oneshot::Sender<Result<(), WikiError>>,
    },
    /// 解析锚点并返回对应条目
    ResolveAnchor(Uuid, oneshot::Sender<Result<WikiEntry, WikiError>>),
    /// 将锚点标记为悬空
    MarkDangling(Uuid, oneshot::Sender<Result<(), WikiError>>),
    /// 带矛盾检测的插入(P3-W11.2)— 事务内原子执行:
    /// 标记旧条目 Historical + 写入矛盾关系 + 写入新条目
    ///
    /// WHY(P3-W11.2 D12):spec.md:298 "写入路径检测 Contradicts 关系 → 标记过渡期不删旧记录"
    /// 矛盾检测在 async 调用方完成(用读连接池查相似候选),结果发送到写入线程
    /// 事务执行,避免 TOCTOU 且保证原子性。
    ///
    /// bool 返回值表示新条目是否真实新增
    InsertWithContradictionCheck {
        /// 待插入的新条目(保持 Current 状态)
        entry: WikiEntry,
        /// 需标记 Historical 的旧条目 ID 列表(被矛盾的旧条目,不删除)
        target_ids: Vec<String>,
        /// 矛盾关系记录(写入 entry_relations 表)
        relations: Vec<EntryRelation>,
        /// 响应通道
        respond: oneshot::Sender<Result<bool, WikiError>>,
    },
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
    /// 写入命令发送端
    write_tx: mpsc::Sender<WriteOp>,
    /// 写入线程句柄 — 仅在最后一个 Clone 被 Drop 时才 join,
    /// 确保 SQLite 连接在线程退出前关闭,避免 Windows 上临时目录清理失败。
    writer_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    /// 只读连接池
    read_conns: Arc<Vec<Mutex<Connection>>>,
    /// 下一个使用的读连接索引(round-robin)
    next_reader: AtomicUsize,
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
    /// 条目数缓存(通过 Arc 在所有 clone 间共享)
    ///
    /// WHY:insert/delete 后无需再执行 SELECT COUNT(*) 即可更新 Prometheus gauge,
    /// 将 O(1) 的 spawn_blocking 查询从每次写操作的热路径移除。
    /// 计数由写入线程返回的实际影响结果驱动,保证与 DB 一致(UPSERT/幂等删除正确)。
    entry_count: Arc<AtomicUsize>,
    /// 惰性 HNSW dense 索引(P1-2 hybrid_query dense 通道)
    ///
    /// WHY RwLock<Option<Arc<...>>>:索引首次 dense 检索时才构建(惰性),
    /// 避免 open 时全量加载 embedding 的开销;`None` 表示尚未构建。
    /// 构建在 spawn_blocking 内从 DB 全量读取,完成后发布 Arc 快照供 Top-K 使用。
    hnsw: Arc<RwLock<Option<Arc<HnswStore>>>>,
    /// HNSW 索引数据版本 — 写操作(insert/delete)后 `fetch_add(1)`
    ///
    /// WHY epoch 版本计数替代布尔脏标记(W0-F3,修复 lost-update):
    /// 旧实现的重建收尾"无条件 dirty=false"与并发写(store(true))竞争时,
    /// 会丢失该次写入的失效信号(dense 召回静默漏条目)。epoch 语义下,
    /// 重建只把"已构建版本号"推进到构建启动时观测到的版本;构建期间
    /// 新增的写入使版本号继续前移,下一次检索必然检测到
    /// `hnsw_epoch != hnsw_built_epoch` 而再次重建——失效信号不可能丢失。
    hnsw_epoch: Arc<AtomicUsize>,
    /// 内存索引最近一次重建所对应的数据版本
    ///
    /// `usize::MAX` = 从未构建(初始态,首次 dense 检索必然触发构建)。
    /// 重建完成后设为构建启动时观测到的 `hnsw_epoch` 值。
    hnsw_built_epoch: Arc<AtomicUsize>,
    /// dense 索引重建单飞闸 — 并发 `hybrid_query` 只允许一个重建者
    ///
    /// WHY tokio::sync::Mutex(而非 std):锁需跨 `spawn_blocking` 的 await
    /// 持有(重建全程单飞),std::sync::MutexGuard 跨 await 违反 §4.4 反模式 1。
    hnsw_rebuild_lock: Arc<tokio::sync::Mutex<()>>,
    /// 可选事件总线 — 写入路径发布 `WikiUpdated` 的注入点(B4′)
    bus: Option<EventBus>,
}

impl Clone for WikiStore {
    fn clone(&self) -> Self {
        Self {
            write_tx: self.write_tx.clone(),
            writer_handle: Arc::clone(&self.writer_handle),
            read_conns: Arc::clone(&self.read_conns),
            next_reader: AtomicUsize::new(self.next_reader.load(Ordering::Relaxed)),
            config: self.config.clone(),
            fts_capability: self.fts_capability,
            metrics: Arc::clone(&self.metrics),
            entry_count: Arc::clone(&self.entry_count),
            hnsw: Arc::clone(&self.hnsw),
            hnsw_epoch: Arc::clone(&self.hnsw_epoch),
            hnsw_built_epoch: Arc::clone(&self.hnsw_built_epoch),
            hnsw_rebuild_lock: Arc::clone(&self.hnsw_rebuild_lock),
            bus: self.bus.clone(),
        }
    }
}

impl Drop for WikiStore {
    fn drop(&mut self) {
        // 关闭发送端,写入线程的 recv 会收到 Disconnected,从而退出循环。
        drop(std::mem::replace(&mut self.write_tx, mpsc::channel().0));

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

/// 单次稀疏检索的默认物化上限；与 L0 知识契约共享同一常量。
pub use nexus_contracts::knowledge::MAX_SEARCH_LIMIT;
/// 稀疏查询输入上限(Unicode 标量值)。
pub const MAX_SEARCH_QUERY_CHARS: usize = 1024;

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
// WHY 抽取：本文件 pub 写入口(insert / insert_batch /
// insert_with_contradiction_check)必须共用同一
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

fn validate_idempotency_key(key: &IdempotencyKey) -> Result<(), WikiError> {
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
        let db_path = config.db_path.to_string_lossy();

        // WHY:SQLite `:memory:` 数据库每个 Connection 是独立实例,
        // 读连接池无法看到写线程连接的数据。即使 read_pool_size=0,
        // 后续代码也会把 pool_size 提升到至少 1,导致读操作看到的是空库。
        // 因此彻底拒绝 `:memory:`,强制使用文件数据库以保证读写一致性。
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
            let count: i64 = writer_conn
                .query_row("SELECT COUNT(*) FROM entries;", [], |row| row.get(0))
                .unwrap_or(0);
            u32::try_from(count).unwrap_or(0)
        };

        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || run_writer(writer_conn, rx));

        // 读连接池大小至少为 1,避免除零;默认 2 以体现并发优势。
        let pool_size = config.read_pool_size.max(1);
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
            read_conns.push(Mutex::new(conn));
        }

        let metrics = Arc::new(WikiMetrics::new());
        metrics.set_entries(initial_count);

        Ok(Self {
            write_tx: tx,
            writer_handle: Arc::new(Mutex::new(Some(handle))),
            read_conns: Arc::new(read_conns),
            next_reader: AtomicUsize::new(0),
            config,
            fts_capability,
            metrics,
            entry_count: Arc::new(AtomicUsize::new(initial_count as usize)),
            // P1-2:惰性 HNSW 索引初始未构建(版本 0、未构建哨兵 usize::MAX),
            // 首次 dense 检索时重建
            hnsw: Arc::new(RwLock::new(None)),
            hnsw_epoch: Arc::new(AtomicUsize::new(0)),
            hnsw_built_epoch: Arc::new(AtomicUsize::new(usize::MAX)),
            hnsw_rebuild_lock: Arc::new(tokio::sync::Mutex::new(())),
            bus: None,
        })
    }

    /// 链式注入事件总线 — 写入路径(`insert`/`insert_batch`/
    /// `insert_with_contradiction_check`)发布 `WikiUpdated` 的注入点。
    #[must_use]
    pub fn with_event_bus(mut self, bus: EventBus) -> Self {
        self.bus = Some(bus);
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

    /// 异步查询当前 journal_mode(用于验证 WAL 是否启用)
    pub async fn journal_mode(&self) -> Result<String, WikiError> {
        self.with_read_conn(|conn| {
            let mode: String = conn.query_row("PRAGMA journal_mode;", [], |row| row.get(0))?;
            Ok(mode)
        })
        .await
    }

    /// 异步插入或更新 Wiki 条目(UPSERT 语义)
    ///
    /// 若 `entry_id` 已存在,则更新所有字段(含 `created_at` 重置);
    /// 否则插入新记录。
    ///
    /// WHY 不再调用 `refresh_metrics`:`refresh_metrics` 会触发一次
    /// `SELECT COUNT(*)` + `spawn_blocking`,在持续高频写入场景下成为热路径瓶颈。
    /// 写入线程返回是否真实新增,调用方据此原子更新计数缓存与 gauge,
    /// 既保证指标准确,又避免额外查询。
    pub async fn insert(&self, entry: WikiEntry) -> Result<(), WikiError> {
        self.insert_inner(entry).await.map(|_| ())
    }

    async fn insert_inner(&self, entry: WikiEntry) -> Result<bool, WikiError> {
        validate_entry_for_write(&entry, self.config.vector_dim)?;
        let (tx, rx) = oneshot::channel();
        // WHY 在 `entry` 移入写线程前取指纹:此处借用 entry_id(零克隆),过了 send 就再也拿不到
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        self.write_tx
            .send(WriteOp::Insert(entry, tx))
            .map_err(|_| WikiError::WriteChannelClosed)?;
        // WHY 双 ??:rx.await 返回 Result<Result<bool, WikiError>, RecvError>。
        // 第一个 ? 展开 RecvError,第二个 ? 展开写入线程返回的 WikiError。
        // bool 表示是否真实新增(UPSERT 已存在条目时返回 false)。
        let is_new = rx.await.map_err(|_| WikiError::WriteChannelClosed)??;

        // 更新计数缓存与 Prometheus gauge(失败不阻断已成功的 insert)
        if is_new {
            self.entry_count.fetch_add(1, Ordering::Relaxed);
        }
        let count = self.entry_count.load(Ordering::Relaxed) as u32;
        self.metrics.set_entries(count);
        // P1-2/W0-F3:写操作后 HNSW 索引数据版本前移,下次 dense 检索前重建
        self.hnsw_epoch.fetch_add(1, Ordering::Relaxed);
        self.publish_wiki_updated(&wiki_hash, u32::from(is_new));
        Ok(is_new)
    }

    /// 只接受 Current 条目的幂等 UPSERT；归档态及其复活意图显式拒绝。
    ///
    /// 同一键与同一规范请求重复提交返回历史回执并标记 `replayed=true`；
    /// 同键不同内容返回 `IdempotencyConflict`，不会覆盖已提交条目。
    pub async fn upsert_current(
        &self,
        entry: WikiEntry,
        idempotency_key: IdempotencyKey,
    ) -> Result<WriteReceipt, WikiError> {
        if !entry.is_current() {
            return Err(WikiError::TemporalStateRegression {
                entry_id: entry.entry_id,
            });
        }
        validate_entry_for_write(&entry, self.config.vector_dim)?;
        validate_idempotency_key(&idempotency_key)?;
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.write_tx
            .send(WriteOp::UpsertCurrent(entry, idempotency_key, tx))
            .map_err(|_| WikiError::WriteChannelClosed)?;
        let receipt = rx.await.map_err(|_| WikiError::WriteChannelClosed)??;
        if !receipt.replayed {
            if receipt.created {
                self.entry_count.fetch_add(1, Ordering::Relaxed);
            }
            if receipt.changed {
                self.hnsw_epoch.fetch_add(1, Ordering::Relaxed);
            }
            let count = self.entry_count.load(Ordering::Relaxed) as u32;
            self.metrics.set_entries(count);
            self.publish_wiki_updated(&wiki_hash, u32::from(receipt.created));
        }
        Ok(receipt)
    }

    /// 异步批量插入或更新 Wiki 条目(UPSERT 语义)
    ///
    /// 将多个条目打包为单次写线程任务,在 SQLite 事务中串行写入,
    /// 只刷新一次 Prometheus 指标。适用于需要一次性沉淀多条 Wiki 条目的场景,
    /// 可显著降低每次 insert 的事务提交与指标刷新开销。
    ///
    /// 注意:FTS5 同步由数据库触发器在同一写事务内完成,触发器失败会
    /// 导致整个批次回滚,不会以 warning 方式继续提交不完整索引。
    pub async fn insert_batch(&self, entries: Vec<WikiEntry>) -> Result<(), WikiError> {
        if entries.is_empty() {
            return Ok(());
        }
        for entry in &entries {
            validate_embedding(entry, self.config.vector_dim)?;
        }
        // v2.3 §(b.5): 批量插入同走敏感扫描(否则绕过单条 insert 的守卫)。
        // Block-only;高熵/键名设 Pass 防误报;任一条目命中硬敏感载荷则整批拒绝(与事务原子性一致)。
        let scan_policy = wiki_scan_policy();
        if let Some(bad) = entries.iter().find(|e| {
            nexus_contracts::sensitive::scan(&format!("{}\n{}", e.title, e.content), &scan_policy)
                .is_blocked()
        }) {
            return Err(WikiError::SensitiveContent(bad.entry_id.clone()));
        }
        // WHY 空批已在上面早退：那是一次"什么都没变"的调用,发事件会凭空抬高沉淀计数
        let wiki_hash = Self::wiki_update_hash(entries.iter().map(|e| e.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.write_tx
            .send(WriteOp::InsertBatch(entries, tx))
            .map_err(|_| WikiError::WriteChannelClosed)?;
        let newly_inserted = rx.await.map_err(|_| WikiError::WriteChannelClosed)??;

        self.entry_count
            .fetch_add(newly_inserted, Ordering::Relaxed);
        let count = self.entry_count.load(Ordering::Relaxed) as u32;
        self.metrics.set_entries(count);
        // P1-2/W0-F3:批量写后 HNSW 索引数据版本前移
        self.hnsw_epoch.fetch_add(1, Ordering::Relaxed);
        // 一次批量写入 = 一条事件(delta 为其中真实新增的条数),不是每条一事件
        self.publish_wiki_updated(&wiki_hash, newly_inserted as u32);
        Ok(())
    }

    /// 带矛盾检测的插入(P3-W11.2 D12 修复)
    ///
    /// 写入路径检测 `Contradicts` 关系:
    /// 1. 用读连接池查所有 Current 状态条目的 embedding
    /// 2. 用 `ContradictionDetector` 检测矛盾(向量相似度 > 阈值 0.9)
    /// 3. 检测到的矛盾关系 + 旧条目标记 Historical,在写入线程事务内原子执行
    ///
    /// WHY(P3-W11.2 D12):spec.md:298 "写入路径检测 Contradicts 关系 → 标记过渡期不删旧记录"
    /// - 旧条目标记 Historical(归档,不删除),保留谱系完整性
    /// - 新条目保持 Current
    /// - 矛盾关系记录到 `entry_relations` 表
    ///
    /// # 与 `insert` 的区别
    /// - `insert`:普通 UPSERT,无矛盾检测开销(向后兼容,现有调用方不受影响)
    /// - `insert_with_contradiction_check`:多一次 O(n) 相似度扫描,用于需要矛盾检测的场景
    ///
    /// # 返回
    /// `ContradictionResult` 包含:
    /// - `inserted`:新条目是否真实新增
    /// - `contradictions`:检测到的矛盾关系列表(可能为空)
    pub async fn insert_with_contradiction_check(
        &self,
        entry: WikiEntry,
    ) -> Result<crate::contradiction::ContradictionResult, WikiError> {
        validate_embedding(&entry, self.config.vector_dim)?;
        // v2.3 §(b.5) 入口级补齐:本入口与 `insert` 写同一 `WikiEntry`
        // (title + content 为自由文本),缺扫描则形成“同文件已插桩但本入口可无声
        // 绕过”的盲区(G-84 现为文件级存在性判定,拦不住)。口径与 `insert` 一致。
        let scan_policy = wiki_scan_policy();
        if nexus_contracts::sensitive::scan(
            &format!("{}\n{}", entry.title, entry.content),
            &scan_policy,
        )
        .is_blocked()
        {
            return Err(WikiError::SensitiveContent(entry.entry_id.clone()));
        }

        // 1. 查找相似候选(用读连接池,仅 Current 状态条目)
        let candidates = self.find_contradiction_candidates().await?;

        // 2. 检测矛盾(向量相似度 > 阈值)
        let detector = ContradictionDetector::new();
        let contradictions = detector.detect(&entry, &candidates);

        // 3. 提取需标记 Historical 的旧条目 ID(被矛盾的旧条目,不删除)
        let target_ids: Vec<String> = contradictions.iter().map(|r| r.target_id.clone()).collect();

        // 4. 发送写入命令 — 事务内原子执行:标记旧条目 + 写入关系 + 写入新条目
        //    变更集指纹须在 `entry` 移入 op 前取(借用 entry_id,零克隆)
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.write_tx
            .send(WriteOp::InsertWithContradictionCheck {
                entry,
                target_ids,
                relations: contradictions.clone(),
                respond: tx,
            })
            .map_err(|_| WikiError::WriteChannelClosed)?;
        let is_new = rx.await.map_err(|_| WikiError::WriteChannelClosed)??;

        // 更新计数缓存与 Prometheus gauge(与 insert 一致)
        if is_new {
            self.entry_count.fetch_add(1, Ordering::Relaxed);
        }
        let count = self.entry_count.load(Ordering::Relaxed) as u32;
        self.metrics.set_entries(count);
        // P1-2/W0-F3:矛盾检测写入(标记 Historical)同样影响 dense 索引,版本前移
        self.hnsw_epoch.fetch_add(1, Ordering::Relaxed);
        // delta 只记新条目是否真新增;被归档的旧条目是"变更"而非"新增",
        // 其数量在 `ContradictionResult.contradictions` 里由调用方直接取,不必绕事件
        self.publish_wiki_updated(&wiki_hash, u32::from(is_new));

        Ok(crate::contradiction::ContradictionResult {
            inserted: is_new,
            contradictions,
        })
    }

    /// 查找矛盾候选 — 用读连接池查询所有 Current 状态条目(P3-W11.2)
    ///
    /// WHY:MVP 方案用 O(n) 全表扫描,适用于 ≤1000 entry 规模。
    /// P4 学习层可替换为 HnswStore 近似最近邻搜索(O(log n))。
    ///
    /// 只查询 Current 状态条目(temporal_meta 为 NULL 或 transition_type = Current),
    /// 跳过已归档(Historical)的条目,避免对已归档条目重复标记矛盾。
    async fn find_contradiction_candidates(&self) -> Result<Vec<WikiEntry>, WikiError> {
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
    pub async fn get_many<I>(&self, ids: I) -> Result<Vec<WikiEntry>, WikiError>
    where
        I: IntoIterator,
        I::Item: std::borrow::Borrow<WikiEntryId>,
    {
        let _timer = self.metrics.get_many_latency.timer();
        let ids: Vec<String> = ids.into_iter().map(|id| id.borrow().to_string()).collect();
        if ids.is_empty() {
            return Ok(Vec::new());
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

    /// 异步删除条目并联动标记悬空锚点
    ///
    /// 若条目不存在,返回 `Ok(())`(幂等)。
    /// dense 索引一致性:删除后 `hnsw_epoch` 前移,下次 dense 检索前
    /// 自动重建惰性 HNSW 索引(`ensure_hnsw_index`),无需调用方手动同步。
    ///
    /// WHY 不再调用 `refresh_metrics`:与 insert 对称,通过写入线程返回的
    /// 真实删除结果原子更新计数缓存与 gauge,避免 delete 热路径上的 SELECT COUNT(*)。
    pub async fn delete(&self, entry_id: String) -> Result<(), WikiError> {
        let (tx, rx) = oneshot::channel();
        self.write_tx
            .send(WriteOp::Delete(entry_id, tx))
            .map_err(|_| WikiError::WriteChannelClosed)?;
        // WHY 双 ??:同 insert,展开 oneshot 的 RecvError + 写入线程的 WikiError。
        // bool 表示是否真实删除(幂等删除不存在条目时返回 false)。
        let is_deleted = rx.await.map_err(|_| WikiError::WriteChannelClosed)??;

        // 更新计数缓存与 Prometheus gauge(失败不阻断已成功的 delete)
        if is_deleted {
            self.entry_count.fetch_sub(1, Ordering::Relaxed);
        }
        let count = self.entry_count.load(Ordering::Relaxed) as u32;
        self.metrics.set_entries(count);
        // P1-2/W0-F3:删除后 HNSW 索引数据版本前移
        self.hnsw_epoch.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// 显式归档条目 — 保留物理行，将 Current/Transition 转为 Historical。
    ///
    /// 已归档条目返回 `changed=false`；不存在条目返回 `EntryNotFound`。
    /// 旧库 `temporal_meta=NULL` 视为 Current，可归档并写入 Historical 元数据。
    /// 归档不改变条目总数，但会使 dense 索引失效，下次检索仅从 Current 重建。
    pub async fn archive(
        &self,
        entry_id: WikiEntryId,
        reason: ArchiveReason,
    ) -> Result<WriteReceipt, WikiError> {
        let entry_id = entry_id.to_string();
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.write_tx
            .send(WriteOp::Archive(entry_id, reason.clone(), tx))
            .map_err(|_| WikiError::WriteChannelClosed)?;
        let receipt = rx.await.map_err(|_| WikiError::WriteChannelClosed)??;
        if receipt.changed {
            self.hnsw_epoch.fetch_add(1, Ordering::Relaxed);
        }
        self.publish_wiki_updated(&wiki_hash, 0);
        Ok(receipt)
    }

    /// 异步按 tag 过滤(精确匹配 tags JSON 数组中的某个元素)
    ///
    /// WHY:tags 存储为 JSON 数组字符串(如 `["a","b"]`),
    /// 用 `"%"tag"%"` 匹配 JSON 元素边界,避免误匹配子串。
    pub async fn list_by_tag(&self, tag: String) -> Result<Vec<WikiEntry>, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let pattern = format!("%\"{tag}\"%");
            let mut stmt = conn.prepare(
                "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
                 FROM entries WHERE tags LIKE ?1;",
            )?;
            let entries = collect_entries(
                stmt.query_map(params![pattern], EntryRow::from_row)?,
                Some(dim),
            )
            .map_err(|error| observe_corrupt_read(&metrics, error))?;
            Ok(entries)
        })
        .await
    }

    /// 异步全文检索 — v1.3.0 三级降级链(trigram > unicode61 > LIKE)。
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
        let ids = self.search_fulltext_ids(query, MAX_SEARCH_LIMIT).await?;
        let ids: Vec<WikiEntryId> = ids.into_iter().map(WikiEntryId::new).collect();
        self.get_many(ids).await
    }

    /// 返回按相关度排序的稀疏 ID,并在 SQL 层应用 LIMIT,不物化正文与向量。
    ///
    /// 输入上限为 1024 个 Unicode 标量值,单次结果上限为 1000,防止超长
    /// tokenizer 输入与无界 LIKE/FTS 物化。trigram 短查询和 MATCH 语法失败
    /// 保持既有 LIKE 降级语义。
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
    ) -> Result<Vec<crate::search::HybridSearchResult>, WikiError> {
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
            .map(|hit| crate::search::HybridSearchResult {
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
    ) -> Result<Vec<crate::search::HybridSearchResult>, WikiError> {
        if top_k == 0 || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        // 1. sparse 通道:FTS5 三级降级链(与 search_fulltext 一致)
        let sparse_ids = self.search_fulltext_ids(query.to_string(), top_k).await?;

        // 2. dense 通道(可选):惰性 HNSW 索引 + Top-K 近邻
        let dense_ids: Vec<String> = match query_embedding {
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
                index
                    .top_k_blocking(qe.to_vec(), top_k)
                    .await?
                    .iter()
                    .map(|h| h.id.clone())
                    .collect()
            }
            None => Vec::new(),
        };

        // 3. RRF 融合两路排名
        let _timer = self.metrics.rrf_latency.timer();
        let results = rrf_fuse(&dense_ids, &sparse_ids, &self.config.hybrid_search, top_k);

        Ok(results)
    }

    /// 计算一次 Wiki 写入的 `wiki_hash` — 变更 entry_id **集合**的 SHA-256 hex。
    ///
    /// 两条语义约束(均由消费方需求决定,见 [`Self::publish_wiki_updated`]):
    /// - **与写入顺序无关**:先排序再哈希 ⇒ 同一变更集在不同调用顺序下同一读数;
    /// - **逐 id 追加 `0x00` 分隔符**:否则 `["ab","c"]` 与 `["a","bc"]` 会同哈希,
    ///   两个不同变更集在消费方看起来完全相同(假同一)。
    ///
    /// WHY 哈希 entry_id 而非 content:content 单条可达数 KB,批量写入逐条哈希会把
    /// 写热路径开销抬到 O(总字节);entry_id 定长,且"哪些条目变了"才是沉淀度量
    /// 需要的信息。成本 = O(条数 × ~36 B),相对一次 SQLite 事务可忽略。
    fn wiki_update_hash<'a>(ids: impl Iterator<Item = &'a str>) -> String {
        use std::fmt::Write as _;

        let mut sorted: Vec<&str> = ids.collect();
        sorted.sort_unstable();
        let mut hasher = Sha256::new();
        for id in sorted {
            hasher.update(id.as_bytes());
            hasher.update([0u8]);
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest.iter() {
            // 写进 String 不会失败(无 IO),故丢弃 Result 而非 expect
            let _ = write!(&mut hex, "{byte:02x}");
        }
        hex
    }

    /// 发布 `WikiUpdated` — Wiki 内容发生写入后的留痕(B4′ 事件接线)。
    ///
    /// 载荷语义:`wiki_hash` = 本次变更 entry_id 集合的指纹;`delta` = **真实新增**
    /// 条目数,`0` 表示本次只更新既有条目(UPSERT 命中)。消费方
    /// `efficiency-monitor/src/auditor.rs` 把 `count("WikiUpdated")` 计入"经验沉淀"
    /// 维度分子 ⇒ delta 把"更新"算成"新增"会让沉淀率虚高,这是本函数唯一的硬语义。
    ///
    /// 未注入 EventBus 时静默跳过;发布失败仅 warn —— 条目已落库,通知是旁路观测面,
    /// 不得因广播通道满而把成功的写入报成失败(广播类事件的同款投递纪律)。
    ///
    /// WHY 同步 + `publish_blocking`(§4.4 反模式 8):三个调用点都已拿到写线程回执,
    /// 再 `.await` 一次 publish 会改变各自 async 状态机;同步投递既够
    /// (broadcast `send` 本就即时)又不改变调用方的并发形状。
    ///
    /// ⚠ **可达性现状(2026-09-24 实测,勿据"已接 emit"就以为指标活了)**:本 crate 之外
    /// 只有测试驱动 `WikiStore` 的写路径(`chimera-mas/tests/knowledge_test.rs`、
    /// `quest-engine/tests/e2e.rs`);生产持有者(`chimera-cli` 的 `wiki`/`grep` 子命令、
    /// `chimera-mas/src/knowledge/wiki_retrieval.rs`)只做读。⇒ 事件在**生产路径上目前
    /// 不会触发**,要等"沉淀写入"接进命令面才算闭环(登记在 B4′ 决策 ⑩)。
    fn publish_wiki_updated(&self, wiki_hash: &str, delta: u32) {
        let Some(bus) = &self.bus else { return };
        let event = NexusEvent::WikiUpdated {
            metadata: EventMetadata::new("repo-wiki"),
            wiki_hash: wiki_hash.to_string(),
            delta,
        };
        if let Err(e) = bus.publish_blocking(event) {
            tracing::warn!(error = %e, "发布 WikiUpdated 事件失败");
        }
    }

    /// 确保 dense 索引可用且未过期(单飞闸 + 双重校验,W0-F3)
    ///
    /// 快路径:无锁比对版本号(`hnsw_epoch == hnsw_built_epoch` 且索引已构建),
    /// 热路径零竞争成本。慢路径:获取单飞闸后重检(等待期间另一查询可能已
    /// 完成重建),仍过期才真正重建——并发 `hybrid_query` 不会双重全量重建。
    async fn ensure_hnsw_index(&self) -> Result<(), WikiError> {
        let is_fresh = self.hnsw_built_epoch.load(Ordering::Acquire)
            == self.hnsw_epoch.load(Ordering::Relaxed)
            && self.hnsw.read().map(|g| g.is_some()).unwrap_or(false);
        if is_fresh {
            return Ok(());
        }

        // 单飞:重建全程只允许一个执行者;tokio::sync::Mutex 允许跨 await 持有
        let _guard = self.hnsw_rebuild_lock.lock().await;
        let observed_epoch = self.hnsw_epoch.load(Ordering::Relaxed);
        let is_fresh_after_lock = self.hnsw_built_epoch.load(Ordering::Acquire) == observed_epoch
            && self.hnsw.read().map(|g| g.is_some()).unwrap_or(false);
        if is_fresh_after_lock {
            return Ok(());
        }
        let index_missing = self
            .hnsw
            .read()
            .map(|guard| guard.is_none())
            .unwrap_or(true);
        let reason = if self.hnsw_built_epoch.load(Ordering::Acquire) == usize::MAX || index_missing
        {
            IndexRebuildReason::InitialBuild
        } else {
            IndexRebuildReason::StaleIndex
        };
        let result = self.rebuild_hnsw_index(observed_epoch).await;
        self.metrics.record_rebuild(reason, result.is_ok());
        result
    }

    /// 重建惰性 HNSW 索引 — 从 DB 全量加载 embedding 并在阻塞线程池构建
    ///
    /// `build_epoch`:构建启动时观测到的数据版本,完成后写入
    /// `hnsw_built_epoch`。构建期间到达的写操作使 `hnsw_epoch` 继续前移,
    /// 下一次检索必然检测到版本不一致而再次重建——失效信号不可能丢失
    /// (旧布尔脏标记实现在此处无条件清脏,与并发写竞争会静默丢信号)。
    ///
    /// WHY spawn_blocking:全量扫描 + HNSW 图构建是 CPU 密集操作,
    /// 不得阻塞 async runtime 工作线程(与所有 SQLite 读操作同款理由)。
    async fn rebuild_hnsw_index(&self, build_epoch: usize) -> Result<(), WikiError> {
        let dim = self.config.vector_dim;
        let read_conns = Arc::clone(&self.read_conns);
        let hnsw = Arc::clone(&self.hnsw);
        let built = Arc::clone(&self.hnsw_built_epoch);
        let metrics = Arc::clone(&self.metrics);
        let metrics_for_read = Arc::clone(&metrics);
        let hnsw_config = self.config.hnsw.clone();

        spawn_blocking(move || -> Result<(), WikiError> {
            let conn = read_conns[0]
                .lock()
                .map_err(|e| WikiError::VectorIndexError(format!("conn poisoned: {e}")))?;
            // 先显式拒绝损坏时间状态，再由 SQL 只读取 Current；归档行不得进入重建输入。
            if let Some(entry_id) = invalid_temporal_entry(&conn)? {
                metrics_for_read.record_corrupt_row();
                return Err(WikiError::CorruptEntry {
                    entry_id,
                    reason: "temporal_meta JSON is invalid".into(),
                });
            }
            let mut stmt = conn.prepare(
                "SELECT entry_id, embedding FROM entries
                 WHERE temporal_meta IS NULL
                    OR (json_valid(temporal_meta)
                        AND json_extract(temporal_meta, '$.transition_type') = 'Current');",
            )?;
            let rows = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let blob: Vec<u8> = row.get(1)?;
                Ok((id, blob))
            })?;
            let mut entries: Vec<(String, Vec<f32>)> = Vec::new();
            for row in rows {
                let (id, blob) = row?;
                let vec = decode_embedding_blob(&id, &blob, dim)?;
                entries.push((id, vec));
            }

            // 构建新索引(独立实例,构建完成后原子替换)
            let index = HnswStore::with_config(dim, &hnsw_config);
            for (id, embedding) in &entries {
                index
                    .upsert(id, embedding, ())
                    .map_err(|e| WikiError::VectorIndexError(format!("hnsw upsert {id}: {e}")))?;
            }
            *hnsw
                .write()
                .map_err(|e| WikiError::VectorIndexError(format!("hnsw lock poisoned: {e}")))? =
                Some(Arc::new(index));
            // Release 序:保证索引替换先于版本推进对读者可见
            built.store(build_epoch, Ordering::Release);
            Ok(())
        })
        .await
        .map_err(WikiError::BlockingJoinError)
        .and_then(|result| result)
        .map_err(|error| observe_corrupt_read(&metrics, error))?;
        Ok(())
    }

    /// 异步列出所有条目(按 created_at 升序)
    pub async fn list_all(&self) -> Result<Vec<WikiEntry>, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        self.with_read_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
                 FROM entries ORDER BY created_at ASC;",
            )?;
            let entries = collect_entries(stmt.query_map([], EntryRow::from_row)?, Some(dim))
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

    /// 刷新 Prometheus 指标 — 调用 `count()` 后更新 `wiki_entries_total` gauge
    ///
    /// WHY 在 insert/delete 后自动调用:保证 gauge 与实际数据库条目数一致。
    /// `count()` 是 O(1) 的 `SELECT COUNT(*)`(SQLite 维护行计数,无需全表扫描),
    /// 在 `spawn_blocking` 中执行不阻塞 async runtime,性能开销可接受。
    ///
    /// 对于 `open_with_config` 打开已有数据库的场景,调用方应手动调用此方法
    /// 初始化指标(因 open_with_config 是同步函数,无法调用 async 的 count)。
    pub async fn refresh_metrics(&self) -> Result<(), WikiError> {
        let count = self.count().await?;
        self.metrics.set_entries(count);
        Ok(())
    }

    // ============================================================
    // ISCM 跨层共享锚点方法(Week 2 Task 5;W1-R5 起 pub(crate),GATED)
    // ============================================================

    /// 异步创建跨层共享锚点
    ///
    /// 锚点 ID 自动生成 UUIDv7(时间有序),`created_at`/`updated_at` 自动设为当前 UTC。
    /// 同一 (layer, crate_name, entity_id) 组合可创建多个锚点(不同层引用同一实体)。
    pub async fn create_anchor(
        &self,
        layer: Layer,
        crate_name: String,
        entity_id: String,
    ) -> Result<IscmAnchor, WikiError> {
        let anchor = IscmAnchor::new(layer, crate_name, entity_id);
        let anchor_for_writer = anchor.clone();
        let (tx, rx) = oneshot::channel();
        self.write_tx
            .send(WriteOp::CreateAnchor {
                anchor: anchor_for_writer,
                respond: tx,
            })
            .map_err(|_| WikiError::WriteChannelClosed)?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)??;
        Ok(anchor)
    }

    /// 异步解析锚点 — 返回指向的 Wiki 条目
    ///
    /// 解析流程:
    /// 1. 查询 anchors 表,若锚点不存在返回 `EntryNotFound`
    /// 2. 若 `is_dangling=true`,返回 `AnchorDangling`(实体已被删除)
    /// 3. 根据 `entity_id` 查询 entries 表
    /// 4. 若条目不存在,自动标记锚点为悬空并返回 `AnchorDangling`
    ///    (懒清理:发现悬空时才更新状态,避免删除时全表扫描)
    pub async fn resolve_anchor(&self, anchor_id: Uuid) -> Result<WikiEntry, WikiError> {
        let (tx, rx) = oneshot::channel();
        self.write_tx
            .send(WriteOp::ResolveAnchor(anchor_id, tx))
            .map_err(|_| WikiError::WriteChannelClosed)?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 异步标记锚点为悬空(实体被删除或失效时调用)
    ///
    /// 幂等操作:对已悬空的锚点再次标记不会报错。
    pub async fn mark_dangling(&self, anchor_id: Uuid) -> Result<(), WikiError> {
        let (tx, rx) = oneshot::channel();
        self.write_tx
            .send(WriteOp::MarkDangling(anchor_id, tx))
            .map_err(|_| WikiError::WriteChannelClosed)?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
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
    async fn with_read_conn<F, R>(&self, f: F) -> Result<R, WikiError>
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
    /// # 约束（§4.4 红线 2）
    /// 本方法为同步（锁内执行闭包）；async 上下文调用方必须用 `spawn_blocking`
    /// 包裹本方法本身（CLI grep 命令即如此）。
    pub fn with_read_conn_sync<F, R>(&self, f: F) -> Result<R, WikiError>
    where
        F: FnOnce(&mut Connection) -> Result<R, WikiError>,
    {
        let pool = Arc::clone(&self.read_conns);
        let len = pool.len();
        let idx = self.next_reader.fetch_add(1, Ordering::Relaxed) % len;
        let mut conn = pool[idx]
            .lock()
            .map_err(|e| WikiError::VectorIndexError(format!("mutex poisoned: {e}")))?;
        f(&mut conn)
    }
}

/// 初始化 schema — 由 L1 迁移框架执行连续版本迁移。
fn init_schema(conn: &Connection) -> Result<(), WikiError> {
    ensure_json1_available(conn)?;
    let migration = crate::schema_migration::WikiMigrationConnection::new(conn);
    nexus_core::run_migrations(&migration, crate::schema_migration::REPO_WIKI_MIGRATIONS).map_err(
        |error| WikiError::DatabaseError(rusqlite::Error::InvalidParameterName(error.to_string())),
    )?;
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

/// 写入线程主循环 — 持有单一 `Connection` 串行执行写操作
///
/// `fts` 为 FTS5 可用性状态,用于决定 insert/delete 时是否同步 FTS5 索引。
/// `Copy` 语义,每次循环复制无需担心所有权。
fn run_writer(mut conn: Connection, rx: mpsc::Receiver<WriteOp>) {
    while let Ok(op) = rx.recv() {
        match op {
            WriteOp::Insert(entry, respond) => {
                let _ = respond.send(writer_insert(&mut conn, entry));
            }
            WriteOp::UpsertCurrent(entry, key, respond) => {
                let _ = respond.send(writer_upsert_current(&mut conn, entry, key));
            }
            WriteOp::Delete(entry_id, respond) => {
                let _ = respond.send(writer_delete(&mut conn, entry_id));
            }
            WriteOp::Archive(entry_id, reason, respond) => {
                let _ = respond.send(writer_archive(&mut conn, entry_id, reason));
            }
            WriteOp::InsertBatch(entries, respond) => {
                let _ = respond.send(writer_insert_batch(&mut conn, entries));
            }
            WriteOp::CreateAnchor { anchor, respond } => {
                let _ = respond.send(writer_create_anchor(&conn, anchor));
            }
            WriteOp::ResolveAnchor(anchor_id, respond) => {
                let _ = respond.send(writer_resolve_anchor(&conn, anchor_id));
            }
            WriteOp::MarkDangling(anchor_id, respond) => {
                let _ = respond.send(writer_mark_dangling(&conn, anchor_id));
            }
            // P3-W11.2: 带矛盾检测的插入 — 事务内原子执行
            WriteOp::InsertWithContradictionCheck {
                entry,
                target_ids,
                relations,
                respond,
            } => {
                let _ = respond.send(writer_insert_with_contradiction_check(
                    &mut conn, entry, target_ids, relations,
                ));
            }
        }
    }
}

/// 写入线程:执行 entries 表写入(INSERT OR IGNORE + UPDATE),返回是否真实新增。
///
/// entries 的 INSERT/UPDATE/DELETE 由数据库触发器在同一写事务内维护 FTS5;
/// 触发器失败会使整个写入事务回滚。
///
/// 实现采用 `INSERT OR IGNORE` + `UPDATE` 而非 `INSERT OR REPLACE`:
/// - 新条目:一次 INSERT 完成,避免 REPLACE 的"先删后插"带来的索引抖动;
/// - 已存在条目:INSERT 被忽略,再执行 UPDATE 覆盖字段,仍保持 UPSERT 语义。
///
/// 这显著降低高频唯一写入场景下的累积性能退化。
fn writer_insert_core(conn: &Connection, entry: WikiEntry) -> Result<bool, WikiError> {
    ensure_no_temporal_regression(conn, &entry)?;
    let EntryRow {
        entry_id,
        title,
        content,
        tags_json,
        embedding_blob,
        created_at: created_iso,
        updated_at: updated_iso,
        temporal_meta_json,
    } = EntryRow::try_from(entry)?;

    // 第一步:尝试插入;若 entry_id 已存在则静默忽略。
    conn.execute(
        "INSERT OR IGNORE INTO entries
            (entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
        params![
            &entry_id,
            &title,
            &content,
            &tags_json,
            &embedding_blob,
            &created_iso,
            &updated_iso,
            &temporal_meta_json,
        ],
    )?;
    let is_new = conn.changes() > 0;

    // 第二步:仅当为 UPSERT 时执行 UPDATE,覆盖除 entry_id/created_at 外的字段。
    if !is_new {
        conn.execute(
            "UPDATE entries
             SET title = ?2,
                 content = ?3,
                 tags = ?4,
                 embedding = ?5,
                 updated_at = ?6,
                 temporal_meta = ?7
             WHERE entry_id = ?1;",
            params![
                &entry_id,
                &title,
                &content,
                &tags_json,
                &embedding_blob,
                &updated_iso,
                &temporal_meta_json,
            ],
        )?;
    }

    Ok(is_new)
}

/// 幂等 Current UPSERT：请求摘要、条目与回执在同一 IMMEDIATE 事务内提交。
fn writer_upsert_current(
    conn: &mut Connection,
    entry: WikiEntry,
    idempotency_key: IdempotencyKey,
) -> Result<WriteReceipt, WikiError> {
    validate_idempotency_key(&idempotency_key)?;
    let request_digest = hex_digest(&serde_json::to_vec(&entry)?);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(mut receipt) = read_write_receipt(&tx, &idempotency_key)? {
        if receipt.entry_id != entry.entry_id {
            return Err(WikiError::IdempotencyConflict(format!(
                "key '{}' 已用于条目 '{}'",
                idempotency_key.as_str(),
                receipt.entry_id
            )));
        }
        if receipt_request_digest(&tx, &idempotency_key)? != request_digest {
            return Err(WikiError::IdempotencyConflict(format!(
                "key '{}' 的请求内容已变化",
                idempotency_key.as_str()
            )));
        }
        receipt.replayed = true;
        tx.commit()?;
        return Ok(receipt);
    }

    ensure_no_temporal_regression(&tx, &entry)?;
    let existing = tx
        .query_row(
            "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
             FROM entries WHERE entry_id = ?1;",
            [&entry.entry_id],
            EntryRow::from_row,
        )
        .optional()?;
    let created = existing.is_none();
    let changed = match existing {
        Some(row) => row.into_entry(None)? != entry,
        None => true,
    };
    if changed {
        writer_insert_core(&tx, entry.clone())?;
    }
    let receipt = WriteReceipt {
        entry_id: entry.entry_id,
        changed,
        created,
        replayed: false,
        reason: ArchiveReason::Upsert,
    };
    tx.execute(
        "INSERT INTO wiki_write_receipts
         (idempotency_key, entry_id, request_digest, created, changed, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            idempotency_key.as_str(),
            receipt.entry_id,
            request_digest,
            i64::from(receipt.created),
            i64::from(receipt.changed),
            serde_json::to_string(&receipt.reason)?,
        ],
    )?;
    tx.commit()?;
    Ok(receipt)
}

fn read_write_receipt(
    conn: &Connection,
    key: &IdempotencyKey,
) -> Result<Option<WriteReceipt>, WikiError> {
    conn.query_row(
        "SELECT entry_id, created, changed, reason FROM wiki_write_receipts
         WHERE idempotency_key = ?1;",
        [key.as_str()],
        |row| {
            Ok(WriteReceipt {
                entry_id: row.get(0)?,
                created: row.get::<_, i64>(1)? != 0,
                changed: row.get::<_, i64>(2)? != 0,
                replayed: false,
                reason: serde_json::from_str(&row.get::<_, String>(3)?).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?,
            })
        },
    )
    .optional()
    .map_err(WikiError::from)
}

fn receipt_request_digest(conn: &Connection, key: &IdempotencyKey) -> Result<String, WikiError> {
    conn.query_row(
        "SELECT request_digest FROM wiki_write_receipts WHERE idempotency_key = ?1;",
        [key.as_str()],
        |row| row.get(0),
    )
    .map_err(WikiError::from)
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 写入线程:在单事务中执行 entries 与 FTS5 写入
///
/// 返回 `true` 表示真实新增条目,`false` 表示仅为 UPSERT 替换。
fn writer_insert(conn: &mut Connection, entry: WikiEntry) -> Result<bool, WikiError> {
    let tx = conn.transaction()?;
    let is_new = writer_insert_core(&tx, entry)?;
    tx.commit()?;
    Ok(is_new)
}

/// 在写入前检查时间状态单调性,检查与 UPSERT 共用同一事务
fn ensure_no_temporal_regression(conn: &Connection, entry: &WikiEntry) -> Result<(), WikiError> {
    let stored_meta: Option<String> = conn
        .query_row(
            "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
            params![entry.entry_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    let Some(stored_meta) = stored_meta else {
        return Ok(());
    };
    let meta: TemporalMeta =
        serde_json::from_str(&stored_meta).map_err(|error| WikiError::CorruptEntry {
            entry_id: entry.entry_id.clone(),
            reason: format!("temporal_meta JSON is invalid: {error}"),
        })?;
    if meta.transition_type.is_archived() && !entry.is_archived() {
        return Err(WikiError::TemporalStateRegression {
            entry_id: entry.entry_id.clone(),
        });
    }
    Ok(())
}

/// 写入线程:带矛盾检测的插入(P3-W11.2)— 事务内原子执行
///
/// 操作序列(单事务,保证原子性):
/// 1. 写入新条目(entry,保持 Current,复用 `writer_insert_core`)
/// 2. 标记旧条目(target_ids)为 Historical(更新 temporal_meta,INV-8 单调性)
/// 3. 写入矛盾关系(relations)到 `entry_relations` 表
///
/// entries 写入及随后对旧条目的 UPDATE 均由 AFTER INSERT/UPDATE 触发器
/// 在本事务内同步 FTS5;任一步失败都会回滚主表与索引。
///
/// WHY 事务:避免 TOCTOU + 保证原子性(部分失败回滚,谱系完整性)
///
/// # INV-8 归档单调性
///
/// 标记 Historical 是单向降级(Current → Historical),不可逆向。
/// `mark_entry_historical` 对已是 Historical 的条目为 no-op,保证幂等。
///
/// 返回 `true` 表示新条目真实新增(UPSERT 已存在条目时返回 false)
fn writer_insert_with_contradiction_check(
    conn: &mut Connection,
    entry: WikiEntry,
    target_ids: Vec<String>,
    relations: Vec<EntryRelation>,
) -> Result<bool, WikiError> {
    // 先取得 SQLite 写锁,再复验读池快照中的目标,消除候选检测到提交之间的 TOCTOU。
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    verify_contradiction_targets(&tx, &target_ids)?;

    // 1. 写入新条目(保持 Current,复用 writer_insert_core)
    //
    // WHY 先写新条目(P3-W11.2.4 修复):
    // entry_relations 表有 FOREIGN KEY 约束引用 entries(entry_id),
    // 矛盾关系的 source_id(新条目)必须先存在于 entries 表才能写入关系记录。
    // 原顺序(先标记 Historical → 写关系 → 写新条目)导致 source_id 尚未存在,
    // 触发 "FOREIGN KEY constraint failed"(SQLite extended_code 787)。
    // 调整为:先写新条目 → 标记旧条目 Historical → 写矛盾关系,确保 FK 完整性。
    // Transaction: Deref<Target=Connection>,&tx 自动解引用为 &Connection
    let is_new = writer_insert_core(&tx, entry)?;

    // 2. 标记旧条目为 Historical(P3-W11.2 INV-8 单调性)
    for target_id in &target_ids {
        mark_entry_historical(&tx, target_id)?;
    }

    // 3. 写入矛盾关系到 entry_relations 表(INSERT OR REPLACE 保证幂等)
    //
    // WHY 此时写入:新条目(步骤 1)与旧条目(步骤 2 标记 Historical 但仍存在于 entries 表)
    // 均已存在,FOREIGN KEY 约束(source_id/target_id → entries.entry_id)可满足。
    for rel in &relations {
        tx.execute(
            "INSERT OR REPLACE INTO entry_relations
                (relation_id, source_id, target_id, kind, evidence, confidence, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
            params![
                &rel.relation_id,
                &rel.source_id,
                &rel.target_id,
                rel.kind.as_str(),
                &rel.evidence,
                rel.confidence,
                rel.created_at.to_rfc3339(),
            ],
        )?;
    }

    tx.commit()?;
    Ok(is_new)
}

/// 写锁内复验候选仍存在且为 Current;状态变化或损坏均使整批回滚。
fn verify_contradiction_targets(tx: &Transaction, target_ids: &[String]) -> Result<(), WikiError> {
    for target_id in target_ids {
        let stored: Option<Option<String>> = tx
            .query_row(
                "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
                params![target_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?;
        let Some(stored) = stored else {
            return Err(WikiError::EntryNotFound(target_id.clone()));
        };
        if let Some(json) = stored {
            let meta: TemporalMeta =
                serde_json::from_str(&json).map_err(|error| WikiError::CorruptEntry {
                    entry_id: target_id.clone(),
                    reason: format!("temporal_meta JSON is invalid: {error}"),
                })?;
            if !meta.transition_type.is_current() {
                return Err(WikiError::TemporalStateRegression {
                    entry_id: target_id.clone(),
                });
            }
        }
    }
    Ok(())
}

/// 在事务内标记条目为 Historical(P3-W11.2 INV-8 单调性)
///
/// 逻辑(与 `WikiEntry::mark_historical` 一致,作用于数据库行):
/// - 现有 temporal_meta 存在 → 保留 `valid_from`/`confidence`,仅改 `transition_type = Historical`
/// - 现有 temporal_meta 为 None → 创建新的 Historical meta(`valid_from=now`, `confidence=0.5`)
///
/// WHY confidence=0.5:被矛盾的旧条目置信度降低,但保留谱系(不删除,INV-8)
///
/// # 幂等性
///
/// 对已是 Historical 的条目为 no-op(`transition_type` 不变),保证幂等。
///
/// # 参数
///
/// - `tx`:事务引用(确保在事务内执行,避免部分更新)
/// - `entry_id`:待标记的条目 ID
fn mark_entry_historical(tx: &Transaction, entry_id: &str) -> Result<(), WikiError> {
    // 读取现有 temporal_meta(Option<String>,NULL → None)
    //
    // WHY 用 Option<String> 而非 String 读取(P3-W11.2.4 修复):
    // `row.get::<_, String>(0)` 对 NULL 值返回 `Err(InvalidColumnType)`,
    // 而 `.optional()` 只处理 `QueryReturnedNoRows`,不处理 `InvalidColumnType`,
    // 导致老条目(temporal_meta=NULL)的矛盾检测写入失败。
    // 用 `Option<String>` 让 NULL 返回 `Ok(None)`,`.flatten()` 展平 `Option<Option<String>>`。
    let current_meta_json: Option<String> = tx
        .query_row(
            "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
            params![entry_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();

    // 构造 Historical 状态的 temporal_meta
    let now_ts = Utc::now().timestamp();
    let new_meta = match current_meta_json {
        Some(json) => {
            let mut meta: TemporalMeta =
                serde_json::from_str(&json).map_err(|error| WikiError::CorruptEntry {
                    entry_id: entry_id.to_string(),
                    reason: format!("temporal_meta JSON is invalid: {error}"),
                })?;
            // INV-8 单调性:已是 Historical 则 no-op;否则改 transition_type
            if meta.transition_type != TransitionType::Historical {
                meta.transition_type = TransitionType::Historical;
            }
            meta
        }
        None => {
            // 老条目无 temporal_meta,创建 Historical meta
            // WHY confidence=0.5:被矛盾的旧条目置信度降低(从默认 1.0 降级)
            TemporalMeta {
                valid_from: now_ts,
                valid_until: Some(now_ts),
                transition_type: TransitionType::Historical,
                confidence: 0.5,
            }
        }
    };
    let new_meta_json = serde_json::to_string(&new_meta)?;

    let updated = tx.execute(
        "UPDATE entries SET temporal_meta = ?2 WHERE entry_id = ?1;",
        params![entry_id, &new_meta_json],
    )?;
    if updated == 0 {
        return Err(WikiError::EntryNotFound(entry_id.to_string()));
    }
    Ok(())
}

/// 写入线程:显式归档并返回是否实际改变状态。
fn writer_archive(
    conn: &mut Connection,
    entry_id: String,
    reason: ArchiveReason,
) -> Result<WriteReceipt, WikiError> {
    let tx = conn.transaction()?;
    let stored_meta: Option<Option<String>> = tx
        .query_row(
            "SELECT temporal_meta FROM entries WHERE entry_id = ?1;",
            params![entry_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?;
    let Some(stored_meta) = stored_meta else {
        return Err(WikiError::EntryNotFound(entry_id));
    };
    let changed = match stored_meta {
        Some(json) => {
            let meta: TemporalMeta =
                serde_json::from_str(&json).map_err(|error| WikiError::CorruptEntry {
                    entry_id: entry_id.clone(),
                    reason: format!("temporal_meta JSON is invalid: {error}"),
                })?;
            meta.transition_type != TransitionType::Historical
        }
        None => true,
    };
    if changed {
        mark_entry_historical(&tx, &entry_id)?;
        tx.execute(
            "UPDATE entries SET updated_at = ?1 WHERE entry_id = ?2;",
            params![Utc::now().to_rfc3339(), entry_id],
        )?;
    }
    tx.commit()?;
    tracing::info!(entry_id, reason = ?reason, changed, "wiki entry archive completed");
    Ok(WriteReceipt {
        entry_id,
        changed,
        created: false,
        replayed: false,
        reason,
    })
}

/// 写入线程:执行 delete 并联动标记悬空锚点
///
/// entries 的 DELETE 触发器在同一事务内清除 FTS5 索引,随后再联动标记悬空锚点。
///
/// 返回 `true` 表示真实删除条目,`false` 表示条目不存在(幂等删除)。
fn writer_delete(conn: &mut Connection, entry_id: String) -> Result<bool, WikiError> {
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM entries WHERE entry_id = ?1;",
        params![&entry_id],
    )?;
    let deleted = tx.changes() > 0;

    let now_iso = Utc::now().to_rfc3339();
    tx.execute(
        "UPDATE anchors SET is_dangling = 1, updated_at = ?1 WHERE entity_id = ?2;",
        params![now_iso, entry_id],
    )?;

    tx.commit()?;
    Ok(deleted)
}

/// 写入线程:批量 insert
///
/// 在单一 SQLite 事务中执行所有条目写入,只提交一次,降低事务开销。
/// 返回本次真实新增的条目数(UPSERT 已存在的条目不计入)。
///
/// 所有 entries 写入通过数据库触发器在本事务内同步 FTS5,无需按新增或
/// UPSERT 选择不同的应用层索引策略。
fn writer_insert_batch(conn: &mut Connection, entries: Vec<WikiEntry>) -> Result<usize, WikiError> {
    let tx = conn.transaction()?;
    let mut newly_inserted: usize = 0;
    for entry in entries {
        let is_new = writer_insert_core(&tx, entry)?;
        if is_new {
            newly_inserted += 1;
        }
    }
    tx.commit()?;
    Ok(newly_inserted)
}

/// 写入线程:创建锚点
fn writer_create_anchor(conn: &Connection, anchor: IscmAnchor) -> Result<(), WikiError> {
    conn.execute(
        "INSERT INTO anchors
            (anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7);",
        params![
            anchor.anchor_id.to_string(),
            anchor.layer.as_str(),
            anchor.crate_name,
            anchor.entity_id,
            anchor.created_at.to_rfc3339(),
            anchor.updated_at.to_rfc3339(),
            anchor.is_dangling as i64,
        ],
    )?;
    Ok(())
}

/// 写入线程:解析锚点,必要时懒标记悬空
fn writer_resolve_anchor(conn: &Connection, anchor_id: Uuid) -> Result<WikiEntry, WikiError> {
    let anchor_row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT entity_id, layer, is_dangling FROM anchors WHERE anchor_id = ?1;",
            params![anchor_id.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;

    let (entity_id, _layer_str, is_dangling) =
        anchor_row.ok_or_else(|| WikiError::EntryNotFound(format!("anchor {anchor_id}")))?;

    if is_dangling != 0 {
        return Err(WikiError::AnchorDangling(format!(
            "anchor {anchor_id} marked dangling"
        )));
    }

    let entry_result = conn
        .query_row(
            "SELECT entry_id, title, content, tags, embedding, created_at, updated_at, temporal_meta
             FROM entries WHERE entry_id = ?1;",
            params![entity_id],
            EntryRow::from_row,
        )
        .optional()?;
    let entry_result = entry_result.map(|row| row.into_entry(None)).transpose()?;

    match entry_result {
        Some(entry) => Ok(entry),
        None => {
            let now_iso = Utc::now().to_rfc3339();
            conn.execute(
                "UPDATE anchors SET is_dangling = 1, updated_at = ?1
                 WHERE anchor_id = ?2;",
                params![now_iso, anchor_id.to_string()],
            )?;
            Err(WikiError::AnchorDangling(format!(
                "anchor {anchor_id} entity {entity_id} missing"
            )))
        }
    }
}

/// 写入线程:标记锚点悬空
fn writer_mark_dangling(conn: &Connection, anchor_id: Uuid) -> Result<(), WikiError> {
    let now_iso = Utc::now().to_rfc3339();
    let affected = conn.execute(
        "UPDATE anchors SET is_dangling = 1, updated_at = ?1 WHERE anchor_id = ?2;",
        params![now_iso, anchor_id.to_string()],
    )?;
    if affected == 0 {
        return Err(WikiError::EntryNotFound(format!("anchor {anchor_id}")));
    }
    Ok(())
}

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
    let layer = Layer::from_str(&layer_str).unwrap_or(Layer::L5_Knowledge);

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
            verify_contradiction_targets(&tx, &[entry_id.to_string()])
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
    /// 逐条 `try_recv` 会把无关事件误当失败。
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
}
