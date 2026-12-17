//! repo-wiki 工作流提交幂等键契约测试 —— W-V7 P5 SubTask 5.1
//!
//! # 锁什么
//! 1. **默认关**：`WorkflowPortConfig::default()` 下两次完全相同的提交必须得到
//!    **两个不同 `run_id`**，`runs_submitted` = 2、`idempotent_hits` = 0
//!    （默认配置与现状逐字等价，零额外开销）；
//! 2. **开启后去重**：两次完全相同的提交返回**同一 `run_id`**，
//!    `runs_submitted` = 1、`idempotent_hits` = 1（命中不递增提交计数、
//!    不写运行头审计、不新建句柄）；
//! 3. **内容敏感**：改输入正文 / 改 `input_digest` / 改节点集合 ⇒ 不同 `run_id`；
//! 4. **命中已完成运行**：返回既有 `run_id`，终态不变、**不重跑**；
//! 5. **命中后 cancel / snapshot 正常**（不得 `InvalidInput`——去重索引必须与
//!    注册表同生共死）；
//! 6. **驱逐同步摘键**：registry 满载驱逐后，被驱逐 run 的幂等键不再命中；
//! 7. **键确定性**（proptest）：同提交同键、异内容异键。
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
use proptest::prelude::*;
use repo_wiki::workflow::registry::IdempotencyKey;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use tokio::sync::Semaphore;

/// 记录 handler 启动顺序的执行体；可选门禁挂起（模拟未完成运行）。
struct CountingTask {
    kind: WorkflowKind,
    started: Arc<Mutex<Vec<String>>>,
    gate: Arc<Semaphore>,
}

impl WorkflowTask for CountingTask {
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

fn node(id: &str, kind: WorkflowKind, resource: ResourceClass) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind,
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
    inputs: Vec<(&str, Vec<u8>)>,
    started: &Arc<Mutex<Vec<String>>>,
    gate: &Arc<Semaphore>,
) -> WorkflowSubmission {
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    for kind in [WorkflowKind::WikiSearch, WorkflowKind::WikiIngest] {
        handlers.insert(
            kind,
            Arc::new(CountingTask {
                kind,
                started: Arc::clone(started),
                gate: Arc::clone(gate),
            }),
        );
    }
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("idempotency-dag"),
            nodes,
        },
        inputs: inputs
            .into_iter()
            .map(|(id, bytes)| (NodeId::new(id), bytes))
            .collect(),
        handlers,
    }
}

/// 单节点提交（内容固定 ⇒ 两次调用产生「完全相同」的提交）。
fn one_node_submission(
    started: &Arc<Mutex<Vec<String>>>,
    gate: &Arc<Semaphore>,
) -> WorkflowSubmission {
    submission(
        vec![node("a", WorkflowKind::WikiSearch, ResourceClass::DbRead)],
        vec![("a", b"a".to_vec())],
        started,
        gate,
    )
}

fn open_gate() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(64))
}

fn closed_gate() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(0))
}

fn port_with(idempotency_enabled: bool) -> WikiWorkflowPort {
    WikiWorkflowPort::in_memory(WorkflowPortConfig {
        idempotency_enabled,
        ..WorkflowPortConfig::default()
    })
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
async fn default_config_does_not_deduplicate_identical_submissions() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = open_gate();
    let port = port_with(false);

    let first = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("首提交受理");
    let second = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("次提交受理");

    assert_ne!(
        first, second,
        "默认配置必须与现状逐字等价：相同提交得到两个不同 run_id"
    );
    assert_eq!(
        port.telemetry().runs_submitted.get(),
        2,
        "默认配置下两次提交都必须递增 runs_submitted"
    );
    assert_eq!(
        port.telemetry().idempotent_hits.get(),
        0,
        "默认配置下不得产生任何幂等命中"
    );

    assert_eq!(
        wait_terminal(&port, first).await,
        WorkflowRunState::Succeeded
    );
    assert_eq!(
        wait_terminal(&port, second).await,
        WorkflowRunState::Succeeded
    );
}

