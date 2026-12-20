//! 形式化验证器 CI 门禁端到端测试 — R2 解冻阶段③ 前置 2
//!
//! 对应架构层: L5 gsoe-evolution(门禁) × L4 decay-engine(验证器) × L4 偏好/因果夹具
//! 对应 ADR: ADR-052 待办 2(验证器 CI 门禁化)+ ADR-042(R2 冻结)+ ADR-331 W-L4-2(7/7 补齐)
//! 对应计划: R2 解冻阶段③ 前置 2
//!
//! # 闭环验证:真实验证器 → CI 门禁(用户要求 1 功能闭环)
//!
//! 本 E2E 在测试层(dev-dep 可依赖任意 crate)采集真实验证器输出,喂给
//! `FormalVerifierGate` 聚合为 CI 裁决——演示门禁的完整采集接线:
//! 各 crate 验证器 → 候选绑定 FormalEvidence → 门禁 evaluate → CiGateResult。
//!
//! # 三路径覆盖(用户要求 1)
//!
//! - **正常路径**:七属性全 Satisfied → 门禁通过
//! - **边界条件**:全 Skipped(证据不足)→ 门禁失败但非违规;min_satisfied 门槛
//! - **异常场景**:任一验证器 Violated → 门禁失败，携带属性名 + 反例
//!
//! preference-consistency / causal-consistency 两验证器按 L1-B-3 口径住根 E2E
//! 夹具（零生产消费者，ADR-331 W-L4-2 登记），经 `#[path]` 挂载进本采集链。

#[path = "causal_consistency_support.rs"]
mod causal_support;
#[path = "preference_consistency_support.rs"]
mod preference_support;

use decay_engine::formal::critic_monotonicity::CriticMonotonicityChecker;
use decay_engine::formal::invariant_closure::{InvariantClosureChecker, InvariantEdge};
use decay_engine::formal::lineage_checker::{
    LineageChecker, LineageEdge, LineageGraph, LineageNode,
};
use decay_engine::formal::{DecayConsistencyChecker, DecayEventKind, LevelTransition};
use decay_engine::shadow_breaker::ShadowModeCircuitBreaker;
use event_bus::EventMetadata;
use gsoe_evolution::formal_gate::FormalVerifierGate;
use nexus_contracts::spec::formal_props::{
    CandidateDigest, EvidenceBinding, FormalEvidence, FormalPropertyId, ProposalId, SignalCounts,
    VerificationResult,
};
use omega_learner::formal::LearningMonotonicityChecker;
use preference_support::{PreferenceConsistencyChecker, PreferencePair};

fn tr(event: DecayEventKind, before: f32, after: f32) -> LevelTransition {
    LevelTransition::new(event, before, after)
}

/// 采集七个注册属性的真实验证器输出（正常合法数据）。
fn collect_healthy_results() -> Vec<(FormalPropertyId, VerificationResult)> {
    let decay = DecayConsistencyChecker::new();
    let seq = [
        tr(DecayEventKind::TimeDecay, 1.0, 0.9),
        tr(DecayEventKind::ViolationPenalty, 0.9, 0.5),
        tr(DecayEventKind::Freeze, 0.5, 0.0),
    ];
    let closure = InvariantClosureChecker::new();
    let closure_edges = [InvariantEdge::new("derived", "inv-9")];
    let preference = PreferenceConsistencyChecker::new();
    let healthy_pairs = [
        PreferencePair::new("traj-a", "traj-b"),
        PreferencePair::new("traj-b", "traj-c"),
    ];
    let causal = causal_support::CausalConsistencyChecker::new();
    let events: Vec<EventMetadata> = ["quest-engine", "parliament", "seccore"]
        .iter()
        .map(|source| EventMetadata::new(*source))
        .collect();
    let lineage = LineageGraph::with_nodes_and_edges(
        vec![LineageNode::new("spec@v1"), LineageNode::new("spec@v2")],
        vec![LineageEdge::new("spec@v1", "spec@v2")],
    );

    vec![
        (
            FormalPropertyId::LineageDag,
            LineageChecker::verify_dag_property(&lineage),
        ),
        (
            FormalPropertyId::CriticMonotonicity,
            CriticMonotonicityChecker::new().verify_monotonicity(&[0.1, 0.2], &[0.1, 0.2]),
        ),
        (
            FormalPropertyId::PreferenceConsistency,
            preference.verify_preference_asymmetry(&healthy_pairs),
        ),
        (
            FormalPropertyId::CausalConsistency,
            causal.verify_event_id_ordering(&events),
        ),
        (
            FormalPropertyId::LearningMonotonicity,
            LearningMonotonicityChecker::new().verify_steps_monotonic(&[1, 5, 10]),
        ),
        (
            FormalPropertyId::DecayConsistency,
            decay.verify_decay_monotonic(&seq),
        ),
        (
            FormalPropertyId::InvariantClosure,
            closure.verify_dependency_acyclic(&closure_edges),
        ),
    ]
}

