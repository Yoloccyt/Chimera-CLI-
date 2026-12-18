//! mas-sched 控制面黑盒不变量测试 — Con-02 租约控制面修复的端到端验证
//!
//! 对应架构层: L9 Quest（mas-sched 控制面，ADR-145）
//!
//! ## 覆盖的不变量（全部仅经公开 API 验证，不触碰内部状态）
//! 1. **参考模型等价**：任意操作序列下 `SimplePeerScheduler` 的输出与独立参考模型逐位一致
//!    （claim 判定顺序：时长 → 任务独占 → 配额；handoff：未找到 → 过期 → 同 peer 幂等 →
//!    目标已声明配额 → 归属更新；renew/should_run 语义）。
//! 2. **配额守恒**：任一已声明上限的 peer，活跃租约数恒 ≤ 其最近一次成功 claim 声明的
//!    `max_concurrent`（claim 与 handoff 两条增长路径同时受约束）。
//! 3. **并发单持有者**：并发 handoff 后租约恰有一个有效持有者（renew 探针验证）。
//! 4. **并发状态一致**：claim / handoff / HANDOFF 释放 / renew 并发交错后，租约表与
//!    `should_run` 裁决、续期主体保持一致（不存在半更新状态）。
//! 5. **拒绝零副作用**：handoff 目标配额拒绝不改变租约归属与原持有者续期能力；
//!    handoff 配额拒绝与限流拒绝不消耗限流窗口配额。
//!
//! ## 语法约束（§4.1 规范）
//! proptest 1.11+ 用 block-named 语法：`fn name(arg in strategy) { body }`

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)] // 测试码 unwrap/expect 为 Rust 惯用法；E-5 lint 意在治理生产码

use std::collections::HashMap;
use std::sync::{Arc, Barrier};
use std::thread;

use mas_sched::{
    ClaimOutcome, DenyReason, PeerScheduler, Priority, Quota, RenewOutcome, SchedError,
    ShouldRunVerdict, SimplePeerScheduler, TaskId, TodoClaim, HANDOFF,
};
use proptest::prelude::*;

// ============================================================
// 参考模型（仅依据对外契约推导，不复用实现代码）
// ============================================================

/// 任务/peer 编号 → 稳定名称（小规模取值域让操作序列充分碰撞同一任务/peer）
fn task_name(t: usize) -> String {
    format!("t{t}")
}

fn peer_name(p: usize) -> String {
    format!("p{p}")
}

fn claim_for(task: usize, peer: usize, max_concurrent: usize, est_ms: u64) -> TodoClaim {
    let mut c = TodoClaim::new(task_name(task), peer_name(peer), Priority::Medium, est_ms);
    c.quota.max_concurrent = max_concurrent;
    c
}

/// 控制面一次调用（参数用编号表示，便于模型与真实调度器共享同一输入）
#[derive(Debug, Clone)]
enum Op {
    Claim {
        task: usize,
        peer: usize,
        limit: usize,
        est_ms: u64,
    },
    Renew {
        task: usize,
        peer: usize,
    },
    /// `to == None` 表示 `HANDOFF` 哨兵（释放回编排层）
    Handoff {
        task: usize,
        to: Option<usize>,
    },
    ShouldRun {
        task: usize,
    },
}

fn arb_op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (
            0usize..4,
            0usize..3,
            1usize..4,
            prop_oneof![
                Just(0u64),
                Just(10_000),
                Just(300_000),
                Just(300_001),
                Just(400_000)
            ]
        )
            .prop_map(|(task, peer, limit, est_ms)| Op::Claim {
                task,
                peer,
                limit,
                est_ms
            }),
        (0usize..4, 0usize..3).prop_map(|(task, peer)| Op::Renew { task, peer }),
        (0usize..4, proptest::option::of(0usize..3))
            .prop_map(|(task, to)| Op::Handoff { task, to }),
        (0usize..4).prop_map(|task| Op::ShouldRun { task }),
    ]
}

/// 可比较的预期结果（错误按对外变体归类，不依赖内部细节）
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// `Ok(())` = Granted
    Claim(Result<(), DenyReason>),
    Renew(Result<RenewOutcome, RenewErr>),
    Handoff(Result<(), HandoffErr>),
    Verdict(ShouldRunVerdict),
}

