//! repo-wiki 工作流取消契约测试 —— x-23 Task 9 Step 5/7
//!
//! # 锁什么
//! 1. **取消收敛**:cancel → run=Cancelled;在飞 future 由内核 drop,释放门禁后
//!    不得再有任何完成事件(**不遗留 async 子任务**);
//! 2. **幂等**:重复 cancel 返回 Ok;已完成运行 cancel 不反转终态;
//! 3. **错误面**:未知 run_id 的 cancel/snapshot 返回 `InvalidInput`;
//! 4. **快照观测**:取消运行的节点终态 = Cancelled(已派发)或保持 Pending(未派发),
//!    run_state 恒为 Cancelled。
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
use tokio::sync::Semaphore;

#[derive(Clone, Default)]
struct Trace {
    events: Arc<Mutex<Vec<(String, String)>>>,
}

impl Trace {
    fn record(&self, kind: &str, node: &str) {
        self.events
            .lock()
            .expect("trace")
            .push((kind.to_string(), node.to_string()));
    }

    fn seen(&self, kind: &str, node: &str) -> bool {
        self.events
            .lock()
            .expect("trace")
            .iter()
            .any(|(event, name)| event == kind && name == node)
    }
}

struct GateTask {
    gate: Arc<Semaphore>,
    trace: Trace,
}

impl WorkflowTask for GateTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        _context: &'a WorkflowContext,
    ) -> nexus_contracts::workflow_contract::BoxFuture<'a, Result<WorkflowOutput, WorkflowError>>
    {
        let key = String::from_utf8_lossy(input).to_string();
        let gate = Arc::clone(&self.gate);
        let trace = self.trace.clone();
        Box::pin(async move {
            trace.record("start", &key);
            // 取消即内核 drop 本 future,获取等待随之中断
            if gate.acquire().await.is_err() {
                return Err(WorkflowError::Transient("gate closed".into()));
            }
            trace.record("finish", &key);
            Ok(WorkflowOutput {
                output_digest: format!("digest-{key}"),
                artifacts: Vec::new(),
                metrics: Vec::new(),
            })
        })
    }
}

fn node(id: &str, deps: Vec<&str>) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: deps.iter().map(|dep| NodeId::new(*dep)).collect(),
        priority: TaskPriority::Medium,
        resource: ResourceClass::Io,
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

fn gated_submission(
    gate: Arc<Semaphore>,
    trace: Trace,
    nodes: Vec<NodeSpec>,
) -> WorkflowSubmission {
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(WorkflowKind::WikiSearch, Arc::new(GateTask { gate, trace }));
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("cancel-dag"),
            nodes,
        },
        inputs: [
            ("g1", &b"g1"[..]),
            ("g2", &b"g2"[..]),
            ("child", &b"child"[..]),
        ]
        .into_iter()
        .map(|(node, bytes)| (NodeId::new(node), bytes.to_vec()))
        .collect(),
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

#[tokio::test]
async fn cancel_aborts_run_and_leaves_no_inflight() {
    let gate = Arc::new(Semaphore::new(0));
    let trace = Trace::default();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_parallel: 8,
        ..WorkflowPortConfig::default()
    });
    // g1/g2 门禁挂起;child 依赖 g1(永不应派发)
    let run_id = port
        .submit(gated_submission(
            Arc::clone(&gate),
            trace.clone(),
            vec![
                node("g1", vec![]),
                node("g2", vec![]),
                node("child", vec!["g1"]),
            ],
        ))
        .await
        .expect("submit 受理");

    // 等两个门禁节点都挂起
    for _ in 0..1_000 {
        if trace.seen("start", "g1") && trace.seen("start", "g2") {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(trace.seen("start", "g1") && trace.seen("start", "g2"));

    port.cancel(run_id.clone()).await.expect("cancel 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled
    );

    let snapshot = port.snapshot(run_id).await.expect("snapshot");
    assert_eq!(snapshot.state, WorkflowRunState::Cancelled);
    let state_of = |name: &str| {
        snapshot
            .nodes
            .iter()
            .find(|node| node.node_id.as_str() == name)
            .map(|node| node.state)
            .expect("节点在快照中")
    };
    assert_eq!(state_of("g1"), WorkflowNodeState::Cancelled);
    assert_eq!(state_of("g2"), WorkflowNodeState::Cancelled);
    assert_eq!(
        state_of("child"),
        WorkflowNodeState::Cancelled,
        "未派发节点在取消运行中不得保持 Pending"
    );

    // 无泄漏铁证:释放门禁后,被取消的在飞 future 不得再完成
    gate.add_permits(8);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !trace.seen("finish", "g1"),
        "取消后 g1 完成 = 在飞 future 泄漏"
    );
    assert!(
        !trace.seen("finish", "g2"),
        "取消后 g2 完成 = 在飞 future 泄漏"
    );
}

#[tokio::test]
async fn cancel_is_idempotent_and_terminal_is_stable() {
    let gate = Arc::new(Semaphore::new(1));
    let trace = Trace::default();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
    let run_id = port
        .submit(gated_submission(
            Arc::clone(&gate),
            trace.clone(),
            vec![node("g1", vec![])],
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );

    // 已完成运行:cancel 幂等 Ok,终态不反转
    port.cancel(run_id.clone())
        .await
        .expect("完成运行 cancel 幂等");
    let snapshot = port.snapshot(run_id).await.expect("snapshot");
    assert_eq!(
        snapshot.state,
        WorkflowRunState::Succeeded,
        "cancel 不得反转终态"
    );

    // 未知 run_id:cancel/snapshot 均 InvalidInput
    let ghost = WorkflowRunId::new("no-such-run");
    let err = port
        .cancel(ghost.clone())
        .await
        .expect_err("未知运行必须报错");
    assert!(matches!(err, WorkflowError::InvalidInput(_)), "{err}");
    let err = port.snapshot(ghost).await.expect_err("未知运行必须报错");
    assert!(matches!(err, WorkflowError::InvalidInput(_)), "{err}");
}

#[tokio::test]
async fn double_cancel_both_succeed() {
    let gate = Arc::new(Semaphore::new(0));
    let trace = Trace::default();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
    let run_id = port
        .submit(gated_submission(
            Arc::clone(&gate),
            trace.clone(),
            vec![node("g1", vec![])],
        ))
        .await
        .expect("submit 受理");
    port.cancel(run_id.clone()).await.expect("第一次 cancel");
    port.cancel(run_id.clone())
        .await
        .expect("第二次 cancel 幂等");
    assert_eq!(
        wait_terminal(&port, run_id).await,
        WorkflowRunState::Cancelled
    );
    gate.add_permits(1);
}
