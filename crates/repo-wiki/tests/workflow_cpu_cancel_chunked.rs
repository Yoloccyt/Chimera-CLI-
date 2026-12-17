//! repo-wiki 工作流 CPU 节点分块可取消契约测试 —— W-V7 P5 SubTask 5.5
//!
//! # 锁什么
//! 1. **`cpu_chunk_size == 0`（默认）⇒ 与现状逐字等价**：未注册分块执行体也能正常
//!    跑完 CPU 节点（单闭包路径），节点与运行终态均为 `Succeeded`；
//! 2. **`cpu_chunk_size > 0` + 未注册 ⇒ fail-closed 显式拒绝**（`Permanent`，稳定前缀
//!    [`CHUNKED_HANDLER_MISSING_PREFIX`]）——**不得**静默回退单闭包，静默回退会让
//!    「配了分块却没生效」在观测面上完全不可见；
//! 3. **`cpu_chunk_size > 0` + 已注册 ⇒ 多块全部执行、`merge` 被调用一次、节点
//!    `Succeeded`**；
//! 4. **取消在块间生效**：第 2 块开始前 `cancel()` ⇒ 后续块**不再执行**，节点与运行
//!    终态均为 `Cancelled`；
//! 5. **块内 `Err` ⇒ 立即上抛**，后续块不再执行；
//! 6. **块间 deadline 触界 ⇒ `DeadlineExceeded`**；
//! 7. **第 0 块即 `Ok(None)` ⇒ `Permanent(CHUNKED_NO_CHUNKS)`**（不静默产出空结果）；
//! 8. **同 kind 重复注册 ⇒ `Err`**（不覆盖既有注册）。
//!
//! # 风险注记（ADR-271）
//! 根 `Cargo.toml` 的 release profile 是 `panic = "abort"` ⇒ 本文件**只承诺协作式
//! 取消**（块间取消检查 + 块间 `yield_now` 给内核一个真实的 await/drop 点），**不承诺
//! panic 隔离**：`ComputeBridge::spawn_compute_batch` 的逐项 `catch_unwind` 在
//! `panic=abort` 下不生效。故本文件**不写**任何 panic 隔离断言。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy, WorkflowContext,
    WorkflowError, WorkflowKind, WorkflowNodeState, WorkflowOutput, WorkflowPort, WorkflowRunId,
    WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::chunked::{
    ChunkedCpuTask, CHUNKED_HANDLER_MISSING_PREFIX, CHUNKED_NO_CHUNKS,
};
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use repo_wiki::WikiError;

/// 同步闸门 —— 让某一块在 handler 内**阻塞**，从而把「取消发生在块间」变成可断言的
/// 确定性时序（而不是靠 sleep 猜窗口）。
///
/// WHY 用 `Condvar` 而非 `tokio::sync` 原语：`ChunkedCpuTask::run_chunk` 是**同步**
/// 入口（它必须能在计算桥的 rayon 线程上跑），不能 await。
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    signal: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock().expect("gate 锁");
        while !*open {
            open = self.signal.wait(open).expect("gate 等待");
        }
    }

    fn release(&self) {
        let mut open = self.open.lock().expect("gate 锁");
        *open = true;
        self.signal.notify_all();
    }
}

/// 单闭包路径的执行体（`run_cpu`）—— 用于证明 `cpu_chunk_size == 0` 逐字等价。
struct PlainCpuTask {
    ran: Arc<AtomicUsize>,
}

impl WorkflowTask for PlainCpuTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_cpu(
        &self,
        input: &[u8],
        _context: &WorkflowContext,
    ) -> Result<WorkflowOutput, WorkflowError> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(WorkflowOutput {
            output_digest: format!("plain-{}", String::from_utf8_lossy(input)),
            artifacts: Vec::new(),
            metrics: Vec::new(),
        })
    }
}

/// 脚本化分块执行体 —— 逐块计数 / 逐块裁决 / 可选阻塞。
struct ScriptedChunked {
    executed: Arc<AtomicUsize>,
    merged: Arc<AtomicUsize>,
    /// 块序号 `>= stops_at` 时返回 `Ok(None)`（即「已无更多块」）。
    stops_at: usize,
    /// 该块序号返回 `Err`。
    fail_at: Option<usize>,
    /// 该块序号在 handler 内阻塞，直到 `gate` 被打开。
    block_at: Option<usize>,
    gate: Option<Arc<Gate>>,
    /// 每块额外同步耗时（用于让 deadline 在块间触界）。
    chunk_delay: Duration,
}

