//! A3 红灯契约测试 —— 启动间隔 limiter 的等待必须随取消而中断。
//!
//! # 锁什么
//! 1. **结构锁（红）**：`crates/repo-wiki/src/workflow/gates.rs` 的启动间隔 limiter
//!    获取点**不得**使用永不取消的令牌。今天 `workflow/gates.rs:123-127` 正是
//!    `let _ = limiter.acquire(CancellationToken::new()).await;` —— 与 R-03 记载的
//!    代码事实逐字对应（注释自陈「此处令牌永不取消(简化面)」）。
//! 2. **行为护栏（绿）**：取消一个正等在限流窗口上的运行后，该运行必须收敛为
//!    `Cancelled` 终态，且等待中的节点**不得**启动其 handler（取消 ⇒ 不滞留于
//!    限流等待）。
//!
//! # 为什么红灯是结构锁而不是端口行为红
//!
//! 端口层今天**已经**能及时取消：`crates/nexus-compute/src/workflow/runner.rs:206-247`
//! 的 `wrap_node` 用 `tokio::select!` 把节点 future 与 `ct.cancelled()` 竞速，
//! 取消时内核 **drop 节点 future**，连带 drop 掉 `limiter.acquire(...)` 的等待。
//! 因此「取消后运行仍滞留于限流等待」这一端口症状被内核的取消投递**掩盖**，
//! 今天的代码在端口可观测面上与修复后不可区分。
//!
//! 真正残留的缺口是 `workflow/gates.rs:124` 传入的令牌**永不取消**：限流等待自身
//! 不响应取消，只是被内核 drop 兜住；且 L5 驱动 `let _ = ...` **丢弃**了
//! `LimitOutcome`，无法区分「取消」与「限流窗口结束」（spec §9.2 风险登记项）。
//! 修复（Task 2.4：改传运行/节点级取消令牌，并按 `LimitOutcome::Cancelled` 与
//! 「窗口结束」分流）之后，等待由令牌自身中断。本文件的结构锁把这个事实钉死，
//! 防止后续重构把该等待移出内核取消投递的作用域（届时端口症状会立刻显形）。
//!
//! 仓库内同类先例：`crates/chimera-cli/tests/cancel_root.rs`（源码结构锁）。
//!
//! # 本测试不依赖未实现 API
//! 只用当前已存在的公开面：`repo_wiki::workflow::{WikiWorkflowPort,
//! WorkflowPortConfig}` / `nexus_contracts::workflow_contract::*`。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowPort, WorkflowRunState,
    WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};

/// 启动间隔窗口。`ResourceGates::limiter_of` 取 `rate = 1e9 / interval_ns`，
/// 窗口 ≥ 1s 时 rate 被截断为 1 ⇒ 实际等待窗口约 1s。
const START_INTERVAL: Duration = Duration::from_secs(1);
/// 取消后允许的收敛时间上限（远小于限流等待窗口 ⇒ 证明未滞留）。
const CONVERGE_BUDGET: Duration = Duration::from_millis(500);

/// 记录 handler 启动顺序的执行体。
struct RecordingTask {
    started: Arc<Mutex<Vec<String>>>,
}

impl WorkflowTask for RecordingTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        _context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        let key = String::from_utf8_lossy(input).to_string();
        let started = Arc::clone(&self.started);
        Box::pin(async move {
            started.lock().expect("started 记录").push(key.clone());
            Ok(WorkflowOutput {
                output_digest: key,
                artifacts: Vec::new(),
                metrics: Vec::new(),
            })
        })
    }
}

fn io_node(id: &str, depends_on: &[&str]) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: depends_on.iter().map(|dep| NodeId::new(*dep)).collect(),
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