#[derive(Debug, PartialEq, Eq)]
enum RenewErr {
    TaskNotFound,
    LeaseHolderMismatch,
    Other,
}

#[derive(Debug, PartialEq, Eq)]
enum HandoffErr {
    TaskNotFound,
    LeaseExpired,
    HandoffQuotaExceeded { active: usize, limit: usize },
    Other,
}

/// 独立参考模型：活跃租约表 + 已声明上限表（不建模过期——测试序列在毫秒级完成）
#[derive(Debug, Default)]
struct Model {
    /// task → peer（存在即持有未过期租约）
    owners: HashMap<usize, usize>,
    /// peer → 最近一次成功 claim 声明的 max_concurrent
    declared_limits: HashMap<usize, usize>,
}

impl Model {
    fn active(&self, peer: usize) -> usize {
        self.owners.values().filter(|&&p| p == peer).count()
    }

    fn apply(&mut self, op: &Op) -> Outcome {
        match op {
            Op::Claim {
                task,
                peer,
                limit,
                est_ms,
            } => {
                // 判定顺序：时长 → 任务独占 → 配额 → 授予并记录声明上限
                if *est_ms > Quota::default().max_duration_ms {
                    return Outcome::Claim(Err(DenyReason::DurationExceedsQuota));
                }
                if self.owners.contains_key(task) {
                    return Outcome::Claim(Err(DenyReason::TaskClaimed));
                }
                if self.active(*peer) >= *limit {
                    return Outcome::Claim(Err(DenyReason::QuotaExceeded));
                }
                self.owners.insert(*task, *peer);
                self.declared_limits.insert(*peer, *limit);
                Outcome::Claim(Ok(()))
            }
            Op::Renew { task, peer } => match self.owners.get(task) {
                None => Outcome::Renew(Err(RenewErr::TaskNotFound)),
                Some(owner) if owner != peer => Outcome::Renew(Err(RenewErr::LeaseHolderMismatch)),
                Some(_) => Outcome::Renew(Ok(RenewOutcome::Renewed)),
            },
            Op::Handoff { task, to } => {
                let Some(owner) = self.owners.get(task).copied() else {
                    return Outcome::Handoff(Err(HandoffErr::TaskNotFound));
                };
                let Some(target) = to else {
                    self.owners.remove(task);
                    return Outcome::Handoff(Ok(()));
                };
                if owner == *target {
                    return Outcome::Handoff(Ok(()));
                }
                if let Some(&limit) = self.declared_limits.get(target) {
                    let active = self.active(*target);
                    if active >= limit {
                        return Outcome::Handoff(Err(HandoffErr::HandoffQuotaExceeded {
                            active,
                            limit,
                        }));
                    }
                }
                self.owners.insert(*task, *target);
                Outcome::Handoff(Ok(()))
            }
            Op::ShouldRun { task } => Outcome::Verdict(if self.owners.contains_key(task) {
                ShouldRunVerdict::Run
            } else {
                ShouldRunVerdict::NoActionableWork
            }),
        }
    }
}

