//! EvolutionStateStore — GSOE 状态持久化端口与 SQLite 实现(计划 §3.7,Task 6 / D-07)
//!
//! # 端口语义
//!
//! 对象安全 trait(方法返回 boxed future),组合根按
//! `Option<Arc<dyn EvolutionStateStore>>` 注入:
//!
//! - **默认无 store(非 r2_unfreeze 装配)**:引擎/注册表行为与 Task 5 之前
//!   完全一致(纯内存态),`save`/`load` 从不被调用;
//! - **r2_unfreeze 组合根**:`SqliteEvolutionStateStore::open` eager 打开,
//!   失败 fail-closed(错误上抛,绝不静默退回内存态——裁决 3)。
//!
//! # 事务与 CAS(计划 §3.7 Step 3)
//!
//! `save` 在**单事务**内完成:snapshot 行(revision CAS 守卫)+ outbox 行。
//! CAS 语义:`expected_revision` 与库内当前 revision 不等即整事务回滚并返回
//! `RevisionConflict { expected, actual }`——并发写者(两个进程共享同一
//! 状态文件)的后者显式失败,不覆盖前者。空库当前 revision 视为 0,
//! 首个快照以 `expected_revision = 0` 落盘。
//!
//! # 崩溃语义(至少一次 outbox)
//!
//! 正常序:`save(state+events)` → 发布事件 → `mark_outbox_published`。
//! 「save 后、mark 前崩溃」→ 下次启动 `drain_outbox` 重放未发布事件;
//! 「发布后、mark 前崩溃」→ 事件重复发布。**重复发布由事件消费方幂等承担**
//! (至少一次语义,裁决 4);事件总线订阅者本就必须容忍重复。
//!
//! # 异步边界(裁决 2)
//!
//! rusqlite 非 async(AGENTS.md §4.4 反模式 2):所有 trait 实现内部经
//! `tokio::task::spawn_blocking` 执行,`std::sync::Mutex<Connection>` 的
//! 临界区全部在 blocking 闭包内获取与释放,**锁不跨任何 await 点**。
//! `open` 保持同步(仅文件创建 + 迁移 + 版本守卫,亚毫秒),
//! 使组合根可在 sync 的 `build()` 内 fail-closed。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use nexus_contracts::spec::l5_error::{ClassifiedError, RetryClass};
use nexus_events::NexusEvent;
use rusqlite::{Connection, OptionalExtension};
use thiserror::Error;

use super::migration::{migrate_and_guard, SCHEMA_VERSION};
use super::outbox::OutboxEvent;
use super::snapshot::EvolutionSnapshot;

