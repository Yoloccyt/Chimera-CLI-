//! 工作流 DAG 契约测试 — x-23 Task 8（L0 工作流契约与 IoBound 路由）
//!
//! # 锁什么
//! 1. **serde 往返**（ADR-004 口径：JSON + MessagePack 双通道）——全部线型载荷
//!    （ID newtype / 枚举 / 快照 / 错误）可编解码且逐字段等价;
//! 2. **纯类型性质**——ID 透明 newtype 语义、枚举 snake_case 线名、默认值与
//!    serde `default` 兜底、`WorkflowSubmission::shape_error` 形状判定;
//! 3. **对象安全**——`WorkflowPort` / `WorkflowTask` 的 `Arc<dyn …>` 可用性
//!    编译断言 + 经 dyn 虚表真实调用（stub 实现）;
//! 4. **错误 Display**——`WorkflowError` 每个变体的 thiserror 消息面。
//!
//! 图结构校验（环/悬空边/重复 ID）与调度内核不在本契约——x-23 Task 9
//! （共享 DAG 内核）的论域,本文件不越界预锁。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code

use std::sync::Arc;

use nexus_contracts::workflow_contract::{
    DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, WorkflowContext,
    WorkflowError, WorkflowKind, WorkflowNodeSnapshot, WorkflowNodeState, WorkflowOutput,
    WorkflowPort, WorkflowRunId, WorkflowRunState::*, WorkflowSnapshot, WorkflowSubmission,
    WorkflowTask,
};
use nexus_contracts::TaskPriority;

/// 构造一个覆盖全字段的样例 DAG（线性依赖 a→b→c,混合资源类别）
fn sample_dag() -> DagSpec {
    DagSpec {
        dag_id: DagId::new("dag-x"),
        nodes: vec![
            NodeSpec {
                id: NodeId::new("a"),
                kind: WorkflowKind::WikiIngest,
                deps: vec![],
                resource: ResourceClass::Io,
                retry: Default::default(),
            },
            NodeSpec {
                id: NodeId::new("b"),
                kind: WorkflowKind::WikiSearch,
                deps: vec![NodeId::new("a")],
                resource: ResourceClass::Cpu,
                retry: Default::default(),
            },
            NodeSpec {
                id: NodeId::new("c"),
                kind: WorkflowKind::FitnessEvaluate,
                deps: vec![NodeId::new("b")],
                resource: ResourceClass::Cpu,
                retry: Default::default(),
            },
        ],
        budget: ResourceBudget {
            max_concurrent: 4,
            wall_clock_ms: Some(60_000),
        },
        priority: TaskPriority::High,
    }
}

