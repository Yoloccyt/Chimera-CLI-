//! repo-wiki 工作流 per-class 失败率熔断契约测试 —— W-V7 P5 SubTask 5.4
//!
//! # 锁什么
//! 1. **默认 `breaker = None`**：行为与现状等价，大量失败也不产生任何拒绝；
//! 2. **非法策略构造即失败**（类型级 fail-closed）：`window = 0` / `min_samples = 0`
//!    / `min_samples > window` / `failure_ratio` 非有限或落在 `(0.0, 1.0]` 之外
//!    / `cooldown` 为零，全部 `Err`（`failure_ratio` 区间外取值由 proptest 覆盖）；
//! 3. **超阈值 ⇒ 后续同 class 节点被拒**（`Permanent` 且消息以 `"breaker open"`
//!    开头），`breaker_rejections` 递增；**不同 `ResourceClass` 互不影响**；
//! 4. **冷却后恢复**：探测成功即转 `Closed`，后续节点正常执行；
//! 5. **冷却后探测失败 ⇒ 重新 `Open`**（fail-closed）；
//! 6. **样本不足（`samples < min_samples`）不熔断**；
//! 7. **熔断拒绝的审计行**：状态 `"failed"`、无 `"retry_wait"` 滞留、`error_code`
//!    为 `NULL`、且**先于资源门**（被拒节点不产生 permit 等待样本）；
//! 8. **熔断拒绝不消耗 run 级重试预算**。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowNodeState, WorkflowOutput, WorkflowPort,
    WorkflowRunId, WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use prometheus_client::encoding::text::encode_registry;
use prometheus_client::registry::Registry;
use proptest::prelude::*;
use repo_wiki::workflow::breaker::{BreakerOpen, BreakerPolicy, FailureRateBreaker};
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};

/// 节点行为 —— 按输入正文（节点名）键控的脚本，按声明顺序消费。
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

/// 从文本编码里读 `<metric>_count{...resource="<label>"...}` 的样本数。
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

fn encoded_permit_wait(port: &WikiWorkflowPort) -> String {
    let mut registry = Registry::default();
    port.telemetry().register(&mut registry);
    let mut buffer = String::new();
    encode_registry(&mut buffer, &registry).expect("encode registry");
    buffer
}

fn policy(
    window: usize,
    min_samples: u32,
    failure_ratio: f64,
    cooldown: Duration,
) -> BreakerPolicy {
    BreakerPolicy::new(window, min_samples, failure_ratio, cooldown).expect("策略必须合法")
}

fn port_with(breaker: Option<BreakerPolicy>) -> WikiWorkflowPort {
    WikiWorkflowPort::in_memory(WorkflowPortConfig {
        // 单并发 ⇒ 节点串行，熔断窗口的样本顺序可判定
        max_parallel: 1,
        breaker,
        ..WorkflowPortConfig::default()
    })
}

// ───────────────────────── 策略校验（类型级 fail-closed） ─────────────────────────

#[test]
fn default_config_has_no_breaker() {
    assert!(
        WorkflowPortConfig::default().breaker.is_none(),
        "默认必须为 None（与重构前逐字等价）"
    );
}

#[test]
fn invalid_policies_are_rejected_at_construction() {
    let cooldown = Duration::from_secs(1);
    assert!(
        BreakerPolicy::new(0, 1, 0.5, cooldown).is_err(),
        "window = 0 必须拒绝"
    );
    assert!(
        BreakerPolicy::new(4, 0, 0.5, cooldown).is_err(),
        "min_samples = 0 必须拒绝"
    );
    assert!(
        BreakerPolicy::new(4, 5, 0.5, cooldown).is_err(),
        "min_samples > window 必须拒绝"
    );
    for ratio in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        0.0,
        -0.0,
        -0.5,
        1.5,
    ] {
        assert!(
            BreakerPolicy::new(4, 2, ratio, cooldown).is_err(),
            "failure_ratio = {ratio} 必须拒绝"
        );
    }
    assert!(
        BreakerPolicy::new(4, 2, 0.5, Duration::ZERO).is_err(),
        "cooldown 为零必须拒绝"
    );
    assert!(
        BreakerPolicy::new(4, 2, 1.0, cooldown).is_ok(),
        "failure_ratio = 1.0 是闭区间上界，必须合法"
    );
}

