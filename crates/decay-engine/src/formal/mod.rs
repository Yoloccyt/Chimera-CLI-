//! L4 FormalVerifier hub — 衰减一致性、Critic、谱系与不变量闭包验证。
//!
//! 对应架构层: L4 Security / FormalVerifier
//! 对应 ADR: ADR-002、ADR-047、ADR-050、ADR-052
//! 对应计划: L5 知识层深度重构 A6
//!
//! 验证器在此拥有唯一实现；跨 crate 的图与治理 DTO 位于 L0
//! [`nexus_contracts::spec::formal_dtos`]。各子模块 re-export 所需 DTO，
//! 以保持验证器输入路径的稳定性。

pub mod critic_monotonicity;
pub mod decay_consistency;
pub mod invariant_closure;
pub mod lineage_checker;

pub use critic_monotonicity::CriticMonotonicityChecker;
pub use decay_consistency::{DecayConsistencyChecker, DecayEventKind, LevelTransition};
pub use invariant_closure::{InvariantClosureChecker, InvariantEdge, InvariantNode};
pub use lineage_checker::{LineageChecker, LineageEdge, LineageGraph, LineageNode, MutationSpec};