#[tokio::test]
async fn enabled_config_returns_the_existing_run_id_for_identical_submissions() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = open_gate();
    let port = port_with(true);

    let first = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("首提交受理");
    let second = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("次提交受理");

    assert_eq!(first, second, "开启后相同提交必须命中既有 run_id");
    assert_eq!(
        port.telemetry().runs_submitted.get(),
        1,
        "命中不得递增 runs_submitted"
    );
    assert_eq!(
        port.telemetry().idempotent_hits.get(),
        1,
        "命中必须递增 idempotent_hits"
    );

    assert_eq!(
        wait_terminal(&port, first).await,
        WorkflowRunState::Succeeded
    );
    assert_eq!(
        started.lock().expect("started 记录").len(),
        1,
        "命中不得重跑 handler"
    );
}

#[tokio::test]
async fn different_content_yields_distinct_run_ids() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = open_gate();
    let port = port_with(true);

    let base = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("基线提交受理");

    // ① 输入正文不同（input_digest 逐字不变 —— 只信 digest 会漏判）
    let body_changed = port
        .submit(submission(
            vec![node("a", WorkflowKind::WikiSearch, ResourceClass::DbRead)],
            vec![("a", b"a-modified".to_vec())],
            &started,
            &gate,
        ))
        .await
        .expect("改正文提交受理");
    assert_ne!(base, body_changed, "输入正文变化必须产生新 run_id");

    // ② input_digest 不同（正文不变）
    let mut digest_node = node("a", WorkflowKind::WikiSearch, ResourceClass::DbRead);
    digest_node.input_digest = "digest-other".to_string();
    let digest_changed = port
        .submit(submission(
            vec![digest_node],
            vec![("a", b"a".to_vec())],
            &started,
            &gate,
        ))
        .await
        .expect("改 digest 提交受理");
    assert_ne!(base, digest_changed, "input_digest 变化必须产生新 run_id");
    assert_ne!(
        body_changed, digest_changed,
        "两种变化彼此也必须产生不同 run_id"
    );

    // ③ 节点集合不同
    let node_set_changed = port
        .submit(submission(
            vec![
                node("a", WorkflowKind::WikiSearch, ResourceClass::DbRead),
                node("b", WorkflowKind::WikiIngest, ResourceClass::DbWrite),
            ],
            vec![("a", b"a".to_vec()), ("b", b"b".to_vec())],
            &started,
            &gate,
        ))
        .await
        .expect("改节点集合提交受理");
    assert_ne!(base, node_set_changed, "节点集合变化必须产生新 run_id");

    assert_eq!(
        port.telemetry().idempotent_hits.get(),
        0,
        "内容不同的提交不得命中幂等键"
    );
}

#[tokio::test]
async fn hitting_a_finished_run_keeps_terminal_state_and_does_not_rerun() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = open_gate();
    let port = port_with(true);

    let first = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("首提交受理");
    assert_eq!(
        wait_terminal(&port, first.clone()).await,
        WorkflowRunState::Succeeded
    );
    let before = port.snapshot(first.clone()).await.expect("终态快照");

    let second = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("命中已完成运行必须受理");
    assert_eq!(first, second, "命中已完成运行必须返回既有 run_id");

    let after = port.snapshot(second).await.expect("命中后快照可读");
    assert_eq!(after.state, WorkflowRunState::Succeeded, "终态不得反转");
    assert_eq!(after.finished_at, before.finished_at, "终局时刻不得改写");
    assert_eq!(
        started.lock().expect("started 记录").len(),
        1,
        "命中已完成运行不得重跑 handler"
    );
    assert_eq!(port.telemetry().idempotent_hits.get(), 1);
}