#[test]
fn config_validate_accepts_a_legal_breaker_policy() {
    WorkflowPortConfig {
        breaker: Some(policy(4, 2, 0.5, Duration::from_secs(1))),
        ..WorkflowPortConfig::default()
    }
    .validate()
    .expect("合法策略必须通过 validate");

    WorkflowPortConfig {
        breaker: None,
        ..WorkflowPortConfig::default()
    }
    .validate()
    .expect("None 必须通过 validate");
}

proptest! {
    /// `failure_ratio` 合法性边界：闭开区间 `(0.0, 1.0]`，且必须有限。
    #[test]
    fn failure_ratio_boundary_is_exactly_the_half_open_interval(ratio in any::<f64>()) {
        let expected_ok = ratio.is_finite() && ratio > 0.0 && ratio <= 1.0;
        let actual = BreakerPolicy::new(4, 2, ratio, Duration::from_secs(1)).is_ok();
        prop_assert_eq!(actual, expected_ok, "failure_ratio = {}", ratio);
    }

    /// 区间内的任意取值必须全部可构造（防「校验比语义更严」）。
    #[test]
    fn failure_ratio_inside_the_interval_is_always_accepted(basis_points in 1u32..=10_000u32) {
        let ratio = f64::from(basis_points) / 10_000.0;
        prop_assert!(
            BreakerPolicy::new(8, 2, ratio, Duration::from_secs(1)).is_ok(),
            "failure_ratio = {} 落在 (0.0, 1.0] 内，必须可构造",
            ratio
        );
    }
}

// ───────────────────────── 熔断器状态机（直接单测） ─────────────────────────

#[test]
fn breaker_open_display_starts_with_the_stable_prefix() {
    let breaker = FailureRateBreaker::new(policy(4, 2, 0.5, Duration::from_secs(60)));
    breaker.record(ResourceClass::Io, false);
    breaker.record(ResourceClass::Io, false);
    let open: BreakerOpen = breaker
        .check(ResourceClass::Io)
        .expect_err("超阈值后必须拒绝");
    let rendered = open.to_string();
    assert!(
        rendered.starts_with("breaker open"),
        "Display 必须以稳定前缀开头: {rendered}"
    );
    assert!(rendered.contains("io"), "必须含 resource 线名: {rendered}");
    assert!(
        rendered.contains("2/2"),
        "必须含 failures/samples: {rendered}"
    );
    assert!(rendered.contains("1.000"), "必须含失败率: {rendered}");
    assert_eq!(open.resource, ResourceClass::Io);
    assert_eq!(open.failures, 2);
    assert_eq!(open.samples, 2);
    assert_eq!(open.window, 4);
    assert_eq!(open.cooldown, Duration::from_secs(60));
}

#[test]
fn breaker_is_per_class_and_half_open_is_fail_closed() {
    let breaker = FailureRateBreaker::new(policy(2, 2, 0.5, Duration::from_millis(50)));
    breaker.record(ResourceClass::Io, false);
    breaker.record(ResourceClass::Io, false);
    assert!(
        breaker.check(ResourceClass::Io).is_err(),
        "Io 超阈值后必须拒绝"
    );
    assert!(
        breaker.check(ResourceClass::DbRead).is_ok(),
        "不同 ResourceClass 不得受影响（per-class 隔离）"
    );

    std::thread::sleep(Duration::from_millis(150));
    assert!(
        breaker.check(ResourceClass::Io).is_ok(),
        "冷却后必须放行一个探测"
    );
    assert!(
        breaker.check(ResourceClass::Io).is_err(),
        "探测在飞期间必须 fail-closed（不得并发放行第二个探测）"
    );

    breaker.record(ResourceClass::Io, true);
    assert!(
        breaker.check(ResourceClass::Io).is_ok(),
        "探测成功必须转 Closed"
    );
    assert_eq!(breaker.policy().window(), 2);
    assert_eq!(breaker.policy().min_samples(), 2);
    assert_eq!(breaker.policy().failure_ratio(), 0.5);
    assert_eq!(breaker.policy().cooldown(), Duration::from_millis(50));
}

