//! repo-wiki 工作流「取消终态一致性」契约测试 —— W-V7 P5 补遗 SubTask 5.7
//!
//! # 锁什么
//! 「节点被取消」这一事实有**两条到达路径**，改动前只有一条被正确记账：
//!
//! | 路径 | 触发 | 改动前记账 |
//! |---|---|---|
//! A：内核 drop 节点 future | `wrap_node` 的 `tokio::select!` 取消臂在 await 点折断 | `Termination::Cancelled` ⇒ `"cancelled"` ✅ |
//! B：节点 future **自报** `Err(WorkflowError::Cancelled)` | 重试环顶部早退 / `run_cpu_chunked` 块间 / limiter 等待 / handler 自报 | `Termination::Completed(Err(Cancelled))` ⇒ **`"failed"`**（两条早退路径甚至**零审计行**）❌ |
//!
//! 于是节点终态在 `Cancelled` / `Failed` 之间**取决于竞态**（`run_cpu_chunked` 的
//! 块间 `yield_now().await` 正是两条路径的竞争点），运行终态随之在
//! `Cancelled` / `Failed` / `Partial` 之间漂移。
//!
//! 本文件锁死修复后的统一语义：**自报取消与内核 drop 归一为 `cancelled`**，
//! 且「每个已进入执行面的节点恰好一条终态审计行」。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowNodeState, WorkflowOutput, WorkflowPort,
    WorkflowRunId, WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};

/// 节点行为脚本 —— 按输入正文（= 节点名）键控，按声明顺序消费。
#[derive(Clone)]
enum Behavior {
    /// 正常成功
    Ok,
    /// 直接返回给定错误
    Fail(WorkflowError),
    /// 本跳**先置协作取消旗标**再返回给定错误。
    ///
    /// WHY 需要这一态：`WorkflowContext.cancelled` 与 `WikiShared.cancelled` 是**同一个
    /// `Arc<AtomicBool>`**，故 handler 置位即等价于「外部已请求取消」——用它把
    /// 「重试环顶部早退」变成**确定性**时序（不靠 sleep 猜窗口，也不触发内核
    /// `CancellationToken`，因此节点 future 不会被内核 drop）。
    SetFlagThenFail(WorkflowError),
}

/// 脚本化执行体：逐次消费该节点的行为脚本，并逐次记录 handler 启动。
struct ScriptedTask {
    plan: Arc<Mutex<HashMap<String, Vec<Behavior>>>>,
    starts: Arc<Mutex<Vec<String>>>,
}

impl WorkflowTask for ScriptedTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        let key = String::from_utf8_lossy(input).to_string();
        let behavior = self
            .plan
            .lock()
            .expect("plan")
            .get_mut(&key)
            .and_then(|script| (!script.is_empty()).then(|| script.remove(0)));
        let starts = Arc::clone(&self.starts);
        Box::pin(async move {
            starts.lock().expect("starts 记录").push(key.clone());
            match behavior {
                Some(Behavior::Ok) | None => Ok(WorkflowOutput {
                    output_digest: format!("digest-{key}"),
                    artifacts: Vec::new(),
                    metrics: Vec::new(),
                }),
                Some(Behavior::Fail(error)) => Err(error),
                Some(Behavior::SetFlagThenFail(error)) => {
                    context.cancelled.store(true, Ordering::Relaxed);
                    Err(error)
                }
            }
        })
    }
}

fn node(id: &str, deps: Vec<&str>, resource: ResourceClass, max_attempts: u32) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: deps.into_iter().map(NodeId::new).collect(),
        priority: TaskPriority::Medium,
        resource,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration: Duration::from_secs(30),
        },
        retry: RetryPolicy {
            max_attempts,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(2),
        },
        input_digest: format!("digest-{id}"),
    }
}

fn submission(
    nodes: Vec<NodeSpec>,
    behaviors: Vec<(&str, Vec<Behavior>)>,
    starts: &Arc<Mutex<Vec<String>>>,
) -> WorkflowSubmission {
    let inputs: HashMap<NodeId, Vec<u8>> = nodes
        .iter()
        .map(|spec| (spec.id.clone(), spec.id.as_str().as_bytes().to_vec()))
        .collect();
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(
        WorkflowKind::WikiSearch,
        Arc::new(ScriptedTask {
            plan: Arc::new(Mutex::new(
                behaviors
                    .into_iter()
                    .map(|(id, script)| (id.to_string(), script))
                    .collect(),
            )),
            starts: Arc::clone(starts),
        }),
    );
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("cancel-terminal-parity-dag"),
            nodes,
        },
        inputs,
        handlers,
    }
}

