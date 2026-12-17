//! `FitnessEvaluate` CPU 分块等价性契约 —— W-V8 P3 SubTask 3.1（G-02 / R-01）
//!
//! # 落点裁决（与 tasks.md 建议的 `crates/gsoe-evolution/tests/…` 不同）
//! `ChunkedCpuTask` 是 **repo-wiki** 的 trait，而 `gsoe-evolution` **没有**也**不得**新增
//! `repo-wiki` 依赖（本波次「零新增依赖」硬约束）⇒ 分块执行体只能落在同时依赖两者的
//! L10 `chimera-cli`，等价性测试因此也必须落在 L10 侧 —— 放在 `gsoe-evolution/tests/`
//! 既拿不到 `ChunkedCpuTask`，也拿不到真实 driver，等价性判据会退化成「测自己的替身」。
//!
//! # 锁什么
//! 1. **等价性三项（硬门）**：整体路径（`WorkflowTask::run_cpu`）与分块路径
//!    （`ChunkedCpuTask::run_chunk` 循环 + `merge`）产出 ① 完全相同的 `sinks.fitness`
//!    （顺序 + 内容）② 完全相同的 `output_digest` ③ 完全相同的 `metrics`；
//! 2. 边界：空 / 单条 / 恰好等于 `chunk_size` / 不可整除；
//! 3. `Ok(None)` 边界：越界块返回 `None`；**第 0 块恒产出**（空输入与整体路径
//!    `reports.is_empty()` 分支行为一致，不得触发 driver 的 `CHUNKED_NO_CHUNKS`）；
//!    同时 driver 侧 fail-closed 未被削弱（零块执行体 ⇒ `Permanent(CHUNKED_NO_CHUNKS)`）；
//! 4. 取消在块间生效：第 2 块前取消 ⇒ 后续块不执行、`merge` 不被调用、sinks 零写入；
//! 5. 端口级对拍：`cpu_chunk_size = 0` 与 `> 0` 的节点产出 digest 逐字相同。
//!
//! # 风险注记（ADR-271）
//! 根 `Cargo.toml` 的 release profile 是 `panic = "abort"` ⇒ 本文件**只承诺协作式取消**
//! （块间取消检查 + 块间 `yield_now`），**不承诺 panic 隔离**。
#![cfg(feature = "r2_unfreeze")]
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use chimera_cli::workflow_chunked::FitnessEvaluateChunked;
use gsoe_evolution::workflow_adapter::{GsoeWorkflowHandlers, GsoeWorkflowSinks};
use gsoe_evolution::{FitnessReport, GrpoRollout, MockCiGate};
use nexus_contracts::workflow_contract::{
    DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy, WorkflowContext,
    WorkflowError, WorkflowKind, WorkflowOutput, WorkflowPort, WorkflowRunId, WorkflowRunState,
    WorkflowSubmission,
};
use nexus_contracts::TaskPriority;
use proptest::prelude::*;
use repo_wiki::workflow::chunked::{ChunkedCpuTask, CHUNKED_NO_CHUNKS};
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};

// ───────────────────────── 夹具 ─────────────────────────

fn context() -> WorkflowContext {
    WorkflowContext {
        cancelled: Arc::new(AtomicBool::new(false)),
        deadline: Instant::now() + Duration::from_secs(30),
        attempt: 1,
    }
}

/// 由 `(reward, 动作数)` 规格构造 rollouts（动作全 0.5，仅长度影响 confidence）。
fn rollouts_from(spec: &[(f32, usize)]) -> Vec<GrpoRollout> {
    spec.iter()
        .enumerate()
        .map(|(index, (reward, actions))| {
            GrpoRollout::new(format!("t-{index}"), vec![0.5; *actions], *reward)
        })
        .collect()
}

fn encode(rollouts: &[GrpoRollout]) -> Vec<u8> {
    serde_json::to_vec(rollouts).expect("rollouts 序列化应成功")
}

/// 整体路径（`cpu_chunk_size = 0` 走的正是这条 `WorkflowTask::run_cpu`）。
fn whole_path(input: &[u8], sinks: &Arc<GsoeWorkflowSinks>) -> WorkflowOutput {
    let registry = GsoeWorkflowHandlers::new(Arc::new(MockCiGate::with_passing_result()))
        .into_registry(Arc::clone(sinks));
    let task = registry
        .get(&WorkflowKind::FitnessEvaluate)
        .expect("fitness handler 必须注册");
    task.run_cpu(input, &context()).expect("整体路径应成功")
}