fn exec_real(sched: &SimplePeerScheduler, op: &Op) -> Outcome {
    match op {
        Op::Claim {
            task,
            peer,
            limit,
            est_ms,
        } => {
            let c = claim_for(*task, *peer, *limit, *est_ms);
            match sched.claim(&c) {
                ClaimOutcome::Granted(_) => Outcome::Claim(Ok(())),
                ClaimOutcome::Denied(reason) => Outcome::Claim(Err(reason)),
            }
        }
        Op::Renew { task, peer } => match sched.renew_lease(&task_name(*task), &peer_name(*peer)) {
            Ok(outcome) => Outcome::Renew(Ok(outcome)),
            Err(SchedError::TaskNotFound(_)) => Outcome::Renew(Err(RenewErr::TaskNotFound)),
            Err(SchedError::LeaseHolderMismatch(..)) => {
                Outcome::Renew(Err(RenewErr::LeaseHolderMismatch))
            }
            Err(_) => Outcome::Renew(Err(RenewErr::Other)),
        },
        Op::Handoff { task, to } => {
            let target = to.map(peer_name).unwrap_or_else(|| HANDOFF.to_string());
            match sched.handoff(&task_name(*task), &target) {
                Ok(()) => Outcome::Handoff(Ok(())),
                Err(SchedError::TaskNotFound(_)) => Outcome::Handoff(Err(HandoffErr::TaskNotFound)),
                Err(SchedError::LeaseExpired(_)) => Outcome::Handoff(Err(HandoffErr::LeaseExpired)),
                Err(SchedError::HandoffQuotaExceeded { active, limit, .. }) => {
                    Outcome::Handoff(Err(HandoffErr::HandoffQuotaExceeded { active, limit }))
                }
                Err(_) => Outcome::Handoff(Err(HandoffErr::Other)),
            }
        }
        Op::ShouldRun { task } => Outcome::Verdict(sched.should_run(&task_name(*task))),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// 任意操作序列下真实调度器与参考模型逐位一致，且配额守恒不变量恒成立
    #[test]
    fn operations_match_reference_model_and_preserve_quota_invariant(
        ops in prop::collection::vec(arb_op(), 0..40),
    ) {
        let sched = SimplePeerScheduler::new();
        let mut model = Model::default();

        for (step, op) in ops.iter().enumerate() {
            let actual = exec_real(&sched, op);
            let expected = model.apply(op);
            prop_assert_eq!(
                &actual,
                &expected,
                "第 {} 步输出不一致 op={:?}",
                step,
                op
            );
            // 不变量 1：已声明上限的 peer，活跃租约数不得超过其声明上限
            for (&peer, &limit) in &model.declared_limits {
                let active = model.active(peer);
                prop_assert!(
                    active <= limit,
                    "第 {} 步 peer p{} 活跃 {} 超过声明上限 {}",
                    step,
                    peer,
                    active,
                    limit
                );
            }
            // 不变量 2：租约表大小与模型完全一致（黑盒 lease_count）
            prop_assert_eq!(
                sched.lease_count(),
                model.owners.len(),
                "第 {} 步 lease_count 不一致",
                step
            );
            // 不变量 3：每个任务的 should_run 与租约表一致
            for task in 0usize..4 {
                let verdict = sched.should_run(&task_name(task));
                let expected_verdict = if model.owners.contains_key(&task) {
                    ShouldRunVerdict::Run
                } else {
                    ShouldRunVerdict::NoActionableWork
                };
                prop_assert_eq!(
                    verdict,
                    expected_verdict,
                    "第 {} 步任务 t{} 的 should_run 不一致",
                    step,
                    task
                );
            }
        }
    }
}

// ============================================================
// 并发不变量（Barrier 对齐起跑，放大竞态窗口）
// ============================================================

/// 并发 handoff 到多个未声明上限目标：全部成功，最终恰有一个有效持有者
#[test]
fn concurrent_handoff_has_exactly_one_owner() {
    const N: usize = 12;
    let sched = Arc::new(SimplePeerScheduler::new());
    let c = claim_for(0, 0, 4, 60_000);
    assert!(matches!(sched.claim(&c), ClaimOutcome::Granted(_)));

    let gate = Arc::new(Barrier::new(N));
    let handles: Vec<_> = (0..N)
        .map(|i| {
            let sched = Arc::clone(&sched);
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                gate.wait();
                sched.handoff("t0", &format!("target-{i}")).is_ok()
            })
        })
        .collect();
    let mut succeeded = 0usize;
    for h in handles {
        if h.join().expect("并发 handoff 线程应正常退出") {
            succeeded += 1;
        }
    }
    assert_eq!(succeeded, N, "未声明上限目标的所有 handoff 均应成功");
    assert_eq!(sched.lease_count(), 1, "移交不得复制租约");

    // renew 探针：恰有一个 peer 能续期（即最终持有者）
    let owners: Vec<String> = (0..N)
        .map(|i| format!("target-{i}"))
        .filter(|peer| sched.renew_lease("t0", peer).is_ok())
        .collect();
    assert_eq!(
        owners.len(),
        1,
        "并发移交后租约必须恰有一个持有者: {owners:?}"
    );
    assert_eq!(sched.should_run("t0"), ShouldRunVerdict::Run);
}

