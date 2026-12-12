//! repo-wiki 工作流审计 —— append-only 审计表写入通道（x-23 Task 9 Step 5/6）
//!
//! 对应架构层:L5 Knowledge
//!
//! # 设计
//! - **只存 digest/artifact ref/状态/耗时**(x-23 计划 Assumption 4)——正文与
//!   向量不进审计库;节点输入正文经 `WorkflowSubmission.inputs` 通道,审计只留
//!   `NodeSpec::input_digest`;
//! - **append-only**:`workflow_node_audit` 纯 INSERT(seq 单调);
//!   `workflow_runs` 按 `run_id` 幂等 UPSERT(运行头/尾两写,终态覆盖);
//! - **专用写线程 + 有界通道**(容量 `AUDIT_QUEUE_CAPACITY`,repo-wiki 写线程
//!   同款模式):rusqlite 同步调用不阻塞 async runtime(§4.4 #2 红线——本通道
//!   的消费方是专用 `std::thread`,不经 tokio worker);
//! - 队列满 `try_send` 显式丢弃并计数(**背压不 OOM**,x-23 完成标准),
//!   审计丢失可见于 `dropped` 计数;
//! - **独立版本键** `workflow_schema_version`(见 `schema_migration.rs`),
//!   entries 版本不动,旧二进制可回滚。
//!
//! # flush 语义
//! `Flush(oneshot)` 随通道 FIFO 到达写线程时,其之前的事件均已落盘——
//! 测试与停机路径用 `flush()` 拿确定性回执。
//! 队列满时 `flush()` **立即返回 `Err`**（不再静默丢弃 ack）：回执根本没进
//! 通道，等待它只会永远挂起或拿到一个注定失败的 `Receiver`，调用方必须
//! 立刻知道「此前审计尚未落盘」。

use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use rusqlite::{Connection, OptionalExtension};
use tokio::sync::{mpsc, oneshot};

use crate::error::WikiError;
use crate::schema_migration::{WorkflowMigrationConnection, WORKFLOW_MIGRATIONS};

/// 审计通道容量(有界背压;满即丢弃并计数)
pub const AUDIT_QUEUE_CAPACITY: usize = 256;

/// 运行级审计记录 —— `workflow_runs` 行
#[derive(Debug, Clone)]
pub struct RunRecord {
    /// 运行标识
    pub run_id: String,
    /// DAG 模板标识
    pub dag_id: String,
    /// 运行状态(snake_case 线名)
    pub state: String,
    /// 受理时刻(RFC 3339)
    pub started_at: String,
    /// 终局时刻(RFC 3339;未终局为 None)
    pub finished_at: Option<String>,
    /// 节点总数
    pub node_total: u32,
    /// 成功节点数
    pub node_succeeded: u32,
    /// 失败节点数
    pub node_failed: u32,
    /// 被跳过节点数
    pub node_skipped: u32,
    /// 被取消节点数
    pub node_cancelled: u32,
    /// 运行级错误摘要
    pub error: Option<String>,
}

/// 节点级审计记录 —— `workflow_node_audit` 行(append-only)
#[derive(Debug, Clone)]
pub struct NodeRecord {
    /// 运行标识
    pub run_id: String,
    /// 节点标识
    pub node_id: String,
    /// 业务种类(snake_case 线名)
    pub kind: String,
    /// 节点终态(snake_case 线名)
    pub state: String,
    /// 已消耗尝试次数
    pub attempts: u32,
    /// 节点输入 digest(正文不进审计库)
    pub input_digest: String,
    /// 产出 digest(终态成功时)
    pub output_digest: Option<String>,
    /// artifact ref 清单(JSON 数组;不进正文)
    pub artifacts: Option<String>,
    /// 节点耗时(ms)
    pub duration_ms: Option<u64>,
    /// 错误摘要
    pub error: Option<String>,
    /// 稳定错误码(`WikiError::error_code()`;非 `WikiError` 归因的失败为 None)
    ///
    /// WHY 与 `error` 并存:`error` 是 `Display` 文案,会随排障需要改写;
    /// `error_code` 是编译期固定的 `&'static str`(见 `crate::error` 的
    /// `ClassifiedError` impl),审计/指标按它分桶才不会随文案漂移断链。
    /// WHY 用 `String` 而非 `&'static str`:本字段要落盘并可反序列化,
    /// `'static` 借用会把它绑死在写入线程的栈帧生命周期上。
    pub error_code: Option<String>,
    /// 记录时刻(RFC 3339)
    pub recorded_at: String,
}