fn starts_recorder() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn starts_of(starts: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    starts.lock().expect("starts 记录").clone()
}

async fn wait_terminal(port: &WikiWorkflowPort, run_id: WorkflowRunId) -> WorkflowRunState {
    for _ in 0..4_000 {
        let snapshot = port.snapshot(run_id.clone()).await.expect("snapshot 可读");
        if snapshot.state != WorkflowRunState::Running {
            return snapshot.state;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("运行未在 8s 内收敛");
}

async fn node_state(
    port: &WikiWorkflowPort,
    run_id: WorkflowRunId,
    name: &str,
) -> WorkflowNodeState {
    let snapshot = port.snapshot(run_id).await.expect("snapshot 可读");
    snapshot
        .nodes
        .into_iter()
        .find(|node| node.node_id.as_str() == name)
        .unwrap_or_else(|| panic!("节点 {name} 必须在快照中"))
        .state
}

/// 审计行 `(node_id, state, attempts, error, error_code)`，按 `seq` 升序。
type AuditRow = (String, String, u32, Option<String>, Option<String>);

fn audit_rows(db_dir: &Path, run_id: &str) -> Vec<AuditRow> {
    let connection = rusqlite::Connection::open(db_dir.join("wiki.db")).expect("conn");
    let mut statement = connection
        .prepare(
            "SELECT node_id, state, attempts, error, error_code FROM workflow_node_audit
             WHERE run_id = ?1 ORDER BY seq",
        )
        .expect("prepare");
    statement
        .query_map([run_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

fn rows_of<'a>(rows: &'a [AuditRow], node_id: &str) -> Vec<&'a AuditRow> {
    rows.iter().filter(|row| row.0 == node_id).collect()
}

/// `nodes_finished{kind,state}` 当前计数（`get_or_create` 幂等，缺桶读 0）。
fn node_finished(port: &WikiWorkflowPort, kind: &str, state: &str) -> u64 {
    port.telemetry()
        .nodes_finished
        .get_or_create(&[("kind".into(), kind.into()), ("state".into(), state.into())])
        .get()
}

// ───────────────────────── 确定性回归（本次缺陷的正向锁） ─────────────────────────

/// handler 在 `run_async` 里**直接返回** `Err(WorkflowError::Cancelled)`（零竞态）
/// ⇒ 节点/运行终态必须 `Cancelled`，审计表恰好一行 `state = "cancelled"`、
/// `error_code IS NULL`，遥测出现 `(kind, "cancelled")` 且**不出现** `(kind, "failed")`。
#[tokio::test(flavor = "multi_thread")]
async fn self_reported_cancel_is_terminal_cancelled_not_failed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())
        .expect("open");
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            vec![node("c", vec![], ResourceClass::DbRead, 1)],
            vec![("c", vec![Behavior::Fail(WorkflowError::Cancelled)])],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled,
        "自报取消的运行终态必须是 Cancelled（改动前会因 failed 记账漂成 Failed）"
    );
    assert_eq!(
        node_state(&port, run_id.clone(), "c").await,
        WorkflowNodeState::Cancelled,
        "自报取消的节点终态必须是 Cancelled"
    );

    port.flush_audit().await.expect("audit flush");
    let rows = audit_rows(dir.path(), run_id.as_str());
    let node_rows = rows_of(&rows, "c");
    assert_eq!(node_rows.len(), 1, "该节点必须恰好一条终态审计行: {rows:?}");
    assert_eq!(node_rows[0].1, "cancelled", "终态行必须记 cancelled");
    assert_eq!(
        node_rows[0].3, None,
        "取消行不得带错误文案（与内核 drop 行同款）"
    );
    assert_eq!(node_rows[0].4, None, "取消行 error_code 必须为 NULL");

    assert_eq!(
        node_finished(&port, "wiki_search", "cancelled"),
        1,
        "遥测必须出现 (wiki_search, cancelled)"
    );
    assert_eq!(
        node_finished(&port, "wiki_search", "failed"),
        0,
        "取消路径不得出现 (wiki_search, failed)"
    );
}

// ───────────────────────── limiter 取消路径（此前零审计行） ─────────────────────────