/// 对象安全 future 别名(等价 `futures::future::BoxFuture`,但零新增依赖)。
pub type StateBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 带 CAS 守卫的 state 行 upsert(参数序:schema_version, new_revision,
/// payload, updated_at, expected_revision)。
///
/// `ON CONFLICT … WHERE state.revision = ?5` 把「比较 + 写入」合并进单条
/// SQL 语句:SQLite 语句执行期间持有写锁且对最新已提交行求值,并发写者
/// 后提交时 WHERE 判假 → 0 行 → `RevisionConflict`——不存在
/// read-check-write 的 TOCTOU 窗口(评审 I-1 修复)。
///
/// 空库 + `expected != 0` 的洞由前置快读拦截(见 `save`);并发抢先插入的
/// 情况同样落到 ON CONFLICT 路径,被 WHERE 判假拒绝。
const UPSERT_STATE_GUARDED_SQL: &str = "
    INSERT INTO state (id, schema_version, revision, payload, updated_at)
    VALUES (1, ?1, ?2, ?3, ?4)
    ON CONFLICT (id) DO UPDATE SET
        schema_version = excluded.schema_version,
        revision = excluded.revision,
        payload = excluded.payload,
        updated_at = excluded.updated_at
    WHERE state.revision = ?5";

/// 环境变量:覆盖 GSOE 状态库路径(测试封闭专用;生产默认 `~/.chimera/gsoe/state.db`)。
pub const STATE_DB_PATH_ENV: &str = "CHIMERA_GSOE_STATE_DB";

/// GSOE 状态存储错误 — 库层 thiserror enum(§4.1)。
#[derive(Debug, Error)]
pub enum GsoeStateError {
    /// 存储不可用(文件损坏/权限不足/SQL 失败/编解码失败)。
    #[error("GSOE 状态存储不可用: {reason}")]
    Unavailable {
        /// 失败原因。
        reason: String,
    },

    /// 修订号 CAS 冲突 — `expected_revision` 与库内实际值不符。
    ///
    /// 触发场景:两个进程共享同一状态文件并发写;或加载后外部改写。
    /// 处理策略:调用方显式失败(fail-closed),不得静默以内存态继续。
    #[error("修订号 CAS 冲突: expected={expected}, actual={actual}")]
    RevisionConflict {
        /// 调用方持有的预期修订号。
        expected: u64,
        /// 库内实际修订号。
        actual: u64,
    },

    /// 快照超出字节/条目预算 — 显式拒绝,**绝不静默截断谱系**(Ω₉-Preserve)。
    #[error("快照超出预算: {limit},实际 {actual}")]
    BudgetExceeded {
        /// 预算上限(人类可读)。
        limit: String,
        /// 实际值(人类可读)。
        actual: String,
    },

    /// 状态文件 schema 版本高于当前代码 — 旧二进制不打开新文件(回滚安全)。
    #[error("状态文件 schema 版本过新: found={found}, supported={supported}(请升级 chimera)")]
    FutureSchema {
        /// 文件中的 schema 版本。
        found: u32,
        /// 当前代码支持的最新版本。
        supported: u32,
    },
}

/// L5 错误分类契约（W-V7 P3 / spec §5.2.1）。
///
/// # WHY 这样分类
/// - `Unavailable` → [`RetryClass::Transient`]：文件损坏/权限/SQL 失败/编解码
///   失败在共享状态文件上多为**瞬时**（另一个进程持锁、磁盘抖动），退避重试
///   是唯一能自愈的路径。
/// - `RevisionConflict` → [`RetryClass::Transient`]：CAS 冲突意味着「别人先写
///   了」，调用方重新 load 最新 revision 后再提交即可成功，不是语义拒绝。
/// - `BudgetExceeded` → [`RetryClass::Permanent`]：快照超出字节/条目预算属
///   **确定性**拒绝——重试同一快照必然同样超界，且契约明令绝不静默截断谱系
///   （Ω₉-Preserve）。
/// - `FutureSchema` → [`RetryClass::Permanent`]：旧二进制不打开新文件是回滚
///   安全设计；重试不会让版本降下来，只能升级 chimera。
///
/// # WHY `error_code()` 是逐变体字面量
/// 审计/指标按错误码分桶；`format!` 动态生成会让码随文案演进漂移，历史面板
/// 静默断链。故每个变体一个 `&'static str` 字面量，编译期固定。
impl ClassifiedError for GsoeStateError {
    fn retry_class(&self) -> RetryClass {
        match self {
            Self::Unavailable { .. } | Self::RevisionConflict { .. } => RetryClass::Transient,
            Self::BudgetExceeded { .. } | Self::FutureSchema { .. } => RetryClass::Permanent,
        }
    }

    fn error_code(&self) -> &'static str {
        match self {
            Self::Unavailable { .. } => "gsoe_state.unavailable",
            Self::RevisionConflict { .. } => "gsoe_state.revision_conflict",
            Self::BudgetExceeded { .. } => "gsoe_state.budget_exceeded",
            Self::FutureSchema { .. } => "gsoe_state.future_schema",
        }
    }
}

/// save 的落盘结果 — 新修订号 + 本批 outbox 上界 seq。
///
/// WHY 携带 `outbox_up_to_seq`:outbox `seq` 是 AUTOINCREMENT 主键,与
/// revision 无等值关系(每批事件递增 seq 数不定);调用方 mark 必须以
/// 本批最大 seq 为上界,否则少标/多标(评审 I-2 修复)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveReceipt {
    /// CAS 成功后的新修订号(`expected_revision + 1`)。
    pub revision: u64,
    /// 本批入箱事件的 seq 上界;本批无事件时为 0(此时无须 mark)。
    pub outbox_up_to_seq: u64,
}