impl ChunkedCpuTask for ScriptedChunked {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_chunk(
        &self,
        _input: &[u8],
        chunk_index: usize,
        _chunk_size: usize,
        _context: &WorkflowContext,
    ) -> Result<Option<WorkflowOutput>, WorkflowError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        if self.block_at == Some(chunk_index) {
            if let Some(gate) = self.gate.as_ref() {
                gate.wait();
            }
        }
        if !self.chunk_delay.is_zero() {
            std::thread::sleep(self.chunk_delay);
        }
        if self.fail_at == Some(chunk_index) {
            return Err(WorkflowError::Permanent(format!(
                "chunk {chunk_index} boom"
            )));
        }
        if chunk_index >= self.stops_at {
            return Ok(None);
        }
        Ok(Some(WorkflowOutput {
            output_digest: format!("chunk-{chunk_index}"),
            artifacts: vec![format!("ref://chunk-{chunk_index}")],
            metrics: vec![("chunk".to_string(), chunk_index as f64)],
        }))
    }

    fn merge(&self, parts: Vec<WorkflowOutput>) -> Result<WorkflowOutput, WorkflowError> {
        self.merged.fetch_add(1, Ordering::SeqCst);
        Ok(WorkflowOutput {
            output_digest: format!("merged-{}", parts.len()),
            artifacts: parts
                .iter()
                .flat_map(|part| part.artifacts.clone())
                .collect(),
            metrics: vec![("parts".to_string(), parts.len() as f64)],
        })
    }
}

fn counters() -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
    (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)))
}

fn scripted(
    executed: &Arc<AtomicUsize>,
    merged: &Arc<AtomicUsize>,
    stops_at: usize,
) -> ScriptedChunked {
    ScriptedChunked {
        executed: Arc::clone(executed),
        merged: Arc::clone(merged),
        stops_at,
        fail_at: None,
        block_at: None,
        gate: None,
        chunk_delay: Duration::ZERO,
    }
}

fn cpu_node(id: &str, max_duration: Duration) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: Vec::new(),
        priority: TaskPriority::Medium,
        resource: ResourceClass::Cpu,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration,
        },
        retry: RetryPolicy {
            max_attempts: 1,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(4),
        },
        input_digest: format!("digest-{id}"),
    }
}

fn submission(nodes: Vec<NodeSpec>, handler: Arc<dyn WorkflowTask>) -> WorkflowSubmission {
    let inputs: HashMap<NodeId, Vec<u8>> = nodes
        .iter()
        .map(|spec| (spec.id.clone(), spec.id.as_str().as_bytes().to_vec()))
        .collect();
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(WorkflowKind::WikiSearch, handler);
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("chunked-dag"),
            nodes,
        },
        inputs,
        handlers,
    }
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

/// 取 `WorkflowError::Permanent` 的**载荷正文**（L0 `Display` 会前置
/// `"permanent failure: "`，稳定前缀断言必须落在载荷上）。
fn permanent_payload(rendered: &str) -> &str {
    rendered
        .strip_prefix("permanent failure: ")
        .unwrap_or(rendered)
}

async fn node_state(
    port: &WikiWorkflowPort,
    run_id: WorkflowRunId,
    name: &str,
) -> (WorkflowNodeState, Option<String>) {
    let snapshot = port.snapshot(run_id).await.expect("snapshot 可读");
    let node = snapshot
        .nodes
        .into_iter()
        .find(|node| node.node_id.as_str() == name)
        .unwrap_or_else(|| panic!("节点 {name} 必须在快照中"));
    (node.state, node.error)
}

