//! A7 verifier fail-closed regressions for weak or truncated evidence.

use decay_engine::formal::{CriticMonotonicityChecker, InvariantClosureChecker, LineageChecker};
use nexus_contracts::formal_props::VerificationResult;
use nexus_contracts::spec::formal_dtos::{
    InvariantEdge, InvariantNode, LineageEdge, LineageGraph, LineageNode,
};

#[test]
fn non_finite_and_empty_critic_inputs_never_report_satisfied() {
    let checker = CriticMonotonicityChecker::new();
    for values in [
        vec![f64::NAN, 1.0],
        vec![f64::INFINITY, 1.0],
        vec![f64::NEG_INFINITY, 1.0],
        vec![1.0, f64::NAN],
        vec![1.0, f64::INFINITY],
    ] {
        let scores = vec![0.5; values.len()];
        assert!(!checker.verify_monotonicity(&values, &scores).is_satisfied());
        assert!(!checker
            .verify_no_reward_hacking(&values, &scores, 1.0)
            .is_satisfied());
    }
    assert!(!checker.verify_monotonicity(&[], &[]).is_satisfied());
    assert!(!checker
        .verify_no_reward_hacking(&[], &[], 1.0)
        .is_satisfied());
    assert!(!checker
        .verify_score_bounded(&[f64::NAN], 0.0, 1.0)
        .is_satisfied());
    assert!(!checker
        .verify_score_bounded(&[f64::INFINITY], 0.0, 1.0)
        .is_satisfied());
    assert!(!checker.verify_score_bounded(&[], 0.0, 1.0).is_satisfied());
}

#[test]
fn unknown_lineage_nodes_never_report_satisfied() {
    let graph = LineageGraph::with_nodes_and_edges(
        vec![LineageNode::new("known")],
        vec![LineageEdge::new("known", "unknown")],
    );
    assert!(!LineageChecker::verify_dag_property(&graph).is_satisfied());
    let empty = LineageGraph::new();
    assert!(!LineageChecker::verify_dag_property(&empty).is_satisfied());
}

#[test]
fn traversal_beyond_4096_steps_never_reports_satisfied() {
    let nodes: Vec<_> = (0..4097)
        .map(|index| InvariantNode::new(format!("n{index}"), true, false))
        .collect();
    let edges: Vec<_> = (0..4096)
        .map(|index| InvariantEdge::new(format!("n{index}"), format!("n{}", index + 1)))
        .collect();
    let result = InvariantClosureChecker::new().verify_satisfaction_propagation(&nodes, &edges);
    assert!(matches!(
        result,
        VerificationResult::Skipped { .. } | VerificationResult::Violated { .. }
    ));
}
