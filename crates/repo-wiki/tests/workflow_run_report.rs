//! repo-wiki 工作流 run 级聚合报告契约测试 —— W-V7 P5 SubTask 5.6
//!
//! # 锁什么
//! 1. **三处口径对拍（快照）**：`RunReport.state` / 每个 `NodeReport.state` /
//!    `attempts` 与 `port.snapshot(run_id)` **逐字段相等**——报告不得成为第二个真值源；
//! 2. **三处口径对拍（审计）**：落盘后直读 `workflow_node_audit` / `workflow_runs`，
//!    `error_code` / `duration_ms` / 终态计数与审计行一致（`error_code` 必须与审计行
//!    **同源**，不得二次推断）；
//! 3. **三处口径对拍（指标）**：`port.telemetry()` 的 `nodes_finished` /
//!    `runs_finished` 计数与 `RunReport.total` 一致；
//! 4. 四种终态各一条：取消运行 / deadline 运行 / 部分成功（Partial）/ 依赖 Skipped；
//! 5. 未知 `run_id` ⇒ `InvalidInput`（与 `snapshot` 同款错误面）；
//! 6. **节点顺序确定性**：提交顺序与报告顺序不同，报告恒按 `node_id` 字典序；
//! 7. proptest：随机 DAG 形状（节点数 1..8、依赖恒为 DAG）⇒ `total == nodes.len()`
//!    且四类终态计数之和 == `total`。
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
use prometheus_client::encoding::text::encode_registry;
use prometheus_client::registry::Registry;
use proptest::prelude::*;
use repo_wiki::workflow::state::RunReport;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use tokio::sync::Semaphore;

/// 节点行为 —— 按输入正文（节点名）键控的脚本，按声明顺序消费。
#[derive(Clone)]
enum Behavior {
    Fail(WorkflowError),
    Sleep(Duration),
    Gate(Arc<Semaphore>),
}

struct ScriptedTask {
    plan: Arc<Mutex<HashMap<String, Vec<Behavior>>>>,
}

impl WorkflowTask for ScriptedTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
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
        Box::pin(async move {
            match behavior {
                Some(Behavior::Fail(error)) => Err(error),
                Some(Behavior::Sleep(duration)) => {
                    tokio::time::sleep(duration).await;
                    Ok(WorkflowOutput {
                        output_digest: format!("digest-{key}"),
                        artifacts: Vec::new(),
                        metrics: Vec::new(),
                    })
                }
                Some(Behavior::Gate(semaphore)) => {
                    if semaphore.acquire().await.is_err() {
                        return Err(WorkflowError::Transient("gate closed".into()));
                    }
                    Ok(WorkflowOutput {
                        output_digest: format!("digest-{key}"),
                        artifacts: Vec::new(),
                        metrics: Vec::new(),
                    })
                }
                None => Ok(WorkflowOutput {
                    output_digest: format!("digest-{key}"),
                    artifacts: vec![format!("ref://{key}")],
                    metrics: Vec::new(),
                }),
            }
        })
    }
}

fn no_retry() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 1,
        initial_backoff: Duration::from_millis(1),
        max_backoff: Duration::from_millis(4),
    }
}

fn spec_node(id: &str, deps: Vec<&str>, resource: ResourceClass) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: deps.iter().map(|dep| NodeId::new(*dep)).collect(),
        priority: TaskPriority::Medium,
        resource,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration: Duration::from_secs(30),
        },
        retry: no_retry(),
        input_digest: format!("digest-{id}"),
    }
}

fn submission(
    dag_id: &str,
    nodes: Vec<NodeSpec>,
    behaviors: Vec<(&str, Vec<Behavior>)>,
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
                    .map(|(node, script)| (node.to_string(), script))
                    .collect(),
            )),
        }),
    );
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new(dag_id),
            nodes,
        },
        inputs,
        handlers,
    }
}

