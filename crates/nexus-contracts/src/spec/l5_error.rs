//! L5 错误分类契约 — 重试分类与稳定错误码（W-V7 P3，spec §5.2.1）
//!
//! 对应架构层：L0-A Contracts。
//!
//! # WHY 存在
//! L5（repo-wiki / gsoe-evolution）库层错误此前**各自**决定「是否可重试」：
//! `repo-wiki` 在 `workflow/handler.rs` 里手写一张 `WikiError → WorkflowError`
//! 映射表，`gsoe-evolution` 在 `workflow_adapter.rs` 里散落 `map_err` 闭包。
//! 两张表互不知情，调度器只能靠 `WorkflowError` 的**变体**反推语义，
//! 而「背压（应退避）」「瞬态（可立即重试）」在 `WorkflowError` 里共用
//! `Transient` 一个变体 —— 分类信息在跨越 L5→L0 边界时丢失。
//!
//! 本模块把「分类」提升为 L0 契约：
//! - [`RetryClass`]：五分类重试语义，**唯一**映射到 `WorkflowError` 信封；
//! - [`ClassifiedError`]：L5 库层错误必须实现的 trait，把分类与稳定错误码
//!   从「每个调用点的 `map_err` 闭包」收敛为「每个错误类型的一处实现」。
//!
//! # WHY 稳定错误码
//! 审计与指标聚合需要跨版本可比的键。文案（`Display`）会随排障需要改写，
//! 改写即让历史告警面板断链；`error_code()` 因此**必须**是 `&'static str`
//! 常量、**不得**用 `format!` 动态生成。
//!
//! # 纯度
//! 本模块只用 `std::error` + `serde`：零 IO / 零运行时 / 零共享可变状态，
//! 满足 ADR-033「纯类型 + 受控纯逻辑」红线。

use serde::{Deserialize, Serialize};

/// 重试分类 — 与 L0 `WorkflowError` 一一映射。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryClass {
    /// 瞬态（锁竞争/IO 抖动）→ `WorkflowError::Transient`，可按 RetryPolicy 退避重试
    Transient,
    /// 永久（语义/校验拒绝）→ `WorkflowError::Permanent`，立即终态
    Permanent,
    /// 背压（队列满/池耗尽）→ `WorkflowError::Transient`，但调用方应退避而非立即重试
    Backpressure,
    /// 被取消 → `WorkflowError::Cancelled`
    Cancelled,
    /// 超时 → `WorkflowError::DeadlineExceeded`
    Deadline,
}

/// 可分类错误 — L5 库层错误必须实现。
pub trait ClassifiedError: std::error::Error {
    /// 重试分类（决定调度器是否重试）
    fn retry_class(&self) -> RetryClass;
    /// 稳定错误码（`"<domain>.<snake_case>"`，如 `"wiki.write_queue_full"`）；
    /// 用于审计/指标聚合，**不得**随文案变化。
    fn error_code(&self) -> &'static str;
}

impl RetryClass {
    /// 映射到 L0 工作流错误信封（集中映射，禁止散落 `map_err`）。
    #[must_use]
    pub fn to_workflow_message(
        self,
        detail: String,
    ) -> crate::spec::workflow_contract::WorkflowError {
        use crate::spec::workflow_contract::WorkflowError as W;
        match self {
            Self::Transient => W::Transient(detail),
            Self::Backpressure => W::Transient(format!("backpressure: {detail}")),
            Self::Permanent => W::Permanent(detail),
            Self::Cancelled => W::Cancelled,
            Self::Deadline => W::DeadlineExceeded,
        }
    }
}
