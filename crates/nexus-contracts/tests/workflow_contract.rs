//! 工作流 DAG 契约测试 — x-23 Task 8（L0 工作流契约与 IoBound 路由）
//!
//! # 锁什么
//! 1. **serde 往返**（ADR-004 口径：JSON + MessagePack 双通道）——全部线型载荷
//!    （ID newtype / 枚举 / 规格 / 快照 / 错误）可编解码且逐字段等价;
//!    `WorkflowContext` 为刻意的 serde 边界（Instant/AtomicBool 无线型,计划 §3.2
//!    Serialize 边界裁决）,本文件以构造/取消旗标语义测试代替;
//! 2. **纯类型性质**——ID 透明 newtype 语义、枚举 snake_case 线名、
//!    `WorkflowTask` 双入口默认拒绝语义、`WorkflowSubmission` 双键控形状;
//! 3. **对象安全**——`WorkflowPort` / `WorkflowTask` 的 `Arc<dyn …>` 可用性
//!    编译断言 + 经 dyn 虚表真实调用（stub 实现）;
//! 4. **错误分类**——`WorkflowError` 六变体的 thiserror 消息面与重试分类语义。
//!
//! 图结构校验（环/悬空边/重复 ID）与调度内核不在本契约——x-23 Task 9
//! （共享 DAG 内核）的论域,本文件不越界预锁。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowNodeSnapshot, WorkflowNodeState,
    WorkflowOutput, WorkflowPort, WorkflowRunId, WorkflowRunState, WorkflowSnapshot,
    WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;

/// 构造一个覆盖全字段的样例 DAG（线性依赖 a→b→c,混合资源类别）
fn sample_dag() -> DagSpec {
    let budget = ResourceBudget {
        max_items: 1_000,
        max_bytes: 64 * 1024,
        max_duration: Duration::from_secs(30),
    };
    let retry = RetryPolicy {
        max_attempts: 3,
        initial_backoff: Duration::from_millis(100),
        max_backoff: Duration::from_secs(2),
    };
    let node =
        |id: &str, kind: WorkflowKind, deps: Vec<NodeId>, resource: ResourceClass| NodeSpec {
            id: NodeId::new(id),
            kind,
            dependencies: deps,
            priority: TaskPriority::High,
            resource,
            budget: budget.clone(),
            retry: retry.clone(),
            input_digest: format!("digest-{id}"),
        };
    DagSpec {
        id: DagId::new("dag-x"),
        nodes: vec![
            node("a", WorkflowKind::WikiIngest, vec![], ResourceClass::Io),
            node(
                "b",
                WorkflowKind::WikiIndexRebuild,
                vec![NodeId::new("a")],
                ResourceClass::DbWrite,
            ),
            node(
                "c",
                WorkflowKind::FitnessEvaluate,
                vec![NodeId::new("b")],
                ResourceClass::Cpu,
            ),
        ],
    }
}

fn sample_snapshot() -> WorkflowSnapshot {
    WorkflowSnapshot {
        run_id: WorkflowRunId::new("run-1"),
        state: WorkflowRunState::Failed,
        nodes: vec![
            WorkflowNodeSnapshot {
                node_id: NodeId::new("a"),
                state: WorkflowNodeState::Succeeded,
                attempts: 1,
                error: None,
            },
            WorkflowNodeSnapshot {
                node_id: NodeId::new("b"),
                state: WorkflowNodeState::RetryWait,
                attempts: 2,
                error: Some("transient: lock busy".to_string()),
            },
        ],
        started_at: Some("2026-12-02T00:00:00Z".to_string()),
        finished_at: None,
    }
}

/// JSON + MessagePack 双通道往返（ADR-004 消息协议口径）
fn assert_roundtrip<T>(value: &T)
where
    T: serde::Serialize + for<'de> serde::Deserialize<'de> + PartialEq + std::fmt::Debug,
{
    let json = serde_json::to_vec(value).expect("JSON 编码");
    let back: T = serde_json::from_slice(&json).expect("JSON 解码");
    assert_eq!(&back, value, "JSON 往返必须逐字段等价");
    let msgpack = rmp_serde::to_vec(value).expect("MessagePack 编码");
    let back: T = rmp_serde::from_slice(&msgpack).expect("MessagePack 解码");
    assert_eq!(&back, value, "MessagePack 往返必须逐字段等价");
}

