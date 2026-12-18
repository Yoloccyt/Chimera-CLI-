use std::path::Path;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use event_bus::EventBus;
use rusqlite::{Connection, OptionalExtension};
use tokio::sync::mpsc;

use crate::error::WikiError;
use crate::fts::{self, FtsCapability};
use crate::metrics::WikiMetrics;
use crate::store::writer::{run_writer, WriterContext};
use crate::types::WikiConfig;

use super::WikiStore;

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
        // WAL 读并发不阻塞，但 checkpoint/写锁切换时仍需短暂等待；未设
        // busy_timeout 会让 SQLITE_BUSY 立即上抛（覆盖率/慢盘下可复现）。
        writer_conn.busy_timeout(Duration::from_secs(5))?;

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
            conn.busy_timeout(Duration::from_secs(5))?;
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
pub(super) fn count_to_u32(count: i64) -> Result<u32, WikiError> {
    u32::try_from(count).map_err(|_| WikiError::CountOverflow { count })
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
pub(super) fn invalid_temporal_entry(conn: &Connection) -> rusqlite::Result<Option<String>> {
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