/// 并发 handoff 争抢已声明配额目标（上限 1）：恰一个成功，其余 HandoffQuotaExceeded
#[test]
fn concurrent_handoff_to_declared_target_grants_exactly_one() {
    const N: usize = 12;
    let sched = Arc::new(SimplePeerScheduler::new());
    // 目标 p2 声明上限 1 后释放其租约：声明保留、活跃归 0
    assert!(matches!(
        sched.claim(&claim_for(0, 2, 1, 60_000)),
        ClaimOutcome::Granted(_)
    ));
    sched.handoff("t0", HANDOFF).expect("释放 p2 租约");

    // 源 peer p1 持有 N 个任务（上限 N）
    for i in 0..N {
        let mut c = TodoClaim::new(format!("job-{i}"), "p1", Priority::Medium, 60_000);
        c.quota.max_concurrent = N;
        assert!(matches!(sched.claim(&c), ClaimOutcome::Granted(_)));
    }

    let gate = Arc::new(Barrier::new(N));
    let handles: Vec<_> = (0..N)
        .map(|i| {
            let sched = Arc::clone(&sched);
            let gate = Arc::clone(&gate);
            thread::spawn(move || {
                gate.wait();
                match sched.handoff(&format!("job-{i}"), "p2") {
                    Ok(()) => 1usize,
                    Err(SchedError::HandoffQuotaExceeded { .. }) => 0,
                    Err(other) => panic!("意外错误: {other:?}"),
                }
            })
        })
        .collect();
    let succeeded: usize = handles
        .into_iter()
        .map(|h| h.join().expect("并发 handoff 线程应正常退出"))
        .sum();
    assert_eq!(succeeded, 1, "目标声明上限 1，并发移交必须恰一个成功");
    // renew 探针：恰有一个任务归属 p2
    let owned_by_p2 = (0..N)
        .filter(|i| sched.renew_lease(&format!("job-{i}"), "p2").is_ok())
        .count();
    assert_eq!(owned_by_p2, 1, "目标最终只能持有一个任务");
}

/// 并发 claim / handoff / HANDOFF 释放 / renew 交错后，租约表与裁决/续期主体保持一致
#[test]
fn concurrent_mixed_ops_keep_state_consistent() {
    const ROUNDS: usize = 32;
    const THREADS: usize = 6;

    for _ in 0..ROUNDS {
        let sched = Arc::new(SimplePeerScheduler::new());
        let gate = Arc::new(Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);

        for i in 0..THREADS {
            let sched = Arc::clone(&sched);
            let gate = Arc::clone(&gate);
            handles.push(thread::spawn(move || {
                gate.wait();
                match i {
                    // 两条 claim 线：同一任务 t0、不同 peer（p0/p1），配额 4
                    0 => {
                        let _ = sched.claim(&claim_for(0, 0, 4, 60_000));
                    }
                    1 => {
                        let _ = sched.claim(&claim_for(0, 1, 4, 60_000));
                    }
                    // 两条移交/释放线：扩宽与 claim 的交错窗口
                    2 => {
                        let _ = sched.handoff("t0", "p1");
                    }
                    3 => {
                        let _ = sched.handoff("t0", HANDOFF);
                    }
                    // 续期线 + 再释放线
                    4 => {
                        let _ = sched.renew_lease("t0", "p0");
                    }
                    _ => {
                        let _ = sched.handoff("t0", HANDOFF);
                    }
                }
            }));
        }
        for h in handles {
            h.join().expect("并发混合操作线程应正常退出");
        }

        let count = sched.lease_count();
        assert!(count <= 1, "同一任务租约数只能为 0 或 1，实际 {count}");
        let holders: Vec<&str> = ["p0", "p1"]
            .into_iter()
            .filter(|peer| sched.renew_lease("t0", peer).is_ok())
            .collect();
        if count == 1 {
            assert_eq!(holders.len(), 1, "有租约时恰有一个有效持有者: {holders:?}");
            assert_eq!(sched.should_run("t0"), ShouldRunVerdict::Run);
        } else {
            assert!(holders.is_empty(), "无租约时不应有可续期主体: {holders:?}");
            assert_eq!(sched.should_run("t0"), ShouldRunVerdict::NoActionableWork);
        }
    }
}

