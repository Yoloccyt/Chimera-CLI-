//! repo-wiki 工作流 run 级重试预算契约测试 —— W-V7 P5 SubTask 5.3
//!
//! # 锁什么
//! 1. **默认 `max_retry_budget = 0` = 不限**：与重构前逐字等价——节点跑满
//!    `max_attempts` 后失败，`retry_budget_exhausted` 恒 0；
//! 2. **预算计的是「重试」而非「尝试」**：`max_retry_budget = 1` + `max_attempts = 5`
//!    的 Transient 节点只发生 2 次尝试（首试 + 1 次重试），终态失败且错误面含
//!    `"retry budget exhausted"`；
//! 3. **预算充足时与现状等价**（跑满 `max_attempts`）；
//! 4. **run 级共享**：同一 run 内两个各需重试的节点共享同一份预算，第二个节点
//!    可用重试数随第一个节点的消耗而减少（证明不是 per-node）；
//! 5. **Permanent 不消耗预算**（永久失败立即终态，与现状等价）；
//! 6. **预算耗尽是终态失败**：审计末行必须为 `"failed"`、不得滞留 `"retry_wait"`，
//!    且 `error_code` 为 `NULL`（适配层合成失败，无 `WikiError` 归因）。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowNodeState, WorkflowOutput, WorkflowPort,
    WorkflowRunId, WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};

/// 节点行为 —— 按输入正文（节点名）键控的脚本，按声明顺序消费。
#[derive(Clone)]
enum Behavior {
    Ok,
    Fail(WorkflowError),
}

/// 脚本化执行体：逐次消费该节点的行为脚本，并逐次记录 handler 启动。
struct ScriptedTask {
    kind: WorkflowKind,
    plan: Arc<Mutex<HashMap<String, Vec<Behavior>>>>,
    starts: Arc<Mutex<Vec<String>>>,
}

impl WorkflowTask for ScriptedTask {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        _context: &'a WorkflowContext,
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
                Some(Behavior::Fail(error)) => Err(error),
                Some(Behavior::Ok) | None => Ok(WorkflowOutput {
                    output_digest: format!("digest-{key}"),
                    artifacts: Vec::new(),
                    metrics: Vec::new(),
                }),
            }
        })
    }
}

fn transient(message: &str) -> Behavior {
    Behavior::Fail(WorkflowError::Transient(message.to_string()))
}

fn permanent(message: &str) -> Behavior {
    Behavior::Fail(WorkflowError::Permanent(message.to_string()))
}