fn sample_snapshot() -> WorkflowSnapshot {
    WorkflowSnapshot {
        run_id: WorkflowRunId::new("run-1"),
        dag_id: DagId::new("dag-x"),
        state: Failed,
        nodes: vec![
            WorkflowNodeSnapshot {
                node_id: NodeId::new("a"),
                state: WorkflowNodeState::Succeeded,
                attempts: 1,
                error: None,
            },
            WorkflowNodeSnapshot {
                node_id: NodeId::new("b"),
                state: WorkflowNodeState::Failed,
                attempts: 3,
                error: Some(WorkflowError::NodeFailed(
                    NodeId::new("b"),
                    "boom".to_string(),
                )),
            },
        ],
        elapsed_ms: 42,
        error: Some(WorkflowError::UnknownRun(WorkflowRunId::new("run-0"))),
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

    // 值语义:相等按内容,Hash 可用于 registry 键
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
    let cases: &[(WorkflowKind, &str)] = &[
        (WorkflowKind::WikiIngest, "\"wiki_ingest\""),
        (WorkflowKind::WikiSearch, "\"wiki_search\""),
        (WorkflowKind::SkillLoad, "\"skill_load\""),
        (WorkflowKind::SpecValidate, "\"spec_validate\""),
        (WorkflowKind::CiEvaluate, "\"ci_evaluate\""),
        (WorkflowKind::FitnessEvaluate, "\"fitness_evaluate\""),
    ];
    for (kind, want) in cases {
        assert_eq!(
            serde_json::to_string(kind).expect("编码"),
            *want,
            "WorkflowKind 线名漂移"
        );
    }
    assert_eq!(
        serde_json::to_string(&ResourceClass::Io).expect("编码"),
        "\"io\""
    );
    assert_eq!(
        serde_json::to_string(&ResourceClass::Cpu).expect("编码"),
        "\"cpu\""
    );
    // 运行/节点状态机的全部终态与线名锁定（Interrupted 为重启遗留标记,计划 Assumption 4）
    for (state, want) in [
        (Pending, "\"pending\""),
        (Running, "\"running\""),
        (Succeeded, "\"succeeded\""),
        (Failed, "\"failed\""),
        (Cancelled, "\"cancelled\""),
        (Interrupted, "\"interrupted\""),
    ] {
        assert_eq!(serde_json::to_string(&state).expect("编码"), want);
    }
    for (state, want) in [
        (WorkflowNodeState::Pending, "\"pending\""),
        (WorkflowNodeState::Running, "\"running\""),
        (WorkflowNodeState::Succeeded, "\"succeeded\""),
        (WorkflowNodeState::Failed, "\"failed\""),
        (WorkflowNodeState::Cancelled, "\"cancelled\""),
        (WorkflowNodeState::Skipped, "\"skipped\""),
    ] {
        assert_eq!(serde_json::to_string(&state).expect("编码"), want);
    }
}

#[test]
fn dag_spec_full_serde_roundtrip() {
    assert_roundtrip(&sample_dag());
}

#[test]
fn dag_spec_serde_defaults_fill_gaps() {
    // 缺省字段（budget / priority / deps / retry）反序列化时按契约默认兜底
    let json = r#"{"dag_id":"dag-y","nodes":[{"id":"a","kind":"wiki_ingest","resource":"cpu"}]}"#;
    let dag: DagSpec = serde_json::from_str(json).expect("缺省字段须可解码");
    assert_eq!(dag.budget, ResourceBudget::default());
    assert_eq!(dag.budget.max_concurrent, 8, "max_concurrent 默认 8");
    assert_eq!(dag.budget.wall_clock_ms, None);
    assert_eq!(dag.priority, TaskPriority::Medium, "priority 默认 Medium");
    assert!(dag.nodes[0].deps.is_empty(), "deps 默认空");
    assert_eq!(
        dag.nodes[0].retry,
        nexus_contracts::workflow_contract::RetryPolicy::default()
    );
}

#[test]
fn retry_policy_is_harness_spec_type_reused() {
    // Ω6-Reuse 锁:workflow_contract::RetryPolicy 是 harness_spec::RetryPolicy 的
    // 再导出（同一类型,非平行定义）——类型等价由赋值编译断言
    let reused: nexus_contracts::workflow_contract::RetryPolicy =
        nexus_contracts::harness_spec::RetryPolicy::default();
    assert_eq!(reused.max_attempts, 5);
    // 两个路径 serde 线型一致（同一类型的双路径,无双真值源）
    let via_wf = serde_json::to_string(&reused).expect("编码");
    let via_hs = serde_json::to_string(&nexus_contracts::harness_spec::RetryPolicy::default())
        .expect("编码");
    assert_eq!(via_wf, via_hs);
}

#[test]
fn snapshot_and_context_roundtrip() {
    assert_roundtrip(&sample_snapshot());
    let ctx = WorkflowContext {
        run_id: WorkflowRunId::new("run-1"),
        node_id: NodeId::new("a"),
        attempt: 2,
        input: b"payload".to_vec(),
    };
    assert_roundtrip(&ctx);
    let out = WorkflowOutput {
        payload: b"result".to_vec(),
    };
    assert_roundtrip(&out);
}

#[test]
fn error_variants_roundtrip_and_display() {
    // Display 消息面（thiserror,库层错误标准 §4.1）
    let invalid = WorkflowError::InvalidDag("cycle at a".to_string());
    assert_eq!(format!("{invalid}"), "invalid dag: cycle at a");
    let unknown_node = WorkflowError::UnknownNode(NodeId::new("ghost"));
    assert_eq!(format!("{unknown_node}"), "unknown node: ghost");
    let unknown_run = WorkflowError::UnknownRun(WorkflowRunId::new("r9"));
    assert_eq!(format!("{unknown_run}"), "unknown run: r9");
    let node_failed = WorkflowError::NodeFailed(NodeId::new("b"), "boom".to_string());
    assert_eq!(format!("{node_failed}"), "node b failed: boom");
    let cancelled = WorkflowError::Cancelled(WorkflowRunId::new("r9"));
    assert_eq!(format!("{cancelled}"), "run cancelled: r9");
    let budget = WorkflowError::BudgetExceeded("wall clock".to_string());
    assert_eq!(format!("{budget}"), "budget exceeded: wall clock");
    let internal = WorkflowError::Internal("port down".to_string());
    assert_eq!(
        format!("{internal}"),
        "workflow port internal error: port down"
    );

    // 携带 ID 的变体 serde 往返（snapshot 内嵌错误随快照序列化）
    for err in [
        invalid,
        unknown_node,
        unknown_run.clone(),
        node_failed,
        cancelled,
        budget,
        internal,
    ] {
        assert_roundtrip(&err);
    }
    assert_eq!(
        unknown_run,
        WorkflowError::UnknownRun(WorkflowRunId::new("r9"))
    );
}

// ===== 对象安全:Arc<dyn …> 可用性编译断言 + 经 dyn 虚表真实调用 =====

/// 最小 stub 任务 — 立即成功,产出空载荷
struct StubTask {
    kind: WorkflowKind,
    resource: ResourceClass,
}

impl WorkflowTask for StubTask {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }

    fn resource_class(&self) -> ResourceClass {
        self.resource
    }

    fn run<'a>(
        &'a self,
        _ctx: WorkflowContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<WorkflowOutput, WorkflowError>> + Send + 'a>,
    > {
        Box::pin(std::future::ready(Ok(WorkflowOutput {
            payload: Vec::new(),
        })))
    }
}

