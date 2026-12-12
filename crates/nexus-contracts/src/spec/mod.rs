//! 规格与行为契约组 — Harness-as-Spec、六维控制面、行为契约、蓝图、变体、
//! 形式化属性、正式验证 DTO、平台接地、ToolPlan DSL、工具派发契约、工具名解析契约、
//! 副作用真值源契约、类型化执行结果契约、
//! 批派发准入契约、调度契约、工作流 DAG 契约（L0 契约）。
//!
//! 既有成员经 crate 根 re-export，旧路径 `crate::<leaf>` / `nexus_contracts::<leaf>` 不变；
//! A6 新增的 `formal_dtos` 仅经组路径发布，避免扩大 L0 根 re-export 棘轮面。

pub mod behavior_contract;
pub mod blueprint;
pub mod formal_dtos;
pub mod formal_props;
pub mod harness_dimensions;
pub mod harness_spec;
pub mod knowledge;
pub mod l5_error;
pub mod platform_grounding;
pub mod scheduler_contract;
pub mod tool_access;
pub mod tool_admission;
pub mod tool_dispatch;
pub mod tool_effects;
pub mod tool_name;
pub mod tool_plan;
pub mod tool_result;
pub mod variant;
pub mod workflow_contract;
