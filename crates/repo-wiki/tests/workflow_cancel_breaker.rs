//! repo-wiki 工作流「取消 × 熔断」语义契约测试 —— W-V8 P4（Q-03 裁决：按 `RetryClass::Cancelled` 分流）
//!
//! # 锁什么
//! 熔断回答的是「这一类下游现在还要不要打」；取消是**调用方主动撤回**，不是下游劣化。
//! 本 target 锁住 W-V7 5.7 遗留的语义修正面：
//!
//! 1. [`workflow_error_retry_class`] 穷举 `WorkflowError` 6 变体（无通配臂）：
//!    `Cancelled → RetryClass::Cancelled`，其余 5 变体**均不**返回 `Cancelled`；
//! 2. 节点**自报** `Err(WorkflowError::Cancelled)` **不**进入熔断失败窗口
//!    （breaker 仍 `Closed`，后续同 class 节点不被拒绝）；
//! 3. 取消样本**不得稀释**真失败率（失败率只按真失败计算）；
//! 4. `breaker = None`（默认）时行为与 W-V7 **逐字等价**；
//! 5. 内核 drop 路径与自报路径在熔断面上**口径一致**（都不入窗）；
//! 6. 真失败（`Transient` / `Permanent` / `DeadlineExceeded` / `InvalidInput` /
//!    `DependencyFailed`）**仍**入窗（未误伤）；
//! 7. **重试环 `retryable` 判定未被改动** —— 分类函数**只**用于熔断窗口，
//!    `matches!(error, Transient(_) | DeadlineExceeded)` 仍是既有重试语义。
//!
//! # WHY 断言 3 用多次运行而非单次运行
//! 自报取消走 `Commit::Halt`（`driver.rs` 的 `commit` 分支），**停止整轮调度**；
//! 同一 run 内「先取消若干再真失败若干」因此在结构上不可达（第一个取消节点即
//! Halt，后继节点不再派发）。熔断窗口是 **port 级共享**（`WikiShared.breaker`），
//! 跨运行累计，故用「同一 port 上的连续三次运行」复现同一窗口读数，语义等价且
//! 无竞态 —— 这比依赖调度顺序的写法更能钉住判据本身。
//!
//! # 与既有 target 的分工（不重复）
//! - `workflow_breaker` 锁熔断器**自身**状态机（窗口/阈值/冷却/半开）；
//! - `workflow_cancel_terminal_parity` / `workflow_cancellation` 锁取消的**终态归一**；
//! - `workflow_error_map_parity` 锁 `WikiError → WorkflowError` **信封映射零行为变更**；
//! - 本 target 只锁「取消**是否计入**熔断失败窗口」这一**交叉面**。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_contracts::spec::l5_error::RetryClass;
use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowNodeState, WorkflowOutput, WorkflowPort,
    WorkflowRunId, WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::breaker::BreakerPolicy;
use repo_wiki::workflow::retry_class::workflow_error_retry_class;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use tokio::sync::Notify;

/// 节点行为 —— 按节点名键控的脚本，按声明顺序消费。
#[derive(Clone)]
enum Behavior {
    Ok,
    Fail(WorkflowError),
}

/// 脚本化执行体：逐次消费该节点的行为脚本，并逐次记录 handler 启动。
struct ScriptedTask {
    kind: WorkflowKind,
    plan: Arc<Mutex<HashMap<String, Vec<Behavior>>>>,
    starts: Arc<Mutex<Vec<String>>>,
}

impl WorkflowTask for ScriptedTask {
    fn kind(&self) -> WorkflowKind {
        self.kind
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
        let starts = Arc::clone(&self.starts);
        Box::pin(async move {
            starts.lock().expect("starts 记录").push(key.clone());
            match behavior {
                Some(Behavior::Fail(error)) => Err(error),
                Some(Behavior::Ok) | None => Ok(WorkflowOutput {
                    output_digest: format!("digest-{key}"),
                    artifacts: Vec::new(),
                    metrics: Vec::new(),
                }),
            }
        })
    }
}

