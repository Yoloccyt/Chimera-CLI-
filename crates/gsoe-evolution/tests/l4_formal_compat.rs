//! A6 兼容契约：GSOE 旧公开路径必须 re-export L4/L0 的唯一类型，不得复制实现。

use decay_engine::formal::critic_monotonicity::CriticMonotonicityChecker as L4CriticChecker;
use decay_engine::formal::invariant_closure::{
    InvariantClosureChecker as L4InvariantChecker, InvariantEdge as L4InvariantEdge,
    InvariantNode as L4InvariantNode,
};
use decay_engine::formal::lineage_checker::{
    LineageChecker as L4LineageChecker, LineageEdge as L4LineageEdge,
    LineageGraph as L4LineageGraph, LineageNode as L4LineageNode, MutationSpec as L4MutationSpec,
};
use decay_engine::r2_governance::unfreeze_governor::{
    DenialDimension as L4DenialDimension, UnfreezeDecision as L4UnfreezeDecision,
    UnfreezeGovernor as L4UnfreezeGovernor,
};
use decay_engine::r2_governance::unfreeze_scope::{
    RlUpdateTarget as L4RlUpdateTarget, ScopeVerdict as L4ScopeVerdict,
    UnfreezeScope as L4UnfreezeScope,
};
use gsoe_evolution::formal::critic_monotonicity::CriticMonotonicityChecker;
use gsoe_evolution::formal::invariant_closure::{
    InvariantClosureChecker, InvariantEdge, InvariantNode,
};
use gsoe_evolution::formal::lineage_checker::{
    LineageChecker, LineageEdge, LineageGraph, LineageNode, MutationSpec,
};
use gsoe_evolution::unfreeze_governor::{DenialDimension, UnfreezeDecision, UnfreezeGovernor};
use gsoe_evolution::unfreeze_scope::{RlUpdateTarget, ScopeVerdict, UnfreezeScope};
use nexus_contracts::spec::formal_dtos;

fn assert_same_type<T>(_left: T, _right: T) {}

#[test]
fn legacy_gsoe_paths_reexport_l4_types() {
    assert_same_type(CriticMonotonicityChecker::new(), L4CriticChecker::new());
    assert_same_type(LineageChecker, L4LineageChecker);
    assert_same_type(InvariantClosureChecker::new(), L4InvariantChecker::new());
    assert_same_type(
        UnfreezeGovernor::fully_frozen(),
        L4UnfreezeGovernor::fully_frozen(),
    );
    assert_same_type(UnfreezeScope::frozen(), L4UnfreezeScope::frozen());

    assert_same_type(LineageNode::new("v1"), L4LineageNode::new("v1"));
    assert_same_type(LineageEdge::new("v1", "v2"), L4LineageEdge::new("v1", "v2"));
    assert_same_type(LineageGraph::new(), L4LineageGraph::new());
    assert_same_type(
        MutationSpec::new("temperature", 0.1),
        L4MutationSpec::new("temperature", 0.1),
    );
    assert_same_type(
        InvariantNode::new("inv-9", true, true),
        L4InvariantNode::new("inv-9", true, true),
    );
    assert_same_type(
        InvariantEdge::new("derived", "inv-9"),
        L4InvariantEdge::new("derived", "inv-9"),
    );
    assert_same_type(
        RlUpdateTarget::GsoeVariantSelection,
        L4RlUpdateTarget::GsoeVariantSelection,
    );
    assert_same_type(ScopeVerdict::InScope, L4ScopeVerdict::InScope);
    assert_same_type(DenialDimension::Both, L4DenialDimension::Both);
    assert_same_type(UnfreezeDecision::Allowed, L4UnfreezeDecision::Allowed);
}

#[test]
fn legacy_gsoe_dtos_reexport_l0_types() {
    assert_same_type(LineageGraph::new(), formal_dtos::LineageGraph::new());
    assert_same_type(
        RlUpdateTarget::AutoDpoPreference,
        formal_dtos::RlUpdateTarget::AutoDpoPreference,
    );
    assert_same_type(ScopeVerdict::InScope, formal_dtos::ScopeVerdict::InScope);
    assert_same_type(DenialDimension::Both, formal_dtos::DenialDimension::Both);
    assert_same_type(
        UnfreezeDecision::Allowed,
        formal_dtos::UnfreezeDecision::Allowed,
    );
}

#[test]
fn legacy_gsoe_root_exports_remain_available() {
    let _: gsoe_evolution::UnfreezeScope = UnfreezeScope::frozen();
    let _: gsoe_evolution::UnfreezeGovernor = UnfreezeGovernor::fully_frozen();
    let _: gsoe_evolution::RlUpdateTarget = RlUpdateTarget::GsoeVariantSelection;
    let _: gsoe_evolution::ScopeVerdict = ScopeVerdict::InScope;
    let _: gsoe_evolution::DenialDimension = DenialDimension::OutOfScope;
    let _: gsoe_evolution::UnfreezeDecision = UnfreezeDecision::Allowed;
}
