//! 主题四：超时 —— 节点级 deadline 与 run 级 deadline 的**嵌套语义**。
//!
//! # 与既有 target 的分工（不重复）
//! - `workflow_run_report::deadline_run_report_marks_leftovers_failed`：锁 **run 级**
//!   deadline 触界后 2 节点（`max_parallel = 1`）被归一为 `Failed`；
//! - `workflow_cancel_terminal_parity::deadline_exceeded_accounting_is_unchanged`：
//!   锁 handler **自报** `DeadlineExceeded` 的记账不变；
//! - `workflow_cpu_cancel_chunked`：锁**分块** CPU 路径的块间 deadline。
//!
//! 三者各自成立，但**没有任何用例把两条 deadline 放进同一张图里对照**。本模块锁的
//! 正是这个嵌套关系：
//!
//! | 情形 | 触界者 | 归一范围 | 运行终态 |
//! |---|---|---|---|
//! | A | **节点级**（`NodeSpec.budget.max_duration`，handler 自裁） | **仅该节点** | 兄弟节点仍成功 ⇒ `Partial` |
//! | B | **run 级**（`WorkflowPortConfig.run_timeout`，内核 `timeout_at` 强折） | **全部未终态节点** | `Failed` |
//! | C | 两者同值（谁先触界取决于调度） | 不定 | **不变量**：守恒 + 零残留 + 零 `Cancelled` |
//!
//! # 两条 deadline 的机制差异（被测事实）
//! - 节点级：适配层只把 `Instant::now() + budget.max_duration` 放进
//!   `WorkflowContext.deadline`，**由 handler 自裁**；适配层不替它 timeout；
//! - run 级：内核 `wrap_node` 用 `tokio::time::timeout_at(run_deadline, fut)`
//!   **强制折断**节点 future，并在 `DagExit::TimedOut` 后由保险丝出口归一残留。
//!
//! # 情形 C 的确定性纪律
//! 「谁先触界」本质是竞态，**不允许**断言「可能是 A 也可能是 B」。本模块只断言
//! 在任意交错下都成立的**不变量**：四类计数守恒、非终态零残留、以及
//! **未请求取消时任何节点都不得落入 `Cancelled`**（超时不是取消）。
//!
//! # 违反后果
//! 若节点级 deadline 被误当成 run 级（或反之），一次单节点超时会把整个运行的所有
//! 未派发节点打成 `Failed`（可用性事故），或一次 run 级超时只打掉一个节点而让其余
//! 节点静默停在非终态（报告把超时误报成成功）。两侧各自的单测都测不到这个嵌套关系。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::time::Duration;

use nexus_contracts::workflow_contract::{
    ResourceClass, WorkflowNodeState, WorkflowPort, WorkflowRunState,
};
use proptest::prelude::*;
use repo_wiki::workflow::state::RunReport;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};

use crate::support::{node, starts_recorder, submission, wait_terminal, Behavior};

fn is_terminal(state: WorkflowNodeState) -> bool {
    matches!(
        state,
        WorkflowNodeState::Succeeded
            | WorkflowNodeState::Failed
            | WorkflowNodeState::Skipped
            | WorkflowNodeState::Cancelled
    )
}

/// 断言「守恒 + 非终态零残留」。
fn assert_conserved_and_drained(report: &RunReport) {
    assert_eq!(
        report.total as usize,
        report.nodes.len(),
        "total 必须等于 nodes.len()"
    );
    assert_eq!(
        report.succeeded + report.failed + report.skipped + report.cancelled,
        report.total,
        "四类终态计数之和必须等于 total: {report:?}"
    );
    for reported in &report.nodes {
        assert!(
            is_terminal(reported.state),
            "终局报告不得出现非终态残留: {} = {:?}",
            reported.node_id.as_str(),
            reported.state
        );
    }
}

fn state_of(report: &RunReport, name: &str) -> WorkflowNodeState {
    report
        .nodes
        .iter()
        .find(|reported| reported.node_id.as_str() == name)
        .map(|reported| reported.state)
        .unwrap_or_else(|| panic!("节点 {name} 必须在报告中"))
}

