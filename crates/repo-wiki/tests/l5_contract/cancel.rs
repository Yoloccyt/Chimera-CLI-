//! 主题三：取消 —— **多节点 DAG** 上的全局守恒与非终态零残留。
//!
//! # 与既有 target 的分工（不重复）
//! - `workflow_cancel_terminal_parity`：锁**单节点**三条取消路径（内核 drop /
//!   自报 `Cancelled` / limiter 等待）各自的终态与审计行；
//! - `workflow_cancellation`：锁取消收敛、幂等、未知 `run_id` 错误面；
//! - `workflow_run_report`：锁**无取消**的随机 DAG 报告自洽（四类计数之和 == `total`）。
//!
//! 三者合起来仍留一个缺口：**「取消」与「多节点 DAG」的交叉**。既有随机 DAG
//! proptest 从不取消，而既有取消用例最多 2 个节点且形状固定。本模块锁的正是
//! 这个交叉面上的三条全局不变量：
//!
//! 1. **计数守恒**：`succeeded + failed + skipped + cancelled == total`；
//! 2. **非终态零残留**：终局后**不存在** `Pending` / `Ready` / `Running` /
//!    `RetryWait` 节点（改动前「保险丝出口」上的残留节点无归一、无审计行）；
//! 3. **审计行守恒**：每个节点**恰好一条**终态审计行，且行状态与报告节点终态一致。
//!
//! # 确定性构造（无 sleep 猜窗口）
//! 所有节点 handler 挂起在**显式闸门**（`Semaphore(0)`，测试从不放行）上，因此
//! 取消发生时运行**必然**处于在飞态、不可能有节点已完成 —— 取消点不依赖时序。
//! 放行闸门只发生在观测到终态之后（卫生处理，不参与断言）。
//!
//! # 违反后果
//! 多节点 DAG 上的取消若漏了某一类出口（例如 `Commit::Halt` 直接 `break` 而不为
//! 未派发节点补终态），残留节点会停在 `Pending` 且**零审计行**：报告把一次取消
//! 误报成 `Succeeded`/`Partial`，运维面查不到这些节点曾存在。单节点用例无法暴露
//! 这类缺口（单节点只有一条出口）。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::sync::Arc;
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    ResourceClass, WorkflowError, WorkflowNodeState, WorkflowPort, WorkflowRunState,
};
use proptest::prelude::*;
use repo_wiki::workflow::state::RunReport;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use tokio::sync::Semaphore;

use crate::support::{node, starts_of, starts_recorder, submission, wait_terminal, Behavior};

/// 终态集合 —— 报告终局后节点**只允许**落在这四个状态里。
fn is_terminal(state: WorkflowNodeState) -> bool {
    matches!(
        state,
        WorkflowNodeState::Succeeded
            | WorkflowNodeState::Failed
            | WorkflowNodeState::Skipped
            | WorkflowNodeState::Cancelled
    )
}

/// 断言报告的三条全局不变量（守恒 / 零残留 / 节点全终态）。
fn assert_global_invariants(report: &RunReport) {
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
    for node in &report.nodes {
        assert!(
            is_terminal(node.state),
            "终局报告不得出现非终态残留: {} = {:?}",
            node.node_id.as_str(),
            node.state
        );
    }
}