#[test]
fn probe_failure_reopens_the_breaker() {
    let breaker = FailureRateBreaker::new(policy(2, 2, 0.5, Duration::from_millis(50)));
    breaker.record(ResourceClass::Io, false);
    breaker.record(ResourceClass::Io, false);
    std::thread::sleep(Duration::from_millis(150));
    assert!(breaker.check(ResourceClass::Io).is_ok(), "冷却后放行探测");
    breaker.record(ResourceClass::Io, false);
    assert!(
        breaker.check(ResourceClass::Io).is_err(),
        "探测失败必须重新 Open（fail-closed）"
    );
}

// ───────────────────────── 端口级集成 ─────────────────────────

#[tokio::test]
async fn default_config_never_rejects_even_under_mass_failures() {
    let starts = starts_recorder();
    let port = port_with(None);
    let names = ["f0", "f1", "f2", "f3", "f4", "f5"];
    let nodes: Vec<NodeSpec> = names
        .iter()
        .map(|name| node(name, ResourceClass::Io, 2))
        .collect();
    let behaviors: Vec<(&str, Vec<Behavior>)> = names
        .iter()
        .map(|name| {
            (
                *name,
                vec![transient("downstream down"), transient("downstream down")],
            )
        })
        .collect();

    let run_id = port
        .submit(submission("no-breaker", nodes, behaviors, &starts))
        .await
        .expect("submit 受理");
    assert_eq!(wait_terminal(&port, run_id).await, WorkflowRunState::Failed);
    assert_eq!(
        starts_of(&starts).len(),
        12,
        "默认无熔断 ⇒ 6 节点 × 2 次尝试全部执行"
    );
    assert_eq!(
        port.telemetry().breaker_rejections.get(),
        0,
        "默认配置不得产生任何熔断拒绝"
    );
}