/// 分块路径（与 driver `run_cpu_chunked` 同款循环：逐块 `run_chunk` 直到 `Ok(None)`，
/// 再 `merge` 一次）。返回 `(合并输出, 实际执行的块数)`。
fn chunked_path(
    input: &[u8],
    chunk_size: usize,
    sinks: &Arc<GsoeWorkflowSinks>,
) -> (WorkflowOutput, usize) {
    let task = FitnessEvaluateChunked::new(Arc::clone(sinks));
    let mut parts: Vec<WorkflowOutput> = Vec::new();
    let mut executed = 0usize;
    loop {
        let outcome = task
            .run_chunk(input, executed, chunk_size, &context())
            .expect("块执行不得失败");
        executed += 1;
        match outcome {
            Some(part) => parts.push(part),
            None => break,
        }
        assert!(
            executed < 10_000,
            "分块循环必须由 Ok(None) 终止（防死循环）"
        );
    }
    let merged = task.merge(parts).expect("merge 应成功");
    (merged, executed)
}

/// 三项等价断言（① sinks.fitness 顺序+内容 ② output_digest ③ metrics）+ 附加：
/// 最终 `artifacts` 也必须与整体路径一致（整体路径恒为空）。
fn assert_three_items_equal(
    whole_sinks: &Arc<GsoeWorkflowSinks>,
    whole: &WorkflowOutput,
    chunked_sinks: &Arc<GsoeWorkflowSinks>,
    chunked: &WorkflowOutput,
    what: &str,
) {
    let whole_reports: Vec<FitnessReport> = whole_sinks.fitness_reports();
    let chunked_reports: Vec<FitnessReport> = chunked_sinks.fitness_reports();
    assert_eq!(
        whole_reports.len(),
        chunked_reports.len(),
        "{what}：① sinks.fitness 长度必须相等"
    );
    for (index, (left, right)) in whole_reports.iter().zip(chunked_reports.iter()).enumerate() {
        assert_eq!(
            left, right,
            "{what}：① sinks.fitness 第 {index} 项必须逐项相等（顺序 + 内容）"
        );
    }
    assert_eq!(
        whole.output_digest, chunked.output_digest,
        "{what}：② output_digest 必须逐字相等"
    );
    assert_eq!(
        whole.metrics, chunked.metrics,
        "{what}：③ metrics 必须逐项相等"
    );
    assert_eq!(
        whole.artifacts, chunked.artifacts,
        "{what}：最终 artifacts 必须与整体路径一致（整体路径恒为空）"
    );
}

// ───────────────────────── 1/2. 等价性 + 边界 ─────────────────────────

#[test]
fn empty_rollouts_match_whole_path_empty_reports_branch() {
    let input = encode(&[]);
    let whole_sinks = Arc::new(GsoeWorkflowSinks::default());
    let chunked_sinks = Arc::new(GsoeWorkflowSinks::default());

    let whole = whole_path(&input, &whole_sinks);
    let (chunked, executed) = chunked_path(&input, 3, &chunked_sinks);

    // 整体路径的 `reports.is_empty()` 分支：mean = 0.0、digest = sha256(空串)、rollouts = 0
    assert_eq!(whole.metrics[0], ("rollouts".to_string(), 0.0));
    assert_eq!(whole.metrics[1], ("mean_fitness".to_string(), 0.0));
    assert!(whole_sinks.fitness_reports().is_empty());

    assert_three_items_equal(
        &whole_sinks,
        &whole,
        &chunked_sinks,
        &chunked,
        "空 rollouts",
    );
    assert_eq!(
        executed, 2,
        "空输入也必须恰好执行 2 块（第 0 块恒产出 + 第 1 块终止），不得在第 0 块返回 None"
    );
}