/// GSOE 进化状态存储端口 — 快照 load/save + outbox 至少一次队列。
///
/// 实现须满足:
///
/// - `save` 快照与 outbox **同一事务**(崩溃不产生「状态已存、事件未入箱」);
/// - `save` 的 revision CAS 在 **SQL 语句层原子生效**(`ON CONFLICT … WHERE`
///   守卫,无 read-check-write 窗口,trait 承诺无并发覆盖);
/// - `drain_outbox` 只读未发布行,`mark_outbox_published` 按 seq 上界整批置标(幂等)。
pub trait EvolutionStateStore: Send + Sync {
    /// 加载最新快照;空库返回 `Ok(None)`。
    ///
    /// 载荷内 schema_version 大于当前代码时返回 `FutureSchema`(双保险,
    /// 打开侧守卫之外的载荷级检查)。
    fn load(&self) -> StateBoxFuture<'_, Result<Option<EvolutionSnapshot>, GsoeStateError>>;

    /// 单事务写快照 + outbox 事件,revision CAS(SQL 层原子)。
    ///
    /// # 参数
    /// - `snapshot`:待存快照(`revision` 字段由本方法以 CAS 结果覆写);
    /// - `expected_revision`:调用方持有的当前修订号(空库 = 0);
    /// - `outbox_events`:本次提交产生、随事务入箱的待发布事件。
    ///
    /// # 返回
    /// [`SaveReceipt`]:新修订号 + 本批 outbox seq 上界(供发布后 mark)。
    fn save(
        &self,
        snapshot: &EvolutionSnapshot,
        expected_revision: u64,
        outbox_events: Vec<NexusEvent>,
    ) -> StateBoxFuture<'_, Result<SaveReceipt, GsoeStateError>>;

    /// 读取全部未发布 outbox 事件(按 seq 升序);不修改任何状态。
    fn drain_outbox(&self) -> StateBoxFuture<'_, Result<Vec<OutboxEvent>, GsoeStateError>>;

    /// 把 seq ≤ `up_to_seq` 的 outbox 行整批标记为已发布(幂等)。
    fn mark_outbox_published(
        &self,
        up_to_seq: u64,
    ) -> StateBoxFuture<'_, Result<(), GsoeStateError>>;
}

/// 解析默认状态库路径:`CHIMERA_GSOE_STATE_DB` 覆盖优先,否则
/// `~/.chimera/gsoe/state.db`。
///
/// # 展开约定
/// 本 crate 无 nexus-core 依赖(B1/ADR-311 生产边已删),`~` 展开内联实现:
/// 取 `HOME`(类 Unix)/ `USERPROFILE`(Windows)环境变量;取不到则返回
/// 原字面路径(调用方 `open` 会因目录创建失败而显式报错,fail-closed,
/// 不静默落到进程 CWD)。
///
/// WHY env 覆盖:集成测试需要进程级 hermetic(真实二进制子进程无法注入
/// 路径参数);生产用户不应设置该变量。
#[must_use]
pub fn default_state_db_path() -> PathBuf {
    if let Ok(override_path) = std::env::var(STATE_DB_PATH_ENV) {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    expand_tilde(Path::new("~/.chimera/gsoe/state.db"))
}

/// 内联 `~` 家目录展开(仅前缀展开;非 `~` 开头原样返回)。
fn expand_tilde(path: &Path) -> PathBuf {
    let Some(first) = path.components().next() else {
        return path.to_path_buf();
    };
    let std::path::Component::Normal(os_str) = first else {
        return path.to_path_buf();
    };
    if os_str != "~" {
        return path.to_path_buf();
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let Some(home) = home else {
        return path.to_path_buf();
    };
    home.join(path.strip_prefix("~").unwrap_or(path))
}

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
    use super::super::snapshot::{
        PersistedSpec, RegistrySnapshot, SignificanceState, MAX_SPEC_VERSIONS,
    };
    use super::*;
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