/// 复刻 `workflow_limiter_cancellation` 的场景：`io_start_interval` 非零 + 依赖节点
/// 等在限流窗口 ⇒ 取消后等待节点**必须**有 `"cancelled"` 审计行。
///
/// 改动前该路径 `gates.acquire` 的 `LimitOutcome::Cancelled` 直接
/// `return Termination::Completed(Err(Cancelled))`，节点 future 侧零审计行、
/// `commit` 也不为 `Completed(Err(_))` 补行 ⇒ **审计表完全查不到这个节点**。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limiter_cancelled_waiting_node_gets_a_cancelled_audit_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(
        &dir.path().join("wiki.db"),
        WorkflowPortConfig {
            io_start_interval: Duration::from_secs(1),
            ..WorkflowPortConfig::default()
        },
    )
    .expect("open");
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            vec![
                node("first", vec![], ResourceClass::Io, 1),
                node("second", vec!["first"], ResourceClass::Io, 1),
            ],
            vec![
                ("first", vec![Behavior::Ok]),
                ("second", vec![Behavior::Ok]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");

    // 等 `first` 启动：它已取走启动间隔令牌 ⇒ `second` 随后必定进入 limiter 等待。
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && !starts_of(&starts).iter().any(|key| key == "first") {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(
        starts_of(&starts).iter().any(|key| key == "first"),
        "first 节点应已启动（否则本用例未构造出限流等待场景）"
    );
    // 给 `second` 时间进入 limiter 等待窗口（窗口约 1s，200ms 远在其内）。
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !starts_of(&starts).iter().any(|key| key == "second"),
        "`second` 应仍在限流等待窗口内（尚未启动 handler）"
    );

    port.cancel(run_id.clone()).await.expect("cancel 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled
    );
    assert_eq!(
        node_state(&port, run_id.clone(), "second").await,
        WorkflowNodeState::Cancelled,
        "限流等待中被取消的节点终态必须是 Cancelled"
    );
    assert!(
        !starts_of(&starts).iter().any(|key| key == "second"),
        "等待限流令牌的节点在取消后不得启动 handler"
    );

    port.flush_audit().await.expect("audit flush");
    let rows = audit_rows(dir.path(), run_id.as_str());
    let second_rows = rows_of(&rows, "second");
    assert_eq!(
        second_rows.len(),
        1,
        "等待节点必须恰好一条终态审计行（改动前为 0 行）: {rows:?}"
    );
    assert_eq!(
        second_rows[0].1, "cancelled",
        "限流取消行的终态必须是 cancelled"
    );
}

// ───────────────────────── 重试环顶部早退（此前零审计行） ─────────────────────────

/// `max_attempts >= 2` 的节点在第 1 跳置协作旗标 ⇒ 第 2 跳前重试环顶部早退。
/// 断言：恰好一条 `"cancelled"` 行、末行不是 `retry_wait` 残留、无 `failed` 行。
#[tokio::test(flavor = "multi_thread")]
async fn retry_loop_top_early_exit_records_exactly_one_cancelled_row() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())
        .expect("open");
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            vec![node("r", vec![], ResourceClass::DbRead, 2)],
            vec![(
                "r",
                vec![Behavior::SetFlagThenFail(WorkflowError::Transient(
                    "lock busy".into(),
                ))],
            )],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled
    );
    assert_eq!(
        starts_of(&starts).iter().filter(|key| *key == "r").count(),
        1,
        "第 2 跳必须在重试环顶部早退（不得进入 handler）"
    );
    assert_eq!(
        node_state(&port, run_id.clone(), "r").await,
        WorkflowNodeState::Cancelled
    );

    port.flush_audit().await.expect("audit flush");
    let rows = audit_rows(dir.path(), run_id.as_str());
    let node_rows = rows_of(&rows, "r");
    assert_eq!(
        node_rows.iter().filter(|row| row.1 == "cancelled").count(),
        1,
        "必须恰好一条 cancelled 行: {rows:?}"
    );
    assert_eq!(
        node_rows.last().map(|row| row.1.as_str()),
        Some("cancelled"),
        "末行必须是 cancelled（不得滞留 retry_wait）: {rows:?}"
    );
    assert!(
        node_rows.iter().all(|row| row.1 != "failed"),
        "取消路径不得出现 failed 行: {rows:?}"
    );
    assert_eq!(node_finished(&port, "wiki_search", "cancelled"), 1);
    assert_eq!(node_finished(&port, "wiki_search", "failed"), 0);
}

// ───────────────────────── 不消耗重试预算 ─────────────────────────