#[test]
fn single_rollout_matches_whole_path() {
    let input = encode(&rollouts_from(&[(0.5, 2)]));
    let whole_sinks = Arc::new(GsoeWorkflowSinks::default());
    let chunked_sinks = Arc::new(GsoeWorkflowSinks::default());

    let whole = whole_path(&input, &whole_sinks);
    let (chunked, executed) = chunked_path(&input, 4, &chunked_sinks);

    assert_three_items_equal(
        &whole_sinks,
        &whole,
        &chunked_sinks,
        &chunked,
        "单条 rollout",
    );
    assert_eq!(
        executed, 2,
        "1 条 rollout + chunk_size=4 ⇒ 1 产出块 + 1 终止块"
    );
}

#[test]
fn exactly_chunk_size_and_indivisible_both_match_whole_path() {
    for (count, chunk_size, what) in [
        (4usize, 4usize, "恰好等于 chunk_size"),
        (7usize, 3usize, "不可整除"),
        (1usize, 1usize, "单条且 chunk_size=1"),
    ] {
        let spec: Vec<(f32, usize)> = (0..count)
            .map(|index| (index as f32 * 0.3 - 1.0, index % 5))
            .collect();
        let input = encode(&rollouts_from(&spec));
        let whole_sinks = Arc::new(GsoeWorkflowSinks::default());
        let chunked_sinks = Arc::new(GsoeWorkflowSinks::default());

        let whole = whole_path(&input, &whole_sinks);
        let (chunked, executed) = chunked_path(&input, chunk_size, &chunked_sinks);

        assert_three_items_equal(&whole_sinks, &whole, &chunked_sinks, &chunked, what);
        let expected_chunks = count.div_ceil(chunk_size) + 1;
        assert_eq!(
            executed, expected_chunks,
            "{what}：块数 = ceil(count/chunk_size) + 1 个终止块"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// 随机 rollouts 集合 × 随机 chunk_size ⇒ 三项逐项相等。
    #[test]
    fn random_rollouts_and_chunk_sizes_match_whole_path(
        specs in prop::collection::vec((-200i32..200i32, 0usize..6), 0..24),
        chunk_size in 1usize..8,
    ) {
        let spec: Vec<(f32, usize)> = specs
            .iter()
            .map(|(reward, actions)| (*reward as f32 / 100.0, *actions))
            .collect();
        let input = encode(&rollouts_from(&spec));
        let whole_sinks = Arc::new(GsoeWorkflowSinks::default());
        let chunked_sinks = Arc::new(GsoeWorkflowSinks::default());

        let whole = whole_path(&input, &whole_sinks);
        let (chunked, _executed) = chunked_path(&input, chunk_size, &chunked_sinks);

        assert_three_items_equal(
            &whole_sinks,
            &whole,
            &chunked_sinks,
            &chunked,
            "proptest 随机集合",
        );
    }
}

// ───────────────────────── 3. Ok(None) 边界 ─────────────────────────

#[test]
fn out_of_range_chunk_returns_none_but_chunk_zero_always_produces() {
    let input = encode(&rollouts_from(&[(0.5, 1), (-0.5, 2), (0.25, 0)]));
    let sinks = Arc::new(GsoeWorkflowSinks::default());
    let task = FitnessEvaluateChunked::new(Arc::clone(&sinks));

    // chunk_size = 2 ⇒ 产出块 = {0, 1}；chunk_index = 2 起越界
    assert!(
        task.run_chunk(&input, 0, 2, &context())
            .expect("第 0 块不得失败")
            .is_some(),
        "第 0 块必须产出（否则 driver 判 Permanent(CHUNKED_NO_CHUNKS)）"
    );
    assert!(
        task.run_chunk(&input, 1, 2, &context())
            .expect("第 1 块不得失败")
            .is_some(),
        "第 1 块必须产出"
    );
    assert!(
        task.run_chunk(&input, 2, 2, &context())
            .expect("越界块不得失败")
            .is_none(),
        "越界块必须返回 Ok(None)（循环终止信号）"
    );
    assert!(
        task.run_chunk(&input, 9, 2, &context())
            .expect("越界块不得失败")
            .is_none(),
        "远越界块同样返回 Ok(None)"
    );

    // chunk_size = 0 是不可达但致命的输入（driver 恒传 > 0）：必须显式拒绝，
    // 否则 start 恒为 0 ⇒ 每块都产出 ⇒ 无限循环。
    let error = task
        .run_chunk(&input, 0, 0, &context())
        .expect_err("chunk_size = 0 必须显式拒绝（防无限循环）");
    assert!(
        matches!(error, WorkflowError::InvalidInput(_)),
        "chunk_size = 0 必须以 InvalidInput 显式失败: {error:?}"
    );
}

// ───────────────────────── 4/5. driver 级：取消 + 端口对拍 ─────────────────────────

/// 同步闸门 —— 让某一块在 handler 内阻塞，把「取消发生在块间」变成确定性时序。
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

/// 测试专用装饰器：计数 + 可选阻塞，**执行体本身委托生产适配器**
/// （证明取消语义落在 driver × 生产适配器的真实交互上，而不是替身上）。
struct GatedChunked {
    inner: FitnessEvaluateChunked,
    executed: Arc<AtomicUsize>,
    merged: Arc<AtomicUsize>,
    block_at: Option<usize>,
    gate: Option<Arc<Gate>>,
}

impl ChunkedCpuTask for GatedChunked {
    fn kind(&self) -> WorkflowKind {
        self.inner.kind()
    }

    fn run_chunk(
        &self,
        input: &[u8],
        chunk_index: usize,
        chunk_size: usize,
        context: &WorkflowContext,
    ) -> Result<Option<WorkflowOutput>, WorkflowError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        if self.block_at == Some(chunk_index) {
            if let Some(gate) = self.gate.as_ref() {
                gate.wait();
            }
        }
        self.inner
            .run_chunk(input, chunk_index, chunk_size, context)
    }

    fn merge(&self, parts: Vec<WorkflowOutput>) -> Result<WorkflowOutput, WorkflowError> {
        self.merged.fetch_add(1, Ordering::SeqCst);
        self.inner.merge(parts)
    }
}

/// 零块执行体 —— 第 0 块即 `Ok(None)`，用于证明 driver 侧 fail-closed 未被削弱。
struct ZeroChunkTask;

impl ChunkedCpuTask for ZeroChunkTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::FitnessEvaluate
    }

    fn run_chunk(
        &self,
        _input: &[u8],
        _chunk_index: usize,
        _chunk_size: usize,
        _context: &WorkflowContext,
    ) -> Result<Option<WorkflowOutput>, WorkflowError> {
        Ok(None)
    }

    fn merge(&self, _parts: Vec<WorkflowOutput>) -> Result<WorkflowOutput, WorkflowError> {
        Ok(WorkflowOutput {
            output_digest: "unreachable".to_string(),
            artifacts: Vec::new(),
            metrics: Vec::new(),
        })
    }
}

