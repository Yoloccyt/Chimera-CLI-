//! repo-wiki 工作流排队等待可观测契约测试 —— W-V7 P5 SubTask 5.2
//!
//! # 锁什么
//! 1. **等待时长被记账**：节点成功 ⇒ `node_wait_metrics` 可读出
//!    `permit_wait_ms` / `limiter_wait_ms` / `total_wait_ms`；
//! 2. **默认配置下 limiter 段恒 0**（`io_start_interval = ZERO` = 只限并发）；
//! 3. **门禁饱和可测**：单并发资源门下，后进入 handler 的节点 `total_wait_ms > 0`；
//! 4. **直方图按 `resource` 分桶且样本数正确**（`wiki_workflow_permit_wait_ms_count`）；
//! 5. **未知 run / node ⇒ `InvalidInput`**（观测出口不静默返回 0）。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowPort, WorkflowRunId,
    WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use prometheus_client::encoding::text::encode_registry;
use prometheus_client::registry::Registry;
use repo_wiki::workflow::telemetry::WorkflowTelemetry;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use tokio::sync::Semaphore;

struct RecordingTask {
    kind: WorkflowKind,
    started: Arc<Mutex<Vec<String>>>,
    gate: Arc<Semaphore>,
}

impl WorkflowTask for RecordingTask {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        _context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        let key = String::from_utf8_lossy(input).to_string();
        let started = Arc::clone(&self.started);
        let gate = Arc::clone(&self.gate);
        Box::pin(async move {
            started.lock().expect("started 记录").push(key.clone());
            if gate.acquire().await.is_err() {
                return Err(WorkflowError::Transient("gate closed".into()));
            }
            Ok(WorkflowOutput {
                output_digest: format!("digest-{key}"),
                artifacts: Vec::new(),
                metrics: Vec::new(),
            })
        })
    }
}

fn node(id: &str, resource: ResourceClass) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: Vec::new(),
        priority: TaskPriority::Medium,
        resource,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration: Duration::from_secs(30),
        },
        retry: RetryPolicy {
            max_attempts: 1,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(4),
        },
        input_digest: format!("digest-{id}"),
    }
}

fn submission(
    nodes: Vec<NodeSpec>,
    started: &Arc<Mutex<Vec<String>>>,
    gate: &Arc<Semaphore>,
) -> WorkflowSubmission {
    let inputs: HashMap<NodeId, Vec<u8>> = nodes
        .iter()
        .map(|spec| (spec.id.clone(), spec.id.as_str().as_bytes().to_vec()))
        .collect();
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(
        WorkflowKind::WikiSearch,
        Arc::new(RecordingTask {
            kind: WorkflowKind::WikiSearch,
            started: Arc::clone(started),
            gate: Arc::clone(gate),
        }),
    );
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("queue-wait-dag"),
            nodes,
        },
        inputs,
        handlers,
    }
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

/// 从文本编码里读 `<metric>_count{...resource="<label>"...} <n>` 的样本数。
fn histogram_count(encoded: &str, metric: &str, resource: &str) -> Option<u64> {
    let prefix = format!("{metric}_count{{");
    encoded.lines().find_map(|line| {
        let rest = line.strip_prefix(prefix.as_str())?;
        if !rest.contains(&format!("resource=\"{resource}\"")) {
            return None;
        }
        rest.rsplit(' ').next()?.parse::<u64>().ok()
    })
}

#[tokio::test]
async fn node_wait_metrics_are_recorded_and_unknown_ids_are_rejected() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Semaphore::new(64));
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());

    let run_id = port
        .submit(submission(
            vec![node("a", ResourceClass::DbRead)],
            &started,
            &gate,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );

    let metrics = port
        .node_wait_metrics(run_id.clone(), NodeId::new("a"))
        .await
        .expect("等待指标必须可读");
    assert_eq!(
        metrics.limiter_wait_ms, 0,
        "默认 io_start_interval = ZERO ⇒ limiter 段必须恒为 0"
    );
    assert_eq!(
        metrics.total_wait_ms,
        metrics.permit_wait_ms + metrics.limiter_wait_ms,
        "total 必须是 permit 段与 limiter 段之和"
    );

    let unknown_run = port
        .node_wait_metrics(WorkflowRunId::new("no-such-run"), NodeId::new("a"))
        .await
        .expect_err("未知 run 必须报错");
    assert!(
        matches!(unknown_run, WorkflowError::InvalidInput(_)),
        "{unknown_run}"
    );

    let unknown_node = port
        .node_wait_metrics(run_id, NodeId::new("ghost"))
        .await
        .expect_err("未知 node 必须报错");
    assert!(
        matches!(unknown_node, WorkflowError::InvalidInput(_)),
        "{unknown_node}"
    );
}