/// 节点审计行（`node_id` / `state` / `attempts` / `error_code` / `duration_ms`）。
type AuditNodeRow = (String, String, u32, Option<String>, Option<i64>);
/// 去掉 `node_id` 后的终态行载荷。
type AuditNodeTail = (String, u32, Option<String>, Option<i64>);

fn port() -> WikiWorkflowPort {
    WikiWorkflowPort::in_memory(WorkflowPortConfig::default())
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

/// 把文本编码里 `<sample_prefix>... <n>` 的所有样本求和。
fn metric_sum(encoded: &str, sample_prefix: &str) -> u64 {
    encoded
        .lines()
        .filter(|line| line.starts_with(sample_prefix))
        .filter_map(|line| line.rsplit(' ').next()?.parse::<u64>().ok())
        .sum()
}

fn encoded_telemetry(port: &WikiWorkflowPort) -> String {
    let mut registry = Registry::default();
    port.telemetry().register(&mut registry);
    let mut buffer = String::new();
    encode_registry(&mut buffer, &registry).expect("encode registry");
    buffer
}

/// 断言报告与快照逐字段同口径（`state` / 每节点 `state` / `attempts`）。
async fn assert_report_matches_snapshot(
    port: &WikiWorkflowPort,
    run_id: WorkflowRunId,
) -> RunReport {
    let snapshot = port.snapshot(run_id.clone()).await.expect("snapshot 可读");
    let report = port.run_report(run_id).await.expect("报告必须可读");
    assert_eq!(report.state, snapshot.state, "运行终态必须与快照一致");
    assert_eq!(
        report.nodes.len(),
        snapshot.nodes.len(),
        "报告节点数必须与快照一致"
    );
    for (reported, seen) in report.nodes.iter().zip(snapshot.nodes.iter()) {
        assert_eq!(reported.node_id, seen.node_id, "节点顺序必须与快照一致");
        assert_eq!(reported.state, seen.state, "节点终态必须与快照一致");
        assert_eq!(reported.attempts, seen.attempts, "attempts 必须与快照一致");
        assert_eq!(reported.error, seen.error, "错误面必须与快照一致");
    }
    report
}

// ───────────────────────── 快照对拍 ─────────────────────────

#[tokio::test]
async fn report_matches_snapshot_field_by_field() {
    let port = port();
    let run_id = port
        .submit(submission(
            "report-dag",
            vec![
                spec_node("c", vec!["a"], ResourceClass::DbRead),
                spec_node("a", vec![], ResourceClass::DbRead),
                spec_node("b", vec![], ResourceClass::Io),
            ],
            vec![],
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );

    let report = assert_report_matches_snapshot(&port, run_id).await;
    assert_eq!(report.dag_id, "report-dag");
    assert!(report.finished_at.is_some(), "终局必须写 finished_at");
    assert!(!report.started_at.is_empty(), "受理时刻必须非空");
    assert_eq!(report.total, 3);
    assert_eq!(
        (
            report.succeeded,
            report.failed,
            report.skipped,
            report.cancelled
        ),
        (3, 0, 0, 0)
    );
    for node in &report.nodes {
        assert_eq!(node.kind, "wiki_search", "kind 必须是 kind_wire 线名");
        assert!(
            !node.resource.is_empty(),
            "resource 必须是 resource_wire 线名"
        );
        assert!(node.duration_ms.is_some(), "已执行节点必须带 duration_ms");
        assert!(node.output_digest.is_some(), "成功节点必须带 output_digest");
        assert_eq!(node.error_code, None, "成功节点不得带稳定错误码");
        assert!(
            node.permit_wait_ms.is_some(),
            "已取 permit 的节点必须带等待度量"
        );
        assert!(node.limiter_wait_ms.is_some());
    }
}

// ───────────────────────── 节点顺序确定性 ─────────────────────────

#[tokio::test]
async fn report_nodes_are_sorted_by_node_id_regardless_of_submit_order() {
    let port = port();
    // 提交顺序刻意与字典序不同
    let run_id = port
        .submit(submission(
            "order-dag",
            vec![
                spec_node("zeta", vec![], ResourceClass::DbRead),
                spec_node("alpha", vec![], ResourceClass::DbRead),
                spec_node("mid", vec![], ResourceClass::DbRead),
            ],
            vec![],
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );

    let report = port.run_report(run_id).await.expect("报告必须可读");
    let order: Vec<&str> = report
        .nodes
        .iter()
        .map(|node| node.node_id.as_str())
        .collect();
    assert_eq!(
        order,
        vec!["alpha", "mid", "zeta"],
        "报告必须恒按 node_id 字典序（与提交顺序无关）"
    );
}

// ───────────────────────── 未知 run ─────────────────────────

#[tokio::test]
async fn unknown_run_id_is_rejected() {
    let port = port();
    let error = port
        .run_report(WorkflowRunId::new("no-such-run"))
        .await
        .expect_err("未知 run 必须报错");
    assert!(matches!(error, WorkflowError::InvalidInput(_)), "{error}");
}

// ───────────────────────── 审计对拍 ─────────────────────────

#[tokio::test]
async fn report_matches_audit_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())
        .expect("open");

    let run_id = port
        .submit(submission(
            "audit-dag",
            vec![
                spec_node("ok", vec![], ResourceClass::DbRead),
                spec_node("bad", vec![], ResourceClass::Io),
                spec_node("dep", vec!["bad"], ResourceClass::DbRead),
            ],
            vec![(
                "bad",
                vec![Behavior::Fail(WorkflowError::Permanent("语义错误".into()))],
            )],
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Partial
    );
    port.flush_audit().await.expect("audit flush");

    let report = port.run_report(run_id.clone()).await.expect("报告必须可读");

    let connection = rusqlite::Connection::open(dir.path().join("wiki.db")).expect("conn");
    let run_row = repo_wiki::workflow::audit::read_run_row(&connection, run_id.as_str())
        .expect("read")
        .expect("run row");
    assert_eq!(run_row.state, "partial");
    assert_eq!(
        run_row.node_total, report.total,
        "node_total 必须与报告一致"
    );
    assert_eq!(run_row.node_succeeded, report.succeeded);
    assert_eq!(run_row.node_failed, report.failed);
    assert_eq!(run_row.node_skipped, report.skipped);
    assert_eq!(run_row.node_cancelled, report.cancelled);

    // 节点审计 append-only ⇒ 取每个节点的**最后一行**（终态行）
    let rows: Vec<AuditNodeRow> = {
        let mut statement = connection
            .prepare(
                "SELECT node_id, state, attempts, error_code, duration_ms
                 FROM workflow_node_audit WHERE run_id = ?1 ORDER BY seq",
            )
            .expect("prepare");
        statement
            .query_map([run_id.as_str()], |row| {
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
    };
    let mut last_by_node: HashMap<String, AuditNodeTail> = HashMap::new();
    for (node_id, state, attempts, error_code, duration_ms) in rows {
        last_by_node.insert(node_id, (state, attempts, error_code, duration_ms));
    }
    assert_eq!(
        last_by_node.len(),
        report.nodes.len(),
        "每个节点都必须有终态审计行"
    );
    for node in &report.nodes {
        let (state, attempts, error_code, duration_ms) = last_by_node
            .get(node.node_id.as_str())
            .unwrap_or_else(|| panic!("节点 {} 缺审计行", node.node_id.as_str()));
        assert_eq!(
            *attempts,
            node.attempts,
            "attempts 必须与审计行一致: {}",
            node.node_id.as_str()
        );
        assert_eq!(
            error_code,
            &node.error_code,
            "error_code 必须与审计行同源: {}",
            node.node_id.as_str()
        );
        assert_eq!(
            duration_ms.map(|ms| ms as u64),
            node.duration_ms,
            "duration_ms 必须与审计行一致: {}",
            node.node_id.as_str()
        );
        let expected_state = match node.state {
            WorkflowNodeState::Succeeded => "succeeded",
            WorkflowNodeState::Failed => "failed",
            WorkflowNodeState::Skipped => "skipped",
            WorkflowNodeState::Cancelled => "cancelled",
            other => panic!("终态报告不得出现非终态: {other:?}"),
        };
        assert_eq!(state, expected_state, "审计行终态必须与报告一致");
    }
}

// ───────────────────────── 指标对拍 ─────────────────────────

#[tokio::test]
async fn report_matches_telemetry_counters() {
    let port = port();
    let run_id = port
        .submit(submission(
            "metrics-dag",
            vec![
                spec_node("n1", vec![], ResourceClass::DbRead),
                spec_node("n2", vec![], ResourceClass::Io),
                spec_node("n3", vec!["n1"], ResourceClass::DbRead),
            ],
            vec![],
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );

    let report = port.run_report(run_id).await.expect("报告必须可读");
    let encoded = encoded_telemetry(&port);
    assert_eq!(
        metric_sum(&encoded, "wiki_workflow_nodes_finished_total{"),
        u64::from(report.total),
        "nodes_finished 计数必须与报告 total 一致；实际编码:\n{encoded}"
    );
    assert_eq!(
        metric_sum(&encoded, "wiki_workflow_runs_finished_total{"),
        1,
        "单次运行必须恰好记一次 runs_finished；实际编码:\n{encoded}"
    );
}

// ───────────────────────── 四种终态 ─────────────────────────

#[tokio::test]
async fn cancelled_run_report_is_terminal_and_counted() {
    let gate = Arc::new(Semaphore::new(0));
    let port = port();
    let run_id = port
        .submit(submission(
            "cancel-dag",
            vec![
                spec_node("gated", vec![], ResourceClass::Io),
                spec_node("child", vec!["gated"], ResourceClass::Io),
            ],
            vec![("gated", vec![Behavior::Gate(Arc::clone(&gate))])],
        ))
        .await
        .expect("submit 受理");
    port.cancel(run_id.clone()).await.expect("cancel 受理");
    gate.add_permits(4);
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled
    );

    let report = assert_report_matches_snapshot(&port, run_id).await;
    assert_eq!(report.state, WorkflowRunState::Cancelled);
    assert_eq!(report.total, 2);
    assert_eq!(report.cancelled, 2, "取消运行下两节点都必须计入 cancelled");
    assert_eq!(
        report.succeeded + report.failed + report.skipped + report.cancelled,
        report.total
    );
}

#[tokio::test]
async fn deadline_run_report_marks_leftovers_failed() {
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
    let run_id = port
        .submit(submission(
            "deadline-dag",
            vec![
                spec_node("slow", vec![], ResourceClass::Io),
                spec_node("never", vec![], ResourceClass::Io),
            ],
            vec![("slow", vec![Behavior::Sleep(Duration::from_secs(10))])],
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );

    let report = assert_report_matches_snapshot(&port, run_id).await;
    assert_eq!(report.state, WorkflowRunState::Failed);
    assert_eq!(report.total, 2);
    assert_eq!(report.failed, 2, "超时运行下未派发节点必须归一为 Failed");
    for node in &report.nodes {
        assert_eq!(node.state, WorkflowNodeState::Failed);
        assert!(
            node.error
                .as_deref()
                .is_some_and(|error| error.contains("deadline")),
            "归一节点必须带 deadline 归因: {:?}",
            node.error
        );
    }
}

#[tokio::test]
async fn partial_run_report_counts_succeeded_and_failed() {
    let port = port();
    let run_id = port
        .submit(submission(
            "partial-dag",
            vec![
                spec_node("p", vec![], ResourceClass::DbRead),
                spec_node("free", vec![], ResourceClass::DbRead),
            ],
            vec![(
                "p",
                vec![Behavior::Fail(WorkflowError::Permanent("语义错误".into()))],
            )],
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Partial
    );

    let report = assert_report_matches_snapshot(&port, run_id).await;
    assert_eq!(report.state, WorkflowRunState::Partial);
    assert_eq!((report.total, report.succeeded, report.failed), (2, 1, 1));
}

#[tokio::test]
async fn skipped_dependency_is_reported_as_skipped() {
    let port = port();
    let run_id = port
        .submit(submission(
            "skip-dag",
            vec![
                spec_node("root", vec![], ResourceClass::DbRead),
                spec_node("dep", vec!["root"], ResourceClass::DbRead),
                spec_node("free", vec![], ResourceClass::DbRead),
            ],
            vec![(
                "root",
                vec![Behavior::Fail(WorkflowError::Permanent("语义错误".into()))],
            )],
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Partial
    );

    let report = assert_report_matches_snapshot(&port, run_id).await;
    let state_of = |name: &str| {
        report
            .nodes
            .iter()
            .find(|node| node.node_id.as_str() == name)
            .map(|node| node.state)
            .expect("节点在报告中")
    };
    assert_eq!(state_of("root"), WorkflowNodeState::Failed);
    assert_eq!(state_of("dep"), WorkflowNodeState::Skipped);
    assert_eq!(state_of("free"), WorkflowNodeState::Succeeded);
    assert_eq!(report.skipped, 1, "依赖失败传播必须计入 skipped");
}

// ───────────────────────── proptest：随机 DAG 形状 ─────────────────────────

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// 随机 DAG 形状（节点数 1..8、依赖恒满足 `dep < node` ⇒ 无环）下，报告的
    /// 自洽不变量必须恒成立。
    #[test]
    fn random_dag_shapes_keep_report_counts_consistent(
        node_count in 1usize..=8,
        edges in prop::collection::vec((0usize..8, 0usize..8), 0..10),
        fail_flags in prop::collection::vec(any::<bool>(), 8),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let outcome: Result<(), TestCaseError> = runtime.block_on(async move {
            let mut nodes = Vec::new();
            let mut scripts: Vec<(String, Vec<Behavior>)> = Vec::new();
            for index in 0..node_count {
                let name = format!("n{index:02}");
                // 依赖只允许指向更小的序号 ⇒ 结构性无环；去重以免重复边把入度算两次
                let deps: std::collections::BTreeSet<String> = edges
                    .iter()
                    .filter(|(from, to)| *to == index && *from < index)
                    .map(|(from, _)| format!("n{from:02}"))
                    .collect();
                let dep_refs: Vec<&str> = deps.iter().map(String::as_str).collect();
                nodes.push(spec_node(&name, dep_refs, ResourceClass::DbRead));
                if fail_flags.get(index).copied().unwrap_or(false) {
                    scripts.push((
                        name,
                        vec![Behavior::Fail(WorkflowError::Permanent("boom".into()))],
                    ));
                }
            }
            let behaviors: Vec<(&str, Vec<Behavior>)> = scripts
                .iter()
                .map(|(name, script)| (name.as_str(), script.clone()))
                .collect();

            let port = port();
            let run_id = port
                .submit(submission("proptest-dag", nodes, behaviors))
                .await
                .expect("submit 受理");
            wait_terminal(&port, run_id.clone()).await;

            let report = port.run_report(run_id).await.expect("报告必须可读");
            prop_assert_eq!(
                report.total as usize,
                report.nodes.len(),
                "total 必须等于 nodes.len()"
            );
            prop_assert_eq!(
                report.succeeded + report.failed + report.skipped + report.cancelled,
                report.total,
                "四类终态计数之和必须等于 total"
            );
            for node in &report.nodes {
                prop_assert!(
                    matches!(
                        node.state,
                        WorkflowNodeState::Succeeded
                            | WorkflowNodeState::Failed
                            | WorkflowNodeState::Skipped
                            | WorkflowNodeState::Cancelled
                    ),
                    "终局报告不得出现非终态: {:?}",
                    node.state
                );
            }
            Ok(())
        });
        outcome.expect("proptest 运行体");
    }
}