fn fitness_node(id: &str) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::FitnessEvaluate,
        dependencies: Vec::new(),
        priority: TaskPriority::Medium,
        resource: ResourceClass::Cpu,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 1024 * 1024,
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

fn submission(input: &[u8], sinks: &Arc<GsoeWorkflowSinks>) -> WorkflowSubmission {
    let node = fitness_node("fitness");
    let mut inputs: HashMap<NodeId, Vec<u8>> = HashMap::new();
    inputs.insert(node.id.clone(), input.to_vec());
    let handlers = GsoeWorkflowHandlers::new(Arc::new(MockCiGate::with_passing_result()))
        .into_registry(Arc::clone(sinks));
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("fitness-chunked-equivalence"),
            nodes: vec![node],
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

async fn node_digest(port: &WikiWorkflowPort, run_id: WorkflowRunId, name: &str) -> String {
    let report = port.run_report(run_id).await.expect("run_report 可读");
    report
        .nodes
        .into_iter()
        .find(|node| node.node_id.as_str() == name)
        .and_then(|node| node.output_digest)
        .unwrap_or_else(|| panic!("节点 {name} 必须带 output_digest"))
}

/// 端口级对拍：`cpu_chunk_size = 0`（整体）与 `> 0`（分块）产出同一 digest 与同一 sinks。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn port_level_chunked_run_matches_single_closure_run() {
    let spec: Vec<(f32, usize)> = (0..9)
        .map(|index| (index as f32 * 0.2 - 0.8, index % 4))
        .collect();
    let input = encode(&rollouts_from(&spec));

    // 整体（cpu_chunk_size = 0 ⇒ driver 走单闭包路径）
    let whole_port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
    let whole_sinks = Arc::new(GsoeWorkflowSinks::default());
    let whole_run = whole_port
        .submit(submission(&input, &whole_sinks))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&whole_port, whole_run.clone()).await,
        WorkflowRunState::Succeeded
    );
    let whole_digest = node_digest(&whole_port, whole_run, "fitness").await;

    // 分块（cpu_chunk_size = 2 + 生产适配器）
    let chunked_port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 2,
        ..WorkflowPortConfig::default()
    });
    let chunked_sinks = Arc::new(GsoeWorkflowSinks::default());
    chunked_port
        .register_chunked_cpu_handler(Arc::new(FitnessEvaluateChunked::new(Arc::clone(
            &chunked_sinks,
        ))))
        .expect("首次注册必须成功");
    let chunked_run = chunked_port
        .submit(submission(&input, &chunked_sinks))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&chunked_port, chunked_run.clone()).await,
        WorkflowRunState::Succeeded
    );
    let chunked_digest = node_digest(&chunked_port, chunked_run, "fitness").await;

    assert_eq!(
        whole_digest, chunked_digest,
        "端口级：分块与整体的节点 output_digest 必须逐字相同"
    );
    assert_eq!(
        whole_sinks.fitness_reports(),
        chunked_sinks.fitness_reports(),
        "端口级：分块与整体的 sinks.fitness 必须逐项相等"
    );
}

