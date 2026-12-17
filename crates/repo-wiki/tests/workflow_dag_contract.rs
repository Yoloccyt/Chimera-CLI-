//! repo-wiki 工作流 DAG 契约测试 —— x-23 Task 9 Step 5/7
//!
//! # 锁什么
//! 1. **DAG 语义**:`WorkflowSubmission` → 共享内核图的映射正确(依赖序线性化);
//! 2. **校验拒绝**:重复 ID / 悬空依赖 / 环 / 缺 handler → `InvalidInput`;
//! 3. **并发上限**:`max_parallel` 在飞峰值钳制;DbWrite=1 写串行;
//! 4. **优先级**:Critical 先于 Low 派发;
//! 5. **业务重试**:只包 Transient/DeadlineExceeded 指数退避,attempts 进快照;
//!    Permanent 立即终态,失败传播(依赖 Skipped,run=Partial);
//! 6. **审计**:workflow_runs/workflow_node_audit 落盘(append-only);
//! 7. **背压**:有界 RunRegistry 满载拒绝新提交(Transient)。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy, WorkflowContext,
    WorkflowError, WorkflowKind, WorkflowNodeState, WorkflowOutput, WorkflowPort, WorkflowRunId,
    WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use rusqlite::OptionalExtension;
use tokio::sync::Semaphore;

/// 节点行为 —— 按输入正文(节点名)键控的脚本
#[derive(Clone)]
enum Behavior {
    Ok,
    Fail(WorkflowError),
    Sleep(Duration),
    Gate(Arc<Semaphore>),
}

#[derive(Clone, Default)]
struct Trace {
    events: Arc<Mutex<Vec<(String, String)>>>,
    /// 在飞峰值(DbWrite 串行/并发上限断言用)
    current: Arc<std::sync::atomic::AtomicUsize>,
    peak: Arc<std::sync::atomic::AtomicUsize>,
}

impl Trace {
    fn record(&self, kind: &str, node: &str) {
        self.events
            .lock()
            .expect("trace")
            .push((kind.to_string(), node.to_string()));
    }

    fn order(&self, kind: &str) -> Vec<String> {
        self.events
            .lock()
            .expect("trace")
            .iter()
            .filter(|(event, _)| event == kind)
            .map(|(_, node)| node.clone())
            .collect()
    }

    fn position(&self, kind: &str, node: &str) -> Option<usize> {
        self.order(kind).iter().position(|seen| seen == node)
    }

    fn peak(&self) -> usize {
        self.peak.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn guard(&self) -> TraceGuard {
        let current = self
            .current
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.peak
            .fetch_max(current, std::sync::atomic::Ordering::SeqCst);
        TraceGuard {
            trace: self.clone(),
        }
    }
}

struct TraceGuard {
    trace: Trace,
}

impl Drop for TraceGuard {
    fn drop(&mut self) {
        self.trace
            .current
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

struct ScriptedTask {
    kind: WorkflowKind,
    plan: Arc<Mutex<HashMap<String, Vec<Behavior>>>>,
    trace: Trace,
}

impl WorkflowTask for ScriptedTask {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        _context: &'a WorkflowContext,
    ) -> nexus_contracts::workflow_contract::BoxFuture<'a, Result<WorkflowOutput, WorkflowError>>
    {
        let key = String::from_utf8_lossy(input).to_string();
        // 脚本按声明顺序消费(头部取出),而非栈序
        let behavior = self
            .plan
            .lock()
            .expect("plan")
            .get_mut(&key)
            .and_then(|script| (!script.is_empty()).then(|| script.remove(0)));
        let trace = self.trace.clone();
        Box::pin(async move {
            let _guard = trace.guard();
            trace.record("start", &key);
            let result = match behavior {
                Some(Behavior::Ok) | None => Ok(WorkflowOutput {
                    output_digest: format!("digest-{key}"),
                    artifacts: vec![format!("ref://{key}")],
                    metrics: vec![],
                }),
                Some(Behavior::Fail(error)) => Err(error),
                Some(Behavior::Sleep(duration)) => {
                    tokio::time::sleep(duration).await;
                    Ok(WorkflowOutput {
                        output_digest: format!("digest-{key}"),
                        artifacts: vec![],
                        metrics: vec![],
                    })
                }
                Some(Behavior::Gate(sem)) => {
                    if sem.acquire().await.is_err() {
                        return Err(WorkflowError::Transient("gate closed".into()));
                    }
                    Ok(WorkflowOutput {
                        output_digest: format!("digest-{key}"),
                        artifacts: vec![],
                        metrics: vec![],
                    })
                }
            };
            trace.record("finish", &key);
            result
        })
    }
}

fn spec_node(
    id: &str,
    kind: WorkflowKind,
    deps: Vec<&str>,
    resource: ResourceClass,
    priority: TaskPriority,
    retry: RetryPolicy,
) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind,
        dependencies: deps.iter().map(|dep| NodeId::new(*dep)).collect(),
        priority,
        resource,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration: Duration::from_secs(30),
        },
        retry,
        input_digest: format!("digest-{id}"),
    }
}

