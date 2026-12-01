//! 三态派发计划的公开契约 — `TaskKind` 登记表完整性 + `route` 的三态切割
//!
//! `bridge::decide` 是 `pub(crate)` 纯函数,集成测试只能经公开 `ComputeBridge::route`
//! 观测三态。x-23 Task 8 起 `TaskKind::IoBound` 已登记（L5 工作流 DAG 的 IO 节点,
//! `nexus-contracts` workflow_contract 契约 `ResourceClass::Io` 的映射目标）,
//! Async 分支对真实负载可达——本文件锁定「仅 IoBound 落 Async,其余十类永不」。
//!
//! 只读纪律:本文件**不调用** `update_threshold`,全局单例表保持出厂值,
//! 以免与同二进制的其他用例互相干扰（集成测试并行执行）。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code

use nexus_compute::{bridge, DispatchPlan, TaskKind};

#[test]
fn task_kind_all_is_complete_and_duplicate_free() {
    // 契约:`ALL` 是登记清单唯一来源 —— 长度与 COUNT 单源一致,且无重复变体
    assert_eq!(
        TaskKind::ALL.len(),
        TaskKind::COUNT,
        "ALL 长度必须等于 COUNT（编译期绑定）"
    );
    assert_eq!(
        TaskKind::COUNT,
        11,
        "手册 §8.4 十类 + IoBound（x-23 Task 8）"
    );
    for (i, a) in TaskKind::ALL.iter().enumerate() {
        for (j, b) in TaskKind::ALL.iter().enumerate() {
            assert_eq!(i == j, a == b, "ALL[{i}] 与 ALL[{j}] 重复或比较失真");
        }
    }
}

#[test]
fn route_is_inline_strictly_below_threshold_and_rayon_from_threshold() {
    // 契约:阈值是干净切割点（off-by-one 由 n−1 / n 双侧锁定）
    // IoBound 为 IO 型（is_io_bound == true）,任意规模直投 Async,
    // 阈值切割仅对 CPU 型有语义——跳过（其断言见
    // `dispatch_async_is_reserved_or_reachable`）。
    let b = bridge();
    for kind in TaskKind::ALL {
        if kind.is_io_bound() {
            continue;
        }
        let threshold = b.threshold_of(kind);
        assert_eq!(
            b.route(kind, 0),
            DispatchPlan::Inline,
            "{kind:?}: 零条目必须就地 Inline"
        );
        assert_eq!(
            b.route(kind, threshold.saturating_sub(1)),
            DispatchPlan::Inline,
            "{kind:?}: n = threshold−1 必须 Inline"
        );
        assert_eq!(
            b.route(kind, threshold),
            DispatchPlan::Rayon,
            "{kind:?}: n = threshold 必须 Rayon（含边界）"
        );
        assert_eq!(
            b.route(kind, threshold.saturating_add(10_000)),
            DispatchPlan::Rayon,
            "{kind:?}: 远超阈值必须 Rayon"
        );
    }
}

#[test]
fn route_dispatches_only_io_bound_to_async() {
    // 契约（x-23 Task 8 后）:唯一 IO 型登记位 IoBound 在任意规模直投 Async;
    // 其余十类 CPU 型（手册 §8.4）永不落 Async（IO 不上 rayon 的对偶约束）。
    let b = bridge();
    for kind in TaskKind::ALL {
        if kind == TaskKind::IoBound {
            continue;
        }
        assert!(
            !kind.is_io_bound(),
            "{kind:?} 应为 CPU 型（手册 §8.4）——若新增 IO 型,同步更新本测试与治理台账"
        );
        assert_ne!(
            b.route(kind, usize::MAX),
            DispatchPlan::Async,
            "{kind:?}: 任意规模都不得落到 Async"
        );
    }
}

#[test]
fn dispatch_async_is_reachable_via_io_bound() {
    // 裁决（x-23 Task 8,关 C-05）:`TaskKind::IoBound`（L5 工作流 DAG 的 IO 节点）
    // 已登记 ⇒ `is_io_bound()` 对唯一变体返回 true ⇒ `DispatchPlan::Async` 对真实
    // 负载可达。本测试把「可达且仅经 IoBound 可达」变成可失败断言:若未来新增
    // IO 型变体或误删 IoBound,此处先红,提示同批审视路由与治理台账。
    let io_bound: Vec<TaskKind> = TaskKind::ALL
        .iter()
        .copied()
        .filter(|kind| kind.is_io_bound())
        .collect();
    assert_eq!(
        io_bound,
        vec![TaskKind::IoBound],
        "IO 型登记位必须恰为 [IoBound];新增 IO 型须同批审视 Async 路由语义: {io_bound:?}"
    );

    let b = bridge();
    // IoBound 在任意规模（含 0 与 usize::MAX）恒判 Async——判定序第一分支,阈值不参与
    for n in [0usize, 1, 10_000, usize::MAX] {
        assert_eq!(
            b.route(TaskKind::IoBound, n),
            DispatchPlan::Async,
            "IoBound 在 n={n} 时必须 Async"
        );
    }
    // 变体本身必须仍存在且可比较（下游比较/matches 不被破坏）
    assert_eq!(DispatchPlan::Async, DispatchPlan::Async);
}

#[test]
fn dispatch_plan_tristate_variants_are_mutually_distinct() {
    // 契约:三态互斥且可比较（路由结果可嵌入断言/日志,无需模式匹配解引用）
    let plans = [
        DispatchPlan::Inline,
        DispatchPlan::Rayon,
        DispatchPlan::Async,
    ];
    for (i, a) in plans.iter().enumerate() {
        for (j, b) in plans.iter().enumerate() {
            assert_eq!(i == j, a == b, "第 {i} 与第 {j} 态比较失真");
        }
    }
}