/// 情形 A：**节点级** deadline 先触界 ⇒ 只有该节点失败，兄弟节点不受影响。
///
/// # 确定性
/// `slow` 的预算 1ms、handler 睡满 80ms 后回读 `WorkflowContext.deadline` ⇒
/// 必然已过界（80ms ≫ 1ms）；`run_timeout` 设 30s ⇒ run 级 deadline 绝不触界。
/// 因此「节点级先触界」是**构造出来的**，不依赖调度。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn node_level_deadline_fails_only_that_node() {
    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        run_timeout: Duration::from_secs(30),
        ..WorkflowPortConfig::default()
    });

    let nodes = vec![
        node(
            "slow",
            &[],
            ResourceClass::DbRead,
            1,
            Duration::from_millis(1),
        ),
        node(
            "fast",
            &[],
            ResourceClass::DbRead,
            1,
            Duration::from_secs(30),
        ),
    ];
    let behaviors = vec![
        (
            "slow",
            vec![Behavior::CensorAfter(Duration::from_millis(80))],
        ),
        ("fast", vec![Behavior::Ok]),
    ];

    let run_id = port
        .submit(submission("node-deadline-first", nodes, behaviors, &starts))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Partial
    );

    let report = port.run_report(run_id).await.expect("报告必须可读");
    assert_conserved_and_drained(&report);
    assert_eq!(
        state_of(&report, "slow"),
        WorkflowNodeState::Failed,
        "节点级 deadline 触界必须让该节点失败: {report:?}"
    );
    assert_eq!(
        state_of(&report, "fast"),
        WorkflowNodeState::Succeeded,
        "节点级 deadline 不得波及兄弟节点（run 级归一未发生）: {report:?}"
    );
    assert_eq!(
        (
            report.succeeded,
            report.failed,
            report.skipped,
            report.cancelled
        ),
        (1, 1, 0, 0),
        "节点级超时不得产生 skipped / cancelled: {report:?}"
    );
    let slow = report
        .nodes
        .iter()
        .find(|reported| reported.node_id.as_str() == "slow")
        .expect("slow 在报告中");
    assert!(
        slow.error
            .as_deref()
            .is_some_and(|error| error.contains("deadline")),
        "节点级超时必须带 deadline 归因: {:?}",
        slow.error
    );
}

/// 情形 B：**run 级** deadline 先触界 ⇒ 全部未终态节点归一为 `Failed`。
///
/// # 与既有 `deadline_run_report_marks_leftovers_failed` 的差异
/// 既有用例是 2 节点 + `max_parallel = 1`；本用例是 **3 个独立节点 + 默认并行度**，
/// 断言的是「run 级归一覆盖**全部**未终态节点」+ 守恒 + 零残留。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn run_level_deadline_normalizes_every_non_terminal_node() {
    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        run_timeout: Duration::from_millis(60),
        ..WorkflowPortConfig::default()
    });

    let long = Duration::from_secs(30);
    let nodes = vec![
        node("a", &[], ResourceClass::DbRead, 1, long),
        node("b", &[], ResourceClass::Io, 1, long),
        node("c", &[], ResourceClass::DbRead, 1, long),
    ];
    let behaviors = vec![
        ("a", vec![Behavior::Sleep(Duration::from_secs(10))]),
        ("b", vec![Behavior::Sleep(Duration::from_secs(10))]),
        ("c", vec![Behavior::Sleep(Duration::from_secs(10))]),
    ];

    let run_id = port
        .submit(submission("run-deadline-first", nodes, behaviors, &starts))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Failed
    );

    let report = port.run_report(run_id).await.expect("报告必须可读");
    assert_conserved_and_drained(&report);
    assert_eq!(
        report.failed, report.total,
        "run 级 deadline 触界 ⇒ 全部未终态节点必须归一为 Failed: {report:?}"
    );
    for reported in &report.nodes {
        assert_eq!(reported.state, WorkflowNodeState::Failed);
        assert!(
            reported
                .error
                .as_deref()
                .is_some_and(|error| error.contains("deadline")),
            "归一节点必须带 deadline 归因: {} = {:?}",
            reported.node_id.as_str(),
            reported.error
        );
    }
}