/// 最小 stub 端口 — submit 仅做形状校验,cancel/snapshot 恒 UnknownRun
struct StubPort;

impl WorkflowPort for StubPort {
    fn submit(&self, submission: WorkflowSubmission) -> Result<WorkflowRunId, WorkflowError> {
        if let Some(err) = submission.shape_error() {
            return Err(err);
        }
        Ok(WorkflowRunId::new("stub-run"))
    }

    fn cancel(&self, run_id: WorkflowRunId) -> Result<(), WorkflowError> {
        Err(WorkflowError::UnknownRun(run_id))
    }

    fn snapshot(&self, run_id: WorkflowRunId) -> Result<WorkflowSnapshot, WorkflowError> {
        Err(WorkflowError::UnknownRun(run_id))
    }

    fn wait<'a>(
        &'a self,
        run_id: WorkflowRunId,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<WorkflowSnapshot, WorkflowError>> + Send + 'a>,
    > {
        Box::pin(std::future::ready(Err(WorkflowError::UnknownRun(run_id))))
    }
}

#[test]
fn workflow_port_and_task_are_object_safe() {
    // 编译断言:dyn 可用（泛型参数化 dyn trait 对象,任一误变非对象安全即编译错）
    fn port_is_dyn<T: WorkflowPort + ?Sized>() {}
    fn task_is_dyn<T: WorkflowTask + ?Sized>() {}
    port_is_dyn::<dyn WorkflowPort>();
    task_is_dyn::<dyn WorkflowTask>();

    // 经 dyn 虚表真实调用,锁「对象安全不只是签名」
    let task: Arc<dyn WorkflowTask> = Arc::new(StubTask {
        kind: WorkflowKind::WikiIngest,
        resource: ResourceClass::Io,
    });
    assert_eq!(task.kind(), WorkflowKind::WikiIngest);
    assert_eq!(task.resource_class(), ResourceClass::Io);

    let ctx = WorkflowContext {
        run_id: WorkflowRunId::new("run-1"),
        node_id: NodeId::new("a"),
        attempt: 1,
        input: Vec::new(),
    };
    let out = {
        // 单线程 poll ready future（L0 零 Tokio:测试亦不引运行时）
        use std::task::{Context as TaskContext, Poll, Waker};
        let waker = Waker::noop();
        let mut task_ctx = TaskContext::from_waker(waker);
        let mut fut = task.run(ctx);
        match fut.as_mut().poll(&mut task_ctx) {
            Poll::Ready(r) => r,
            Poll::Pending => panic!("stub future 必须立即 ready"),
        }
    };
    assert_eq!(out.expect("stub 任务必须成功").payload, Vec::<u8>::new());

    let port: Arc<dyn WorkflowPort> = Arc::new(StubPort);
    // 形状非法的提交被端口以 InvalidDag 拒绝（shape_error 为共享判定入口）
    let rejected = port.submit(WorkflowSubmission::new(sample_dag(), Vec::new()));
    assert!(
        matches!(rejected, Err(WorkflowError::InvalidDag(_))),
        "tasks/nodes 长度不等的提交必须被拒: {rejected:?}"
    );
    // 形状合法的提交受理,回执运行标识
    let tasks: Vec<Arc<dyn WorkflowTask>> = (0..3)
        .map(|_| {
            Arc::new(StubTask {
                kind: WorkflowKind::WikiSearch,
                resource: ResourceClass::Cpu,
            }) as Arc<dyn WorkflowTask>
        })
        .collect();
    let run_id = port
        .submit(WorkflowSubmission::new(sample_dag(), tasks))
        .expect("等长提交必须受理");
    assert_eq!(run_id, WorkflowRunId::new("stub-run"));
    // cancel/snapshot/wait 对未知运行恒 UnknownRun
    assert!(matches!(
        port.snapshot(run_id.clone()),
        Err(WorkflowError::UnknownRun(_))
    ));
}