/// 取消在块间生效：第 2 块阻塞时取消 ⇒ 后续块不执行、`merge` 不被调用、sinks 零写入。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_between_chunks_stops_remaining_chunks_and_skips_merge() {
    let spec: Vec<(f32, usize)> = (0..50)
        .map(|index| (index as f32 * 0.02 - 0.5, 1))
        .collect();
    let input = encode(&rollouts_from(&spec));

    let executed = Arc::new(AtomicUsize::new(0));
    let merged = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let sinks = Arc::new(GsoeWorkflowSinks::default());

    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(GatedChunked {
        inner: FitnessEvaluateChunked::new(Arc::clone(&sinks)),
        executed: Arc::clone(&executed),
        merged: Arc::clone(&merged),
        block_at: Some(1),
        gate: Some(Arc::clone(&gate)),
    }))
    .expect("首次注册必须成功");

    let run_id = port
        .submit(submission(&input, &sinks))
        .await
        .expect("submit 受理");

    for _ in 0..4_000 {
        if executed.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(
        executed.load(Ordering::SeqCst),
        2,
        "第 2 块（chunk_index = 1）必须已经开始执行"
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
    assert!(
        sinks.fitness_reports().is_empty(),
        "取消路径不得写 sinks.fitness（merge 未被调用）"
    );
}

/// driver 侧 fail-closed 未被削弱：第 0 块即 `Ok(None)` ⇒ `Permanent(CHUNKED_NO_CHUNKS)`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zero_chunk_task_still_fails_closed_with_no_chunks() {
    let input = encode(&rollouts_from(&[(0.5, 1)]));
    let sinks = Arc::new(GsoeWorkflowSinks::default());
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(ZeroChunkTask))
        .expect("首次注册必须成功");

    let run_id = port
        .submit(submission(&input, &sinks))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );
    let snapshot = port.snapshot(run_id).await.expect("snapshot 可读");
    let node = snapshot
        .nodes
        .into_iter()
        .find(|node| node.node_id.as_str() == "fitness")
        .expect("节点必须在快照中");
    let error = node.error.expect("失败节点必须带错误面");
    let payload = error
        .strip_prefix("permanent failure: ")
        .unwrap_or(error.as_str());
    assert!(
        payload.starts_with(CHUNKED_NO_CHUNKS),
        "零块必须以 CHUNKED_NO_CHUNKS 显式失败: {error}"
    );
}

/// 未注册分块执行体 ⇒ fail-closed（证明默认路径未被本波次改写）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unregistered_kind_with_positive_chunk_size_is_rejected() {
    let input = encode(&rollouts_from(&[(0.5, 1)]));
    let sinks = Arc::new(GsoeWorkflowSinks::default());
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });

    let run_id = port
        .submit(submission(&input, &sinks))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id).await,
        WorkflowRunState::Failed,
        "未注册分块执行体必须显式失败，不得静默回退单闭包"
    );
}
