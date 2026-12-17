//! L4 R2 治理 — 解冻范围白名单与统一决策闸门。
//!
//! 对应架构层: L4 Security
//! 对应 ADR: ADR-042、ADR-052
//! 对应计划: L5 知识层深度重构 A6
//!
//! 有状态白名单与审计计数由本模块持有；纯目标/裁决类型位于 L0
//! [`nexus_contracts::spec::formal_dtos`]。这里只组合范围与调用方提供的
//! 验证许可，不执行训练或解冻动作。

pub mod unfreeze_governor;
pub mod unfreeze_scope;

pub use unfreeze_governor::{DenialDimension, UnfreezeDecision, UnfreezeGovernor};
pub use unfreeze_scope::{RlUpdateTarget, ScopeVerdict, UnfreezeScope};
