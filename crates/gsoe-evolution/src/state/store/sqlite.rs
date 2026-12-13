use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use nexus_events::NexusEvent;
use rusqlite::{Connection, OptionalExtension};

use super::super::migration::{migrate_and_guard, SCHEMA_VERSION};
use super::super::outbox::OutboxEvent;
use super::super::snapshot::EvolutionSnapshot;
use super::error::GsoeStateError;
use super::sql::UPSERT_STATE_GUARDED_SQL;
use super::trait_def::{EvolutionStateStore, SaveReceipt, StateBoxFuture};

/// SQLite 实现 — 独立状态库(与 repo-wiki 知识库完全隔离,全局约束)。
///
/// 进程内共享:`Arc<Mutex<Connection>>`;跨进程并发由 SQLite 文件锁 +
/// `busy_timeout` 兜底,CAS 语义在应用层保证(见 `save`)。
pub struct SqliteEvolutionStateStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteEvolutionStateStore {
    /// 打开(或创建)状态库并执行 v1 迁移 + 版本守卫。
    ///
    /// # 错误
    /// - `Unavailable`:目录创建/连接/迁移失败;
    /// - `FutureSchema`:文件 schema 版本高于当前代码。
    pub fn open(path: &Path) -> Result<Self, GsoeStateError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|error| GsoeStateError::Unavailable {
                    reason: format!("创建状态库目录 {} 失败: {error}", parent.display()),
                })?;
            }
        }
        let conn = Connection::open(path).map_err(unavailable)?;
        // 跨进程写冲突兜底(第二个进程等锁而非立刻 SQLITE_BUSY);
        // journal_mode=WAL 允许读写并发(发布者读 outbox 时另一进程写)。
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(unavailable)?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(unavailable)?;
        migrate_and_guard(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// 读取当前修订号(空库 = 0)。
    fn current_revision(conn: &Connection) -> Result<u64, GsoeStateError> {
        let revision: Option<i64> = conn
            .query_row("SELECT revision FROM state WHERE id = 1", [], |row| {
                row.get(0)
            })
            .optional()
            .map_err(unavailable)?;
        revision.map_or(Ok(0), |value| {
            u64::try_from(value).map_err(|_| GsoeStateError::Unavailable {
                reason: format!("state.revision 为负({value})"),
            })
        })
    }
}

