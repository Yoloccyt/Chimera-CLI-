//! 共享 DAG 内核契约测试 — x-23 Task 9 Step 1/2/7
//!
//! # 锁什么
//! 1. **图校验**:环/重复 ID/悬空边 100% 拒绝(gqep 既有拒绝语义的内核化);
//! 2. **线性化**:派发序尊重每条边、每节点恰好一次、永不 stall(proptest);
//! 3. **并发上限**:`max_parallel` 在飞峰值钳制 + 1000 节点有界内存;
//! 4. **取消**:在飞 future 随循环退出 drop,不遗留 async 子任务;
//! 5. **失败传播**:只阻塞依赖节点,无关分支继续(`PropagateFailure` 闭包);
//!    fail-soft 模式(gqep 语义)后继照跑;
//! 6. **优先级 + 防饥饿**:高优先级先派发;等待超时提升一级可翻转次序;
//! 7. **绝对 deadline**:超时节点折叠 `Deadline`,运行收敛 `TimedOut`。
//!
//! # 取消退出的双形态说明
//! 取消与在飞 select 存在良性竞态:派发顶先命中 → `Cancelled`;
//! 在飞先命中取消臂 → 该节点以 `Cancelled` 终止提交(驱动方可返回 `Halt`),
//! 退出态为 `Completed`。两者都是合法收敛,断言均按双形态写;
//! 不变量是**门禁释放后不得再有任何完成事件**(无泄漏)。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_compute::workflow::{
    run_dag, BoxFuture, Commit, DagBuildError, DagConfig, DagDriver, DagExit, DagGraph, DagNode,
    ReadyEdit, ReadyOrderKind, Termination,
};
use proptest::prelude::*;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// 节点脚本 — 测试驱动的执行行为
#[derive(Debug, Clone)]
enum Script {
    /// 立即成功
    Ok(String),
    /// 立即失败(错误文本)
    Err(String),
    /// 睡眠后成功
    SleepThenOk(Duration, String),
    /// 取门禁信号量后成功(可挂起节点,用于取消观测)
    Gate(Arc<Semaphore>, String),
}