#[test]
fn id_newtype_transparent_and_owned_semantics() {
    // 透明 newtype:serde 线上值即裸字符串（#[serde(transparent)]）
    let dag = DagId::new("d1");
    assert_eq!(serde_json::to_string(&dag).expect("编码"), "\"d1\"");
    let node = NodeId::new("n1");
    assert_eq!(serde_json::to_string(&node).expect("编码"), "\"n1\"");
    let run = WorkflowRunId::new("r1");
    assert_eq!(serde_json::to_string(&run).expect("编码"), "\"r1\"");

    // 值语义:相等按内容,Hash 可用于 registry / HashMap 键
    assert_eq!(DagId::new("d1"), dag);
    assert_ne!(DagId::new("d1"), DagId::new("d2"));
    let mut set = std::collections::HashSet::new();
    set.insert(run.clone());
    assert!(set.contains(&WorkflowRunId::new("r1")));

    // Display 与 as_str 一致（错误消息/日志面）
    assert_eq!(format!("{dag}"), "d1");
    assert_eq!(node.as_str(), "n1");
    assert_eq!(run.as_str(), "r1");
}

#[test]
fn enums_serde_snake_case_wire_names() {
    // 枚举线名 = snake_case（与 tool_plan / knowledge 等 L0 契约同口径）
    let kinds: &[(WorkflowKind, &str)] = &[
        (WorkflowKind::WikiIngest, "\"wiki_ingest\""),
        (WorkflowKind::WikiIndexRebuild, "\"wiki_index_rebuild\""),
        (WorkflowKind::WikiSearch, "\"wiki_search\""),
        (WorkflowKind::SkillLoad, "\"skill_load\""),
        (WorkflowKind::SpecValidate, "\"spec_validate\""),
        (WorkflowKind::CiEvaluate, "\"ci_evaluate\""),
        (WorkflowKind::FitnessEvaluate, "\"fitness_evaluate\""),
    ];
    for (kind, want) in kinds {
        assert_eq!(
            serde_json::to_string(kind).expect("编码"),
            *want,
            "WorkflowKind 线名漂移"
        );
    }
    // ResourceClass 五类（计划 §3.2 权威形状）
    for (rc, want) in [
        (ResourceClass::DbRead, "\"db_read\""),
        (ResourceClass::DbWrite, "\"db_write\""),
        (ResourceClass::Cpu, "\"cpu\""),
        (ResourceClass::Io, "\"io\""),
        (ResourceClass::Subprocess, "\"subprocess\""),
    ] {
        assert_eq!(serde_json::to_string(&rc).expect("编码"), want);
    }
    // 运行状态机六态（Partial 为部分成功终态,Interrupted 为重启遗留标记）
    for (state, want) in [
        (WorkflowRunState::Running, "\"running\""),
        (WorkflowRunState::Succeeded, "\"succeeded\""),
        (WorkflowRunState::Partial, "\"partial\""),
        (WorkflowRunState::Failed, "\"failed\""),
        (WorkflowRunState::Cancelled, "\"cancelled\""),
        (WorkflowRunState::Interrupted, "\"interrupted\""),
    ] {
        assert_eq!(serde_json::to_string(&state).expect("编码"), want);
    }
    // 节点状态机八态（Ready/RetryWait 为调度中间态）
    for (state, want) in [
        (WorkflowNodeState::Pending, "\"pending\""),
        (WorkflowNodeState::Ready, "\"ready\""),
        (WorkflowNodeState::Running, "\"running\""),
        (WorkflowNodeState::RetryWait, "\"retry_wait\""),
        (WorkflowNodeState::Succeeded, "\"succeeded\""),
        (WorkflowNodeState::Failed, "\"failed\""),
        (WorkflowNodeState::Skipped, "\"skipped\""),
        (WorkflowNodeState::Cancelled, "\"cancelled\""),
    ] {
        assert_eq!(serde_json::to_string(&state).expect("编码"), want);
    }
}

#[test]
fn dag_spec_full_serde_roundtrip() {
    assert_roundtrip(&sample_dag());
}