fn no_retry() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 1,
        initial_backoff: Duration::from_millis(1),
        max_backoff: Duration::from_millis(4),
    }
}

fn submission(
    nodes: Vec<NodeSpec>,
    inputs: Vec<(&str, &[u8])>,
    behaviors: Vec<(&str, Vec<Behavior>)>,
    trace: Trace,
) -> WorkflowSubmission {
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    for kind in [
        WorkflowKind::WikiIngest,
        WorkflowKind::WikiSearch,
        WorkflowKind::WikiIndexRebuild,
    ] {
        handlers.insert(
            kind,
            Arc::new(ScriptedTask {
                kind,
                plan: Arc::new(Mutex::new(
                    behaviors
                        .iter()
                        .map(|(node, script)| (node.to_string(), script.clone()))
                        .collect(),
                )),
                trace: trace.clone(),
            }),
        );
    }
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("contract-dag"),
            nodes,
        },
        inputs: inputs
            .into_iter()
            .map(|(node, bytes)| (NodeId::new(node), bytes.to_vec()))
            .collect(),
        handlers,
    }
}

fn port() -> WikiWorkflowPort {
    WikiWorkflowPort::in_memory(WorkflowPortConfig::default())
}

async fn wait_terminal(port: &WikiWorkflowPort, run_id: WorkflowRunId) -> WorkflowRunState {
    for _ in 0..2_000 {
        let snapshot = port.snapshot(run_id.clone()).await.expect("snapshot 可读");
        if snapshot.state != WorkflowRunState::Running {
            return snapshot.state;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("运行未在 4s 内收敛");
}

#[tokio::test]
async fn linear_dag_executes_in_dependency_order() {
    let trace = Trace::default();
    let port = port();
    let nodes = vec![
        spec_node(
            "a",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
        spec_node(
            "b",
            WorkflowKind::WikiSearch,
            vec!["a"],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
        spec_node(
            "c",
            WorkflowKind::WikiIngest,
            vec!["b"],
            ResourceClass::DbWrite,
            TaskPriority::Medium,
            no_retry(),
        ),
    ];
    let run_id = port
        .submit(submission(
            nodes,
            vec![("a", b"a"), ("b", b"b"), ("c", b"c")],
            vec![],
            trace.clone(),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );
    let snapshot = port.snapshot(run_id).await.expect("snapshot");
    assert!(snapshot
        .nodes
        .iter()
        .all(|node| node.state == WorkflowNodeState::Succeeded));
    // 依赖序:a.start < b.start < c.start(窗口 8 下唯一线性化)
    let starts = trace.order("start");
    assert_eq!(starts, vec!["a", "b", "c"]);
}

#[tokio::test]
async fn invalid_specs_are_rejected_at_submit() {
    let port = port();
    // 重复 ID
    let dup = vec![
        spec_node(
            "a",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
        spec_node(
            "a",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
    ];
    let err = port
        .submit(submission(dup, vec![], vec![], Trace::default()))
        .await
        .expect_err("重复 ID 必须拒绝");
    assert!(matches!(err, WorkflowError::InvalidInput(_)), "{err}");

    // 悬空依赖
    let dangling = vec![spec_node(
        "a",
        WorkflowKind::WikiSearch,
        vec!["ghost"],
        ResourceClass::DbRead,
        TaskPriority::Medium,
        no_retry(),
    )];
    let err = port
        .submit(submission(
            dangling,
            vec![("a", b"a")],
            vec![],
            Trace::default(),
        ))
        .await
        .expect_err("悬空依赖必须拒绝");
    assert!(matches!(err, WorkflowError::InvalidInput(_)), "{err}");

    // 环
    let cycle = vec![
        spec_node(
            "a",
            WorkflowKind::WikiSearch,
            vec!["b"],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
        spec_node(
            "b",
            WorkflowKind::WikiSearch,
            vec!["a"],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
    ];
    let err = port
        .submit(submission(
            cycle,
            vec![("a", b"a"), ("b", b"b")],
            vec![],
            Trace::default(),
        ))
        .await
        .expect_err("环必须拒绝");
    assert!(matches!(err, WorkflowError::InvalidInput(_)), "{err}");

    // 缺 handler
    let mut sub = submission(
        vec![spec_node(
            "a",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        )],
        vec![("a", b"a")],
        vec![],
        Trace::default(),
    );
    sub.handlers.clear();
    let err = port.submit(sub).await.expect_err("缺 handler 必须拒绝");
    assert!(matches!(err, WorkflowError::InvalidInput(_)), "{err}");
}

#[tokio::test]
async fn max_parallel_bounds_peak_and_dbwrite_is_serial() {
    let trace = Trace::default();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_parallel: 2,
        ..WorkflowPortConfig::default()
    });
    // 8 个 Io 节点并行:峰值 ≤ 2
    let nodes: Vec<NodeSpec> = (0..8)
        .map(|i| {
            spec_node(
                &format!("io{i}"),
                WorkflowKind::WikiSearch,
                vec![],
                ResourceClass::Io,
                TaskPriority::Medium,
                no_retry(),
            )
        })
        .collect();
    let inputs: Vec<(&str, &[u8])> = (0..8)
        .map(|i| {
            (
                Box::leak(format!("io{i}").into_boxed_str()) as &str,
                &b"x"[..],
            )
        })
        .collect();
    let run_id = port
        .submit(submission(
            nodes,
            inputs,
            vec![("io0", vec![Behavior::Sleep(Duration::from_millis(30))])],
            trace.clone(),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id).await,
        WorkflowRunState::Succeeded
    );
    assert!(trace.peak() <= 2, "在飞峰值 {} 必须 ≤ 2", trace.peak());

    // DbWrite=1:两个写节点严格串行(finish(w0) < start(w1))
    let trace = Trace::default();
    let nodes = vec![
        spec_node(
            "w0",
            WorkflowKind::WikiIngest,
            vec![],
            ResourceClass::DbWrite,
            TaskPriority::Medium,
            no_retry(),
        ),
        spec_node(
            "w1",
            WorkflowKind::WikiIngest,
            vec![],
            ResourceClass::DbWrite,
            TaskPriority::Medium,
            no_retry(),
        ),
    ];
    let run_id = port
        .submit(submission(
            nodes,
            vec![("w0", b"w0"), ("w1", b"w1")],
            vec![
                ("w0", vec![Behavior::Sleep(Duration::from_millis(20))]),
                ("w1", vec![Behavior::Sleep(Duration::from_millis(20))]),
            ],
            trace.clone(),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id).await,
        WorkflowRunState::Succeeded
    );
    let finishes_before_w1_start = trace
        .position("finish", "w0")
        .zip(trace.position("start", "w1"))
        .map(|(finish, start)| finish < start)
        .unwrap_or(false);
    assert!(
        finishes_before_w1_start,
        "DbWrite=1:w0 必须完成后 w1 才开始(events={:?})",
        trace.events.lock().expect("trace")
    );
}

#[tokio::test]
async fn priority_critical_dispatches_before_low() {
    let trace = Trace::default();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_parallel: 1,
        ..WorkflowPortConfig::default()
    });
    let nodes = vec![
        spec_node(
            "lo",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Low,
            no_retry(),
        ),
        spec_node(
            "hi",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Critical,
            no_retry(),
        ),
    ];
    let run_id = port
        .submit(submission(
            nodes,
            vec![("lo", b"lo"), ("hi", b"hi")],
            vec![],
            trace.clone(),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id).await,
        WorkflowRunState::Succeeded
    );
    assert_eq!(
        trace.order("start"),
        vec!["hi", "lo"],
        "Critical 必须先派发"
    );
}

#[tokio::test]
async fn retry_only_wraps_transient_and_deadline_exceeded() {
    let trace = Trace::default();
    let port = port();
    let retry3 = RetryPolicy {
        max_attempts: 3,
        initial_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(20),
    };
    let nodes = vec![spec_node(
        "a",
        WorkflowKind::WikiSearch,
        vec![],
        ResourceClass::Io,
        TaskPriority::Medium,
        retry3.clone(),
    )];
    let run_id = port
        .submit(submission(
            nodes,
            vec![("a", b"a")],
            vec![(
                "a",
                vec![
                    Behavior::Fail(WorkflowError::Transient("lock busy".into())),
                    Behavior::Fail(WorkflowError::Transient("lock busy".into())),
                    Behavior::Ok,
                ],
            )],
            trace.clone(),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );
    let snapshot = port.snapshot(run_id).await.expect("snapshot");
    let node = snapshot
        .nodes
        .iter()
        .find(|node| node.node_id.as_str() == "a")
        .expect("节点 a");
    assert_eq!(node.state, WorkflowNodeState::Succeeded);
    assert_eq!(node.attempts, 3, "Transient 重试两次后成功,attempts=3");

    // Permanent 立即终态,失败传播:run=Partial,依赖 Skipped
    let nodes = vec![
        spec_node(
            "p",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            retry3.clone(),
        ),
        spec_node(
            "dep",
            WorkflowKind::WikiSearch,
            vec!["p"],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
        spec_node(
            "free",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
    ];
    let run_id = port
        .submit(submission(
            nodes,
            vec![("p", b"p"), ("dep", b"dep"), ("free", b"free")],
            vec![(
                "p",
                vec![Behavior::Fail(WorkflowError::Permanent("语义错误".into()))],
            )],
            trace.clone(),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Partial
    );
    let snapshot = port.snapshot(run_id).await.expect("snapshot");
    let state_of = |name: &str| {
        snapshot
            .nodes
            .iter()
            .find(|node| node.node_id.as_str() == name)
            .map(|node| node.state)
            .expect("节点在快照中")
    };
    assert_eq!(state_of("p"), WorkflowNodeState::Failed);
    assert_eq!(state_of("dep"), WorkflowNodeState::Skipped);
    assert_eq!(
        state_of("free"),
        WorkflowNodeState::Succeeded,
        "无关分支继续"
    );
    assert_eq!(snapshot.state, WorkflowRunState::Partial);
}

#[tokio::test]
async fn audit_rows_land_and_entries_version_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())
        .expect("open");
    let nodes = vec![
        spec_node(
            "a",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::DbRead,
            TaskPriority::Medium,
            no_retry(),
        ),
        spec_node(
            "b",
            WorkflowKind::WikiIngest,
            vec!["a"],
            ResourceClass::DbWrite,
            TaskPriority::Medium,
            no_retry(),
        ),
    ];
    let run_id = port
        .submit(submission(
            nodes,
            vec![("a", b"a"), ("b", b"b")],
            vec![],
            Trace::default(),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );
    port.flush_audit().await.expect("audit flush");

    let connection = rusqlite::Connection::open(dir.path().join("wiki.db")).expect("conn");
    let row = repo_wiki::workflow::audit::read_run_row(&connection, run_id.as_str())
        .expect("read")
        .expect("run row");
    assert_eq!(row.state, "succeeded");
    assert!(row.finished_at.is_some(), "终态必须写 finished_at");
    let node_rows: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM workflow_node_audit WHERE run_id = ?1",
            [run_id.as_str()],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(node_rows, 2, "append-only:每节点一行审计");
    let entries_version: Option<String> = connection
        .query_row(
            "SELECT value FROM schema_meta WHERE key='entries_schema_version'",
            [],
            |row| row.get(0),
        )
        .optional()
        .expect("query");
    assert!(
        entries_version.is_none(),
        "workflow 审计不得写 entries 版本键(旧二进制回滚前提)"
    );
}

#[tokio::test]
async fn run_level_deadline_normalizes_leftovers_with_terminal_and_audit() {
    // 评审 I1 钉桩:max_parallel=1 下 a(慢 10s)在飞,运行级 deadline=50ms。
    // a 经自身 timeout_at 以 Deadline 提交(failed,有审计行);下一循环顶
    // deadline 已过期 → 内核 TimedOut 出口,b(未派发)此前会滞留 Pending、
    // 无审计行、且被终局计数忽略(可把超时运行误报为 Succeeded/Partial)。
    // (a 的 10s 远超 50ms,避开 Windows 1/64s 定时器粒度的同拍竞态)
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(
        &dir.path().join("wiki.db"),
        WorkflowPortConfig {
            max_parallel: 1,
            run_timeout: Duration::from_millis(50),
            ..WorkflowPortConfig::default()
        },
    )
    .expect("open");
    let nodes = vec![
        spec_node(
            "a",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::Io,
            TaskPriority::Medium,
            no_retry(),
        ),
        spec_node(
            "b",
            WorkflowKind::WikiSearch,
            vec![],
            ResourceClass::Io,
            TaskPriority::Medium,
            no_retry(),
        ),
    ];
    let run_id = port
        .submit(submission(
            nodes,
            vec![("a", b"a"), ("b", b"b")],
            vec![("a", vec![Behavior::Sleep(Duration::from_secs(10))])],
            Trace::default(),
        ))
        .await
        .expect("submit 受理");
    let terminal = wait_terminal(&port, run_id.clone()).await;
    assert_eq!(
        terminal,
        WorkflowRunState::Failed,
        "运行级 deadline 触界必须 fail-closed(不得 Succeeded/Partial-by-omission)"
    );
    let snapshot = port.snapshot(run_id.clone()).await.expect("snapshot");
    let track = |name: &str| {
        snapshot
            .nodes
            .iter()
            .find(|node| node.node_id.as_str() == name)
            .expect("节点在快照中")
    };
    assert_eq!(track("a").state, WorkflowNodeState::Failed);
    assert_eq!(
        track("b").state,
        WorkflowNodeState::Failed,
        "未派发节点必须归一为 Failed(评审 I1),而非滞留 Pending"
    );
    assert!(
        track("b")
            .error
            .as_deref()
            .is_some_and(|e| e.contains("deadline")),
        "归一节点必须带 deadline 归因: {:?}",
        track("b").error
    );

    port.flush_audit().await.expect("audit flush");
    let connection = rusqlite::Connection::open(dir.path().join("wiki.db")).expect("conn");
    let row = repo_wiki::workflow::audit::read_run_row(&connection, run_id.as_str())
        .expect("read")
        .expect("run row");
    assert_eq!(row.state, "failed");
    let node_rows: Vec<(String, String, Option<String>)> = {
        let mut statement = connection
            .prepare(
                "SELECT node_id, state, error FROM workflow_node_audit
                 WHERE run_id = ?1 ORDER BY seq",
            )
            .expect("prepare");
        statement
            .query_map([run_id.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };
    assert_eq!(node_rows.len(), 2, "两节点都必须有终态审计行(含归一补记)");
    for (node_id, state, error) in &node_rows {
        assert_eq!(state, "failed", "{node_id} 的审计行必须为 failed");
        assert!(
            error.as_deref().is_some_and(|e| e.contains("deadline")),
            "{node_id} 的审计行必须带 deadline 归因: {error:?}"
        );
    }
}

#[tokio::test]
async fn retry_exhaustion_records_failed_terminal_row() {
    // 评审 M1 钉桩:重试耗尽的最后一跳审计行必须是 "failed"——修复前末行
    // 滞留 "retry_wait",观测面与快照面分叉。
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())
        .expect("open");
    let retry2 = RetryPolicy {
        max_attempts: 2,
        initial_backoff: Duration::from_millis(2),
        max_backoff: Duration::from_millis(4),
    };
    let nodes = vec![spec_node(
        "a",
        WorkflowKind::WikiSearch,
        vec![],
        ResourceClass::Io,
        TaskPriority::Medium,
        retry2,
    )];
    let run_id = port
        .submit(submission(
            nodes,
            vec![("a", b"a")],
            vec![(
                "a",
                vec![
                    Behavior::Fail(WorkflowError::Transient("lock busy".into())),
                    Behavior::Fail(WorkflowError::Transient("lock busy".into())),
                ],
            )],
            Trace::default(),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );
    port.flush_audit().await.expect("audit flush");
    let connection = rusqlite::Connection::open(dir.path().join("wiki.db")).expect("conn");
    let states: Vec<String> = {
        let mut statement = connection
            .prepare("SELECT state FROM workflow_node_audit WHERE run_id = ?1 ORDER BY seq")
            .expect("prepare");
        statement
            .query_map([run_id.as_str()], |row| row.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };
    assert_eq!(
        states,
        vec!["retry_wait".to_string(), "failed".to_string()],
        "末跳必须记 failed(评审 M1)"
    );
}

#[tokio::test]
async fn bounded_registry_rejects_under_backpressure() {
    let gate = Arc::new(Semaphore::new(0));
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_runs: 1,
        ..WorkflowPortConfig::default()
    });
    let nodes = vec![spec_node(
        "gated",
        WorkflowKind::WikiSearch,
        vec![],
        ResourceClass::Io,
        TaskPriority::Medium,
        no_retry(),
    )];
    let first = port
        .submit(submission(
            nodes.clone(),
            vec![("gated", b"gated")],
            vec![("gated", vec![Behavior::Gate(Arc::clone(&gate))])],
            Trace::default(),
        ))
        .await
        .expect("首提交受理");

    // 运行未完成 + 注册表满 ⇒ 显式背压
    let err = port
        .submit(submission(vec![], vec![], vec![], Trace::default()))
        .await
        .expect_err("满载必须拒绝");
    assert!(matches!(err, WorkflowError::Transient(_)), "{err}");

    // 取消并放行 ⇒ 运行终态后可再提交(驱逐已完成运行)
    port.cancel(first.clone()).await.expect("cancel");
    gate.add_permits(1);
    assert_eq!(
        wait_terminal(&port, first).await,
        WorkflowRunState::Cancelled
    );
    let second = port
        .submit(submission(
            vec![spec_node(
                "ok",
                WorkflowKind::WikiSearch,
                vec![],
                ResourceClass::DbRead,
                TaskPriority::Medium,
                no_retry(),
            )],
            vec![("ok", b"ok")],
            vec![],
            Trace::default(),
        ))
        .await
        .expect("终态后提交必须受理(驱逐)");
    assert_eq!(
        wait_terminal(&port, second).await,
        WorkflowRunState::Succeeded
    );
}