#[test]
fn submission_shape_error_pairs_length_with_nodes() {
    // 形状不变量:tasks 与 dag.nodes 按下标一一对应,长度不等即 InvalidDag
    let dag = sample_dag(); // 3 节点
    let bad = WorkflowSubmission::new(dag.clone(), Vec::new());
    let err = bad.shape_error().expect("长度不等必须报 InvalidDag");
    assert!(
        matches!(err, WorkflowError::InvalidDag(_)),
        "形状错误必须走 InvalidDag 变体: {err}"
    );
    assert!(format!("{err}").contains("3 nodes"));

    // 长度对齐即合法（执行体内容由端口/内核进一步裁决,契约不管）
    let tasks: Vec<Arc<dyn WorkflowTask>> = (0..3)
        .map(|_| {
            Arc::new(StubTask {
                kind: WorkflowKind::WikiSearch,
                resource: ResourceClass::Cpu,
            }) as Arc<dyn WorkflowTask>
        })
        .collect();
    let good = WorkflowSubmission::new(dag, tasks);
    assert!(good.shape_error().is_none(), "等长提交形状合法");

    // Debug 面:只报 dag 与 tasks 长度,不回填执行体细节（Arc<dyn> 无 Debug）
    let text = format!("{:?}", good);
    assert!(
        text.contains("WorkflowSubmission"),
        "Debug 面应点名类型: {text}"
    );
    assert!(
        text.contains("tasks_len"),
        "Debug 面应给出 tasks 长度: {text}"
    );
}

#[test]
fn context_and_output_are_plain_owned_payloads() {
    // 载荷为领域编码字节,契约不解释内容（审计只存 digest/ref,计划 Assumption 4）
    let out = WorkflowOutput {
        payload: vec![0xde, 0xad],
    };
    assert_roundtrip(&out);
    // WorkflowSubmission 含 Arc<dyn WorkflowTask>,刻意不进 serde 面（进程内契约）
    // ——此处以类型不可序列化的事实表达:无 Serialize 约束可被误加,编译面即真值源。
}
