//! Wiki 存储层门面 — SQLite 持久化、只读连接池与 HNSW 生命周期。
//!
//! 对应架构层:L5 Knowledge。公开 `WikiStore` API 保持不变，具体路径拆分为
//! `reads` / `writes` / `hnsw` 三个责任模块。

mod hnsw;
mod ingest;
mod model;
mod reads;
mod writer;
mod writes;

pub use ingest::IngestSummary;
pub use model::{ArchiveReason, WriteReceipt};
pub use writer::WriteQueueSnapshot;

use event_bus::EventBus;
use nexus_compute::HnswStore;
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::mpsc;

use crate::error::WikiError;
use crate::fts::{self, FtsCapability};
use crate::metrics::WikiMetrics;
use crate::store::writer::{run_writer, QueuedWrite, WriterState};
use crate::types::{WikiConfig, WikiEntry};

/// Wiki 存储器 — 封装 SQLite Connection，提供线程安全的条目 CRUD。
///
/// 写操作通过专用写入线程序列化，读操作通过只读连接池并发执行。
/// `Clone` 共享同一个写入线程、读连接池和 HNSW 发布状态。
pub struct WikiStore {
    write_tx: mpsc::Sender<QueuedWrite>,
    writer_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    read_conns: Arc<Vec<Mutex<Connection>>>,
    next_reader: AtomicUsize,
    config: WikiConfig,
    fts_capability: FtsCapability,
    metrics: Arc<WikiMetrics>,
    entry_count: Arc<AtomicUsize>,
    hnsw: Arc<RwLock<Option<Arc<HnswStore>>>>,
    hnsw_epoch: Arc<AtomicUsize>,
    hnsw_built_epoch: Arc<AtomicUsize>,
    hnsw_rebuild_lock: Arc<tokio::sync::Mutex<()>>,
    /// 写提交与 HNSW 发布共用的短临界区；快照读取和建图不持有此锁。
    hnsw_publish_lock: Arc<Mutex<()>>,
    writer_state: Arc<WriterState>,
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
            hnsw_publish_lock: Arc::clone(&self.hnsw_publish_lock),
            writer_state: Arc::clone(&self.writer_state),
        }
    }
}

