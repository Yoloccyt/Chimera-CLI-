//! A7 candidate-bound formal evidence and single-pending-proposal contract.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use decay_engine::{BreakerState, ShadowModeCircuitBreaker};
use gsoe_evolution::{GsoeConfig, GsoeError, GsoeEvolutionEngine};
use nexus_contracts::spec::formal_props::{
    CandidateDigest, EvidenceBinding, FormalEvidence, FormalEvidenceError, FormalPropertyId,
    ProposalId, SignalCounts, VerificationResult,
};

fn evidence(binding: EvidenceBinding, violated: bool) -> FormalEvidence {
    FormalEvidence::from_results(
        binding,
        FormalPropertyId::ALL.into_iter().map(|property| {
            let result = if violated && property == FormalPropertyId::DecayConsistency {
                VerificationResult::Violated {
                    counterexample: "decay increased".into(),
                    samples_tested: 4,
                }
            } else {
                VerificationResult::Satisfied { samples_tested: 4 }
            };
            (property, result)
        }),
    )
}

#[tokio::test]
async fn candidate_a_evidence_cannot_commit_candidate_b() {
    let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
    let candidate_a = engine.propose().expect("candidate A");
    let evidence_a = evidence(candidate_a.binding().clone(), false);
    let candidate_b = engine.propose().expect("candidate B");

    assert!(matches!(
        engine
            .commit(
                candidate_a,
                evidence_a.clone(),
                &mut ShadowModeCircuitBreaker::new(),
                None
            )
            .await,
        Err(GsoeError::StaleProposal { .. })
    ));
    assert!(matches!(
        engine
            .commit(
                candidate_b,
                evidence_a,
                &mut ShadowModeCircuitBreaker::new(),
                None
            )
            .await,
        Err(GsoeError::StaleProposal { .. })
    ));
    assert_eq!(engine.generation(), 0);

    let replacement = engine.propose().expect("replacement candidate");
    engine
        .commit(
            replacement.clone(),
            evidence(replacement.binding().clone(), false),
            &mut ShadowModeCircuitBreaker::new(),
            None,
        )
        .await
        .expect("matching evidence commits its own candidate");
    assert_eq!(engine.generation(), 1);
}

#[tokio::test]
async fn violated_evidence_is_observed_before_gate_and_preserves_engine_state() {
    let bus = event_bus::EventBus::new();
    let mut rx = bus.subscribe();
    let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone());
    engine.handle_consensus_reached();
    let policy = engine.current_policy().clone();
    let proposal = engine.propose().expect("proposal");
    let mut breaker = ShadowModeCircuitBreaker::new();

    let result = engine
        .commit(
            proposal.clone(),
            evidence(proposal.binding().clone(), true),
            &mut breaker,
            Some(&bus),
        )
        .await;

    assert!(matches!(
        result,
        Err(GsoeError::FormalVerificationRejected { .. })
    ));
    assert_eq!(breaker.state(), BreakerState::Tripped);
    assert_eq!(breaker.observations(), 1);
    assert_eq!(engine.generation(), 0);
    assert_eq!(engine.current_policy(), &policy);
    assert_eq!(
        engine.signal_counts(),
        SignalCounts {
            consensus: 1,
            red_team: 0
        }
    );
    match rx.try_recv() {
        Ok(Some(event_bus::NexusEvent::FormalVerificationFailed { .. })) => {}
        other => panic!("拒绝路径应发布 FormalVerificationFailed，实际收到: {other:?}"),
    }
    let mut audit_events = Vec::new();
    while let Ok(Some(event)) = rx.try_recv() {
        audit_events.push(event);
    }
    assert!(
        audit_events.iter().all(|event| matches!(
            event,
            event_bus::NexusEvent::FormalVerificationFailed { .. }
                | event_bus::NexusEvent::ShadowBreakerTripped { .. }
        )),
        "拒绝路径只能发布审计/熔断事件，实际收到: {audit_events:?}"
    );
}

#[test]
fn strict_evidence_rejects_incomplete_duplicate_zero_and_skipped_results() {
    let binding = EvidenceBinding::new(
        ProposalId::new("proposal-1"),
        CandidateDigest::new([7; 32]),
        9,
        SignalCounts {
            consensus: 2,
            red_team: 3,
        },
    );
    let complete = evidence(binding.clone(), false);
    assert_eq!(complete.binding(), &binding);
    assert!(complete.validate_strict().is_ok());

    let partial = FormalEvidence::from_results(
        binding.clone(),
        [(
            FormalPropertyId::LineageDag,
            VerificationResult::Satisfied { samples_tested: 1 },
        )],
    );
    assert!(matches!(
        partial.validate_strict(),
        Err(FormalEvidenceError::Missing { .. })
    ));

    let duplicate = FormalEvidence::from_results(
        binding.clone(),
        complete
            .iter()
            .map(|(property, result)| (property, result.clone()))
            .chain([(
                FormalPropertyId::LineageDag,
                VerificationResult::Satisfied { samples_tested: 1 },
            )]),
    );
    assert!(matches!(
        duplicate.validate_strict(),
        Err(FormalEvidenceError::Duplicate(_))
    ));

    let zero = FormalEvidence::from_results(
        binding.clone(),
        FormalPropertyId::ALL.into_iter().map(|property| {
            (
                property,
                VerificationResult::Satisfied { samples_tested: 0 },
            )
        }),
    );
    assert!(matches!(
        zero.validate_strict(),
        Err(FormalEvidenceError::ZeroSamples(_))
    ));

    let skipped = FormalEvidence::from_results(
        binding,
        FormalPropertyId::ALL.into_iter().map(|property| {
            (
                property,
                VerificationResult::Skipped {
                    reason: "not run".into(),
                },
            )
        }),
    );
    assert!(matches!(
        skipped.validate_strict(),
        Err(FormalEvidenceError::Skipped(_))
    ));
}