/// 审计事件(通道载荷)
pub enum AuditEvent {
    /// 运行级记录(UPSERT)
    Run(RunRecord),
    /// 节点级记录(append-only INSERT)
    Node(NodeRecord),
    /// 排空回执:此前事件均已落盘后应答
    Flush(oneshot::Sender<()>),
}

fn rfc3339_now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn open_audit_connection(path: &Path) -> Result<Connection, WikiError> {
    let connection = Connection::open(path).map_err(|error| {
        WikiError::WorkflowStorage(format!("打开 workflow 审计库失败: {error}"))
    })?;
    // 与 WikiStore 同库共存:WAL 读写并发 + 忙等(写线程独占,秒级超时兜底)
    connection
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA busy_timeout=5000;
             PRAGMA foreign_keys=ON;",
        )
        .map_err(|error| {
            WikiError::WorkflowStorage(format!("workflow 审计库 PRAGMA 失败: {error}"))
        })?;
    nexus_core::run_migrations(
        &WorkflowMigrationConnection::new(&connection),
        WORKFLOW_MIGRATIONS,
    )
    .map_err(|error| WikiError::WorkflowStorage(format!("workflow 审计迁移失败: {error}")))?;
    Ok(connection)
}

fn upsert_run(connection: &Connection, record: &RunRecord) -> Result<(), WikiError> {
    connection
        .execute(
            "INSERT INTO workflow_runs (
                run_id, dag_id, state, started_at, finished_at,
                node_total, node_succeeded, node_failed, node_skipped, node_cancelled, error
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(run_id) DO UPDATE SET
                state=excluded.state,
                finished_at=excluded.finished_at,
                node_total=excluded.node_total,
                node_succeeded=excluded.node_succeeded,
                node_failed=excluded.node_failed,
                node_skipped=excluded.node_skipped,
                node_cancelled=excluded.node_cancelled,
                error=excluded.error",
            rusqlite::params![
                record.run_id,
                record.dag_id,
                record.state,
                record.started_at,
                record.finished_at,
                record.node_total,
                record.node_succeeded,
                record.node_failed,
                record.node_skipped,
                record.node_cancelled,
                record.error,
            ],
        )
        .map_err(|error| WikiError::WorkflowStorage(format!("写入 workflow_runs 失败: {error}")))?;
    Ok(())
}

fn insert_node(connection: &Connection, record: &NodeRecord) -> Result<(), WikiError> {
    connection
        .execute(
            "INSERT INTO workflow_node_audit (
                run_id, node_id, kind, state, attempts,
                input_digest, output_digest, artifacts, duration_ms, error, error_code,
                recorded_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            rusqlite::params![
                record.run_id,
                record.node_id,
                record.kind,
                record.state,
                record.attempts,
                record.input_digest,
                record.output_digest,
                record.artifacts,
                record.duration_ms.and_then(|ms| i64::try_from(ms).ok()),
                record.error,
                record.error_code,
                record.recorded_at,
            ],
        )
        .map_err(|error| {
            WikiError::WorkflowStorage(format!("写入 workflow_node_audit 失败: {error}"))
        })?;
    Ok(())
}

/// 审计写出器端口 —— `submit` 非阻塞(满即丢弃计数),`flush` 同步回执
pub trait WorkflowAuditWriter: Send + Sync {
    /// 提交事件(非阻塞)
    fn submit(&self, event: AuditEvent);
    /// 等待此前事件全部落盘。
    ///
    /// # WHY 返回 `Result`（显式化）
    /// 旧实现签名是 `oneshot::Receiver<()>`：队列满时 `try_send` 失败 ⇒ ack 被
    /// **静默丢弃**，调用方拿到的 `rx` 只会收到 `Err`，而 `flush_audit` 又用
    /// `let _ =` 吞掉 ⇒ 「审计未落盘」在调用侧完全不可诊断。现在队列满**立即**
    /// 返回 `Err(WikiError::WorkflowStorage(..))`，不回传一个注定失败的通道。
    fn flush(&self) -> Result<oneshot::Receiver<()>, WikiError>;
    /// 因队列满被丢弃的事件数
    fn dropped(&self) -> u64;
    /// 丢弃计数的**共享原子量**（供 `metrics::registry` 注册进 Prometheus）。
    ///
    /// WHY 返回 `Arc` 而非只读快照：注册出口要求与写线程**共享同一份**计数，
    /// 抓取期读当前值；只读快照会让指标与真实丢弃数永久分叉。
    fn dropped_counter(&self) -> Arc<AtomicU64>;
}

