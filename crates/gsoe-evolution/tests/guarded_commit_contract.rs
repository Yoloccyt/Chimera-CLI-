//! D-05/D-06：formal 门拒绝与取消不得污染策略、世代、信号或提议。
#![allow(clippy::expect_used, clippy::unwrap_used)]
#![forbid(unsafe_code)]

use decay_engine::ShadowModeCircuitBreaker;
use gsoe_evolution::{
    EvolutionPolicy, FormalEvidenceCollector, FormalVerifierGate, GsoeConfig, GsoeError,
    GsoeEvolutionEngine,
};
use nexus_contracts::spec::formal_props::{
    EvidenceBinding, FormalEvidence, FormalPropertyId, SignalCounts, VerificationResult,
};

struct MockCollector {
    result: VerificationResult,
}

impl FormalEvidenceCollector for MockCollector {
    fn collect(
        &self,
        binding: &EvidenceBinding,
        _candidate: &EvolutionPolicy,
    ) -> Result<FormalEvidence, GsoeError> {
        Ok(FormalEvidence::from_results(
            binding.clone(),
            FormalPropertyId::ALL
                .into_iter()
                .map(|property| (property, self.result.clone())),
        ))
    }
}

fn skipped_collector() -> MockCollector {
    MockCollector {
        result: VerificationResult::Skipped {
            reason: "mock collector: no observation".into(),
        },
    }
}

fn failed_collector() -> MockCollector {
    MockCollector {
        result: VerificationResult::Violated {
            counterexample: "mock collector: invariant violated".into(),
            samples_tested: 1,
        },
    }
}

fn seeded_engine() -> GsoeEvolutionEngine {
    let mut engine = GsoeEvolutionEngine::new(GsoeConfig::default());
    engine.handle_consensus_reached();
    engine.handle_red_team_audit();
    engine
}

fn assert_state_unchanged(
    engine: &GsoeEvolutionEngine,
    policy: &EvolutionPolicy,
    signals: SignalCounts,
) {
    assert_eq!(engine.generation(), 0, "拒绝/取消不得推进世代");
    assert_eq!(engine.current_policy(), policy, "拒绝/取消不得替换策略");
    assert_eq!(engine.signal_counts(), signals, "拒绝/取消不得消费信号");
}

async fn assert_rejected_without_mutation(collector: MockCollector) {
    let mut engine = seeded_engine();
    let policy = engine.current_policy().clone();
    let signals = engine.signal_counts();
    let proposal = engine.propose().expect("生成候选失败");
    let evidence = collector
        .collect(proposal.binding(), proposal.new_policy())
        .expect("mock collector 应返回结构化证据");
    assert!(
        !FormalVerifierGate::new().evaluate(&evidence).passed,
        "测试夹具必须先被 Strict 门拒绝"
    );

    let result = engine
        .commit(
            proposal,
            evidence,
            &mut ShadowModeCircuitBreaker::new(),
            None,
        )
        .await;
    assert!(result.is_err(), "Skipped/Violated 证据不得提交");
    assert_state_unchanged(&engine, &policy, signals);
}

#[tokio::test]
async fn skipped_collector_evidence_preserves_policy_generation_and_signals() {
    assert_rejected_without_mutation(skipped_collector()).await;
}

#[tokio::test]
async fn failed_collector_evidence_preserves_policy_generation_and_signals() {
    assert_rejected_without_mutation(failed_collector()).await;
}

#[tokio::test]
async fn public_evolve_once_must_not_bypass_formal_guard() {
    let collector = skipped_collector();
    let mut engine = seeded_engine();
    let policy = engine.current_policy().clone();
    let signals = engine.signal_counts();
    let probe = engine.propose().expect("生成门禁探针失败");
    let evidence = collector
        .collect(probe.binding(), probe.new_policy())
        .expect("mock collector 应返回结构化证据");
    assert!(!FormalVerifierGate::new().evaluate(&evidence).passed);

    let result = engine.evolve_once().await;
    assert!(
        result.is_err(),
        "公开 evolve_once 绕过了 collector/formal gate/breaker，实际提交了 {:?}",
        result
    );
    assert_state_unchanged(&engine, &policy, signals);
}

#[tokio::test]
async fn cancelling_commit_before_first_poll_leaves_no_half_commit() {
    let mut engine = seeded_engine();
    let policy = engine.current_policy().clone();
    let signals = engine.signal_counts();
    let proposal = engine.propose().expect("生成候选失败");
    let evidence = FormalEvidence::from_results(
        proposal.binding().clone(),
        FormalPropertyId::ALL.into_iter().map(|property| {
            (
                property,
                VerificationResult::Satisfied { samples_tested: 1 },
            )
        }),
    );

    let mut breaker = ShadowModeCircuitBreaker::new();
    let commit = Box::pin(engine.commit(proposal, evidence, &mut breaker, None));
    // 直接丢弃尚未 poll 的提交 future，确定性覆盖调用方取消的首次 poll 前边界。
    drop(commit);

    assert_state_unchanged(&engine, &policy, signals);
}