/// 情形 C：两条 deadline 同值 ⇒ **不变量**恒成立（不取决于哪条先触界）。
///
/// # 不变量陈述
/// 无论节点级自裁还是 run 级强折先发生：① 四类计数守恒；② 非终态零残留；
/// ③ **未请求取消 ⇒ 零 `Cancelled` 节点**（超时不是取消）；④ 运行终态不得是
/// `Cancelled` / `Interrupted` / `Running`。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn simultaneous_deadlines_preserve_the_invariants_regardless_of_which_fires() {
    let starts = starts_recorder();
    let tied = Duration::from_millis(60);
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        run_timeout: tied,
        ..WorkflowPortConfig::default()
    });

    let nodes = vec![
        node("x", &[], ResourceClass::DbRead, 1, tied),
        node("y", &[], ResourceClass::Io, 1, tied),
    ];
    let behaviors = vec![
        ("x", vec![Behavior::CensorAfter(tied)]),
        ("y", vec![Behavior::CensorAfter(tied)]),
    ];

    let run_id = port
        .submit(submission("tied-deadlines", nodes, behaviors, &starts))
        .await
        .expect("submit 受理");
    let terminal = wait_terminal(&port, run_id.clone()).await;
    assert!(
        matches!(
            terminal,
            WorkflowRunState::Succeeded | WorkflowRunState::Partial | WorkflowRunState::Failed
        ),
        "超时运行的终态不得是 Cancelled / Interrupted / Running: {terminal:?}"
    );

    let report = port.run_report(run_id).await.expect("报告必须可读");
    assert_conserved_and_drained(&report);
    assert_eq!(
        report.cancelled, 0,
        "未请求取消 ⇒ 任何节点都不得落入 Cancelled（超时不是取消）: {report:?}"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]

    /// 随机 DAG 形状 + 极短 run 级 deadline ⇒ 守恒与零残留恒成立。
    ///
    /// # 不变量陈述
    /// 任意形状的 DAG 在 run 级 deadline 触界后，终局必须满足四类计数守恒与非终态
    /// 零残留，且**不得**出现 `Cancelled`（未请求取消）。
    ///
    /// # 违反后果
    /// run 级超时若漏了某一类出口（保险丝 / `blocked` / 派发顶），残留节点会停在
    /// 非终态，报告把超时运行误报成 `Succeeded`；固定形状的用例覆盖不到随机拓扑。
    #[test]
    fn run_level_deadline_on_a_random_dag_keeps_the_invariants(
        node_count in 1usize..=5,
        edges in prop::collection::vec((0usize..5, 0usize..5), 0..6),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let outcome: Result<(), TestCaseError> = runtime.block_on(async move {
            let starts = starts_recorder();
            let mut nodes = Vec::new();
            let mut behaviors: Vec<(String, Vec<Behavior>)> = Vec::new();
            for index in 0..node_count {
                let name = format!("n{index:02}");
                let deps: std::collections::BTreeSet<String> = edges
                    .iter()
                    .filter(|(from, to)| *to == index && *from < index)
                    .map(|(from, _)| format!("n{from:02}"))
                    .collect();
                let dep_refs: Vec<&str> = deps.iter().map(String::as_str).collect();
                nodes.push(node(
                    &name,
                    &dep_refs,
                    ResourceClass::DbRead,
                    1,
                    Duration::from_secs(30),
                ));
                behaviors.push((name.clone(), vec![Behavior::Sleep(Duration::from_secs(10))]));
            }
            let owned: Vec<(&str, Vec<Behavior>)> = behaviors
                .iter()
                .map(|(id, script)| (id.as_str(), script.clone()))
                .collect();

            let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
                run_timeout: Duration::from_millis(60),
                ..WorkflowPortConfig::default()
            });
            let run_id = port
                .submit(submission("timeout-proptest-dag", nodes, owned, &starts))
                .await
                .expect("submit 受理");
            wait_terminal(&port, run_id.clone()).await;

            let report = port.run_report(run_id).await.expect("报告必须可读");
            prop_assert_eq!(
                report.total as usize,
                report.nodes.len(),
                "total 必须等于 nodes.len()"
            );
            prop_assert_eq!(
                report.succeeded + report.failed + report.skipped + report.cancelled,
                report.total,
                "四类终态计数之和必须等于 total"
            );
            prop_assert_eq!(
                report.cancelled, 0,
                "未请求取消 ⇒ 不得出现 cancelled 节点: {:?}", report
            );
            for reported in &report.nodes {
                prop_assert!(
                    is_terminal(reported.state),
                    "终局报告不得出现非终态残留: {} = {:?}",
                    reported.node_id.as_str(),
                    reported.state
                );
            }
            Ok(())
        });
        outcome.expect("proptest 运行体");
    }
}