fn node(id: &str, deps: Vec<&str>, max_attempts: u32) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: deps.into_iter().map(NodeId::new).collect(),
        priority: TaskPriority::Medium,
        resource: ResourceClass::DbRead,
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
            kind: WorkflowKind::WikiSearch,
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
            id: DagId::new("retry-budget-dag"),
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
    for _ in 0..2_000 {
        let snapshot = port.snapshot(run_id.clone()).await.expect("snapshot 可读");
        if snapshot.state != WorkflowRunState::Running {
            return snapshot.state;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("运行未在 4s 内收敛");
}

async fn node_track(
    port: &WikiWorkflowPort,
    run_id: WorkflowRunId,
    name: &str,
) -> nexus_contracts::workflow_contract::WorkflowNodeSnapshot {
    let snapshot = port.snapshot(run_id).await.expect("snapshot 可读");
    snapshot
        .nodes
        .into_iter()
        .find(|node| node.node_id.as_str() == name)
        .unwrap_or_else(|| panic!("节点 {name} 必须在快照中"))
}

#[test]
fn max_retry_budget_is_not_validated_because_every_u32_is_legal() {
    for budget in [0u32, 1, 7, u32::MAX] {
        WorkflowPortConfig {
            max_retry_budget: budget,
            ..WorkflowPortConfig::default()
        }
        .validate()
        .unwrap_or_else(|error| panic!("max_retry_budget = {budget} 必须合法: {error}"));
    }
    assert_eq!(
        WorkflowPortConfig::default().max_retry_budget,
        0,
        "默认必须为 0 = 不限（与重构前逐字等价）"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn default_zero_budget_runs_the_full_attempt_count() {
    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());

    let run_id = port
        .submit(submission(
            vec![node("a", vec![], 3)],
            vec![(
                "a",
                vec![
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                ],
            )],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );
    assert_eq!(starts_of(&starts).len(), 3, "默认不限 ⇒ 必须跑满 3 次尝试");
    let track = node_track(&port, run_id, "a").await;
    assert_eq!(track.state, WorkflowNodeState::Failed);
    assert_eq!(track.attempts, 3, "快照 attempts 必须为 3");
    assert!(
        !track
            .error
            .as_deref()
            .is_some_and(|error| error.contains("retry budget exhausted")),
        "默认配置不得出现预算耗尽归因: {:?}",
        track.error
    );
    assert_eq!(
        port.telemetry().retry_budget_exhausted.get(),
        0,
        "默认配置下预算耗尽计数必须恒 0"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn budget_of_one_allows_exactly_one_retry_then_fails_terminally() {
    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_retry_budget: 1,
        ..WorkflowPortConfig::default()
    });

    let run_id = port
        .submit(submission(
            vec![node("a", vec![], 5)],
            vec![(
                "a",
                vec![
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                ],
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
        starts_of(&starts).len(),
        2,
        "预算计重试不计尝试：1 次首试 + 1 次重试 = 2 次尝试"
    );
    let track = node_track(&port, run_id, "a").await;
    assert_eq!(track.state, WorkflowNodeState::Failed);
    assert_eq!(track.attempts, 2, "快照 attempts 必须为 2");
    assert!(
        track
            .error
            .as_deref()
            .is_some_and(|error| error.contains("retry budget exhausted")),
        "终态错误面必须含预算耗尽归因: {:?}",
        track.error
    );
    assert_eq!(
        port.telemetry().retry_budget_exhausted.get(),
        1,
        "预算耗尽计数必须为 1"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sufficient_budget_is_equivalent_to_the_unlimited_path() {
    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_retry_budget: 10,
        ..WorkflowPortConfig::default()
    });

    let run_id = port
        .submit(submission(
            vec![node("a", vec![], 3)],
            vec![(
                "a",
                vec![
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                ],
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
        starts_of(&starts).len(),
        3,
        "预算充足时必须跑满 max_attempts"
    );
    let track = node_track(&port, run_id, "a").await;
    assert_eq!(track.attempts, 3);
    assert_eq!(
        port.telemetry().retry_budget_exhausted.get(),
        0,
        "预算充足时不得触发耗尽计数"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn budget_is_shared_across_nodes_within_one_run() {
    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_retry_budget: 1,
        ..WorkflowPortConfig::default()
    });

    // a 先消耗掉唯一一次重试并最终成功；b 依赖 a，自身 max_attempts = 5 本可重试
    // 4 次，但 run 级预算已归零 ⇒ 首次失败即预算耗尽。
    let run_id = port
        .submit(submission(
            vec![node("a", vec![], 3), node("b", vec!["a"], 5)],
            vec![
                ("a", vec![transient("lock busy"), Behavior::Ok]),
                (
                    "b",
                    vec![
                        transient("lock busy"),
                        transient("lock busy"),
                        transient("lock busy"),
                        transient("lock busy"),
                        transient("lock busy"),
                    ],
                ),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Partial
    );
    let order = starts_of(&starts);
    assert_eq!(
        order.iter().filter(|name| *name == "a").count(),
        2,
        "a 必须用掉 1 次重试后成功: {order:?}"
    );
    assert_eq!(
        order.iter().filter(|name| *name == "b").count(),
        1,
        "b 的可用重试数必须因 a 的消耗而减少（run 级而非节点级）: {order:?}"
    );

    let a = node_track(&port, run_id.clone(), "a").await;
    assert_eq!(a.state, WorkflowNodeState::Succeeded);
    assert_eq!(a.attempts, 2);

    let b = node_track(&port, run_id, "b").await;
    assert_eq!(b.state, WorkflowNodeState::Failed);
    assert_eq!(b.attempts, 1, "b 首次失败即预算耗尽");
    assert!(
        b.error
            .as_deref()
            .is_some_and(|error| error.contains("retry budget exhausted")),
        "b 必须带预算耗尽归因: {:?}",
        b.error
    );
    assert_eq!(port.telemetry().retry_budget_exhausted.get(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn permanent_failure_does_not_consume_budget() {
    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_retry_budget: 1,
        ..WorkflowPortConfig::default()
    });

    let run_id = port
        .submit(submission(
            vec![node("p", vec![], 5), node("q", vec![], 5)],
            vec![
                ("p", vec![permanent("语义错误")]),
                ("q", vec![transient("lock busy"), Behavior::Ok]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Partial
    );
    let order = starts_of(&starts);
    assert_eq!(
        order.iter().filter(|name| *name == "p").count(),
        1,
        "Permanent 必须立即终态（与现状等价）: {order:?}"
    );
    assert_eq!(
        order.iter().filter(|name| *name == "q").count(),
        2,
        "p 不得消耗预算 ⇒ q 仍可用那 1 次重试: {order:?}"
    );

    let p = node_track(&port, run_id.clone(), "p").await;
    assert_eq!(p.state, WorkflowNodeState::Failed);
    assert_eq!(p.attempts, 1);

    let q = node_track(&port, run_id, "q").await;
    assert_eq!(q.state, WorkflowNodeState::Succeeded);
    assert_eq!(q.attempts, 2);
    assert_eq!(
        port.telemetry().retry_budget_exhausted.get(),
        0,
        "Permanent 路径不得触发预算耗尽"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn budget_exhaustion_records_a_failed_terminal_row_without_retry_wait_leftover() {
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
            vec![node("a", vec![], 5)],
            vec![(
                "a",
                vec![
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                ],
            )],
            &starts,
        ))
        .await
        .expect("submit 受理");

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );
    port.flush_audit().await.expect("audit flush");

    let connection = rusqlite::Connection::open(dir.path().join("wiki.db")).expect("conn");
    let rows: Vec<(String, u32, Option<String>, Option<String>)> = {
        let mut statement = connection
            .prepare(
                "SELECT state, attempts, error, error_code FROM workflow_node_audit
                 WHERE run_id = ?1 ORDER BY seq",
            )
            .expect("prepare");
        statement
            .query_map([run_id.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };

    assert_eq!(rows.len(), 2, "两次尝试必须各有一行审计: {rows:?}");
    assert_eq!(rows[0].0, "retry_wait", "首跳失败且预算充足 ⇒ retry_wait");
    assert_eq!(
        rows[1].0, "failed",
        "预算耗尽的那一跳必须记 failed（不得滞留 retry_wait）"
    );
    assert_eq!(rows[1].1, 2, "预算耗尽行的 attempts 必须为 2");
    assert!(
        rows[1]
            .2
            .as_deref()
            .is_some_and(|error| error.contains("retry budget exhausted")),
        "预算耗尽行必须带归因: {:?}",
        rows[1].2
    );
    assert_eq!(
        rows[1].3, None,
        "适配层合成失败无 WikiError 归因 ⇒ error_code 必须为 NULL"
    );
}
