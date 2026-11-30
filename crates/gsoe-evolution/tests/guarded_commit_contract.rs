//! D-05/D-06：formal 门拒绝与取消不得污染策略、世代、信号或提议。
#![allow(clippy::expect_used, clippy::unwrap_used)]
#![forbid(unsafe_code)]

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use decay_engine::ShadowModeCircuitBreaker;
use event_bus::EventBus;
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

struct NoopWake;

impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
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

fn satisfied_evidence(proposal: &gsoe_evolution::EvolutionProposal) -> FormalEvidence {
    FormalEvidence::from_results(
        proposal.binding().clone(),
        FormalPropertyId::ALL.into_iter().map(|property| {
            (
                property,
                VerificationResult::Satisfied { samples_tested: 1 },
            )
        }),
    )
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
async fn guarded_commit_does_not_await_after_state_change() {
    let bus = EventBus::new();
    let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus);
    engine.handle_consensus_reached();
    engine.handle_red_team_audit();
    let policy = engine.current_policy().clone();
    let proposal = engine.propose().expect("生成候选失败");
    let evidence = satisfied_evidence(&proposal);
    assert!(FormalVerifierGate::new().evaluate(&evidence).passed);

    let mut breaker = ShadowModeCircuitBreaker::new();
    let mut commit = Box::pin(engine.commit(proposal, evidence, &mut breaker, None));
    let waker = Waker::from(Arc::new(NoopWake));
    let first_poll = Future::poll(commit.as_mut(), &mut Context::from_waker(&waker));
    assert!(
        matches!(first_poll, Poll::Ready(Ok(_))),
        "guarded commit 应在一次 poll 内完成，不得在状态提交后等待事件: {first_poll:?}"
    );
    drop(commit);
    assert_eq!(engine.generation(), 1);
    assert_ne!(engine.current_policy(), &policy);
    assert_eq!(engine.signal_counts(), SignalCounts::default());

    // 当前 EventBus::publish 恰好同步 Ready，单次 poll 不能证明未来收紧事件总线后
    // 仍无取消点；用结构契约禁止 commit_evolution 引入任何 await。
    let source = include_str!("../src/engine.rs");
    let (_, commit_body) = source
        .split_once("async fn commit_evolution")
        .expect("commit_evolution 定义不得缺失");
    let (commit_body, _) = commit_body
        .split_once("/// 执行单轮进化")
        .expect("commit_evolution 后的文档锚点不得缺失");
    assert!(
        !commit_body.contains(".await"),
        "D-06：commit_evolution 在状态提交后仍含 await；必须同步发布事件"
    );
}