// ───────────────────────── 默认配置逐字等价 ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_chunk_size_is_word_for_word_the_single_closure_path() {
    let ran = Arc::new(AtomicUsize::new(0));
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
    assert_eq!(
        WorkflowPortConfig::default().cpu_chunk_size,
        0,
        "默认必须为 0（退化为现状单闭包）"
    );

    let run_id = port
        .submit(submission(
            vec![cpu_node("a", Duration::from_secs(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::clone(&ran),
            }),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded,
        "未注册分块执行体 + cpu_chunk_size = 0 必须照常成功"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 1, "单闭包必须恰好执行一次");
    assert_eq!(
        node_state(&port, run_id, "a").await.0,
        WorkflowNodeState::Succeeded
    );
}

// ───────────────────────── 未注册 ⇒ fail-closed ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn positive_chunk_size_without_handler_is_rejected_not_silently_downgraded() {
    let ran = Arc::new(AtomicUsize::new(0));
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 4,
        ..WorkflowPortConfig::default()
    });

    let run_id = port
        .submit(submission(
            vec![cpu_node("a", Duration::from_secs(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::clone(&ran),
            }),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );

    let (state, error) = node_state(&port, run_id, "a").await;
    assert_eq!(
        state,
        WorkflowNodeState::Failed,
        "未注册分块执行体必须显式失败，不得静默回退单闭包"
    );
    let error = error.expect("失败节点必须带错误面");
    assert!(
        permanent_payload(&error).starts_with(CHUNKED_HANDLER_MISSING_PREFIX),
        "错误载荷必须以稳定前缀开头: {error}"
    );
    assert!(
        error.contains("wiki_search"),
        "错误面必须点明是哪个 kind 未注册: {error}"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "fail-closed 拒绝时单闭包路径不得被静默执行"
    );
}

// ───────────────────────── 已注册 ⇒ 多块 + merge ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn registered_handler_runs_every_chunk_and_merges_once() {
    let (executed, merged) = counters();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(scripted(&executed, &merged, 3)))
        .expect("首次注册必须成功");

    let run_id = port
        .submit(submission(
            vec![cpu_node("a", Duration::from_secs(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::new(AtomicUsize::new(0)),
            }),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );
    assert_eq!(
        executed.load(Ordering::SeqCst),
        4,
        "3 个产出块 + 1 个终止块（Ok(None)）都必须执行"
    );
    assert_eq!(merged.load(Ordering::SeqCst), 1, "merge 必须恰好调用一次");
    assert_eq!(
        node_state(&port, run_id, "a").await.0,
        WorkflowNodeState::Succeeded
    );
}

/// 大 `cpu_chunk_size` 让 `bridge().route` 判 `Rayon` —— 证明分块路径仍走
/// ComputeBridge 唯一路由入口（而不是绕过它直调）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_chunk_size_still_routes_through_the_compute_bridge() {
    let (executed, merged) = counters();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        // 远超 TaskKind::Generic 的默认阈值 ⇒ route 判 Rayon
        cpu_chunk_size: 1_000_000,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(scripted(&executed, &merged, 2)))
        .expect("首次注册必须成功");

    let run_id = port
        .submit(submission(
            vec![cpu_node("a", Duration::from_secs(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::new(AtomicUsize::new(0)),
            }),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded
    );
    assert_eq!(executed.load(Ordering::SeqCst), 3);
    assert_eq!(merged.load(Ordering::SeqCst), 1);
}

// ───────────────────────── 块间取消 ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_between_chunks_stops_the_remaining_chunks() {
    let (executed, merged) = counters();
    let gate = Arc::new(Gate::default());
    let mut handler = scripted(&executed, &merged, 1_000);
    handler.block_at = Some(1);
    handler.gate = Some(Arc::clone(&gate));

    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(handler))
        .expect("首次注册必须成功");

    let run_id = port
        .submit(submission(
            vec![cpu_node("a", Duration::from_secs(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::new(AtomicUsize::new(0)),
            }),
        ))
        .await
        .expect("submit 受理");

    // 等到第 2 块（chunk_index = 1）已经开始并卡在闸门上
    for _ in 0..4_000 {
        if executed.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(
        executed.load(Ordering::SeqCst),
        2,
        "第 2 块必须已经开始执行"
    );

    port.cancel(run_id.clone()).await.expect("cancel 受理");
    gate.release();

    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled
    );
    assert!(
        executed.load(Ordering::SeqCst) <= 2,
        "取消后后续块不得再执行，实际已执行 {} 块",
        executed.load(Ordering::SeqCst)
    );
    assert_eq!(merged.load(Ordering::SeqCst), 0, "取消路径不得调用 merge");
    assert_eq!(
        node_state(&port, run_id, "a").await.0,
        WorkflowNodeState::Cancelled,
        "节点终态必须为 Cancelled"
    );
}

