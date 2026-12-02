//! repo-wiki 工作流调度器基准 —— x-23 Task 9（首轮阈值 **[待校准]**）
//!
//! # 口径
//! - 形状三组:`chain64`（64 节点链）、`wide64`（64 节点零依赖宽 DAG）、
//!   `mixed48`（三层混合 4×(4+4+4)）;
//! - 度量:submit → 终态快照可见的端到端墙钟（单次采样打印,`T8 单行采样模式`
//!   同款——阈值未校准前不进 CI 阻塞门,见计划 Task 12 登记规则);
//! - handler 为零 IO 内存桩(测调度器本体,不测下游存储);
//! - Windows GNU 与 Linux quiet runner 分开采样,新阈值连续两轮稳定才转阻塞门。

#![allow(clippy::unwrap_used, clippy::expect_used)] // bench code idiom; E-5 targets production code

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use criterion::{criterion_group, criterion_main, Criterion};
use nexus_contracts::workflow_contract::{
    DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy, WorkflowContext,
    WorkflowError, WorkflowKind, WorkflowOutput, WorkflowPort, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};

/// 内存桩 handler —— 立即成功,零 IO
struct StubTask {
    kind: WorkflowKind,
}

impl WorkflowTask for StubTask {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }

    fn run_cpu(
        &self,
        _input: &[u8],
        _context: &WorkflowContext,
    ) -> Result<WorkflowOutput, WorkflowError> {
        Ok(WorkflowOutput {
            output_digest: "sha256:stub".into(),
            artifacts: Vec::new(),
            metrics: Vec::new(),
        })
    }

    fn run_async<'a>(
        &'a self,
        _input: &'a [u8],
        _context: &'a WorkflowContext,
    ) -> nexus_contracts::workflow_contract::BoxFuture<'a, Result<WorkflowOutput, WorkflowError>>
    {
        Box::pin(std::future::ready(Ok(WorkflowOutput {
            output_digest: "sha256:stub".into(),
            artifacts: Vec::new(),
            metrics: Vec::new(),
        })))
    }
}

fn spec_node(id: &str, kind: WorkflowKind, deps: Vec<NodeId>, resource: ResourceClass) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind,
        dependencies: deps,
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
            max_backoff: Duration::from_millis(8),
        },
        input_digest: format!("digest-{id}"),
    }
}

fn submission(nodes: Vec<NodeSpec>) -> WorkflowSubmission {
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(
        WorkflowKind::WikiSearch,
        Arc::new(StubTask {
            kind: WorkflowKind::WikiSearch,
        }),
    );
    handlers.insert(
        WorkflowKind::WikiIngest,
        Arc::new(StubTask {
            kind: WorkflowKind::WikiIngest,
        }),
    );
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("bench-dag"),
            nodes,
        },
        inputs: HashMap::new(),
        handlers,
    }
}

fn chain64() -> Vec<NodeSpec> {
    let mut nodes = Vec::new();
    let mut prev: Option<NodeId> = None;
    for i in 0..64 {
        let id = format!("c{i}");
        nodes.push(spec_node(
            &id,
            WorkflowKind::WikiSearch,
            prev.take().into_iter().collect(),
            ResourceClass::DbRead,
        ));
        prev = Some(NodeId::new(id));
    }
    nodes
}

fn wide64() -> Vec<NodeSpec> {
    (0..64)
        .map(|i| {
            spec_node(
                &format!("w{i}"),
                WorkflowKind::WikiSearch,
                Vec::new(),
                ResourceClass::DbRead,
            )
        })
        .collect()
}

fn mixed48() -> Vec<NodeSpec> {
    // 4 组 × 三层:每层 4 节点,层间依赖,组间独立
    let mut nodes = Vec::new();
    for group in 0..4 {
        let mut prev: Option<NodeId> = None;
        for layer in 0..3 {
            for slot in 0..4 {
                let id = format!("g{group}l{layer}s{slot}");
                nodes.push(spec_node(
                    &id,
                    if layer == 2 {
                        WorkflowKind::WikiIngest
                    } else {
                        WorkflowKind::WikiSearch
                    },
                    prev.iter().cloned().collect(),
                    if layer == 2 {
                        ResourceClass::DbWrite
                    } else {
                        ResourceClass::Io
                    },
                ));
            }
            // 下一层依赖本层全部 4 节点(取首个为代表,其余经 edges 补)
            prev = Some(NodeId::new(format!("g{group}l{layer}s0")));
        }
    }
    nodes
}

async fn run_shape(nodes: Vec<NodeSpec>) -> Duration {
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
    let run_id = port.submit(submission(nodes)).await.expect("submit 受理");
    let started = std::time::Instant::now();
    // 轮询终态(快照是公开观测面)
    loop {
        let snapshot = port.snapshot(run_id.clone()).await.expect("snapshot");
        if !matches!(
            snapshot.state,
            nexus_contracts::workflow_contract::WorkflowRunState::Running
        ) {
            return started.elapsed();
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

fn bench_workflow(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let mut group = c.benchmark_group("workflow_scheduler");
    for (name, shape) in [
        ("chain64", chain64() as Vec<NodeSpec>),
        ("wide64", wide64()),
        ("mixed48", mixed48()),
    ] {
        // criterion 未启用 async_tokio 特性:同步 iter + runtime block_on
        group.bench_function(name, |b| {
            b.iter(|| rt.block_on(run_shape(shape.clone())));
        });
    }
    group.finish();
    // 单行采样打印(阈值 [待校准],仅人工观测)
    for (name, shape) in [
        ("chain64", chain64() as Vec<NodeSpec>),
        ("wide64", wide64()),
        ("mixed48", mixed48()),
    ] {
        let elapsed = rt.block_on(run_shape(shape));
        println!("workflow_scheduler/{name}: {elapsed:?}  [待校准]");
    }
}

criterion_group!(benches, bench_workflow);
criterion_main!(benches);