impl EvolutionStateStore for SqliteEvolutionStateStore {
    fn load(&self) -> StateBoxFuture<'_, Result<Option<EvolutionSnapshot>, GsoeStateError>> {
        let conn = Arc::clone(&self.conn);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let conn = conn.lock().map_err(|_| poisoned())?;
                let row: Option<(i64, Vec<u8>)> = conn
                    .query_row(
                        "SELECT revision, payload FROM state WHERE id = 1",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()
                    .map_err(unavailable)?;
                let Some((row_revision, payload)) = row else {
                    return Ok(None);
                };
                let mut snapshot = EvolutionSnapshot::decode(&payload)?;
                if snapshot.schema_version > SCHEMA_VERSION {
                    return Err(GsoeStateError::FutureSchema {
                        found: snapshot.schema_version,
                        supported: SCHEMA_VERSION,
                    });
                }
                // revision 以 state 表为唯一权威:载荷内值(旧写路径/手工行可能
                // 不一致)被覆写,消除手工写与 CAS 写两种路径的口径分叉。
                snapshot.revision =
                    u64::try_from(row_revision).map_err(|_| GsoeStateError::Unavailable {
                        reason: format!("state.revision 为负({row_revision})"),
                    })?;
                Ok(Some(snapshot))
            })
            .await
            .map_err(join_err)?
        })
    }

    fn save(
        &self,
        snapshot: &EvolutionSnapshot,
        expected_revision: u64,
        outbox_events: Vec<NexusEvent>,
    ) -> StateBoxFuture<'_, Result<SaveReceipt, GsoeStateError>> {
        let conn = Arc::clone(&self.conn);
        let mut snapshot = snapshot.clone();
        Box::pin(async move {
            // CAS 修订号是确定性的(expected+1):先置位再编码,载荷内的
            // revision 即权威值;若随后 CAS 校验失败,本次编码作废无副作用。
            let new_revision = expected_revision.saturating_add(1);
            snapshot.revision = new_revision;
            // 预算预检在事务外先做(早失败,不写库)。
            let payload = snapshot.encode()?;
            tokio::task::spawn_blocking(move || {
                let mut conn = conn.lock().map_err(|_| poisoned())?;
                // 快路径:前置 revision 比对只为早退与空库洞拦截;
                // 真正的并发正确性由 UPSERT_STATE_GUARDED_SQL 的 WHERE
                // 守卫在语句执行期保证(见该常量文档)。
                let actual = Self::current_revision(&conn)?;
                if actual != expected_revision {
                    return Err(GsoeStateError::RevisionConflict {
                        expected: expected_revision,
                        actual,
                    });
                }

                let tx = conn.transaction().map_err(unavailable)?;
                // CAS 是 SQL 层原子的:并发写者先提交后,本语句 WHERE 判假 →
                // 0 行 → 冲突(写锁内对最新已提交行求值,无 TOCTOU)。
                let updated = tx
                    .execute(
                        UPSERT_STATE_GUARDED_SQL,
                        rusqlite::params![
                            SCHEMA_VERSION,
                            new_revision as i64,
                            payload,
                            Utc::now().to_rfc3339(),
                            expected_revision as i64,
                        ],
                    )
                    .map_err(unavailable)?;
                if updated == 0 {
                    // 并发写者已提交:在事务内读最新已提交行构造冲突错误
                    // (Transaction Deref 到 Connection,不再可变借用 conn)。
                    let actual = Self::current_revision(&tx)?;
                    return Err(GsoeStateError::RevisionConflict {
                        expected: expected_revision,
                        actual,
                    });
                }
                for event in &outbox_events {
                    let bytes = OutboxEvent::encode_event(event)?;
                    tx.execute(
                        "INSERT INTO outbox (revision, event_kind, payload, published)
                         VALUES (?1, ?2, ?3, 0)",
                        rusqlite::params![new_revision as i64, event.type_name(), bytes],
                    )
                    .map_err(unavailable)?;
                }
                // 本批 outbox 上界 = 最后插入行 rowid(AUTOINCREMENT 主键即 seq);
                // 无事件时无须 mark,置 0 语义化。
                let outbox_up_to_seq = if outbox_events.is_empty() {
                    0
                } else {
                    u64::try_from(tx.last_insert_rowid()).unwrap_or(u64::MAX)
                };
                tx.commit().map_err(unavailable)?;
                Ok(SaveReceipt {
                    revision: new_revision,
                    outbox_up_to_seq,
                })
            })
            .await
            .map_err(join_err)?
        })
    }

    fn drain_outbox(&self) -> StateBoxFuture<'_, Result<Vec<OutboxEvent>, GsoeStateError>> {
        let conn = Arc::clone(&self.conn);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let conn = conn.lock().map_err(|_| poisoned())?;
                let mut stmt = conn
                    .prepare(
                        "SELECT seq, revision, payload FROM outbox
                         WHERE published = 0 ORDER BY seq ASC",
                    )
                    .map_err(unavailable)?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, Vec<u8>>(2)?,
                        ))
                    })
                    .map_err(unavailable)?;
                let mut events = Vec::new();
                for row in rows {
                    let (seq, revision, payload) = row.map_err(unavailable)?;
                    events.push(OutboxEvent {
                        seq: u64::try_from(seq).map_err(|_| GsoeStateError::Unavailable {
                            reason: format!("outbox.seq 为负({seq})"),
                        })?,
                        revision: u64::try_from(revision).map_err(|_| {
                            GsoeStateError::Unavailable {
                                reason: format!("outbox.revision 为负({revision})"),
                            }
                        })?,
                        event: OutboxEvent::decode_event(&payload)?,
                    });
                }
                Ok(events)
            })
            .await
            .map_err(join_err)?
        })
    }

    fn mark_outbox_published(
        &self,
        up_to_seq: u64,
    ) -> StateBoxFuture<'_, Result<(), GsoeStateError>> {
        let conn = Arc::clone(&self.conn);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let conn = conn.lock().map_err(|_| poisoned())?;
                conn.execute(
                    "UPDATE outbox SET published = 1 WHERE seq <= ?1",
                    [up_to_seq as i64],
                )
                .map_err(unavailable)?;
                Ok(())
            })
            .await
            .map_err(join_err)?
        })
    }
}