/// 红灯（结构锁）：limiter 的启动间隔等待必须由**可取消**的令牌驱动。
///
/// 今天 `crates/repo-wiki/src/workflow/gates.rs:124` 是
/// `limiter.acquire(CancellationToken::new())` —— 令牌永不取消，等待本身不响应
/// 取消，仅靠内核 drop 节点 future 兜底 ⇒ 本断言失败。
#[test]
fn limiter_wait_must_not_use_a_never_cancelled_token() {
    let source_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/workflow/gates.rs");
    let source = std::fs::read_to_string(&source_path)
        .unwrap_or_else(|e| panic!("读取 {} 应成功: {e}", source_path.display()));

    assert!(
        !source.contains("acquire(CancellationToken::new())"),
        "启动间隔 limiter 的等待不得使用永不取消的令牌（R-03）：\
         crates/repo-wiki/src/workflow/gates.rs 仍向 limiter 传入 CancellationToken::new()，\
         等待本身不响应取消，仅靠内核 drop 节点 future 兜底"
    );
}

/// 行为护栏（绿）：取消正在限流等待的运行 ⇒ 收敛为 Cancelled，且等待中的节点
/// 不得启动 handler。
///
/// 场景构造（确定性）：`first` 与 `second` 都是 Io 节点且 `second` 依赖 `first`。
/// `first` 先跑并取走启动间隔令牌，`second` 随后被派发、进入 limiter 等待窗口；
/// 此刻取消 ⇒ `second` 必须既不启动 handler、也不把运行拖到窗口结束。
///
/// 这条断言在端口层今天即为绿（内核 `wrap_node` 的取消投递已 drop 节点 future），
/// 它的作用是**守住修复后的语义**：修复不得让取消路径退化（例如让节点在取消后
/// 仍启动 handler，或让运行滞留到限流窗口结束）。
#[tokio::test]
async fn cancelled_run_converges_without_starting_the_waiting_node() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let task: Arc<dyn WorkflowTask> = Arc::new(RecordingTask {
        started: Arc::clone(&started),
    });
    let handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> =
        HashMap::from([(WorkflowKind::WikiSearch, task)]);

    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        io_start_interval: START_INTERVAL,
        ..WorkflowPortConfig::default()
    });

    let first = io_node("first", &[]);
    let second = io_node("second", &["first"]);
    let submission = WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("limiter-cancel"),
            nodes: vec![first.clone(), second.clone()],
        },
        inputs: HashMap::from([
            (first.id.clone(), b"first".to_vec()),
            (second.id.clone(), b"second".to_vec()),
        ]),
        handlers,
    };

    let run_id = port.submit(submission).await.expect("DAG 提交应被受理");

    // 等 `first` 启动：它已取走启动间隔令牌 ⇒ `second` 随后必定进入 limiter 等待。
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline
        && !started
            .lock()
            .expect("started 记录")
            .iter()
            .any(|key| key == "first")
    {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(
        started
            .lock()
            .expect("started 记录")
            .iter()
            .any(|key| key == "first"),
        "first 节点应已启动（否则本用例未构造出限流等待场景）"
    );

    // 给 `second` 一点时间进入 limiter 等待窗口（窗口约 1s，200ms 远在其内）。
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !started
            .lock()
            .expect("started 记录")
            .iter()
            .any(|key| key == "second"),
        "`second` 应仍在限流等待窗口内（尚未启动 handler）"
    );

    let cancelled_at = Instant::now();
    port.cancel(run_id.clone()).await.expect("取消运行应成功");

    let mut terminal = None;
    while Instant::now() < deadline + Duration::from_secs(10) {
        let snapshot = port.snapshot(run_id.clone()).await.expect("快照应可读");
        if snapshot.state != WorkflowRunState::Running {
            terminal = Some(snapshot.state);
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let state = terminal.expect("取消后运行必须收敛到终态");
    assert_eq!(
        state,
        WorkflowRunState::Cancelled,
        "取消的运行终态必须是 Cancelled，实得 {state:?}"
    );
    assert!(
        cancelled_at.elapsed() < CONVERGE_BUDGET,
        "取消后收敛耗时 {}ms，必须小于 {CONVERGE_BUDGET:?}（否则说明仍滞留于限流等待）",
        cancelled_at.elapsed().as_millis()
    );

    let recorded = started.lock().expect("started 记录").clone();
    assert!(
        !recorded.iter().any(|key| key == "second"),
        "等待限流令牌的节点在取消后不得启动 handler（实得启动序列 {recorded:?}）"
    );
}