/// SQLite 审计写线程句柄
pub struct SqliteAuditWriter {
    tx: mpsc::Sender<AuditEvent>,
    dropped: Arc<AtomicU64>,
    _thread: JoinHandle<()>,
}

impl SqliteAuditWriter {
    /// 打开(或创建)审计库并启动专用写线程
    pub fn open(path: &Path) -> Result<Self, WikiError> {
        let connection = open_audit_connection(path)?;
        let (tx, mut rx) = mpsc::channel::<AuditEvent>(AUDIT_QUEUE_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let thread_dropped = Arc::clone(&dropped);
        let thread = std::thread::Builder::new()
            .name("workflow-audit-writer".into())
            .spawn(move || {
                while let Some(event) = rx.blocking_recv() {
                    match event {
                        AuditEvent::Run(record) => {
                            if let Err(error) = upsert_run(&connection, &record) {
                                tracing::warn!(%error, "workflow_runs 落盘失败");
                                thread_dropped.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        AuditEvent::Node(record) => {
                            if let Err(error) = insert_node(&connection, &record) {
                                tracing::warn!(%error, "workflow_node_audit 落盘失败");
                                thread_dropped.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        AuditEvent::Flush(ack) => {
                            // 通道 FIFO ⇒ 此刻之前的事件均已执行
                            let _ = ack.send(());
                        }
                    }
                }
            })
            .map_err(|error| WikiError::WorkflowStorage(format!("启动审计写线程失败: {error}")))?;
        Ok(Self {
            tx,
            dropped,
            _thread: thread,
        })
    }
}

impl WorkflowAuditWriter for SqliteAuditWriter {
    fn submit(&self, event: AuditEvent) {
        if self.tx.try_send(event).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn flush(&self) -> Result<oneshot::Receiver<()>, WikiError> {
        let (ack, rx) = oneshot::channel();
        // WHY 不再静默丢 ack：队列满时 flush 请求根本进不了通道，回执永远
        // 不会到来；此时必须**立即**显式失败，让调用方（停机/测试路径）知道
        // 「此前的审计事件尚未落盘」。计数同步 +1：flush 请求同样是通道丢弃。
        self.tx
            .try_send(AuditEvent::Flush(ack))
            .map_err(|error| {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                WikiError::WorkflowStorage(format!(
                    "审计通道已满或写线程已退出，flush 请求未入队（容量 {AUDIT_QUEUE_CAPACITY}）: {error}"
                ))
            })?;
        Ok(rx)
    }

    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn dropped_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.dropped)
    }
}

/// 测试/无 DB 场景的空写器(计数可见,丢弃恒零)
#[derive(Debug, Default)]
pub struct NoopAuditWriter {
    submitted: AtomicUsize,
    /// 恒零丢弃计数（保持 trait 契约的共享语义；空写器永不丢弃）
    dropped: Arc<AtomicU64>,
}

impl WorkflowAuditWriter for NoopAuditWriter {
    fn submit(&self, _event: AuditEvent) {
        self.submitted.fetch_add(1, Ordering::Relaxed);
    }

    fn flush(&self) -> Result<oneshot::Receiver<()>, WikiError> {
        let (ack, rx) = oneshot::channel();
        let _ = ack.send(());
        Ok(rx)
    }

    fn dropped(&self) -> u64 {
        0
    }

    fn dropped_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.dropped)
    }
}

/// 便捷构造:节点记录(时刻自动填充)
///
/// WHY clippy::too_many_arguments 放行:参数列 = 表列镜像,逐列传参即审计
/// schema 的编译期对拍表;收成结构体只会把同一组字段搬到调用侧二次命名。
#[allow(clippy::too_many_arguments)]
pub fn node_record(
    run_id: &str,
    node_id: &str,
    kind: &str,
    state: &str,
    attempts: u32,
    input_digest: &str,
    output_digest: Option<String>,
    artifacts: Option<Vec<String>>,
    duration_ms: Option<u64>,
    error: Option<String>,
    error_code: Option<String>,
) -> NodeRecord {
    NodeRecord {
        run_id: run_id.to_string(),
        node_id: node_id.to_string(),
        kind: kind.to_string(),
        state: state.to_string(),
        attempts,
        input_digest: input_digest.to_string(),
        output_digest,
        artifacts: artifacts.and_then(|list| serde_json::to_string(&list).ok()),
        duration_ms,
        error,
        error_code,
        recorded_at: rfc3339_now(),
    }
}

/// 便捷构造:运行记录(时刻自动填充)
///
/// WHY 同 `node_record`:参数列 = `workflow_runs` 表列镜像。
#[allow(clippy::too_many_arguments)]
pub fn run_record(
    run_id: &str,
    dag_id: &str,
    state: &str,
    started_at: String,
    finished_at: Option<String>,
    node_total: u32,
    node_succeeded: u32,
    node_failed: u32,
    node_skipped: u32,
    node_cancelled: u32,
    error: Option<String>,
) -> RunRecord {
    RunRecord {
        run_id: run_id.to_string(),
        dag_id: dag_id.to_string(),
        state: state.to_string(),
        started_at,
        finished_at,
        node_total,
        node_succeeded,
        node_failed,
        node_skipped,
        node_cancelled,
        error,
    }
}

/// `workflow_runs` 行快照(按 run_id)——测试与运维诊断辅助
#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct RunRow {
    /// 运行状态(snake_case)
    pub state: String,
    /// 终局时刻(RFC 3339;未终局为 None)
    pub finished_at: Option<String>,
    /// 节点总数
    pub node_total: u32,
    /// 成功节点数
    pub node_succeeded: u32,
    /// 失败节点数
    pub node_failed: u32,
    /// 被跳过节点数
    pub node_skipped: u32,
    /// 被取消节点数
    pub node_cancelled: u32,
}

/// 直读 workflow_runs 行(按 run_id)
#[doc(hidden)]
pub fn read_run_row(connection: &Connection, run_id: &str) -> Result<Option<RunRow>, WikiError> {
    connection
        .query_row(
            "SELECT state, finished_at, node_total, node_succeeded, node_failed, node_skipped,
                    node_cancelled
             FROM workflow_runs WHERE run_id = ?1",
            [run_id],
            |row| {
                Ok(RunRow {
                    state: row.get(0)?,
                    finished_at: row.get(1)?,
                    node_total: row.get(2)?,
                    node_succeeded: row.get(3)?,
                    node_failed: row.get(4)?,
                    node_skipped: row.get(5)?,
                    node_cancelled: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|error| WikiError::WorkflowStorage(format!("读取 workflow_runs 失败: {error}")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom
mod tests {
    use super::*;

    #[test]
    fn audit_roundtrip_and_version_key_isolation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wiki.db");
        let writer = SqliteAuditWriter::open(&path).expect("open");

        // entries 版本键不受影响(独立键语义)
        let connection = Connection::open(&path).expect("conn");
        let entries_version: Option<String> = connection
            .query_row(
                "SELECT value FROM schema_meta WHERE key='entries_schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .expect("query");
        assert!(entries_version.is_none(), "审计库不得写 entries 版本键");

        let wf_version: String = connection
            .query_row(
                "SELECT value FROM schema_meta WHERE key='workflow_schema_version'",
                [],
                |row| row.get(0),
            )
            .expect("workflow 版本键必须存在");
        // WHY 由 "1" 改 "2"：`WORKFLOW_MIGRATIONS` 追加了 v2(节点审计增
        // `error_code` 列,additive),版本键随迁移表头递增;断言语义不变
        // ——仍是「审计库写 workflow 键且不写 entries 键」。
        assert_eq!(wf_version, "2");
        drop(connection);

        // append-only 双节点 + 运行 UPSERT 两写
        let started = chrono::Utc::now().to_rfc3339();
        writer.submit(AuditEvent::Run(run_record(
            "run-1",
            "dag-a",
            "running",
            started.clone(),
            None,
            2,
            0,
            0,
            0,
            0,
            None,
        )));
        for (node, state) in [("n1", "succeeded"), ("n2", "failed")] {
            writer.submit(AuditEvent::Node(node_record(
                "run-1",
                node,
                "wiki_ingest",
                state,
                1,
                "sha256:abc",
                (state == "succeeded").then(|| "sha256:out".to_string()),
                (state == "succeeded").then(|| vec!["ref://a".to_string()]),
                Some(12),
                (state == "failed").then(|| "boom".to_string()),
                (state == "failed").then(|| "wiki.database_error".to_string()),
            )));
        }
        writer.submit(AuditEvent::Run(run_record(
            "run-1",
            "dag-a",
            "partial",
            started,
            Some(chrono::Utc::now().to_rfc3339()),
            2,
            1,
            1,
            0,
            0,
            None,
        )));
        let flush = writer.flush().expect("flush 入队");
        drop(writer);
        flush.blocking_recv().expect("flush ack");

        // 校验
        let connection = Connection::open(&path).expect("conn");
        let row = read_run_row(&connection, "run-1")
            .expect("read")
            .expect("row");
        assert_eq!(row.state, "partial");
        assert!(row.finished_at.is_some(), "终态必须写 finished_at");
        assert_eq!(
            (
                row.node_total,
                row.node_succeeded,
                row.node_failed,
                row.node_skipped,
                row.node_cancelled
            ),
            (2, 1, 1, 0, 0)
        );
        let node_rows: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM workflow_node_audit WHERE run_id='run-1'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(node_rows, 2, "append-only:两行节点审计");

        // error_code 落盘读回:成功节点为 NULL,失败节点带稳定码
        let codes: Vec<(String, Option<String>)> = {
            let mut statement = connection
                .prepare(
                    "SELECT node_id, error_code FROM workflow_node_audit
                     WHERE run_id='run-1' ORDER BY seq",
                )
                .expect("prepare");
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .expect("query")
                .collect::<Result<_, _>>()
                .expect("rows")
        };
        assert_eq!(
            codes,
            vec![
                ("n1".to_string(), None),
                ("n2".to_string(), Some("wiki.database_error".to_string())),
            ],
            "稳定错误码必须随节点审计行落盘并可读回"
        );
    }

    /// `error_code` 落盘/读回 roundtrip —— 与文案列 `error` 并存且互不覆盖。
    #[test]
    fn node_audit_persists_error_code_alongside_message() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("wiki.db");
        let writer = SqliteAuditWriter::open(&path).expect("open");

        writer.submit(AuditEvent::Node(node_record(
            "run-code",
            "n-fail",
            "wiki_search",
            "failed",
            2,
            "sha256:in",
            None,
            None,
            Some(7),
            Some("search limit exceeded: 1001 (max 1000)".to_string()),
            Some("wiki.search_limit_exceeded".to_string()),
        )));
        // 无稳定码的失败（非 WikiError 归因，如内核 deadline/取消）必须落 NULL
        writer.submit(AuditEvent::Node(node_record(
            "run-code",
            "n-nocode",
            "wiki_search",
            "cancelled",
            1,
            "sha256:in",
            None,
            None,
            None,
            None,
            None,
        )));
        let flush = writer.flush().expect("flush 入队");
        drop(writer);
        flush.blocking_recv().expect("flush ack");

        let connection = Connection::open(&path).expect("conn");
        let rows: Vec<(String, Option<String>, Option<String>)> = {
            let mut statement = connection
                .prepare(
                    "SELECT node_id, error, error_code FROM workflow_node_audit
                     WHERE run_id='run-code' ORDER BY seq",
                )
                .expect("prepare");
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                .expect("query")
                .collect::<Result<_, _>>()
                .expect("rows")
        };
        assert_eq!(
            rows,
            vec![
                (
                    "n-fail".to_string(),
                    Some("search limit exceeded: 1001 (max 1000)".to_string()),
                    Some("wiki.search_limit_exceeded".to_string()),
                ),
                ("n-nocode".to_string(), None, None),
            ],
            "文案列与稳定码列必须并存;无码失败落 NULL"
        );
    }

    #[test]
    fn noop_writer_counts_and_never_drops() {
        let writer = NoopAuditWriter::default();
        writer.submit(AuditEvent::Flush(oneshot::channel().0));
        writer
            .flush()
            .expect("noop flush 入队")
            .blocking_recv()
            .expect("noop flush");
        assert_eq!(writer.dropped(), 0);
    }
}
