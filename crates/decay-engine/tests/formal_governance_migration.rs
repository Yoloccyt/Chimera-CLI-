//! A6 迁移契约：L4 拥有验证器与 R2 治理实现，L0 只拥有纯 DTO。

use decay_engine::formal::critic_monotonicity::CriticMonotonicityChecker;
use decay_engine::formal::invariant_closure::{
    InvariantClosureChecker, InvariantEdge, InvariantNode,
};
use decay_engine::formal::lineage_checker::{
    LineageChecker, LineageEdge, LineageGraph, LineageNode, MutationSpec,
};
use decay_engine::r2_governance::unfreeze_governor::{
    DenialDimension, UnfreezeDecision, UnfreezeGovernor,
};
use decay_engine::r2_governance::unfreeze_scope::{RlUpdateTarget, ScopeVerdict, UnfreezeScope};
use nexus_contracts::spec::formal_dtos;

fn assert_same_type<T>(_left: T, _right: T) {}

#[test]
fn l4_formal_and_r2_governance_paths_are_public() {
    let graph = LineageGraph::with_nodes_and_edges(
        vec![LineageNode::new("v1"), LineageNode::new("v2")],
        vec![LineageEdge::new("v1", "v2")],
    );
    assert!(LineageChecker::verify_dag_property(&graph).is_satisfied());
    assert!(CriticMonotonicityChecker::new()
        .verify_monotonicity(&[1.0, 2.0], &[0.5, 0.6])
        .is_satisfied());

    let checker = InvariantClosureChecker::new();
    let nodes = [
        InvariantNode::new("inv-9", true, true),
        InvariantNode::new("derived", true, false),
    ];
    let edges = [InvariantEdge::new("derived", "inv-9")];
    assert!(checker.verify_dependency_acyclic(&edges).is_satisfied());
    assert!(checker
        .verify_satisfaction_propagation(&nodes, &edges)
        .is_satisfied());
    assert!(checker.verify_terminal_anchored(&nodes).is_satisfied());

    let scope = UnfreezeScope::frozen().with_target(RlUpdateTarget::GsoeVariantSelection);
    let mut governor = UnfreezeGovernor::new(scope);
    assert!(governor
        .decide(&RlUpdateTarget::GsoeVariantSelection, true)
        .is_allowed());
}

#[test]
fn l0_dtos_are_the_types_reexported_by_l4() {
    assert_same_type(LineageNode::new("v1"), formal_dtos::LineageNode::new("v1"));
    assert_same_type(
        LineageEdge::new("v1", "v2"),
        formal_dtos::LineageEdge::new("v1", "v2"),
    );
    assert_same_type(LineageGraph::new(), formal_dtos::LineageGraph::new());
    assert_same_type(
        MutationSpec::new("temperature", 0.1),
        formal_dtos::MutationSpec::new("temperature", 0.1),
    );
    assert_same_type(
        InvariantNode::new("inv-9", true, true),
        formal_dtos::InvariantNode::new("inv-9", true, true),
    );
    assert_same_type(
        InvariantEdge::new("derived", "inv-9"),
        formal_dtos::InvariantEdge::new("derived", "inv-9"),
    );
    assert_same_type(
        RlUpdateTarget::GsoeVariantSelection,
        formal_dtos::RlUpdateTarget::GsoeVariantSelection,
    );
    assert_same_type(ScopeVerdict::InScope, formal_dtos::ScopeVerdict::InScope);
    assert_same_type(DenialDimension::Both, formal_dtos::DenialDimension::Both);
    assert_same_type(
        UnfreezeDecision::Allowed,
        formal_dtos::UnfreezeDecision::Allowed,
    );
}

#[test]
fn a6_has_one_implementation_and_no_reverse_dependency() {
    let crate_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = crate_root.join("../..");
    let gsoe_root = workspace_root.join("crates/gsoe-evolution");

    for old_path in [
        "src/formal/critic_monotonicity.rs",
        "src/formal/lineage_checker.rs",
        "src/formal/invariant_closure.rs",
        "src/formal/mod.rs",
        "src/unfreeze_scope.rs",
        "src/unfreeze_governor.rs",
    ] {
        assert!(
            !gsoe_root.join(old_path).exists(),
            "旧实现仍存在: {old_path}"
        );
    }

    let decay_manifest = include_str!("../Cargo.toml");
    let dependencies = decay_manifest
        .split_once("[dependencies]")
        .map(|(_, tail)| {
            tail.split_once("[dev-dependencies]")
                .map_or(tail, |(head, _)| head)
        })
        .unwrap_or_default();
    assert!(
        !dependencies
            .lines()
            .any(|line| { line.trim_start().starts_with("gsoe-evolution") }),
        "decay-engine 不得依赖 gsoe-evolution"
    );
    let edge_ledger = std::fs::read_to_string(workspace_root.join("scripts/dep_edge_freeze.txt"))
        .unwrap_or_else(|error| panic!("依赖冻结台账不可读: {error}"));
    assert!(
        !edge_ledger
            .lines()
            .any(|line| line.trim() == "decay-engine|gsoe-evolution"),
        "依赖冻结台账不得登记 decay-engine → gsoe-evolution"
    );
}