// ============================================================
// 拒绝零副作用 / 限流配额回归（黑盒）
// ============================================================

/// handoff 配额拒绝零副作用：原持有者仍可续期；目标释放容量后可正常接收移交
#[test]
fn handoff_quota_rejection_is_side_effect_free() {
    let sched = SimplePeerScheduler::new();
    // p1 声明上限 1 并持有 t0 → 活跃已满
    assert!(matches!(
        sched.claim(&claim_for(0, 1, 1, 60_000)),
        ClaimOutcome::Granted(_)
    ));
    // p0 持有 t1
    assert!(matches!(
        sched.claim(&claim_for(1, 0, 4, 60_000)),
        ClaimOutcome::Granted(_)
    ));

    match sched.handoff("t1", "p1") {
        Err(SchedError::HandoffQuotaExceeded {
            task_id,
            peer_id,
            active,
            limit,
        }) => {
            assert_eq!(task_id, TaskId::from("t1"));
            assert_eq!(peer_id, "p1");
            assert_eq!((active, limit), (1, 1));
        }
        other => panic!("预期 HandoffQuotaExceeded,实际 {other:?}"),
    }
    // 零副作用：原持有者仍可续期，目标仍非持有者
    assert_eq!(
        sched.renew_lease("t1", "p0"),
        Ok(RenewOutcome::Renewed),
        "拒绝后原持有者必须仍可续期"
    );
    assert!(
        sched.renew_lease("t1", "p1").is_err(),
        "拒绝后目标不得成为持有者"
    );

    // 目标释放自身租约后容量恢复 → 移交成功
    sched.handoff("t0", HANDOFF).expect("释放 p1 的租约");
    sched.handoff("t1", "p1").expect("目标容量恢复后移交应成功");
    assert_eq!(sched.renew_lease("t1", "p1"), Ok(RenewOutcome::Renewed));
}

/// 被时长/独占/配额拒绝的 claim 不消耗限流窗口配额；限流拒绝不改变租约表
#[test]
fn rejected_claims_do_not_consume_rate_budget() {
    // 单 peer 窗口内上限 2 次（窗口 100s 覆盖测试时长）
    let sched = SimplePeerScheduler::with_rate_limit(2, 100_000);

    // 1) 时长超限拒绝 → 不计费
    let too_long = claim_for(0, 0, 4, Quota::default().max_duration_ms + 1);
    assert_eq!(
        sched.claim(&too_long),
        ClaimOutcome::Denied(DenyReason::DurationExceedsQuota)
    );

    // 2) 有效 claim #1（消耗第 1 个令牌；p0 活跃 1，配额 1 已满）
    assert!(matches!(
        sched.claim(&claim_for(0, 0, 1, 10_000)),
        ClaimOutcome::Granted(_)
    ));

    // 3) 配额拒绝 → 不计费（不消耗第 2 个令牌）
    assert_eq!(
        sched.claim(&claim_for(1, 0, 1, 10_000)),
        ClaimOutcome::Denied(DenyReason::QuotaExceeded)
    );

    // 4) 任务独占拒绝 → 不计费
    assert_eq!(
        sched.claim(&claim_for(0, 0, 4, 10_000)),
        ClaimOutcome::Denied(DenyReason::TaskClaimed)
    );

    // 5) 释放后有效 claim #2（消耗第 2 个令牌）
    sched.handoff("t0", HANDOFF).expect("释放 t0");
    assert!(matches!(
        sched.claim(&claim_for(1, 0, 1, 10_000)),
        ClaimOutcome::Granted(_)
    ));

    // 6) 再释放后第 3 次有效 claim → 撞上频率上限，且不改变租约表
    sched.handoff("t1", HANDOFF).expect("释放 t1");
    assert_eq!(
        sched.claim(&claim_for(2, 0, 1, 10_000)),
        ClaimOutcome::Denied(DenyReason::RateLimited)
    );
    assert_eq!(sched.lease_count(), 0, "限流拒绝不得产生租约");
}