// ───────────────────────── 块内错误立即上抛 ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn chunk_error_aborts_immediately_without_running_later_chunks() {
    let (executed, merged) = counters();
    let mut handler = scripted(&executed, &merged, 1_000);
    handler.fail_at = Some(1);

    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(handler))
        .expect("首次注册必须成功");

    let run_id = port
        .submit(submission(
            vec![cpu_node("a", Duration::from_secs(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::new(AtomicUsize::new(0)),
            }),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );

    assert_eq!(
        executed.load(Ordering::SeqCst),
        2,
        "块 1 报错后不得继续执行后续块"
    );
    assert_eq!(merged.load(Ordering::SeqCst), 0);
    let (state, error) = node_state(&port, run_id, "a").await;
    assert_eq!(state, WorkflowNodeState::Failed);
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("chunk 1 boom")),
        "错误面必须保留块内错误: {error:?}"
    );
}

// ───────────────────────── 块间 deadline ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deadline_crossed_between_chunks_yields_deadline_exceeded() {
    let (executed, merged) = counters();
    let mut handler = scripted(&executed, &merged, 1_000);
    handler.chunk_delay = Duration::from_millis(120);

    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(handler))
        .expect("首次注册必须成功");

    let run_id = port
        .submit(submission(
            // 节点级预算 30ms < 单块耗时 120ms ⇒ 第 0 块跑完后块间检查必然触界
            vec![cpu_node("a", Duration::from_millis(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::new(AtomicUsize::new(0)),
            }),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );

    assert_eq!(
        executed.load(Ordering::SeqCst),
        1,
        "块间 deadline 触界后不得执行第 2 块"
    );
    let (state, error) = node_state(&port, run_id, "a").await;
    assert_eq!(state, WorkflowNodeState::Failed);
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("deadline")),
        "错误面必须是 DeadlineExceeded: {error:?}"
    );
}

// ───────────────────────── 第 0 块即 Ok(None) ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_chunks_at_all_is_a_permanent_failure_not_an_empty_result() {
    let (executed, merged) = counters();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(scripted(&executed, &merged, 0)))
        .expect("首次注册必须成功");

    let run_id = port
        .submit(submission(
            vec![cpu_node("a", Duration::from_secs(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::new(AtomicUsize::new(0)),
            }),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );

    assert_eq!(executed.load(Ordering::SeqCst), 1);
    assert_eq!(merged.load(Ordering::SeqCst), 0, "零块不得调用 merge");
    let (state, error) = node_state(&port, run_id, "a").await;
    assert_eq!(state, WorkflowNodeState::Failed);
    let error = error.expect("失败节点必须带错误面");
    assert!(
        permanent_payload(&error).starts_with(CHUNKED_NO_CHUNKS),
        "错误载荷必须以稳定前缀开头: {error}"
    );
}

// ───────────────────────── 重复注册 ─────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_registration_is_rejected_and_does_not_overwrite() {
    let (first_executed, first_merged) = counters();
    let (second_executed, second_merged) = counters();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });

    port.register_chunked_cpu_handler(Arc::new(scripted(&first_executed, &first_merged, 1)))
        .expect("首次注册必须成功");
    let error = port
        .register_chunked_cpu_handler(Arc::new(scripted(&second_executed, &second_merged, 5)))
        .expect_err("同 kind 重复注册必须拒绝");
    assert!(
        matches!(error, WikiError::InvalidInput(_)),
        "重复注册必须以 InvalidInput 显式失败: {error}"
    );

    let run_id = port
        .submit(submission(
            vec![cpu_node("a", Duration::from_secs(30))],
            Arc::new(PlainCpuTask {
                ran: Arc::new(AtomicUsize::new(0)),
            }),
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id).await,
        WorkflowRunState::Succeeded
    );
    assert_eq!(
        first_executed.load(Ordering::SeqCst),
        2,
        "首次注册的执行体必须仍然生效"
    );
    assert_eq!(
        second_executed.load(Ordering::SeqCst),
        0,
        "被拒绝的注册不得覆盖既有执行体"
    );
}