#[tokio::test]
async fn hitting_an_inflight_run_keeps_cancel_and_snapshot_usable() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = closed_gate();
    let port = port_with(true);

    let first = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("首提交受理");
    let second = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("命中在飞运行必须受理");
    assert_eq!(first, second);

    // 去重索引不得指向 registry 之外的 run ⇒ snapshot / cancel 不得 InvalidInput
    port.snapshot(second.clone())
        .await
        .expect("命中后 snapshot 必须可读");
    port.cancel(second.clone())
        .await
        .expect("命中后 cancel 必须受理");

    gate.add_permits(8);
    assert_eq!(
        wait_terminal(&port, second).await,
        WorkflowRunState::Cancelled
    );
}

#[tokio::test]
async fn evicted_run_no_longer_hits_its_idempotency_key() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = open_gate();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_runs: 1,
        idempotency_enabled: true,
        ..WorkflowPortConfig::default()
    });

    let first = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("首提交受理");
    assert_eq!(
        wait_terminal(&port, first.clone()).await,
        WorkflowRunState::Succeeded
    );

    // 注册表满载（max_runs = 1）⇒ 提交另一内容必须驱逐已完成的 first
    let other = port
        .submit(submission(
            vec![node("b", WorkflowKind::WikiIngest, ResourceClass::DbWrite)],
            vec![("b", b"b".to_vec())],
            &started,
            &gate,
        ))
        .await
        .expect("驱逐后提交必须受理");
    assert_ne!(first, other);
    assert_eq!(
        wait_terminal(&port, other.clone()).await,
        WorkflowRunState::Succeeded
    );

    // first 已被驱逐 ⇒ 其幂等键必须同步摘除，否则会命中一个不在 registry 的 run
    let resubmitted = port
        .submit(one_node_submission(&started, &gate))
        .await
        .expect("重新提交必须受理");
    assert_ne!(
        resubmitted, first,
        "被驱逐运行的幂等键必须已摘除（不得返回已不在 registry 的 run_id）"
    );
    port.snapshot(resubmitted.clone())
        .await
        .expect("新 run 的 snapshot 必须可读");
    assert_eq!(
        wait_terminal(&port, resubmitted).await,
        WorkflowRunState::Succeeded
    );
}

/// 由参数构造一个确定性的提交（proptest 夹具）。
fn parametrized_submission(
    node_count: usize,
    bodies: &[Vec<u8>],
    dag_id: &str,
) -> WorkflowSubmission {
    let started = Arc::new(Mutex::new(Vec::new()));
    let gate = open_gate();
    let nodes: Vec<NodeSpec> = (0..node_count)
        .map(|index| {
            node(
                &format!("n{index}"),
                WorkflowKind::WikiSearch,
                ResourceClass::DbRead,
            )
        })
        .collect();
    let inputs: Vec<(String, Vec<u8>)> = (0..node_count)
        .map(|index| {
            (
                format!("n{index}"),
                bodies.get(index).cloned().unwrap_or_default(),
            )
        })
        .collect();
    let mut built = submission(
        nodes,
        inputs
            .iter()
            .map(|(id, bytes)| (id.as_str(), bytes.clone()))
            .collect(),
        &started,
        &gate,
    );
    built.spec.id = DagId::new(dag_id);
    built
}

proptest! {
    /// 幂等键必须**只**由规范化后的提交内容决定：
    /// 同一提交两次求键相等（确定性），输入正文变化则键必变（内容敏感）。
    #[test]
    fn idempotency_key_is_deterministic_and_content_sensitive(
        node_count in 1usize..4usize,
        bodies in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..8), 4),
        dag_id in "[a-z]{1,8}",
    ) {
        let base = parametrized_submission(node_count, &bodies, &dag_id);
        let twin = parametrized_submission(node_count, &bodies, &dag_id);
        prop_assert_eq!(
            IdempotencyKey::from_submission(&base),
            IdempotencyKey::from_submission(&twin),
            "同一提交两次求键必须相等"
        );

        let mut mutated_bodies = bodies.clone();
        mutated_bodies[0].push(0xA5);
        let mutated = parametrized_submission(node_count, &mutated_bodies, &dag_id);
        prop_assert_ne!(
            IdempotencyKey::from_submission(&base),
            IdempotencyKey::from_submission(&mutated),
            "输入正文变化必须改变幂等键"
        );
    }
}