#[tokio::test]
async fn threshold_trips_and_rejects_only_the_affected_class() {
    let starts = starts_recorder();
    let port = port_with(Some(policy(4, 2, 0.5, Duration::from_secs(60))));

    // 第一轮：两个 Io 节点各失败一次 ⇒ samples = 2、failures = 2 ⇒ 超阈值
    let first = port
        .submit(submission(
            "trip",
            vec![
                node("io1", ResourceClass::Io, 1),
                node("io2", ResourceClass::Io, 1),
            ],
            vec![
                ("io1", vec![permanent("downstream down")]),
                ("io2", vec![permanent("downstream down")]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(wait_terminal(&port, first).await, WorkflowRunState::Failed);
    assert_eq!(port.telemetry().breaker_rejections.get(), 0);

    let io_samples_before = histogram_count(
        &encoded_permit_wait(&port),
        "wiki_workflow_permit_wait_ms",
        "io",
    );

    // 第二轮：同 class 节点被拒（且先于资源门 ⇒ 不产生 permit 等待样本）；
    // 另一 class 节点不受影响。
    let second = port
        .submit(submission(
            "after-trip",
            vec![
                node("io3", ResourceClass::Io, 1),
                node("db1", ResourceClass::DbRead, 1),
            ],
            vec![("io3", vec![Behavior::Ok]), ("db1", vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, second.clone()).await,
        WorkflowRunState::Partial
    );

    let rejected = node_track(&port, second.clone(), "io3").await;
    assert_eq!(rejected.state, WorkflowNodeState::Failed);
    assert_eq!(rejected.attempts, 0, "熔断拒绝发生在任何尝试之前");
    assert!(
        rejected
            .error
            .as_deref()
            .is_some_and(|error| error.contains("breaker open")),
        "被拒节点错误面必须含稳定前缀: {:?}",
        rejected.error
    );
    assert_eq!(
        port.telemetry().breaker_rejections.get(),
        1,
        "熔断拒绝计数必须为 1"
    );

    let healthy = node_track(&port, second, "db1").await;
    assert_eq!(
        healthy.state,
        WorkflowNodeState::Succeeded,
        "不同 ResourceClass 不得被误伤"
    );

    let io_samples_after = histogram_count(
        &encoded_permit_wait(&port),
        "wiki_workflow_permit_wait_ms",
        "io",
    );
    assert_eq!(
        io_samples_after, io_samples_before,
        "熔断判定必须先于资源门：被拒节点不得产生 permit 等待样本"
    );
    assert!(
        !starts_of(&starts).contains(&"io3".to_string()),
        "被拒节点不得执行 handler"
    );
}

#[tokio::test]
async fn cooldown_then_successful_probe_closes_the_breaker() {
    let starts = starts_recorder();
    let port = port_with(Some(policy(4, 2, 0.5, Duration::from_millis(30))));

    let trip = port
        .submit(submission(
            "trip",
            vec![
                node("io1", ResourceClass::Io, 1),
                node("io2", ResourceClass::Io, 1),
            ],
            vec![
                ("io1", vec![permanent("downstream down")]),
                ("io2", vec![permanent("downstream down")]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(wait_terminal(&port, trip).await, WorkflowRunState::Failed);

    tokio::time::sleep(Duration::from_millis(120)).await;

    let probe = port
        .submit(submission(
            "probe",
            vec![node("probe", ResourceClass::Io, 1)],
            vec![("probe", vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, probe.clone()).await,
        WorkflowRunState::Succeeded,
        "冷却后探测成功必须放行"
    );

    let after = port
        .submit(submission(
            "after",
            vec![node("after", ResourceClass::Io, 1)],
            vec![("after", vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, after).await,
        WorkflowRunState::Succeeded,
        "探测成功后必须转 Closed，后续节点正常执行"
    );
    assert_eq!(
        port.telemetry().breaker_rejections.get(),
        0,
        "整条恢复路径不得产生拒绝"
    );
}

#[tokio::test]
async fn cooldown_then_failed_probe_reopens_the_breaker() {
    let starts = starts_recorder();
    // 冷却取 800ms：探测失败后必须**在冷却内**再提交一次才能观察到「重新 Open」，
    // 冷却太短会与提交/派发的固有延迟赛跑。
    let port = port_with(Some(policy(4, 2, 0.5, Duration::from_millis(800))));

    let trip = port
        .submit(submission(
            "trip",
            vec![
                node("io1", ResourceClass::Io, 1),
                node("io2", ResourceClass::Io, 1),
            ],
            vec![
                ("io1", vec![permanent("downstream down")]),
                ("io2", vec![permanent("downstream down")]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(wait_terminal(&port, trip).await, WorkflowRunState::Failed);

    tokio::time::sleep(Duration::from_millis(1_000)).await;

    let probe = port
        .submit(submission(
            "probe",
            vec![node("probe", ResourceClass::Io, 1)],
            vec![("probe", vec![permanent("still down")])],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, probe).await,
        WorkflowRunState::Failed,
        "探测失败本身是节点失败"
    );

    let next = port
        .submit(submission(
            "next",
            vec![node("next", ResourceClass::Io, 1)],
            vec![("next", vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, next.clone()).await,
        WorkflowRunState::Failed
    );
    let track = node_track(&port, next, "next").await;
    assert_eq!(track.attempts, 0, "探测失败后必须重新 Open（fail-closed）");
    assert!(
        track
            .error
            .as_deref()
            .is_some_and(|error| error.contains("breaker open")),
        "重新 Open 后的节点必须被拒: {:?}",
        track.error
    );
    assert_eq!(port.telemetry().breaker_rejections.get(), 1);
}

#[tokio::test]
async fn insufficient_samples_do_not_trip_the_breaker() {
    let starts = starts_recorder();
    let port = port_with(Some(policy(8, 6, 0.5, Duration::from_secs(60))));

    let trip = port
        .submit(submission(
            "below-min",
            vec![
                node("io1", ResourceClass::Io, 1),
                node("io2", ResourceClass::Io, 1),
                node("io3", ResourceClass::Io, 1),
            ],
            vec![
                ("io1", vec![permanent("downstream down")]),
                ("io2", vec![permanent("downstream down")]),
                ("io3", vec![permanent("downstream down")]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(wait_terminal(&port, trip).await, WorkflowRunState::Failed);

    let next = port
        .submit(submission(
            "still-open-for-business",
            vec![node("io4", ResourceClass::Io, 1)],
            vec![("io4", vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, next).await,
        WorkflowRunState::Succeeded,
        "samples < min_samples 时不得熔断"
    );
    assert_eq!(port.telemetry().breaker_rejections.get(), 0);
}

#[tokio::test]
async fn rejection_audit_row_is_failed_without_retry_wait_and_without_error_code() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port = WikiWorkflowPort::open(
        &dir.path().join("wiki.db"),
        WorkflowPortConfig {
            max_parallel: 1,
            breaker: Some(policy(4, 2, 0.5, Duration::from_secs(60))),
            ..WorkflowPortConfig::default()
        },
    )
    .expect("open");
    let starts = starts_recorder();

    let trip = port
        .submit(submission(
            "trip",
            vec![
                node("io1", ResourceClass::Io, 3),
                node("io2", ResourceClass::Io, 3),
            ],
            vec![
                ("io1", vec![permanent("downstream down")]),
                ("io2", vec![permanent("downstream down")]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(wait_terminal(&port, trip).await, WorkflowRunState::Failed);

    let rejected = port
        .submit(submission(
            "rejected",
            vec![node("io3", ResourceClass::Io, 3)],
            vec![("io3", vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, rejected.clone()).await,
        WorkflowRunState::Failed
    );
    port.flush_audit().await.expect("audit flush");

    let connection = rusqlite::Connection::open(dir.path().join("wiki.db")).expect("conn");
    let rows: Vec<(String, u32, Option<String>, Option<String>)> = {
        let mut statement = connection
            .prepare(
                "SELECT state, attempts, error, error_code FROM workflow_node_audit
                 WHERE run_id = ?1 ORDER BY seq",
            )
            .expect("prepare");
        statement
            .query_map([rejected.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    };

    assert_eq!(rows.len(), 1, "熔断拒绝只允许一行终态审计: {rows:?}");
    assert_eq!(rows[0].0, "failed", "状态必须为 failed");
    assert_eq!(rows[0].1, 0, "attempts 必须为 0（从未执行 handler）");
    assert!(
        rows[0]
            .2
            .as_deref()
            .is_some_and(|error| error.starts_with("breaker open")),
        "审计行错误面必须以稳定前缀开头: {:?}",
        rows[0].2
    );
    assert_eq!(
        rows[0].3, None,
        "适配层合成失败无 WikiError 归因 ⇒ error_code 必须为 NULL"
    );
}

#[tokio::test]
async fn rejection_does_not_consume_the_retry_budget() {
    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_parallel: 1,
        max_retry_budget: 1,
        breaker: Some(policy(4, 2, 0.5, Duration::from_secs(60))),
        ..WorkflowPortConfig::default()
    });

    let trip = port
        .submit(submission(
            "trip",
            vec![
                node("io1", ResourceClass::Io, 1),
                node("io2", ResourceClass::Io, 1),
            ],
            vec![
                ("io1", vec![permanent("downstream down")]),
                ("io2", vec![permanent("downstream down")]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(wait_terminal(&port, trip).await, WorkflowRunState::Failed);

    let second = port
        .submit(submission(
            "rejected-plus-retrier",
            vec![
                node("io3", ResourceClass::Io, 3),
                node("retrier", ResourceClass::DbRead, 3),
            ],
            vec![
                ("io3", vec![Behavior::Ok]),
                ("retrier", vec![transient("lock busy"), Behavior::Ok]),
            ],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, second.clone()).await,
        WorkflowRunState::Partial
    );

    let rejected = node_track(&port, second.clone(), "io3").await;
    assert_eq!(rejected.state, WorkflowNodeState::Failed);
    assert_eq!(rejected.attempts, 0);

    let retrier = node_track(&port, second, "retrier").await;
    assert_eq!(
        retrier.state,
        WorkflowNodeState::Succeeded,
        "熔断拒绝不得消耗预算 ⇒ retrier 仍可用那 1 次重试"
    );
    assert_eq!(retrier.attempts, 2);
    assert_eq!(
        port.telemetry().retry_budget_exhausted.get(),
        0,
        "熔断拒绝不得触发预算耗尽"
    );
    assert_eq!(port.telemetry().breaker_rejections.get(), 1);
}