fn evidence(results: &[(FormalPropertyId, VerificationResult)]) -> FormalEvidence {
    FormalEvidence::from_results(
        EvidenceBinding::new(
            ProposalId::new("formal-verifier-gate-e2e"),
            CandidateDigest::new([11; 32]),
            3,
            SignalCounts {
                consensus: 2,
                red_team: 1,
            },
        ),
        results.iter().cloned(),
    )
}

fn replace_result(
    results: &mut [(FormalPropertyId, VerificationResult)],
    property: FormalPropertyId,
    result: VerificationResult,
) {
    let entry = results
        .iter_mut()
        .find(|entry| entry.0 == property)
        .expect("健康证据必须覆盖七个注册属性");
    entry.1 = result;
}

// ============================================================
// 正常路径:真实验证器全 Satisfied → 门禁通过
// ============================================================

#[test]
fn test_normal_real_verifiers_gate_passes() {
    let gate = FormalVerifierGate::new();
    let results = collect_healthy_results();
    let verdict = gate.evaluate(&evidence(&results));
    assert!(
        verdict.passed,
        "七属性真实验证器全 Satisfied 应通过 CI 门禁"
    );
    assert!(verdict.failures.is_empty());

    let summary = gate.summarize(&evidence(&results));
    assert_eq!(summary.violated, 0);
    assert_eq!(summary.satisfied, 7);
}

// ============================================================
// 异常场景:真实验证器 Violated → 门禁失败
// ============================================================

#[test]
fn test_exception_real_decay_violation_fails_gate() {
    let decay = DecayConsistencyChecker::new();
    let bad = [tr(DecayEventKind::ViolationPenalty, 0.5, 0.9)];
    let mut results = collect_healthy_results();
    replace_result(
        &mut results,
        FormalPropertyId::DecayConsistency,
        decay.verify_decay_monotonic(&bad),
    );
    let verdict = FormalVerifierGate::new().evaluate(&evidence(&results));
    assert!(!verdict.passed, "衰减违规应门禁失败");
    assert!(verdict.failures[0].message.contains("decay-consistency"));
}

#[test]
fn test_exception_real_invariant_cycle_fails_gate() {
    let closure = InvariantClosureChecker::new();
    let cyclic = [InvariantEdge::new("a", "b"), InvariantEdge::new("b", "a")];
    let mut results = collect_healthy_results();
    replace_result(
        &mut results,
        FormalPropertyId::InvariantClosure,
        closure.verify_dependency_acyclic(&cyclic),
    );
    let verdict = FormalVerifierGate::new().evaluate(&evidence(&results));
    assert!(!verdict.passed, "不变量环应门禁失败");
    assert!(verdict.failures[0].message.contains("invariant-closure"));
}

/// 异常:偏好非对称违反(A ≻ B 与 B ≻ A 并存)→ 门禁失败(ADR-331 W-L4-2 实装)
#[test]
fn test_exception_real_preference_asymmetry_violation_fails_gate() {
    let checker = PreferenceConsistencyChecker::new();
    let bad = [PreferencePair::new("a", "b"), PreferencePair::new("b", "a")];
    let mut results = collect_healthy_results();
    replace_result(
        &mut results,
        FormalPropertyId::PreferenceConsistency,
        checker.verify_preference_asymmetry(&bad),
    );
    let verdict = FormalVerifierGate::new().evaluate(&evidence(&results));
    assert!(!verdict.passed, "偏好非对称违反应门禁失败");
    assert!(verdict.failures[0]
        .message
        .contains("preference-consistency"));
}