/// 阻塞执行体 —— 启动后挂起，直到被内核 drop（用于复现内核取消路径）。
struct BlockingTask {
    kind: WorkflowKind,
    started: Arc<Notify>,
    entered: Arc<AtomicBool>,
}

impl WorkflowTask for BlockingTask {
    fn kind(&self) -> WorkflowKind {
        self.kind
    }

    fn run_async<'a>(
        &'a self,
        _input: &'a [u8],
        _context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        let started = Arc::clone(&self.started);
        let entered = Arc::clone(&self.entered);
        Box::pin(async move {
            entered.store(true, Ordering::SeqCst);
            started.notify_one();
            // 挂起到被内核 drop；测试侧会在 `started` 收到通知后 cancel。
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(WorkflowOutput {
                output_digest: "blocked".into(),
                artifacts: Vec::new(),
                metrics: Vec::new(),
            })
        })
    }
}

fn cancelled() -> Behavior {
    Behavior::Fail(WorkflowError::Cancelled)
}

/// 变体样本行：标签 + 构造器（`WorkflowError` 的 payload 类型各异，
/// 用构造器保证每个变体可重复构造）。
///
/// WHY 用别名：直接写 `[(&str, fn() -> WorkflowError); 5]` 会触发
/// `clippy::type_complexity`；本仓不得为让门变绿而加 `#[allow]`，故按
/// `workflow_error_map_parity.rs` 的既有写法抽成别名。
type VariantSample = (&'static str, fn() -> WorkflowError);
fn transient(message: &str) -> Behavior {
    Behavior::Fail(WorkflowError::Transient(message.to_string()))
}

fn permanent(message: &str) -> Behavior {
    Behavior::Fail(WorkflowError::Permanent(message.to_string()))
}

fn node(id: &str, resource: ResourceClass, max_attempts: u32) -> NodeSpec {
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
            max_attempts,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(2),
        },
        input_digest: format!("digest-{id}"),
    }
}

