//! PlanGuards.write_window 写窗口策略机证（ADR-333 D3，run_with 侧锚点）
//!
//! # 验证的不变量
//! 1. `exclusive_write_keeps_exclusive_window`：默认 Exclusive 下，夹在独立读段之间
//!    的写节点执行区间在飞恒 1（run_with 侧基线锚，与 legacy `run` 侧
//!    `toolplan_concurrency_proptest.rs` 的 8 条写屏障锁同语义、不同入口）。
//! 2. `batched_allows_trailing_reads_concurrent_with_write`：`Batched{2}` 下 1 写 +
//!    3 尾随无依赖读，至少 1 个读与写并发（进入时在飞 ≥ 2），4 节点全部执行、
//!    写完成。
//! 3. `batched_writes_stay_serial`：两写节点绝不并发（进入时在飞恒 1 + seq 断言），
//!    尾随读额度不放宽写/写红线。
//! 4. `write_window_content_neutral_on_readonly_dag`：纯读 DAG 在
//!    Exclusive/Batched × c∈{1,8} 下 `PlanSummary` 逐字段相等（duration_ms 除外）。
//!
//! WHY 独立测试二进制：既有 8 条写屏障锁全锚 legacy `run()` 路径（层屏障版），
//! 本文件锚 `run_with`/`dispatch_kernel` 路径（依赖就绪版）——两条路径共用
//! 同一内核后，窗口策略的分支语义必须在 run_with 侧有独立机证，否则
//! `write_window` 接线漂移不会被任何测试拦下。
//!
//! 稳定性：mock executor 只 `tokio::time::sleep(5ms)`，零真实 IO。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use gqep_executor::toolplan_runner::{PlanGuards, PlanRunOptions, PlanRunner, WriteWindowPolicy};
use nexus_contracts::tool_plan::{PlanEdge, SideEffectDecl, ToolNode, ToolOp, ToolPlan};

/// 观测型执行器 — 睡眠 5ms，记录每个节点**进入时**的在飞计数、全局峰值与进入序。
///
/// 「进入时在飞计数」是写窗口断言的关键量：写节点进入时为 1 ⟺ 其整个执行
/// 区间独占窗口（5ms 睡眠期间无其他节点可进入）；读节点进入时 ≥ 2 且晚于写
/// 进入 ⟺ 它与写并发。用计数而非墙钟断言，规避本机 15.6ms 定时器粒度的
/// flaky 面（`benches/sched_plane.rs` 首跑教训同因）。
struct ProbeExecutor {
    /// 当前在飞数
    in_flight: Arc<AtomicUsize>,
    /// 历史在飞峰值
    peak: Arc<AtomicUsize>,
    /// 进入序（工具名 = 节点 ID）与同时记录的进入时在飞计数
    entries: Arc<Mutex<Vec<(String, usize)>>>,
}

#[async_trait]
impl gqep_executor::toolplan_runner::ToolExecutor for ProbeExecutor {
    async fn execute(&self, tool_name: &str, args_json: &str) -> Result<String, String> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        self.entries
            .lock()
            .unwrap()
            .push((tool_name.to_string(), now));
        tokio::time::sleep(Duration::from_millis(5)).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        Ok(args_json.to_string())
    }
}

/// 观测计数器组
#[derive(Clone, Default)]
struct Probe {
    in_flight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    entries: Arc<Mutex<Vec<(String, usize)>>>,
}

impl Probe {
    fn new() -> Self {
        Self::default()
    }

    /// 组装 run_with 运行器：5ms 延迟 + 指定写窗口策略（默认其余守卫不动）
    fn runner(&self, write_window: WriteWindowPolicy) -> PlanRunner {
        let guards = PlanGuards {
            write_window,
            ..PlanGuards::default()
        };
        PlanRunner::new(
            Box::new(ProbeExecutor {
                in_flight: Arc::clone(&self.in_flight),
                peak: Arc::clone(&self.peak),
                entries: Arc::clone(&self.entries),
            }),
            guards,
        )
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    /// 节点进入序（工具名 = 节点 ID）
    fn seq(&self) -> Vec<String> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// 指定节点进入时的在飞计数（未执行返回 None）
    fn entry_in_flight(&self, id: &str) -> Option<usize> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .find(|(seen, _)| seen == id)
            .map(|(_, n)| *n)
    }
}