#[test]
fn snapshot_output_and_error_roundtrip() {
    assert_roundtrip(&sample_snapshot());
    let out = WorkflowOutput {
        output_digest: "sha256:abc".to_string(),
        artifacts: vec!["ref://wiki/1".to_string(), "ref://wiki/2".to_string()],
        metrics: vec![("ingested".to_string(), 42.0)],
    };
    assert_roundtrip(&out);
    // 错误全变体（重试分类:Transient 可退避重试,Permanent 立即终态,DependencyFailed 传播）
    for err in [
        WorkflowError::InvalidInput("bad node".to_string()),
        WorkflowError::Cancelled,
        WorkflowError::DeadlineExceeded,
        WorkflowError::Transient("lock busy".to_string()),
        WorkflowError::Permanent("validation refused".to_string()),
        WorkflowError::DependencyFailed("a -> b".to_string()),
    ] {
        assert_roundtrip(&err);
    }
}

#[test]
fn context_is_serde_boundary_with_cancel_flag_semantics() {
    // WorkflowContext 为计划 §3.2 的 Serialize 边界:Instant/AtomicBool 不进 serde 面
    let cancelled = Arc::new(AtomicBool::new(false));
    let ctx = WorkflowContext {
        cancelled: Arc::clone(&cancelled),
        deadline: Instant::now() + Duration::from_secs(5),
        attempt: 2,
    };
    assert!(!ctx.cancelled.load(Ordering::Relaxed));
    // 内核置位 -> 任务观测（协作式取消旗标的共享语义）
    cancelled.store(true, Ordering::Relaxed);
    assert!(ctx.cancelled.load(Ordering::Relaxed), "取消旗标须共享可见");
    assert_eq!(ctx.attempt, 2);
    assert!(ctx.deadline > Instant::now(), "deadline 为未来时刻");
    // Clone = 共享同一旗标与时刻（Arc 语义）
    let cloned = ctx.clone();
    assert!(cloned.cancelled.load(Ordering::Relaxed));
}

#[test]
fn error_display_and_retry_classification() {
    // thiserror 消息面（库层错误标准 §4.1）
    assert_eq!(
        format!("{}", WorkflowError::InvalidInput("x".to_string())),
        "invalid input: x"
    );
    assert_eq!(
        format!("{}", WorkflowError::Cancelled),
        "workflow cancelled"
    );
    assert_eq!(
        format!("{}", WorkflowError::DeadlineExceeded),
        "workflow deadline exceeded"
    );
    assert_eq!(
        format!("{}", WorkflowError::Transient("net".to_string())),
        "transient failure: net"
    );
    assert_eq!(
        format!("{}", WorkflowError::Permanent("bad".to_string())),
        "permanent failure: bad"
    );
    assert_eq!(
        format!("{}", WorkflowError::DependencyFailed("a".to_string())),
        "dependency failed: a"
    );
}

// ===== 对象安全:Arc<dyn …> 可用性编译断言 + 经 dyn 虚表真实调用 =====

/// 最小 stub 任务 — 只实现 kind(),双入口走默认拒绝语义
struct StubTask {
    kind: WorkflowKind,
}

impl WorkflowTask for StubTask {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }
}

/// 最小 stub 端口 — submit 恒受理,cancel/snapshot 恒错误
struct StubPort;

impl WorkflowPort for StubPort {
    fn submit<'a>(
        &'a self,
        _submission: WorkflowSubmission,
    ) -> BoxFuture<'a, Result<WorkflowRunId, WorkflowError>> {
        Box::pin(std::future::ready(Ok(WorkflowRunId::new("stub-run"))))
    }

    fn cancel<'a>(&'a self, _run_id: WorkflowRunId) -> BoxFuture<'a, Result<(), WorkflowError>> {
        Box::pin(std::future::ready(Err(WorkflowError::InvalidInput(
            "stub port cannot cancel".to_string(),
        ))))
    }

    fn snapshot<'a>(
        &'a self,
        _run_id: WorkflowRunId,
    ) -> BoxFuture<'a, Result<WorkflowSnapshot, WorkflowError>> {
        Box::pin(std::future::ready(Err(WorkflowError::InvalidInput(
            "stub port has no registry".to_string(),
        ))))
    }
}

/// 经 noop waker 单线程 poll 一个立即就绪的 boxed future（测试零 Tokio）
fn poll_ready<F: std::future::Future>(mut fut: std::pin::Pin<Box<F>>) -> F::Output {
    use std::task::{Context as TaskContext, Poll, Waker};
    let waker = Waker::noop();
    let mut task_ctx = TaskContext::from_waker(waker);
    match fut.as_mut().poll(&mut task_ctx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("stub future 必须立即 ready"),
    }
}