fn submission(
    dag_id: &str,
    nodes: Vec<NodeSpec>,
    behaviors: Vec<(&str, Vec<Behavior>)>,
    starts: &Arc<Mutex<Vec<String>>>,
) -> WorkflowSubmission {
    let inputs: HashMap<NodeId, Vec<u8>> = nodes
        .iter()
        .map(|spec| (spec.id.clone(), spec.id.as_str().as_bytes().to_vec()))
        .collect();
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(
        WorkflowKind::WikiSearch,
        Arc::new(ScriptedTask {
            kind: WorkflowKind::WikiSearch,
            plan: Arc::new(Mutex::new(
                behaviors
                    .into_iter()
                    .map(|(id, script)| (id.to_string(), script))
                    .collect(),
            )),
            starts: Arc::clone(starts),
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

fn starts_recorder() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn starts_of(starts: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    starts.lock().expect("starts 记录").clone()
}

fn count_starts(starts: &Arc<Mutex<Vec<String>>>, name: &str) -> usize {
    starts_of(starts)
        .iter()
        .filter(|s| s.as_str() == name)
        .count()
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

async fn node_track(
    port: &WikiWorkflowPort,
    run_id: WorkflowRunId,
    name: &str,
) -> nexus_contracts::workflow_contract::WorkflowNodeSnapshot {
    let snapshot = port.snapshot(run_id).await.expect("snapshot 可读");
    snapshot
        .nodes
        .into_iter()
        .find(|node| node.node_id.as_str() == name)
        .unwrap_or_else(|| panic!("节点 {name} 必须在快照中"))
}

/// `window = 4` / `min_samples = 2` / `failure_ratio = 0.5`：
/// **2 个失败样本即触发熔断** —— 让「取消是否入窗」在最小样本数上即可判定。
fn trip_policy() -> BreakerPolicy {
    BreakerPolicy::new(4, 2, 0.5, Duration::from_secs(60)).expect("策略必须合法")
}

fn port_with(breaker: Option<BreakerPolicy>) -> WikiWorkflowPort {
    WikiWorkflowPort::in_memory(WorkflowPortConfig {
        // 单并发 ⇒ 节点串行，熔断窗口的样本顺序可判定
        max_parallel: 1,
        breaker,
        ..WorkflowPortConfig::default()
    })
}

/// 提交一个单节点运行并等它收敛。
async fn run_one(
    port: &WikiWorkflowPort,
    dag_id: &str,
    name: &str,
    behavior: Behavior,
    max_attempts: u32,
    starts: &Arc<Mutex<Vec<String>>>,
) -> WorkflowRunState {
    let run_id = port
        .submit(submission(
            dag_id,
            vec![node(name, ResourceClass::Io, max_attempts)],
            vec![(name, vec![behavior])],
            starts,
        ))
        .await
        .expect("submit 受理");
    wait_terminal(port, run_id).await
}

// ───────────────────────── 断言 1：分类真值源穷举 ─────────────────────────

/// `WorkflowError` 6 变体全部被分类，且**只有** `Cancelled` 落 `RetryClass::Cancelled`。
#[test]
fn classification_is_exhaustive_and_only_cancelled_maps_to_cancelled() {
    assert_eq!(
        workflow_error_retry_class(&WorkflowError::Cancelled),
        RetryClass::Cancelled,
        "Cancelled 必须分类为 RetryClass::Cancelled —— 熔断窗口据此把取消排除在失败样本之外"
    );

    // 其余 5 变体**均不得**返回 Cancelled：取消是调用方主动撤回，
    // 任何真失败被误判为取消都会让熔断器对下游劣化视而不见（fail-open）。
    let non_cancelled = [
        WorkflowError::InvalidInput("bad shape".into()),
        WorkflowError::DeadlineExceeded,
        WorkflowError::Transient("lock busy".into()),
        WorkflowError::Permanent("semantic reject".into()),
        WorkflowError::DependencyFailed("upstream".into()),
    ];
    assert_eq!(non_cancelled.len(), 5, "WorkflowError 其余变体数必须为 5");
    for error in &non_cancelled {
        assert_ne!(
            workflow_error_retry_class(error),
            RetryClass::Cancelled,
            "{error:?} 不得被分类为 Cancelled —— 真失败必须仍计入熔断失败窗口"
        );
    }
}

// ───────────────────────── 断言 2：自报取消不入窗 ─────────────────────────

/// 节点自报 `Err(WorkflowError::Cancelled)` ⇒ 熔断器**仍 Closed**，后续同 class 节点不被拒。
///
/// # WHY 用两次独立运行而非一个双节点 run
/// 自报取消走 `Commit::Halt`（停止整轮调度），故**同一 run 内最多只能有一个取消
/// 样本** —— 写成双节点 run 时第二个取消节点根本不会被派发，窗口里只有 1 个样本，
/// 达不到 `min_samples = 2`，断言会**恒绿**（假通过）。熔断窗口是 **port 级共享**
/// （`WikiShared.breaker`），跨运行累计，故两次单节点运行才能让判据真正可证伪：
/// 取消入窗 ⇒ 2/2 = 100% 熔断；取消不入窗 ⇒ 0 样本不熔断。
#[tokio::test]
async fn self_reported_cancel_does_not_enter_the_failure_window() {
    let starts = starts_recorder();
    // 策略要求 2 个失败样本才熔断：若取消入窗，2 次取消即 2/2 = 100% ⇒ 必然熔断。
    let port = port_with(Some(trip_policy()));

    run_one(&port, "cancel-1", "c1", cancelled(), 1, &starts).await;
    run_one(&port, "cancel-2", "c2", cancelled(), 1, &starts).await;

    assert_eq!(
        port.telemetry().breaker_rejections.get(),
        0,
        "自报取消不得产生熔断拒绝"
    );

    // 后续同 class 的健康节点必须仍被放行（证明 breaker 仍 Closed）。
    let after = run_one(&port, "after-cancels", "ok1", Behavior::Ok, 1, &starts).await;
    assert_eq!(
        after,
        WorkflowRunState::Succeeded,
        "取消不得把熔断器打开：若取消入窗，此刻 2/2 = 100% 已熔断，ok1 会被前置拒绝"
    );
    assert_eq!(
        port.telemetry().breaker_rejections.get(),
        0,
        "熔断器必须仍为 Closed"
    );
    assert_eq!(
        count_starts(&starts, "ok1"),
        1,
        "健康节点必须真的执行了 handler（未被熔断前置拒绝）"
    );
}

// ───────────────────────── 断言 3：取消不稀释真失败率 ─────────────────────────

/// 「先取消 + 再真失败」⇒ 失败率只按**真失败**计算。
///
/// 若取消入窗：窗口 = [失败, 失败] ⇒ 2/2 = 100% ≥ 0.5 且 samples=2 ≥ min_samples ⇒ 熔断。
/// 取消不入窗：窗口 = [失败] ⇒ samples=1 < min_samples=2 ⇒ **不**熔断。
#[tokio::test]
async fn cancel_samples_do_not_dilute_the_real_failure_rate() {
    let starts = starts_recorder();
    let port = port_with(Some(trip_policy()));

    // 运行 A：单节点自报取消（窗口贡献 0）
    run_one(&port, "run-cancel", "c1", cancelled(), 1, &starts).await;
    // 运行 B：单节点真失败（窗口贡献 1）
    run_one(
        &port,
        "run-fail",
        "f1",
        permanent("downstream down"),
        1,
        &starts,
    )
    .await;

    assert_eq!(
        port.telemetry().breaker_rejections.get(),
        0,
        "1 取消 + 1 真失败：真失败样本数不足 min_samples，不得熔断"
    );

    // 运行 C：健康节点必须仍被放行 —— 证明取消样本没有进窗口。
    let probe = run_one(&port, "run-probe", "p1", Behavior::Ok, 1, &starts).await;
    assert_eq!(
        probe,
        WorkflowRunState::Succeeded,
        "取消样本不得稀释真失败率：若取消入窗，此时 2/2 = 100% 已熔断，p1 会被前置拒绝"
    );
    assert_eq!(count_starts(&starts, "p1"), 1, "p1 必须真的执行 handler");
}

// ───────────────────────── 断言 4：默认 breaker=None 逐字等价 ─────────────────────────

/// `breaker = None`（默认）时整段 `record` 不执行 ⇒ 行为与 W-V7 **逐字等价**。
///
/// # WHY 用三个独立单节点运行
/// 自报取消走 `Commit::Halt`，会把同 run 的后继节点一并停掉；写成单 run 三节点
/// 会让 `f1` / `o1` 根本不被派发，断言「三者都执行」恒假。分三次运行才能钉住
/// 「`breaker = None` 时每个节点都照常执行、零熔断拒绝」这一回归护栏。
#[tokio::test]
async fn default_config_is_verbatim_unchanged() {
    let starts = starts_recorder();
    let port = port_with(None);
    assert!(
        WorkflowPortConfig::default().breaker.is_none(),
        "默认配置必须不带熔断器"
    );

    // 取消 / 真失败 / 成功三类节点：全部执行，零熔断拒绝。
    run_one(&port, "nb-cancel", "c1", cancelled(), 1, &starts).await;
    run_one(
        &port,
        "nb-fail",
        "f1",
        permanent("downstream down"),
        1,
        &starts,
    )
    .await;
    let ok = run_one(&port, "nb-ok", "o1", Behavior::Ok, 1, &starts).await;

    assert_eq!(
        ok,
        WorkflowRunState::Succeeded,
        "breaker=None 时成功节点必须正常收敛"
    );
    assert_eq!(
        port.telemetry().breaker_rejections.get(),
        0,
        "默认配置不得产生任何熔断拒绝"
    );
    // 无熔断 ⇒ 三个节点的 handler 全部被调用（与 W-V7 逐字等价）。
    for name in ["c1", "f1", "o1"] {
        assert_eq!(
            count_starts(&starts, name),
            1,
            "breaker=None 时节点 {name} 必须执行 handler（与 W-V7 逐字等价）"
        );
    }
}

// ───────────────────────── 断言 5：内核 drop 与自报口径一致 ─────────────────────────

/// 内核 drop 路径（`port.cancel` → 节点 future 被 drop）与自报路径在熔断面上**都不入窗**。
#[tokio::test]
async fn kernel_drop_path_and_self_report_path_agree_on_the_breaker_surface() {
    let starts = starts_recorder();
    let port = port_with(Some(trip_policy()));

    // —— 内核 drop 路径：handler 挂起后由 cancel 触发 future drop ——
    let started = Arc::new(Notify::new());
    let entered = Arc::new(AtomicBool::new(false));
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(
        WorkflowKind::WikiSearch,
        Arc::new(BlockingTask {
            kind: WorkflowKind::WikiSearch,
            started: Arc::clone(&started),
            entered: Arc::clone(&entered),
        }),
    );
    let blocked_id = NodeId::new("blocked");
    let blocked_run = port
        .submit(WorkflowSubmission {
            spec: DagSpec {
                id: DagId::new("kernel-drop"),
                nodes: vec![node("blocked", ResourceClass::Io, 1)],
            },
            inputs: HashMap::from([(blocked_id, b"blocked".to_vec())]),
            handlers,
        })
        .await
        .expect("submit 受理");

    // 等 handler 确实进入执行面，再 cancel（否则可能取消发生在派发之前）。
    tokio::time::timeout(Duration::from_secs(4), started.notified())
        .await
        .expect("阻塞 handler 必须启动");
    assert!(entered.load(Ordering::SeqCst), "handler 必须已进入执行面");
    port.cancel(blocked_run.clone()).await.expect("cancel 受理");
    assert_eq!(
        wait_terminal(&port, blocked_run).await,
        WorkflowRunState::Cancelled,
        "内核取消路径的运行终态必须为 Cancelled"
    );

    // —— 自报路径：两次独立运行，各 1 个自报取消节点 ——
    // （同一 run 内自报取消走 Commit::Halt，只可能有一个取消样本；跨运行累计
    //   才能让「取消是否入窗」在 min_samples = 2 上可证伪）
    run_one(&port, "self-report-1", "c1", cancelled(), 1, &starts).await;
    run_one(&port, "self-report-2", "c2", cancelled(), 1, &starts).await;

    // 两条路径都不入窗 ⇒ 窗口为空 ⇒ 健康节点必须仍被放行。
    assert_eq!(
        port.telemetry().breaker_rejections.get(),
        0,
        "内核 drop 与自报取消都不得计入失败窗口 ⇒ 零熔断拒绝"
    );
    let healthy = run_one(&port, "after-both", "ok1", Behavior::Ok, 1, &starts).await;
    assert_eq!(
        healthy,
        WorkflowRunState::Succeeded,
        "两条取消路径口径一致（都不入窗）⇒ 后续健康节点必须被放行"
    );
}

// ───────────────────────── 断言 6：真失败仍入窗（未误伤） ─────────────────────────

/// 五类真失败**仍**入窗 —— 分类函数不得把任何真失败误判为取消。
#[tokio::test]
async fn real_failures_still_enter_the_failure_window() {
    // 每个变体用独立 port：2 个同 class 失败样本 ⇒ 2/2 = 100% ⇒ 必须熔断。
    let variants: [VariantSample; 5] = [
        ("Transient", || WorkflowError::Transient("lock busy".into())),
        ("Permanent", || WorkflowError::Permanent("semantic".into())),
        ("DeadlineExceeded", || WorkflowError::DeadlineExceeded),
        ("InvalidInput", || {
            WorkflowError::InvalidInput("bad shape".into())
        }),
        ("DependencyFailed", || {
            WorkflowError::DependencyFailed("upstream".into())
        }),
    ];

    for (label, make) in variants {
        let starts = starts_recorder();
        let port = port_with(Some(trip_policy()));
        let run_id = port
            .submit(submission(
                "trip",
                vec![
                    node("f1", ResourceClass::Io, 1),
                    node("f2", ResourceClass::Io, 1),
                ],
                vec![
                    ("f1", vec![Behavior::Fail(make())]),
                    ("f2", vec![Behavior::Fail(make())]),
                ],
                &starts,
            ))
            .await
            .expect("submit 受理");
        wait_terminal(&port, run_id).await;

        // 熔断后同 class 的健康节点必须被前置拒绝。
        let rejected = port
            .submit(submission(
                "after-trip",
                vec![node("n1", ResourceClass::Io, 1)],
                vec![("n1", vec![Behavior::Ok])],
                &starts,
            ))
            .await
            .expect("submit 受理");
        wait_terminal(&port, rejected.clone()).await;

        let track = node_track(&port, rejected, "n1").await;
        assert_eq!(
            track.state,
            WorkflowNodeState::Failed,
            "{label}: 真失败必须仍入窗并触发熔断（未误伤）"
        );
        assert_eq!(track.attempts, 0, "{label}: 熔断拒绝必须发生在任何尝试之前");
        assert!(
            track
                .error
                .as_deref()
                .is_some_and(|error| error.contains("breaker open")),
            "{label}: 被拒节点错误面必须含稳定前缀: {:?}",
            track.error
        );
        assert_eq!(
            port.telemetry().breaker_rejections.get(),
            1,
            "{label}: 必须恰好产生 1 次熔断拒绝"
        );
        assert_eq!(
            count_starts(&starts, "n1"),
            0,
            "{label}: 被拒节点不得执行 handler"
        );
    }
}

// ───────────────────────── 断言 7：重试环 retryable 判定未被改动 ─────────────────────────

/// 分类函数**只**用于熔断窗口；重试环 `retryable` 仍是既有语义
/// （`matches!(error, Transient(_) | DeadlineExceeded)`）。
#[tokio::test]
async fn retry_ring_verdict_is_untouched_by_the_breaker_classification() {
    // —— `Cancelled` 不进重试环：max_attempts = 3，但只执行 1 次 ——
    let starts = starts_recorder();
    let port = port_with(None);
    run_one(&port, "cancel-no-retry", "c1", cancelled(), 3, &starts).await;
    assert_eq!(
        count_starts(&starts, "c1"),
        1,
        "Cancelled 不得进重试环（既有 retryable 判定：只包 Transient / DeadlineExceeded）"
    );

    // —— `Transient` 仍进重试环：max_attempts = 3 ⇒ 执行 3 次 ——
    let starts = starts_recorder();
    let port = port_with(None);
    let run_id = port
        .submit(submission(
            "transient-retries",
            vec![node("t1", ResourceClass::Io, 3)],
            vec![(
                "t1",
                vec![
                    transient("lock busy"),
                    transient("lock busy"),
                    transient("lock busy"),
                ],
            )],
            &starts,
        ))
        .await
        .expect("submit 受理");
    wait_terminal(&port, run_id).await;
    assert_eq!(
        count_starts(&starts, "t1"),
        3,
        "Transient 必须仍进重试环（既有语义不得因熔断分类而改变）"
    );

    // —— `DeadlineExceeded` 仍进重试环：max_attempts = 3 ⇒ 执行 3 次 ——
    let starts = starts_recorder();
    let port = port_with(None);
    let run_id = port
        .submit(submission(
            "deadline-retries",
            vec![node("d1", ResourceClass::Io, 3)],
            vec![(
                "d1",
                vec![
                    Behavior::Fail(WorkflowError::DeadlineExceeded),
                    Behavior::Fail(WorkflowError::DeadlineExceeded),
                    Behavior::Fail(WorkflowError::DeadlineExceeded),
                ],
            )],
            &starts,
        ))
        .await
        .expect("submit 受理");
    wait_terminal(&port, run_id).await;
    assert_eq!(
        count_starts(&starts, "d1"),
        3,
        "DeadlineExceeded 必须仍进重试环（既有语义不得因熔断分类而改变）"
    );
}