/// 异常:偏好传递闭包成环(A ≻ B ≻ C ≻ A)→ 门禁失败(ADR-331 W-L4-2 实装)
#[test]
fn test_exception_real_preference_cycle_violation_fails_gate() {
    let checker = PreferenceConsistencyChecker::new();
    let bad = [
        PreferencePair::new("a", "b"),
        PreferencePair::new("b", "c"),
        PreferencePair::new("c", "a"),
    ];
    let mut results = collect_healthy_results();
    replace_result(
        &mut results,
        FormalPropertyId::PreferenceConsistency,
        checker.verify_preference_transitive_closure(&bad),
    );
    let verdict = FormalVerifierGate::new().evaluate(&evidence(&results));
    assert!(!verdict.passed, "偏好环应门禁失败");
}

/// 边界:空偏好集/单事件 → Skipped → 证据不足失败(非违规,fail-closed)
#[test]
fn test_boundary_real_skipped_fails_closed_not_violation() {
    let preference = PreferenceConsistencyChecker::new();
    let mut results = collect_healthy_results();
    replace_result(
        &mut results,
        FormalPropertyId::PreferenceConsistency,
        preference.verify_preference_asymmetry(&[]),
    );
    let verdict = FormalVerifierGate::new().evaluate(&evidence(&results));
    assert!(!verdict.passed, "Skipped 证据不足应失败");
    assert!(
        verdict
            .failures
            .iter()
            .any(|failure| failure.message.contains("Skipped")),
        "Skipped 应给出证据不足措辞: {:?}",
        verdict.failures
    );

    let causal = causal_support::CausalConsistencyChecker::new();
    let single = vec![EventMetadata::new("only-source")];
    let mut results = collect_healthy_results();
    replace_result(
        &mut results,
        FormalPropertyId::CausalConsistency,
        causal.verify_event_id_ordering(&single),
    );
    let verdict = FormalVerifierGate::new().evaluate(&evidence(&results));
    assert!(!verdict.passed, "单事件 Skipped 证据不足应失败");
}

// ============================================================
// 边界条件
// ============================================================

/// 边界:min_satisfied 门槛不能削弱 Strict 的七属性完整性要求。
#[test]
fn test_boundary_strict_min_satisfied_threshold() {
    let results = collect_healthy_results();
    assert!(
        FormalVerifierGate::with_min_satisfied(4)
            .evaluate(&evidence(&results))
            .passed
    );
    assert!(
        FormalVerifierGate::with_min_satisfied(7)
            .evaluate(&evidence(&results))
            .passed
    );

    let mut incomplete = results;
    replace_result(
        &mut incomplete,
        FormalPropertyId::LearningMonotonicity,
        nexus_contracts::formal_props::VerificationResult::Skipped {
            reason: "无学习证据".to_string(),
        },
    );
    assert!(
        !FormalVerifierGate::with_min_satisfied(6)
            .evaluate(&evidence(&incomplete))
            .passed
    );
}

/// 边界:空输入 → fail-closed 失败
#[test]
fn test_boundary_empty_fails() {
    assert!(!FormalVerifierGate::new().evaluate(&evidence(&[])).passed);
}

// ============================================================
// 门禁 + 熔断器协同:CI 门禁失败 ⇔ 熔断器拒绝(一致性)
// ============================================================

/// 门禁与熔断器对同一验证结果应给出一致裁决(都基于 fail-closed)
#[test]
fn test_gate_and_breaker_consistent_on_violation() {
    let closure = InvariantClosureChecker::new();
    let cyclic = [InvariantEdge::new("a", "b"), InvariantEdge::new("b", "a")];
    let cycle_result = closure.verify_dependency_acyclic(&cyclic);
    let mut results = collect_healthy_results();
    replace_result(
        &mut results,
        FormalPropertyId::InvariantClosure,
        cycle_result.clone(),
    );

    let gate_verdict = FormalVerifierGate::new().evaluate(&evidence(&results));
    assert!(!gate_verdict.passed);

    let mut cb = ShadowModeCircuitBreaker::new();
    let breaker_verdict = cb.observe(&[cycle_result]);
    assert!(!breaker_verdict.is_permitted());
    assert!(cb.is_tripped());

    assert_eq!(gate_verdict.passed, breaker_verdict.is_permitted());
}