impl Drop for WikiStore {
    fn drop(&mut self) {
        drop(std::mem::replace(&mut self.write_tx, mpsc::channel(1).0));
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

pub(crate) fn observe_corrupt_read(metrics: &WikiMetrics, error: WikiError) -> WikiError {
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

fn validate_idempotency_key(
    key: &nexus_contracts::knowledge::IdempotencyKey,
) -> Result<(), WikiError> {
    if key.as_str().trim().is_empty() || key.as_str().len() > 256 {
        return Err(WikiError::InvalidInput(
            "idempotency key must contain 1..=256 bytes".into(),
        ));
    }
    Ok(())
}

impl WikiStore {
    /// 使用默认配置打开/创建数据库。
    pub fn open(path: &Path) -> Result<Self, WikiError> {
        let config = WikiConfig {
            db_path: path.to_path_buf(),
            ..Default::default()
        };
        Self::open_with_config(config)
    }

    /// 使用指定配置打开/创建数据库，并启动专用写入线程与只读连接池。
    pub fn open_with_config(config: WikiConfig) -> Result<Self, WikiError> {
        config.hybrid_search.validate()?;
        if config.write_queue_capacity == 0 {
            return Err(WikiError::InvalidInput(
                "write queue capacity must be greater than zero".into(),
            ));
        }
        let db_path = config.db_path.to_string_lossy();
        if db_path == ":memory:" {
            return Err(WikiError::DatabaseError(
                rusqlite::Error::InvalidParameterName(
                    ":memory: is not supported; use a file path".into(),
                ),
            ));
        }

        let mut writer_conn = Connection::open(&config.db_path)?;
        if config.wal_enabled {
            writer_conn.pragma_update(None, "journal_mode", "WAL")?;
            writer_conn.pragma_update(None, "synchronous", "NORMAL")?;
            writer_conn.pragma_update(None, "wal_autocheckpoint", "1000")?;
        }
        init_schema(&writer_conn)?;
        let fts_capability = if config.fts_enabled {
            fts::init_fts_table(&mut writer_conn)?
        } else {
            FtsCapability::Unavailable
        };

        let initial_count: u32 = {
            let count: i64 = writer_conn
                .query_row("SELECT COUNT(*) FROM entries;", [], |row| row.get(0))
                .unwrap_or(0);
            u32::try_from(count).unwrap_or(0)
        };
        let queue_metrics = Arc::new(crate::store::writer::WriteQueueMetrics::default());
        let metrics = Arc::new(WikiMetrics::new());
        metrics.set_entries(initial_count);
        let entry_count = Arc::new(AtomicUsize::new(initial_count as usize));
        let hnsw_epoch = Arc::new(AtomicUsize::new(0));
        let hnsw_publish_lock = Arc::new(Mutex::new(()));
        let bus = Arc::new(RwLock::new(None));
        let writer_state = Arc::new(WriterState {
            metrics: Arc::clone(&metrics),
            entry_count: Arc::clone(&entry_count),
            hnsw_epoch: Arc::clone(&hnsw_epoch),
            hnsw_publish_lock: Arc::clone(&hnsw_publish_lock),
            vector_dim: config.vector_dim,
            bus: Arc::clone(&bus),
            queue_metrics: Arc::clone(&queue_metrics),
            #[cfg(test)]
            completion_panic_phase: None,
        });
        let (tx, rx) = mpsc::channel(config.write_queue_capacity);
        let state_for_writer = WriterState {
            metrics: Arc::clone(&metrics),
            entry_count: Arc::clone(&entry_count),
            hnsw_epoch: Arc::clone(&hnsw_epoch),
            hnsw_publish_lock: Arc::clone(&hnsw_publish_lock),
            vector_dim: config.vector_dim,
            bus,
            queue_metrics,
            #[cfg(test)]
            completion_panic_phase: None,
        };
        let handle = std::thread::spawn(move || run_writer(writer_conn, rx, state_for_writer));

        let pool_size = config.read_pool_size.max(1);
        let mut read_conns = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            let conn = Connection::open_with_flags(
                &config.db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            if config.wal_enabled {
                conn.pragma_update(None, "synchronous", "NORMAL")?;
                conn.pragma_update(None, "wal_autocheckpoint", "1000")?;
            }
            // SQLITE_OPEN_READ_ONLY 是不可撤销的写边界；query_only 仅作纵深防御。
            conn.execute_batch("PRAGMA query_only = ON;")?;
            read_conns.push(Mutex::new(conn));
        }

        Ok(Self {
            write_tx: tx,
            writer_handle: Arc::new(Mutex::new(Some(handle))),
            read_conns: Arc::new(read_conns),
            next_reader: AtomicUsize::new(0),
            config,
            fts_capability,
            metrics,
            entry_count,
            hnsw: Arc::new(RwLock::new(None)),
            hnsw_epoch,
            hnsw_built_epoch: Arc::new(AtomicUsize::new(usize::MAX)),
            hnsw_rebuild_lock: Arc::new(tokio::sync::Mutex::new(())),
            hnsw_publish_lock,
            writer_state,
        })
    }

    /// 链式注入事件总线。
    #[must_use]
    pub fn with_event_bus(self, bus: EventBus) -> Self {
        if let Ok(mut slot) = self.writer_state.bus.write() {
            *slot = Some(bus);
        }
        self
    }

    /// 返回有界写队列的深度、等待、取消与 writer 终态失败指标快照。
    pub fn write_queue_metrics(&self) -> WriteQueueSnapshot {
        self.writer_state
            .queue_metrics
            .snapshot(self.config.write_queue_capacity)
    }

    /// 返回配置的引用。
    pub fn config(&self) -> &WikiConfig {
        &self.config
    }

    /// 返回 FTS5 tokenizer 能力状态。
    pub fn fts_capability(&self) -> FtsCapability {
        self.fts_capability
    }

    /// 计算一次 Wiki 写入的 `wiki_hash` — 变更 entry_id 集合的 SHA-256 hex。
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
            let _ = write!(&mut hex, "{byte:02x}");
        }
        hex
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
pub(crate) const CURRENT_ONLY_PREDICATE: &str =
    "temporal_meta IS NULL OR (json_valid(temporal_meta) AND json_extract(temporal_meta, '$.transition_type') = 'Current')";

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

/// 校验条目 embedding 与配置维度一致且每个值均为有限数。
fn validate_embedding(entry: &WikiEntry, expected_dim: usize) -> Result<(), WikiError> {
    validate_embedding_values(&entry.entry_id, &entry.embedding, expected_dim)
}

/// 校验 embedding 的维度与有限性，写入口和查询入口共用。
pub(crate) fn validate_embedding_values(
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

/// 将 f32 向量序列化为小端序 BLOB。
pub(crate) fn embedding_to_blob(embedding: &[f32]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(embedding.len() * 4);
    for &v in embedding {
        blob.extend_from_slice(&v.to_le_bytes());
    }
    blob
}

/// 将小端序 BLOB 反序列化为 f32 向量。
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

/// 严格解码持久化 embedding，拒绝坏长度、错维度及非有限数值。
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, deprecated)]
mod tests {
    use super::*;
    use crate::store::writes::verify_contradiction_targets;
    use nexus_contracts::{TemporalMeta, TransitionType};
    use rusqlite::{params, TransactionBehavior};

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
            Err(WikiError::CorruptEntry { .. })
        ));
    }

    #[tokio::test]
    async fn cancelled_rebuild_does_not_publish_after_read_connection_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let store = WikiStore::open_with_config(
            WikiConfig::with_path(dir.path().join("cancel-rebuild.db")).read_pool_size(1),
        )
        .unwrap();
        store.insert(wiki_entry("seed")).await.unwrap();
        store.ensure_hnsw_index().await.unwrap();
        let built_before = store.hnsw_built_epoch.load(Ordering::Acquire);
        store.insert(wiki_entry("during-cancel")).await.unwrap();

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocker_store = store.clone();
        let blocker = tokio::task::spawn_blocking(move || {
            blocker_store.with_read_conn_sync(move |_| {
                started_tx.send(()).expect("send blocker start");
                release_rx.recv().expect("release blocker");
                Ok(())
            })
        });
        started_rx.await.unwrap();

        let rebuild_store = store.clone();
        let rebuild = tokio::spawn(async move { rebuild_store.ensure_hnsw_index().await });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        rebuild.abort();
        release_tx.send(()).unwrap();
        blocker.await.unwrap().unwrap();

        // 旧实现会在阻塞任务继续执行时发布并把 built_epoch 推进；新实现只能保持原值。
        drop(store.read_conns[0].lock().unwrap());
        assert_eq!(store.hnsw_built_epoch.load(Ordering::Acquire), built_before);
        store.ensure_hnsw_index().await.unwrap();
        assert_eq!(
            store.hnsw_built_epoch.load(Ordering::Acquire),
            store.hnsw_epoch.load(Ordering::Acquire)
        );
    }

    #[tokio::test]
    async fn stale_hnsw_snapshot_is_discarded_before_publication() {
        let dir = tempfile::tempdir().unwrap();
        let store = WikiStore::open(&dir.path().join("stale-rebuild.db")).unwrap();
        store.insert(wiki_entry("seed")).await.unwrap();
        store.ensure_hnsw_index().await.unwrap();
        let built_before = store.hnsw_built_epoch.load(Ordering::Acquire);
        let stale_epoch = store.hnsw_epoch.load(Ordering::Acquire);
        store.insert(wiki_entry("newer")).await.unwrap();

        let published = store.rebuild_hnsw_snapshot(stale_epoch).await.unwrap();
        assert!(!published, "epoch 已变化的快照不得发布");
        assert_eq!(store.hnsw_built_epoch.load(Ordering::Acquire), built_before);

        store.ensure_hnsw_index().await.unwrap();
        let hits = store
            .hybrid_query("no-sparse-match", Some(&[0.0; 512]), 10)
            .await
            .unwrap();
        assert!(hits
            .iter()
            .any(|hit| hit.doc_id == "newer" && hit.dense_rank.is_some()));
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
        let blob = vec![0u8, 1, 2];
        assert!(blob_to_embedding(&blob).is_empty());
    }

    use proptest::prelude::*;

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
                "2s 内未收到 WikiUpdated"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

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
        let dir = tempfile::TempDir::new().unwrap();
        let store = WikiStore::open(&dir.path().join("wiki.db")).unwrap();
        let err = store
            .insert(sensitive_wiki_entry("sec-1"))
            .await
            .unwrap_err();
        assert!(matches!(err, WikiError::SensitiveContent(ref id) if id == "sec-1"));
        assert_eq!(store.count().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn insert_batch_blocks_whole_batch_on_one_sensitive_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = WikiStore::open(&dir.path().join("wiki.db")).unwrap();
        let err = store
            .insert_batch(vec![wiki_entry("ok-1"), sensitive_wiki_entry("sec-2")])
            .await
            .unwrap_err();
        assert!(matches!(err, WikiError::SensitiveContent(ref id) if id == "sec-2"));
        assert_eq!(store.count().await.unwrap(), 0);
        assert!(store.get("ok-1".into()).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn insert_with_contradiction_check_blocks_sensitive_entry() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = WikiStore::open(&dir.path().join("wiki.db")).unwrap();
        let err = store
            .insert_with_contradiction_check(sensitive_wiki_entry("con-sec"))
            .await
            .unwrap_err();
        assert!(matches!(err, WikiError::SensitiveContent(ref id) if id == "con-sec"));
        assert_eq!(store.count().await.unwrap(), 0);
        let ok = store
            .insert_with_contradiction_check(wiki_entry("con-ok"))
            .await
            .unwrap();
        assert!(ok.inserted);
        assert_eq!(store.count().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn insert_publishes_wiki_updated_with_new_entry_delta() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_bus(&dir, bus);
        store.insert(wiki_entry("e-one")).await.unwrap();
        let (hash, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 1);
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[tokio::test]
    async fn upsert_of_existing_entry_publishes_zero_delta() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_bus(&dir, bus);
        store.insert(wiki_entry("e-dup")).await.unwrap();
        recv_wiki_updated(&mut rx);
        store.insert(wiki_entry("e-dup")).await.unwrap();
        let (_, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 0);
    }

    #[tokio::test]
    async fn insert_batch_publishes_one_event_with_new_only_delta() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_bus(&dir, bus);
        store.insert(wiki_entry("b-0")).await.unwrap();
        recv_wiki_updated(&mut rx);
        store
            .insert_batch(vec![
                wiki_entry("b-0"),
                wiki_entry("b-1"),
                wiki_entry("b-2"),
            ])
            .await
            .unwrap();
        let (hash, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 2);
        assert_eq!(hash.len(), 64);
        let extra = rx.try_recv();
        assert!(matches!(extra, Ok(None) | Err(_)));
    }

    #[tokio::test]
    async fn contradiction_check_insert_publishes_wiki_updated() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_bus(&dir, bus);
        store
            .insert_with_contradiction_check(wiki_entry("c-1"))
            .await
            .unwrap();
        let (_, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 1);
    }

    #[tokio::test]
    async fn contradiction_check_upsert_of_existing_publishes_zero_delta() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let dir = tempfile::TempDir::new().unwrap();
        let store = store_with_bus(&dir, bus);
        store
            .insert_with_contradiction_check(wiki_entry("cc-dup"))
            .await
            .unwrap();
        recv_wiki_updated(&mut rx);
        store
            .insert_with_contradiction_check(wiki_entry("cc-dup"))
            .await
            .unwrap();
        let (_, delta) = recv_wiki_updated(&mut rx);
        assert_eq!(delta, 0);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn wiki_hash_is_set_function_and_unambiguous(
            ids in prop::collection::vec("[a-z0-9]{1,6}", 2..5)
        ) {
            let mut reversed = ids.clone();
            reversed.reverse();
            let a = WikiStore::wiki_update_hash(ids.iter().map(|s| s.as_str()));
            let b = WikiStore::wiki_update_hash(reversed.iter().map(|s| s.as_str()));
            prop_assert_eq!(a, b);
            let ab_c = WikiStore::wiki_update_hash(["ab", "c"].iter().copied());
            let a_bc = WikiStore::wiki_update_hash(["a", "bc"].iter().copied());
            prop_assert_ne!(ab_c, a_bc);
        }
    }
}