/// 只读 ToolCall 节点（工具名 = 节点 ID，回显 args）
fn readonly_node(id: &str) -> ToolNode {
    ToolNode {
        id: id.to_string(),
        op: ToolOp::ToolCall,
        tool_name: Some(id.to_string()),
        args_json: Some(format!(r#"{{"id":"{id}"}}"#)),
        field: None,
        predicate: None,
        side_effect: Some(SideEffectDecl::ReadOnly),
    }
}

/// 「可能写」ToolCall 节点（显式 Write 声明）
fn write_node(id: &str) -> ToolNode {
    ToolNode {
        id: id.to_string(),
        op: ToolOp::ToolCall,
        tool_name: Some(id.to_string()),
        args_json: Some(format!(r#"{{"id":"{id}"}}"#)),
        field: None,
        predicate: None,
        side_effect: Some(SideEffectDecl::Write),
    }
}

/// 扁平计划（无 edges ⇒ 全部就绪，顺序 = 声明序播种）
fn flat_plan(spec: &[(&str, bool)]) -> ToolPlan {
    let nodes = spec
        .iter()
        .map(|(id, read)| {
            if *read {
                readonly_node(id)
            } else {
                write_node(id)
            }
        })
        .collect();
    ToolPlan {
        id: "write-window".into(),
        nodes,
        edges: Vec::new(),
    }
}

/// 纯读 DAG：`deps[i]` 为真表示节点 t{i} 依赖 t{i-1}（独立读段与依赖链混合）
fn readonly_dag(n: usize, deps: &[bool]) -> ToolPlan {
    let nodes = (0..n).map(|i| readonly_node(&format!("t{i}"))).collect();
    let edges = (1..n)
        .filter(|i| deps.get(*i).copied().unwrap_or(false))
        .map(|i| PlanEdge {
            from: format!("t{}", i - 1),
            to: format!("t{i}"),
        })
        .collect();
    ToolPlan {
        id: format!("ro-dag-{n}"),
        nodes,
        edges,
    }
}

fn opts(max_parallel: usize) -> PlanRunOptions {
    PlanRunOptions {
        max_parallel,
        ..PlanRunOptions::default()
    }
}

/// 不变量 1（run_with 侧基线锚）：Exclusive 默认下写节点执行区间在飞恒 1。
///
/// 计划 [r0, r1, w, r2, r3] 无依赖：读段 r0/r1 并发（peak ≥ 2），写 w 须等
/// 窗口排空后独占执行（进入时在飞 == 1），随后读段 r2/r3 恢复并发。
/// 与 legacy 侧 `mixed_layer_write_is_a_barrier_for_read_segments` 同构。
#[tokio::test]
async fn exclusive_write_keeps_exclusive_window() {
    let plan = flat_plan(&[
        ("r0", true),
        ("r1", true),
        ("w", false),
        ("r2", true),
        ("r3", true),
    ]);
    let probe = Probe::new();
    let summary = probe
        .runner(WriteWindowPolicy::Exclusive)
        .run_with(&plan, &opts(4))
        .await
        .expect("Exclusive 默认计划应成功");

    assert_eq!(summary.nodes_executed, 5);
    assert!(!summary.truncated);
    let seq = probe.seq();
    assert_eq!(seq.len(), 5, "每个节点必须执行一次");
    assert_eq!(seq[2], "w", "写节点按声明序夹在两个读段之间，实际 {seq:?}");
    // 写执行区间独占：进入时在飞为 1（窗口已排空，5ms 内无他者可入）
    assert_eq!(
        probe.entry_in_flight("w"),
        Some(1),
        "Exclusive 下写执行区间必须独占窗口"
    );
    assert!(probe.peak() >= 2, "读段内应并发，peak={}", probe.peak());
    assert!(probe.peak() <= 4, "不得突破并发上界，peak={}", probe.peak());
}

/// 不变量 2：Batched{2} 下尾随读可与写并发，且全部节点执行、写完成。
///
/// 计划 [w, r0, r1, r2] 无依赖：w 准入后尾随额度 = 2，r0/r1 与写并发在飞，
/// r2 待窗口排空后执行。断言「至少 1 个读与写并发」用进入时在飞 ≥ 2 且
/// 进入序晚于写——不依赖墙钟，规避定时器粒度 flaky。
#[tokio::test]
async fn batched_allows_trailing_reads_concurrent_with_write() {
    let plan = flat_plan(&[("w", false), ("r0", true), ("r1", true), ("r2", true)]);
    let probe = Probe::new();
    let summary = probe
        .runner(WriteWindowPolicy::Batched {
            max_reads_behind_write: 2,
        })
        .run_with(&plan, &opts(8))
        .await
        .expect("Batched 计划应成功");

    assert_eq!(summary.nodes_executed, 4, "4 节点必须全部执行");
    assert_eq!(summary.tool_calls, 4);
    assert!(!summary.truncated, "写必须完成（无截断）");
    let seq = probe.seq();
    assert_eq!(seq[0], "w", "写节点声明序第一，应先入窗口，实际 {seq:?}");
    assert_eq!(
        probe.entry_in_flight("w"),
        Some(1),
        "写进入时窗口必须已排空（写/写与写准入规则不变）"
    );
    let reads_after_write: Vec<usize> = seq
        .iter()
        .skip(1)
        .filter_map(|id| probe.entry_in_flight(id))
        .collect();
    assert!(
        reads_after_write.iter().any(|&n| n >= 2),
        "Batched{{2}} 下至少 1 个尾随读须与写并发（进入时在飞 ≥ 2），实际 {reads_after_write:?}"
    );
}

/// 不变量 3：Batched 下写/写绝不并发——尾随读额度不放宽写红线。
///
/// 计划 [w0, r0, w1] 无依赖，额度 8 充分大：w1 仍须等 w0 完成且窗口排空，
/// 进入时在飞恒 1，seq 保持声明序。
#[tokio::test]
async fn batched_writes_stay_serial() {
    let plan = flat_plan(&[("w0", false), ("r0", true), ("w1", false)]);
    let probe = Probe::new();
    let summary = probe
        .runner(WriteWindowPolicy::Batched {
            max_reads_behind_write: 8,
        })
        .run_with(&plan, &opts(8))
        .await
        .expect("Batched 计划应成功");

    assert_eq!(summary.nodes_executed, 3);
    assert_eq!(
        probe.seq(),
        vec!["w0".to_string(), "r0".to_string(), "w1".to_string()],
        "写节点必须按声明序、且被读段隔开（写/写不并发）"
    );
    for w in ["w0", "w1"] {
        assert_eq!(
            probe.entry_in_flight(w),
            Some(1),
            "{w} 进入时在飞必须为 1（写/写、写/读不并发红线不变）"
        );
    }
}

/// 不变量 4：写窗口策略对纯读 DAG content-neutral——
/// Exclusive/Batched × c∈{1,8} 下 PlanSummary 逐字段相等（duration_ms 除外）。
///
/// 与 legacy 侧 `readonly_dag_summary_equivalent` proptest 同族；此处锁
/// run_with 入口 + 窗口策略维度：策略分支只允许改变含写计划的派发形状，
/// 纯读路径的对外结果必须逐字段稳定。
#[tokio::test]
async fn write_window_content_neutral_on_readonly_dag() {
    let plan = readonly_dag(6, &[true, false, true, false, true]);
    let base = Probe::new()
        .runner(WriteWindowPolicy::Exclusive)
        .run_with(&plan, &opts(1))
        .await
        .expect("基线应成功");

    let policies = [
        WriteWindowPolicy::Exclusive,
        WriteWindowPolicy::Batched {
            max_reads_behind_write: 2,
        },
    ];
    for policy in policies {
        for c in [1usize, 8] {
            let got = Probe::new()
                .runner(policy)
                .run_with(&plan, &opts(c))
                .await
                .unwrap_or_else(|e| panic!("policy={policy:?}, c={c} 应成功: {e}"));
            assert_eq!(got.plan_id, base.plan_id, "plan_id 须相等");
            assert_eq!(got.summary, base.summary, "summary 须相等");
            assert_eq!(got.tool_calls, base.tool_calls, "tool_calls 须相等");
            assert_eq!(
                got.nodes_executed, base.nodes_executed,
                "nodes_executed 须相等"
            );
            assert_eq!(got.truncated, base.truncated, "truncated 须相等");
            assert_eq!(got.truncation, base.truncation, "truncation 须相等");
        }
    }
    assert_eq!(base.nodes_executed, 6, "6 节点全部执行");
    assert!(!base.truncated);
}