#[test]
fn workflow_task_dual_entry_default_rejection_is_object_safe() {
    // 编译断言:dyn 可用（任一误变非对象安全即编译错）
    fn task_is_dyn<T: WorkflowTask + ?Sized>() {}
    task_is_dyn::<dyn WorkflowTask>();

    let task: Arc<dyn WorkflowTask> = Arc::new(StubTask {
        kind: WorkflowKind::WikiIngest,
    });
    assert_eq!(task.kind(), WorkflowKind::WikiIngest);

    let ctx = WorkflowContext {
        cancelled: Arc::new(AtomicBool::new(false)),
        deadline: Instant::now() + Duration::from_secs(5),
        attempt: 1,
    };
    // 默认拒绝语义（计划 §3.2 权威）:未实现的入口返回 Permanent,而非 panic/静默成功
    let cpu_err = task
        .run_cpu(b"input", &ctx)
        .expect_err("未实现 run_cpu 必须默认拒绝");
    assert!(
        matches!(cpu_err, WorkflowError::Permanent(_)),
        "默认拒绝必须是 Permanent 分类: {cpu_err}"
    );
    assert_eq!(
        format!("{cpu_err}"),
        "permanent failure: task is not CPU-executable"
    );

    let async_err = poll_ready(Box::pin(task.run_async(b"input", &ctx)))
        .expect_err("未实现 run_async 必须默认拒绝");
    assert!(
        matches!(async_err, WorkflowError::Permanent(_)),
        "默认拒绝必须是 Permanent 分类: {async_err}"
    );
}

#[test]
fn workflow_port_is_object_safe_and_submission_is_dual_keyed() {
    // 编译断言:dyn 可用
    fn port_is_dyn<T: WorkflowPort + ?Sized>() {}
    port_is_dyn::<dyn WorkflowPort>();

    // 双键控提交（计划 §3.2 权威）:inputs 以 NodeId 键控,handlers 以 WorkflowKind 键控
    let dag = sample_dag();
    let mut inputs = HashMap::new();
    inputs.insert(NodeId::new("a"), b"payload-a".to_vec());
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(
        WorkflowKind::WikiIngest,
        Arc::new(StubTask {
            kind: WorkflowKind::WikiIngest,
        }),
    );
    let submission = WorkflowSubmission {
        spec: dag,
        inputs,
        handlers,
    };

    // Debug 面:报 spec + 两键控长度,不回填 handler 细节（Arc<dyn> 无 Debug）
    let text = format!("{:?}", submission);
    assert!(
        text.contains("WorkflowSubmission"),
        "Debug 面应点名类型: {text}"
    );
    assert!(
        text.contains("inputs_len"),
        "Debug 面应给出 inputs 长度: {text}"
    );
    assert!(
        text.contains("handlers_len"),
        "Debug 面应给出 handlers 长度: {text}"
    );

    // 经 dyn 虚表真实调用三方法（wait() 已按评审 finding M13 删除,端口只剩 submit/cancel/snapshot）
    let port: Arc<dyn WorkflowPort> = Arc::new(StubPort);
    let run_id = poll_ready(Box::pin(port.submit(submission))).expect("stub 提交必须受理");
    assert_eq!(run_id, WorkflowRunId::new("stub-run"));
    assert!(poll_ready(Box::pin(port.cancel(run_id))).is_err());
    assert!(poll_ready(Box::pin(port.snapshot(WorkflowRunId::new("x")))).is_err());
}

#[test]
fn retry_policy_shape_is_dual_bounded_duration() {
    // I11 锁:RetryPolicy 为 initial/max 双界 Duration 模型（非 harness_spec 的
    // backoff_ms + exponential 开关）——线型含两个时长字段
    let retry = RetryPolicy {
        max_attempts: 3,
        initial_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_secs(1),
    };
    assert_roundtrip(&retry);
    let json = serde_json::to_value(&retry).expect("编码");
    assert!(
        json.get("initial_backoff").is_some(),
        "线型须含 initial_backoff"
    );
    assert!(json.get("max_backoff").is_some(), "线型须含 max_backoff");
    assert!(
        json.get("backoff_ms").is_none(),
        "不得回退为 harness_spec 形状"
    );
}