/// 执行轨迹 — start/finish 事件 + 在飞峰值
#[derive(Clone, Default)]
struct Trace {
    events: Arc<Mutex<Vec<(String, String)>>>,
    current: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl Trace {
    fn record(&self, kind: &str, id: &str) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push((kind.to_string(), id.to_string()));
        }
    }

    fn order(&self, kind: &str) -> Vec<String> {
        self.events
            .lock()
            .map(|guard| {
                guard
                    .iter()
                    .filter(|(event, _)| event == kind)
                    .map(|(_, id)| id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn seen(&self, kind: &str, id: &str) -> bool {
        self.order(kind).iter().any(|seen| seen == id)
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    /// 在飞计数守卫:构造 +1/drop -1,峰值 fetch_max(&self 内部克隆,Trace 全 Arc)
    fn guard(&self) -> TraceGuard {
        let current = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(current, Ordering::SeqCst);
        TraceGuard {
            trace: self.clone(),
        }
    }
}

struct TraceGuard {
    trace: Trace,
}

impl Drop for TraceGuard {
    fn drop(&mut self) {
        self.trace.current.fetch_sub(1, Ordering::SeqCst);
    }
}

struct KShared {
    trace: Trace,
}

/// 记账面
#[derive(Default)]
struct KState {
    outcomes: HashMap<String, Result<String, String>>,
    skipped: Vec<String>,
    /// true = L5 语义(失败传播);false = gqep fail-soft(后继照跑)
    propagate_failure: bool,
}

struct KDriver;

impl<'a> DagDriver<'a, String, Script, String, String> for KDriver {
    type Fut = BoxFuture<'a, Termination<String, String>>;
    type Shared = KShared;
    type State = KState;

    fn pick(
        _shared: &'a Self::Shared,
        _state: &mut Self::State,
        ready: &mut ReadyEdit<'_>,
        _in_flight: usize,
    ) -> Option<usize> {
        ready.pop()
    }

    fn admit(
        _shared: &'a Self::Shared,
        _state: &mut Self::State,
        _idx: usize,
        _node: &'a DagNode<String, Script>,
        _in_flight: usize,
    ) -> Result<bool, String> {
        Ok(false)
    }

    fn execute(
        shared: &'a Self::Shared,
        _state: &mut Self::State,
        _idx: usize,
        node: &'a DagNode<String, Script>,
    ) -> Self::Fut {
        let id = node.id.clone();
        let script = node.data.clone();
        let trace = shared.trace.clone();
        Box::pin(async move {
            let _guard = trace.guard();
            trace.record("start", &id);
            let value = match script {
                Script::Ok(v) => v,
                Script::Err(e) => {
                    trace.record("finish", &id);
                    return Termination::Completed(Err(e));
                }
                Script::SleepThenOk(duration, v) => {
                    tokio::time::sleep(duration).await;
                    v
                }
                Script::Gate(sem, v) => {
                    // 取消即 future drop,获取等待随之中断(无泄漏语义)
                    if sem.acquire().await.is_err() {
                        trace.record("finish", &id);
                        return Termination::Completed(Err("gate closed".to_string()));
                    }
                    v
                }
            };
            trace.record("finish", &id);
            Termination::Completed(Ok(value))
        })
    }

    fn commit(
        _shared: &'a Self::Shared,
        state: &mut Self::State,
        node: &'a DagNode<String, Script>,
        result: Termination<String, String>,
        _completed_before: usize,
    ) -> Commit<String, String> {
        let id = node.id.clone();
        let outcome = match result {
            Termination::Completed(outcome) => outcome,
            Termination::Deadline => Err("deadline".to_string()),
            Termination::Cancelled => {
                state.outcomes.insert(id, Err("cancelled".to_string()));
                return Commit::Halt;
            }
        };
        let failed = outcome.is_err();
        state.outcomes.insert(id, outcome);
        if failed && state.propagate_failure {
            Commit::PropagateFailure
        } else {
            Commit::Advance
        }
    }

    fn blocked(
        _shared: &'a Self::Shared,
        state: &mut Self::State,
        remaining: &[&'a DagNode<String, Script>],
    ) {
        for node in remaining {
            state.skipped.push(node.id.clone());
        }
    }
}

/// 组装一次同步运行(current-thread runtime,确定性调度)
fn run(
    nodes: Vec<(String, Script, u8)>,
    edges: &[(String, String)],
    order: ReadyOrderKind,
    cfg: DagConfig,
    propagate_failure: bool,
) -> (
    Result<nexus_compute::workflow::DagReport<String, String>, DagBuildError<String>>,
    KState,
    Trace,
) {
    let ids: Vec<String> = nodes.iter().map(|(id, _, _)| id.clone()).collect();
    let priorities: Vec<u8> = nodes.iter().map(|(_, _, p)| *p).collect();
    let dag_nodes: Vec<DagNode<String, Script>> = nodes
        .into_iter()
        .map(|(id, script, _)| DagNode { id, data: script })
        .collect();
    let edge_pairs: Vec<(String, String)> = edges.to_vec();
    let trace = Trace::default();
    let shared = KShared {
        trace: trace.clone(),
    };
    let mut state = KState {
        propagate_failure,
        ..KState::default()
    };
    let built = DagGraph::build(&ids, &edge_pairs, order, &priorities);
    let report = match built {
        Ok(graph) => {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            Ok(
                rt.block_on(run_dag::<String, Script, String, String, KDriver>(
                    graph, &dag_nodes, &shared, &mut state, cfg,
                )),
            )
        }
        Err(e) => Err(e),
    };
    (report, state, trace)
}

/// 便捷:&str 字面量组装
fn run_str(
    nodes: Vec<(&str, Script, u8)>,
    edges: &[(&str, &str)],
    order: ReadyOrderKind,
    cfg: DagConfig,
    propagate_failure: bool,
) -> (
    Result<nexus_compute::workflow::DagReport<String, String>, DagBuildError<String>>,
    KState,
    Trace,
) {
    run(
        nodes
            .into_iter()
            .map(|(id, script, p)| (id.to_string(), script, p))
            .collect(),
        &edges
            .iter()
            .map(|(from, to)| (from.to_string(), to.to_string()))
            .collect::<Vec<_>>(),
        order,
        cfg,
        propagate_failure,
    )
}

#[test]
fn build_rejects_duplicate_unknown_and_cycle() {
    // 重复 ID
    let ids = vec!["a".to_string(), "a".to_string()];
    let err = DagGraph::build(&ids, &[], ReadyOrderKind::Fifo, &[]).expect_err("重复 ID 必须拒绝");
    assert_eq!(err, DagBuildError::DuplicateNodeId("a".to_string()));

    // 悬空边
    let ids = vec!["a".to_string()];
    let edges = vec![("a".to_string(), "ghost".to_string())];
    let err = DagGraph::build(&ids, &edges, ReadyOrderKind::Fifo, &[]).expect_err("悬空边必须拒绝");
    assert_eq!(err, DagBuildError::UnknownNode("ghost".to_string()));

    // 环
    let ids = vec!["a".to_string(), "b".to_string()];
    let edges = vec![
        ("a".to_string(), "b".to_string()),
        ("b".to_string(), "a".to_string()),
    ];
    let err = DagGraph::build(&ids, &edges, ReadyOrderKind::Fifo, &[]).expect_err("环必须拒绝");
    assert_eq!(err, DagBuildError::Cycle);
}

#[test]
fn duplicate_edges_dispatch_node_once() {
    // p→q 两条重复边:remaining 按出现次数计数,q 必须恰好派发一次
    let (report, state, trace) = run_str(
        vec![
            ("p", Script::Ok("p".into()), 0),
            ("q", Script::Ok("q".into()), 0),
        ],
        &[("p", "q"), ("p", "q")],
        ReadyOrderKind::Fifo,
        DagConfig {
            max_parallel: 4,
            ..DagConfig::default()
        },
        false,
    );
    let report = report.expect("构建成功");
    assert_eq!(report.exit, DagExit::Completed);
    assert_eq!(report.completed, 2);
    assert_eq!(trace.order("start"), vec!["p", "q"]);
    assert!(state.outcomes["q"].is_ok());
}

#[test]
fn max_parallel_bounds_in_flight_peak() {
    let nodes: Vec<(String, Script, u8)> = (0..16)
        .map(|i| {
            (
                format!("n{i}"),
                Script::SleepThenOk(Duration::from_millis(30), i.to_string()),
                0,
            )
        })
        .collect();
    let (report, state, trace) = run(
        nodes,
        &[],
        ReadyOrderKind::Fifo,
        DagConfig {
            max_parallel: 4,
            ..DagConfig::default()
        },
        false,
    );
    let report = report.expect("构建成功");
    assert_eq!(report.exit, DagExit::Completed);
    assert_eq!(report.completed, 16);
    assert!(trace.peak() <= 4, "在飞峰值 {} 必须 ≤ 4", trace.peak());
    assert_eq!(state.outcomes.len(), 16);
}

#[test]
fn thousand_node_wide_dag_completes_with_bounded_memory() {
    // 1000 节点宽 DAG:在飞窗口有界 ⇒ 峰值内存不随节点数增长
    let nodes: Vec<(String, Script, u8)> = (0..1000)
        .map(|i| (format!("n{i}"), Script::Ok(i.to_string()), 0))
        .collect();
    let (report, state, trace) = run(
        nodes,
        &[],
        ReadyOrderKind::Fifo,
        DagConfig {
            max_parallel: 8,
            ..DagConfig::default()
        },
        false,
    );
    let report = report.expect("构建成功");
    assert_eq!(report.exit, DagExit::Completed);
    assert_eq!(report.completed, 1000);
    assert!(
        trace.peak() <= 8,
        "1000 节点在飞峰值 {} 必须 ≤ 8",
        trace.peak()
    );
    assert_eq!(state.outcomes.len(), 1000);
}

#[tokio::test]
async fn cancel_exits_and_drops_gated_inflight_without_leak() {
    let gate = Arc::new(Semaphore::new(0));
    let cancel = CancellationToken::new();
    let ids: Vec<String> = vec!["g1".into(), "g2".into(), "free".into()];
    let dag_nodes: Vec<DagNode<String, Script>> = vec![
        DagNode {
            id: "g1".into(),
            data: Script::Gate(Arc::clone(&gate), "g1".into()),
        },
        DagNode {
            id: "g2".into(),
            data: Script::Gate(Arc::clone(&gate), "g2".into()),
        },
        DagNode {
            id: "free".into(),
            data: Script::Ok("free".into()),
        },
    ];
    let trace = Trace::default();
    let shared = KShared {
        trace: trace.clone(),
    };
    let mut state = KState::default();

    let task = tokio::spawn({
        let cancel = cancel.clone();
        let ids = ids.clone();
        async move {
            let graph = DagGraph::build(&ids, &[], ReadyOrderKind::Fifo, &[]).expect("构建");
            let report = run_dag::<String, Script, String, String, KDriver>(
                graph,
                &dag_nodes,
                &shared,
                &mut state,
                DagConfig {
                    max_parallel: 8,
                    cancel: Some(cancel),
                    ..DagConfig::default()
                },
            )
            .await;
            (report, state)
        }
    });

    // 等 free 提交、两个门禁节点都挂起在获取上
    for _ in 0..128 {
        if trace.seen("finish", "free") && trace.seen("start", "g1") && trace.seen("start", "g2") {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(trace.seen("start", "g1") && trace.seen("start", "g2"));
    cancel.cancel();
    let (report, state) = tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .expect("取消后运行必须收敛(不挂死)")
        .expect("任务 join");

    // 双形态:派发顶先命中 → Cancelled;在飞先命中 → 该节点 Cancelled 提交后 Halt(Completed)
    let exit_ok =
        matches!(report.exit, DagExit::Cancelled { .. }) || report.exit == DagExit::Completed;
    assert!(
        exit_ok,
        "退出态必须 Cancelled/Completed 双形态之一: {:?}",
        report.exit
    );
    assert!(report.completed >= 1, "free 必须已提交");
    // 不变量:free 成功;门禁节点无论被 drop 还是以 Cancelled 提交,都不得有 finish
    assert_eq!(state.outcomes.get("free"), Some(&Ok("free".to_string())));
    assert!(!trace.seen("finish", "g1"), "g1 不得有完成事件");
    assert!(!trace.seen("finish", "g2"), "g2 不得有完成事件");
    // 释放门禁:若循环已退出,不得再有任何完成事件(无泄漏)
    gate.add_permits(8);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !trace.seen("finish", "g1"),
        "释放门禁后出现 g1 finish = 在飞 future 泄漏"
    );
    assert!(
        !trace.seen("finish", "g2"),
        "释放门禁后出现 g2 finish = 在飞 future 泄漏"
    );
}

#[test]
fn failure_propagates_only_to_dependents() {
    // a(失败) → b → d;c(成功) → d;e 独立无关分支。
    // d 有双前驱:一条经失败路径(b) ⇒ d 必须被跳过;c/e 无关 ⇒ 必须继续。
    let (report, state, trace) = run_str(
        vec![
            ("a", Script::Err("boom".into()), 0),
            ("b", Script::Ok("b".into()), 0),
            ("c", Script::Ok("c".into()), 0),
            ("d", Script::Ok("d".into()), 0),
            ("e", Script::Ok("e".into()), 0),
        ],
        &[("a", "b"), ("b", "d"), ("c", "d")],
        ReadyOrderKind::Fifo,
        DagConfig {
            max_parallel: 8,
            ..DagConfig::default()
        },
        true,
    );
    let report = report.expect("构建成功");
    assert_eq!(report.exit, DagExit::Completed);
    // 提交数 = a(失败) + c + e;b/d 被跳过
    assert_eq!(report.completed, 3);
    // 无关分支继续:c(独立来源)与 e(独立)必须执行
    assert!(trace.seen("finish", "c"), "无关分支 c 必须继续");
    assert!(trace.seen("finish", "e"), "无关分支 e 必须继续");
    assert!(!trace.seen("start", "b"), "失败节点的依赖 b 必须被跳过");
    assert!(!trace.seen("start", "d"), "传递依赖 d 必须被跳过");
    assert!(state.skipped.contains(&"b".to_string()));
    assert!(state.skipped.contains(&"d".to_string()));
    assert!(state.outcomes["a"].is_err());
    assert!(state.outcomes["c"].is_ok());
    assert!(state.outcomes["e"].is_ok());
}

#[test]
fn fail_soft_failure_still_runs_dependents() {
    // gqep 语义:节点失败折叠为结果,后继照常调度
    let (report, _state, trace) = run_str(
        vec![
            ("a", Script::Err("boom".into()), 0),
            ("b", Script::Ok("b".into()), 0),
        ],
        &[("a", "b")],
        ReadyOrderKind::Fifo,
        DagConfig {
            max_parallel: 4,
            ..DagConfig::default()
        },
        false,
    );
    let report = report.expect("构建成功");
    assert_eq!(report.exit, DagExit::Completed);
    assert_eq!(report.completed, 2);
    assert!(trace.seen("finish", "b"), "fail-soft:后继 b 必须照常执行");
}

#[test]
fn priority_queue_dispatches_high_first() {
    let (report, _state, trace) = run_str(
        vec![
            ("lo", Script::Ok("lo".into()), 0),
            ("hi", Script::Ok("hi".into()), 3),
        ],
        &[],
        ReadyOrderKind::Priority {
            aging_tick_threshold: None,
        },
        DagConfig {
            max_parallel: 1,
            ..DagConfig::default()
        },
        false,
    );
    let report = report.expect("构建成功");
    assert_eq!(report.exit, DagExit::Completed);
    assert_eq!(trace.order("start"), vec!["hi", "lo"], "高优先级必须先派发");
}

#[test]
fn aging_promotes_starved_node_over_same_priority_arrival() {
    // m1(Medium) → m2(Medium);l(Low) 与 m1 同时就绪,aging 阈值=1
    // 无老化:m1 → m2 → l(m2=Medium > l=Low,故 m2 先)
    // 有老化:l 等待 ≥1 轮后升为 Medium,与 m2 平级——入队更早者(l)先出
    let shape = |aging: Option<u64>| {
        run_str(
            vec![
                ("m1", Script::Ok("m1".into()), 1),
                ("l", Script::Ok("l".into()), 0),
                ("m2", Script::Ok("m2".into()), 1),
            ],
            &[("m1", "m2")],
            ReadyOrderKind::Priority {
                aging_tick_threshold: aging,
            },
            DagConfig {
                max_parallel: 1,
                ..DagConfig::default()
            },
            false,
        )
    };
    let (report, _, trace) = shape(Some(1));
    assert!(report.is_ok());
    assert_eq!(
        trace.order("start"),
        vec!["m1", "l", "m2"],
        "等待超时提升一级后,l(入队更早)应翻转先于 m2"
    );
    let (report, _, trace) = shape(None);
    assert!(report.is_ok());
    assert_eq!(
        trace.order("start"),
        vec!["m1", "m2", "l"],
        "对照(无老化):m2 保持 Medium 优先,l 最后"
    );
}

#[test]
fn absolute_deadline_times_out_slow_node() {
    let (report, _state, trace) = run_str(
        vec![(
            "slow",
            Script::SleepThenOk(Duration::from_secs(10), "slow".into()),
            0,
        )],
        &[],
        ReadyOrderKind::Fifo,
        DagConfig::with_timeout(Duration::from_millis(50)),
        false,
    );
    let report = report.expect("构建成功");
    assert!(
        matches!(report.exit, DagExit::TimedOut { .. }),
        "慢节点必须触发 TimedOut: {:?}",
        report.exit
    );
    // 慢节点自身经 Deadline 折叠提交(Advance),派发顶在下轮收敛
    assert_eq!(report.completed, 1);
    assert!(trace.seen("start", "slow"));
    assert!(!trace.seen("finish", "slow"), "超时节点不得正常完成");
}

// ===== 线性化 proptest =====

const PROP_NODES: usize = 8;

fn prop_names() -> Vec<String> {
    (0..PROP_NODES).map(|i| format!("n{i}")).collect()
}

fn edge_strategy() -> impl Strategy<Value = Vec<(usize, usize)>> {
    proptest::collection::vec((0usize..PROP_NODES, 0usize..PROP_NODES), 0..20)
        .prop_map(|edges| edges.into_iter().filter(|(from, to)| from < to).collect())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// 派发序是 DAG 偏序的一条线性化:每节点恰好一次 start/finish,
    /// 每条边的起点 start 严格先于终点,运行收敛 Completed。
    #[test]
    fn prop_dispatch_is_a_linearization(edges in edge_strategy()) {
        let names = prop_names();
        let nodes: Vec<(String, Script, u8)> = names
            .iter()
            .map(|name| (name.clone(), Script::Ok(format!("v-{name}")), 0))
            .collect();
        let edge_pairs: Vec<(String, String)> = edges
            .iter()
            .map(|&(from, to)| (names[from].clone(), names[to].clone()))
            .collect();
        let (report, state, trace) = run(
            nodes,
            &edge_pairs,
            ReadyOrderKind::Fifo,
            DagConfig {
                max_parallel: 4,
                ..DagConfig::default()
            },
            false,
        );
        let report = report.expect("无环形状必须构建成功");
        prop_assert_eq!(report.exit, DagExit::Completed);
        prop_assert_eq!(report.completed, PROP_NODES);
        prop_assert_eq!(state.outcomes.len(), PROP_NODES);
        let starts = trace.order("start");
        let finishes = trace.order("finish");
        prop_assert_eq!(starts.len(), PROP_NODES, "每节点恰好一次 start");
        prop_assert_eq!(finishes.len(), PROP_NODES, "每节点恰好一次 finish");
        for name in &names {
            prop_assert_eq!(
                starts.iter().filter(|id| *id == name).count(),
                1,
                "{} start 次数漂移",
                name
            );
        }
        for &(from, to) in &edges {
            let (from_id, to_id) = (names[from].clone(), names[to].clone());
            let before = starts.iter().position(|id| id == &from_id);
            let after = starts.iter().position(|id| id == &to_id);
            prop_assert!(
                before < after,
                "{to_id} 先于其前驱 {from_id} 派发: {starts:?}"
            );
        }
    }
}