#[tokio::test]
async fn saturated_gate_makes_the_later_node_wait() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Semaphore::new(0));
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        db_read_concurrency: 1,
        ..WorkflowPortConfig::default()
    });

    let run_id = port
        .submit(submission(
            vec![
                node("a", ResourceClass::DbRead),
                node("b", ResourceClass::DbRead),
            ],
            &started,
            &gate,
        ))
        .await
        .expect("submit 受理");

    // 等唯一能拿到 db_read permit 的节点进入 handler（另一个必然卡在资源门）
    for _ in 0..2_000 {
        if !started.lock().expect("started 记录").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(
        !started.lock().expect("started 记录").is_empty(),
        "至少一个节点应已进入 handler"
    );
    // 让等待方在资源门上真实排队一段可测时长
    tokio::time::sleep(Duration::from_millis(30)).await;
    gate.add_permits(8);

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );

    let order = started.lock().expect("started 记录").clone();
    assert_eq!(order.len(), 2, "两个节点都必须执行");
    let waiter = order[1].clone();

    let metrics = port
        .node_wait_metrics(run_id, NodeId::new(&waiter))
        .await
        .expect("等待指标必须可读");
    assert!(
        metrics.permit_wait_ms > 0,
        "门禁饱和下后进入 handler 的节点 {waiter} 必须有 permit 等待: {metrics:?}"
    );
    assert!(
        metrics.total_wait_ms > 0,
        "门禁饱和下后进入 handler 的节点 {waiter} 总等待必须 > 0: {metrics:?}"
    );
}

#[tokio::test]
async fn permit_wait_histogram_is_bucketed_by_resource_class() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Semaphore::new(64));
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());

    let run_id = port
        .submit(submission(
            vec![
                node("r", ResourceClass::DbRead),
                node("w", ResourceClass::Io),
            ],
            &started,
            &gate,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id).await,
        WorkflowRunState::Succeeded
    );

    let mut registry = Registry::default();
    port.telemetry().register(&mut registry);
    let mut buffer = String::new();
    encode_registry(&mut buffer, &registry).expect("encode registry");

    assert_eq!(
        histogram_count(&buffer, "wiki_workflow_permit_wait_ms", "db_read"),
        Some(1),
        "db_read 桶样本数必须为 1；实际编码:\n{buffer}"
    );
    assert_eq!(
        histogram_count(&buffer, "wiki_workflow_permit_wait_ms", "io"),
        Some(1),
        "io 桶样本数必须为 1；实际编码:\n{buffer}"
    );
    assert_eq!(
        histogram_count(&buffer, "wiki_workflow_permit_wait_ms", "cpu"),
        None,
        "未出现的 resource 不得有桶"
    );
}

#[test]
fn record_permit_wait_accumulates_samples_per_resource_label() {
    let telemetry = WorkflowTelemetry::new();
    telemetry.record_permit_wait("db_read", 3);
    telemetry.record_permit_wait("db_read", 7);
    telemetry.record_permit_wait("io", 1);

    let mut registry = Registry::default();
    telemetry.register(&mut registry);
    let mut buffer = String::new();
    encode_registry(&mut buffer, &registry).expect("encode registry");

    assert_eq!(
        histogram_count(&buffer, "wiki_workflow_permit_wait_ms", "db_read"),
        Some(2),
        "同 resource 必须累加到同一桶；实际编码:\n{buffer}"
    );
    assert_eq!(
        histogram_count(&buffer, "wiki_workflow_permit_wait_ms", "io"),
        Some(1),
        "不同 resource 必须分桶；实际编码:\n{buffer}"
    );
}