/// 读取某 run 的节点审计行 `(node_id, state)`，按 `seq` 升序。
fn audit_rows(db_path: &std::path::Path, run_id: &str) -> Vec<(String, String)> {
    let connection = rusqlite::Connection::open(db_path).expect("conn");
    let mut statement = connection
        .prepare("SELECT node_id, state FROM workflow_node_audit WHERE run_id = ?1 ORDER BY seq")
        .expect("prepare");
    statement
        .query_map([run_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// 断言「每个节点恰好一条终态审计行，且与报告终态同源」。
fn assert_one_terminal_audit_row_per_node(db_path: &std::path::Path, report: &RunReport) {
    let rows = audit_rows(db_path, report.run_id.as_str());
    for node in &report.nodes {
        let mine: Vec<&(String, String)> = rows
            .iter()
            .filter(|(node_id, _)| node_id == node.node_id.as_str())
            .collect();
        assert_eq!(
            mine.len(),
            1,
            "节点 {} 必须恰好一条终态审计行，实得 {} 行: {mine:?}",
            node.node_id.as_str(),
            mine.len()
        );
        let expected = match node.state {
            WorkflowNodeState::Succeeded => "succeeded",
            WorkflowNodeState::Failed => "failed",
            WorkflowNodeState::Skipped => "skipped",
            WorkflowNodeState::Cancelled => "cancelled",
            other => panic!("终局报告不得出现非终态: {other:?}"),
        };
        assert_eq!(
            mine[0].1,
            expected,
            "节点 {} 的审计行终态必须与报告一致",
            node.node_id.as_str()
        );
    }
}

/// 3 节点链 + 分支的 DAG，全部节点挂起在闭合闸门上 ⇒ 取消后三条全局不变量成立。
///
/// # 形状
/// `root`（无依赖）→ `mid`（依赖 root）→ `leaf`（依赖 mid）；另有 `free`（无依赖）
/// 与 root 并行。取消时最多 `max_parallel` 个节点在飞，其余未派发。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelling_a_multi_node_dag_leaves_no_non_terminal_residue() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("wiki.db");
    let port = WikiWorkflowPort::open(&db_path, WorkflowPortConfig::default()).expect("open");
    let starts = starts_recorder();
    let gate = Arc::new(Semaphore::new(0));

    let nodes = vec![
        node(
            "root",
            &[],
            ResourceClass::DbRead,
            1,
            Duration::from_secs(30),
        ),
        node(
            "mid",
            &["root"],
            ResourceClass::DbRead,
            1,
            Duration::from_secs(30),
        ),
        node(
            "leaf",
            &["mid"],
            ResourceClass::DbRead,
            1,
            Duration::from_secs(30),
        ),
        node("free", &[], ResourceClass::Io, 1, Duration::from_secs(30)),
    ];
    let behaviors = vec![
        ("root", vec![Behavior::Gate(Arc::clone(&gate))]),
        ("mid", vec![Behavior::Gate(Arc::clone(&gate))]),
        ("leaf", vec![Behavior::Gate(Arc::clone(&gate))]),
        ("free", vec![Behavior::Gate(Arc::clone(&gate))]),
    ];

    let run_id = port
        .submit(submission("cancel-multi-dag", nodes, behaviors, &starts))
        .await
        .expect("submit 受理");

    // 等到至少一个节点进入 handler（闸门闭合 ⇒ 运行不可能在此之前收敛）。
    for _ in 0..5_000 {
        if !starts_of(&starts).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert!(
        !starts_of(&starts).is_empty(),
        "至少一个节点应已进入 handler（否则本用例未构造出在飞态）"
    );

    port.cancel(run_id.clone()).await.expect("cancel 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled,
        "取消后运行终态必须是 Cancelled"
    );

    let report = port.run_report(run_id).await.expect("报告必须可读");
    assert_global_invariants(&report);
    assert_eq!(
        report.cancelled, report.total,
        "闸门闭合下取消 ⇒ 全部节点必须计入 cancelled: {report:?}"
    );

    port.flush_audit().await.expect("audit flush");
    assert_one_terminal_audit_row_per_node(&db_path, &report);

    // 卫生：放行闸门，让任何残留 future 自行收尾（不参与断言）。
    gate.add_permits(16);
}

/// 自报取消与内核 drop 在**同一 DAG** 内混合 ⇒ 两条路径收敛到同一终态语义。
///
/// # 形状
/// - `selfcancel`：handler 置协作旗标后自报 `Err(WorkflowError::Cancelled)`；
/// - `gated`：挂起在闭合闸门上（取消时在飞或未派发，走内核 drop / 保险丝出口）；
/// - `dep`：依赖 `gated`，永不派发。
///
/// # 为什么不变量
/// `selfcancel` 与 `gated` 的派发先后不可预测，但「三节点全部 Cancelled + 守恒 +
/// 每节点恰好一条终态行」在任意交错下都成立。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn self_reported_and_kernel_drop_cancels_converge_inside_one_dag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("wiki.db");
    let port = WikiWorkflowPort::open(&db_path, WorkflowPortConfig::default()).expect("open");
    let starts = starts_recorder();
    let gate = Arc::new(Semaphore::new(0));

    let nodes = vec![
        node(
            "selfcancel",
            &[],
            ResourceClass::DbRead,
            1,
            Duration::from_secs(30),
        ),
        node(
            "gated",
            &[],
            ResourceClass::DbRead,
            1,
            Duration::from_secs(30),
        ),
        node(
            "dep",
            &["gated"],
            ResourceClass::DbRead,
            1,
            Duration::from_secs(30),
        ),
    ];
    let behaviors = vec![
        (
            "selfcancel",
            vec![Behavior::SetFlagThenFail(WorkflowError::Cancelled)],
        ),
        ("gated", vec![Behavior::Gate(Arc::clone(&gate))]),
        ("dep", vec![Behavior::Gate(Arc::clone(&gate))]),
    ];

    let run_id = port
        .submit(submission("cancel-mixed-paths", nodes, behaviors, &starts))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Cancelled,
        "自报取消与内核 drop 混合时运行终态必须是 Cancelled"
    );

    let report = port.run_report(run_id).await.expect("报告必须可读");
    assert_global_invariants(&report);
    assert_eq!(
        report.cancelled, report.total,
        "两条取消路径必须收敛到同一终态语义: {report:?}"
    );

    port.flush_audit().await.expect("audit flush");
    assert_one_terminal_audit_row_per_node(&db_path, &report);

    gate.add_permits(16);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// 随机多节点 DAG + 取消 ⇒ 三条全局不变量恒成立。
    ///
    /// # 不变量陈述
    /// 任意形状的 DAG 在「全部节点挂起于闭合闸门」时被取消，终局必须满足：
    /// ① 四类终态计数之和 == `total`；② 无 `Pending`/`Ready`/`Running`/`RetryWait`
    /// 残留；③ 全部节点计入 `cancelled`（闸门闭合 ⇒ 无节点可能成功）。
    ///
    /// # 违反后果
    /// 某一类取消出口漏做归一时，残留节点会停在非终态且零审计行，报告把取消误报
    /// 成 `Succeeded`/`Partial`；固定形状的取消用例覆盖不到随机的依赖拓扑。
    #[test]
    fn cancelling_a_random_dag_keeps_the_global_invariants(
        node_count in 1usize..=6,
        edges in prop::collection::vec((0usize..6, 0usize..6), 0..8),
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let outcome: Result<(), TestCaseError> = runtime.block_on(async move {
            let gate = Arc::new(Semaphore::new(0));
            let starts = starts_recorder();
            let mut nodes = Vec::new();
            let mut behaviors: Vec<(String, Vec<Behavior>)> = Vec::new();
            for index in 0..node_count {
                let name = format!("n{index:02}");
                // 依赖只指向更小序号 ⇒ 结构性无环；BTreeSet 去重以免重复边把入度算两次。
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
                behaviors.push((name.clone(), vec![Behavior::Gate(Arc::clone(&gate))]));
            }
            let owned_behaviors: Vec<(&str, Vec<Behavior>)> = behaviors
                .iter()
                .map(|(id, script)| (id.as_str(), script.clone()))
                .collect();

            let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
            let run_id = port
                .submit(submission("cancel-proptest-dag", nodes, owned_behaviors, &starts))
                .await
                .expect("submit 受理");
            port.cancel(run_id.clone()).await.expect("cancel 受理");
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
                report.cancelled, report.total,
                "闸门闭合下取消 ⇒ 全部节点必须计入 cancelled: {:?}", report
            );
            for reported in &report.nodes {
                prop_assert!(
                    is_terminal(reported.state),
                    "终局报告不得出现非终态残留: {} = {:?}",
                    reported.node_id.as_str(),
                    reported.state
                );
            }
            gate.add_permits(32);
            Ok(())
        });
        outcome.expect("proptest 运行体");
    }
}