/// `max_retry_budget > 0` + 自报取消 ⇒ 取消路径**不得**消耗预算、**不得**递增
/// `retry_budget_exhausted`，也**不得**产生 `retry_wait` 行（即根本没排重试）。
#[tokio::test(flavor = "multi_thread")]
async fn self_reported_cancel_does_not_consume_the_retry_budget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(
        &dir.path().join("wiki.db"),
        WorkflowPortConfig {
            max_retry_budget: 1,
            ..WorkflowPortConfig::default()
        },
    )
    .expect("open");
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            vec![node("b", vec![], ResourceClass::DbRead, 5)],
            vec![("b", vec![Behavior::Fail(WorkflowError::Cancelled)])],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled
    );
    assert_eq!(
        port.telemetry().retry_budget_exhausted.get(),
        0,
        "取消路径不得递增 retry_budget_exhausted"
    );

    port.flush_audit().await.expect("audit flush");
    let rows = audit_rows(dir.path(), run_id.as_str());
    let node_rows = rows_of(&rows, "b");
    assert_eq!(
        node_rows.len(),
        1,
        "取消必须立即终态（不得进入退避/重试 ⇒ 无 retry_wait 行）: {rows:?}"
    );
    assert_eq!(node_rows[0].1, "cancelled");
}

// ───────────────────────── 既有语义不回归 ─────────────────────────

/// `Err(WorkflowError::Transient(_))` 的记账与改动前逐字一致。
#[tokio::test(flavor = "multi_thread")]
async fn transient_failure_accounting_is_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())
        .expect("open");
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            vec![node("t", vec![], ResourceClass::DbRead, 1)],
            vec![(
                "t",
                vec![Behavior::Fail(WorkflowError::Transient("lock busy".into()))],
            )],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );
    assert_eq!(
        node_state(&port, run_id.clone(), "t").await,
        WorkflowNodeState::Failed
    );

    port.flush_audit().await.expect("audit flush");
    let rows = audit_rows(dir.path(), run_id.as_str());
    let node_rows = rows_of(&rows, "t");
    assert_eq!(node_rows.len(), 1, "{rows:?}");
    assert_eq!(node_rows[0].1, "failed", "Transient 末跳必须仍记 failed");
    assert!(
        node_rows[0]
            .3
            .as_deref()
            .is_some_and(|error| error.contains("transient failure: lock busy")),
        "Transient 错误文案必须逐字不变: {:?}",
        node_rows[0].3
    );
    assert_eq!(node_finished(&port, "wiki_search", "failed"), 1);
}

/// `Err(WorkflowError::Permanent(_))` 的记账与改动前逐字一致。
#[tokio::test(flavor = "multi_thread")]
async fn permanent_failure_accounting_is_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())
        .expect("open");
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            vec![node("p", vec![], ResourceClass::DbRead, 3)],
            vec![(
                "p",
                vec![Behavior::Fail(WorkflowError::Permanent("语义错误".into()))],
            )],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );
    assert_eq!(
        starts_of(&starts).iter().filter(|key| *key == "p").count(),
        1,
        "Permanent 必须立即终态（不进重试）"
    );
    assert_eq!(
        node_state(&port, run_id.clone(), "p").await,
        WorkflowNodeState::Failed
    );

    port.flush_audit().await.expect("audit flush");
    let rows = audit_rows(dir.path(), run_id.as_str());
    let node_rows = rows_of(&rows, "p");
    assert_eq!(node_rows.len(), 1, "{rows:?}");
    assert_eq!(node_rows[0].1, "failed", "Permanent 必须仍记 failed");
    assert!(
        node_rows[0]
            .3
            .as_deref()
            .is_some_and(|error| error.contains("permanent failure: 语义错误")),
        "Permanent 错误文案必须逐字不变: {:?}",
        node_rows[0].3
    );
}

/// `Err(WorkflowError::DeadlineExceeded)` 的记账与改动前逐字一致。
#[tokio::test(flavor = "multi_thread")]
async fn deadline_exceeded_accounting_is_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())
        .expect("open");
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            vec![node("d", vec![], ResourceClass::DbRead, 1)],
            vec![("d", vec![Behavior::Fail(WorkflowError::DeadlineExceeded)])],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );
    assert_eq!(
        node_state(&port, run_id.clone(), "d").await,
        WorkflowNodeState::Failed
    );

    port.flush_audit().await.expect("audit flush");
    let rows = audit_rows(dir.path(), run_id.as_str());
    let node_rows = rows_of(&rows, "d");
    assert_eq!(node_rows.len(), 1, "{rows:?}");
    assert_eq!(node_rows[0].1, "failed", "DeadlineExceeded 必须仍记 failed");
    assert!(
        node_rows[0]
            .3
            .as_deref()
            .is_some_and(|error| error.contains("workflow deadline exceeded")),
        "DeadlineExceeded 错误文案必须逐字不变: {:?}",
        node_rows[0].3
    );
}