/// rusqlite 错误统一包 `Unavailable`。
fn unavailable(error: rusqlite::Error) -> GsoeStateError {
    GsoeStateError::Unavailable {
        reason: format!("SQLite 状态库操作失败: {error}"),
    }
}

/// 锁中毒(临界区内无 panic 路径)统一语义。
fn poisoned() -> GsoeStateError {
    GsoeStateError::Unavailable {
        reason: "状态库连接锁中毒".to_string(),
    }
}

/// spawn_blocking join 失败(任务 panic)统一语义。
fn join_err(error: tokio::task::JoinError) -> GsoeStateError {
    GsoeStateError::Unavailable {
        reason: format!("状态库后台任务失败: {error}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::super::expand_tilde;
    use super::*;
    use crate::state::snapshot::{
        PersistedSpec, RegistrySnapshot, SignificanceState, MAX_SPEC_VERSIONS,
    };
    use crate::types::EvolutionPolicy;
    use nexus_contracts::spec::formal_props::SignalCounts;
    use nexus_contracts::EventMetadata;
    use nexus_contracts::HarnessMeta;
    use nexus_contracts::HarnessSpec;
    use nexus_contracts::RetryPolicy;

    fn empty_snapshot() -> EvolutionSnapshot {
        EvolutionSnapshot {
            schema_version: SCHEMA_VERSION,
            revision: 0,
            policy: EvolutionPolicy::default(),
            generation: 0,
            signal_counts: SignalCounts::default(),
            registry: RegistrySnapshot::default(),
            best_checkpoints: vec![],
            significance: SignificanceState::default(),
            rtl_shadow: vec![],
        }
    }

    fn minimal_spec(name: &str) -> HarnessSpec {
        HarnessSpec {
            meta: HarnessMeta {
                name: name.to_string(),
                version: 1,
                immutable: false,
                parent: None,
                task_type: None,
            },
            contracts: vec![],
            hops: vec![],
            retry: RetryPolicy::default(),
            auxiliary: None,
        }
    }

    fn policy_event(generation: u64) -> NexusEvent {
        NexusEvent::GsoePolicyUpdated {
            metadata: EventMetadata::new("gsoe-evolution"),
            generation,
            improvement: 0.5,
            new_mutation_rate: 0.1,
            new_selection_pressure: 1.5,
        }
    }

    #[tokio::test]
    async fn save_load_roundtrip_bumps_revision() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEvolutionStateStore::open(&dir.path().join("state.db")).unwrap();
        assert!(store.load().await.unwrap().is_none());

        let mut snapshot = empty_snapshot();
        snapshot.generation = 1;
        let receipt = store.save(&snapshot, 0, vec![]).await.unwrap();
        assert_eq!(receipt.revision, 1);
        assert_eq!(receipt.outbox_up_to_seq, 0, "无事件批无须 mark");

        let loaded = store.load().await.unwrap().expect("应有快照");
        assert_eq!(loaded.revision, 1);
        assert_eq!(loaded.generation, 1);
        assert_eq!(loaded.policy, snapshot.policy);
    }

    #[tokio::test]
    async fn revision_conflict_reports_actual() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEvolutionStateStore::open(&dir.path().join("state.db")).unwrap();
        let snapshot = empty_snapshot();
        store.save(&snapshot, 0, vec![]).await.unwrap();
        // 陈旧修订号重放必须被拒
        assert!(matches!(
            store.save(&snapshot, 0, vec![]).await,
            Err(GsoeStateError::RevisionConflict {
                expected: 0,
                actual: 1
            })
        ));
    }

    #[tokio::test]
    async fn outbox_events_roundtrip_and_mark() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEvolutionStateStore::open(&dir.path().join("state.db")).unwrap();
        let snapshot = empty_snapshot();
        let receipt = store
            .save(&snapshot, 0, vec![policy_event(1), policy_event(2)])
            .await
            .unwrap();

        let drained = store.drain_outbox().await.unwrap();
        assert_eq!(drained.len(), 2);
        assert!(drained
            .iter()
            .all(|event| event.revision == receipt.revision));
        assert_eq!(drained[0].seq, 1);
        assert_eq!(drained[1].seq, 2);
        // I-2 修复钉:outbox 上界 = 本批最大 seq(2),与 revision(1) 无关。
        assert_eq!(receipt.outbox_up_to_seq, 2);
        assert!(matches!(
            drained[0].event,
            NexusEvent::GsoePolicyUpdated { .. }
        ));

        let max_seq = drained.iter().map(|event| event.seq).max().unwrap();
        store.mark_outbox_published(max_seq).await.unwrap();
        assert!(store.drain_outbox().await.unwrap().is_empty());
        // mark 幂等
        store.mark_outbox_published(max_seq).await.unwrap();
    }

    #[tokio::test]
    async fn budget_exceeded_rejected_without_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEvolutionStateStore::open(&dir.path().join("state.db")).unwrap();
        let mut snapshot = empty_snapshot();
        snapshot.registry.specs = (0..=MAX_SPEC_VERSIONS as u32)
            .map(|index| PersistedSpec {
                name: format!("spec-{index}"),
                version: 1,
                spec: minimal_spec(&format!("spec-{index}")),
                source: "spec-registry".into(),
            })
            .collect();
        assert!(matches!(
            store.save(&snapshot, 0, vec![]).await,
            Err(GsoeStateError::BudgetExceeded { .. })
        ));
        // 拒绝后库仍为空(无副作用)
        assert!(store.load().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn open_rejects_future_schema_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        {
            let store = SqliteEvolutionStateStore::open(&path).unwrap();
            store.save(&empty_snapshot(), 0, vec![]).await.unwrap();
        }
        // 手工写高版本 schema_meta(模拟新版本二进制写过的文件)
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "UPDATE schema_meta SET value = '42' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            SqliteEvolutionStateStore::open(&path),
            Err(GsoeStateError::FutureSchema { found: 42, .. })
        ));
    }

    #[tokio::test]
    async fn two_instances_on_same_file_enforce_cas() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let store_a = SqliteEvolutionStateStore::open(&path).unwrap();
        let store_b = SqliteEvolutionStateStore::open(&path).unwrap();
        let snapshot = empty_snapshot();
        store_a.save(&snapshot, 0, vec![]).await.unwrap();
        // 第二实例持有陈旧修订号 → 冲突
        assert!(matches!(
            store_b.save(&snapshot, 0, vec![]).await,
            Err(GsoeStateError::RevisionConflict {
                expected: 0,
                actual: 1
            })
        ));
        // 同步后成功
        store_b.save(&snapshot, 1, vec![]).await.unwrap();
    }

    #[test]
    fn expand_tilde_passes_through_non_tilde_paths() {
        // 纯路径行为(不读 HOME/USERPROFILE,无 set_var 竞态):
        // 非 ~ 开头路径必须原样返回。
        let path = Path::new("some/relative/state.db");
        assert_eq!(expand_tilde(path), path.to_path_buf());
        let absolute = std::env::temp_dir().join("gsoe-abs-state.db");
        assert_eq!(expand_tilde(&absolute), absolute);
    }

    /// I-1 修复钉:CAS 守卫在 SQL 语句层原子生效——两个并发事务交错时,
    /// 后执行守卫 upsert 的连接对**最新已提交行**求值 WHERE,判假拒绝。
    ///
    /// 用两个裸连接复刻跨进程交错(conn_a 先 BEGIN 并写入未提交,
    /// conn_b 在 conn_a 提交后才执行守卫 upsert),若无 WHERE 守卫
    /// (旧 read-check-write 实现),conn_b 的语句会把 revision 覆盖回 2。
    #[test]
    fn cas_guard_is_atomic_under_interleaved_transactions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let seed = SqliteEvolutionStateStore::open(&path).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async { seed.save(&empty_snapshot(), 0, vec![]).await.unwrap() });
        drop(seed);

        let mut snapshot_v2 = empty_snapshot();
        snapshot_v2.revision = 2;
        let payload_v2 = snapshot_v2.encode().unwrap();

        let conn_a = Connection::open(&path).unwrap();
        let conn_b = Connection::open(&path).unwrap();
        conn_a.execute_batch("BEGIN").unwrap();
        // conn_a:expected=1 的守卫写入(新 revision=2),暂不提交
        let affected_a = conn_a
            .execute(
                UPSERT_STATE_GUARDED_SQL,
                rusqlite::params![
                    SCHEMA_VERSION,
                    2_i64,
                    payload_v2.clone(),
                    "2026-01-01T00:00:00Z",
                    1_i64
                ],
            )
            .unwrap();
        assert_eq!(affected_a, 1, "守卫 upsert 应命中");
        // conn_b 也以陈旧 expected=1 进入(BEGIN 在前,执行在 conn_a 提交后)
        conn_b.execute_batch("BEGIN").unwrap();
        conn_a.execute_batch("COMMIT").unwrap();
        // conn_b 的守卫语句在写锁内对最新已提交行(revision=2)求值 → 0 行
        let affected_b = conn_b
            .execute(
                UPSERT_STATE_GUARDED_SQL,
                rusqlite::params![
                    SCHEMA_VERSION,
                    2_i64,
                    payload_v2,
                    "2026-01-01T00:00:01Z",
                    1_i64
                ],
            )
            .unwrap();
        assert_eq!(
            affected_b, 0,
            "并发提交后 WHERE 必须判假(0 行)——CAS 守卫须为 SQL 层原子"
        );
        conn_b.execute_batch("ROLLBACK").unwrap();
        drop(conn_a);
        drop(conn_b);

        // revision 未被 conn_b 覆盖(仍为 2),且第二写者拿到 conflict 语义
        let store = SqliteEvolutionStateStore::open(&path).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let loaded = store.load().await.unwrap().unwrap();
            assert_eq!(loaded.revision, 2, "revision 不得被并发覆盖写回退");
            assert!(matches!(
                store.save(&empty_snapshot(), 1, vec![]).await,
                Err(GsoeStateError::RevisionConflict {
                    expected: 1,
                    actual: 2
                })
            ));
        });
    }

    /// M-2:载荷级 FutureSchema 守卫(load 双保险)的单测。
    #[tokio::test]
    async fn load_rejects_future_schema_payload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let store = SqliteEvolutionStateStore::open(&path).unwrap();
        // 手工写「未来载荷」(schema_version 高于当前代码)
        let mut future_snapshot = empty_snapshot();
        future_snapshot.schema_version = SCHEMA_VERSION + 1;
        let payload = future_snapshot.encode().unwrap();
        let conn = Connection::open(&path).unwrap();
        conn.execute(
            "INSERT INTO state (id, schema_version, revision, payload, updated_at)
             VALUES (1, ?1, 3, ?2, '2026-01-01T00:00:00Z')",
            rusqlite::params![SCHEMA_VERSION, payload],
        )
        .unwrap();
        drop(conn);

        assert!(matches!(
            store.load().await,
            Err(GsoeStateError::FutureSchema {
                found,
                supported: SCHEMA_VERSION
            }) if found == SCHEMA_VERSION + 1
        ));
    }
}
