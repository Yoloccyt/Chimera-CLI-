//! L5→L0 错误信封集中映射 —— `WikiError → WorkflowError`（W-V7 P3）
//!
//! # WHY 单独成文件
//! 映射此前是 `workflow/handler.rs` 里的一个私有函数，四个 handler 各自
//! `.map_err(...)` 调用；`gsoe-evolution` 侧则是散落的 `map_err` 闭包。分类
//! 规则与执行体耦合在同一文件里，读者无法一眼看出「哪些错误可重试」。
//! 本模块把映射收敛为**单一入口**，执行体只调用、不再各自决定语义。
//!
//! # 两个面的分工：分类 ≠ 信封
//! L0 新契约 [`RetryClass`] 与本模块解决的是**两个不同的问题**，不可互相替代：
//!
//! | 面 | 宿主 | 回答的问题 | 谁是唯一真值源 |
//! |---|---|---|---|
//! | **调度重试建议** | `WikiError::retry_class()`（`crate::error`） | 调度器该不该重试、该不该退避 | `ClassifiedError` impl |
//! | **信封映射** | 本模块 [`wiki_error_to_workflow`] | 跨 L5→L0 边界时 `WorkflowError` 落哪个**变体**、带什么 payload | **本模块** |
//!
//! 也就是说：**`retry_class()` 只是重试建议，本模块才是信封映射的唯一真值源**。
//! 二者不是同一份数据的两种写法，调用方不得用 `retry_class()` 反推信封。
//!
//! # WHY 不统一走 `RetryClass::to_workflow_message`
//! [`RetryClass`] 只有五个分类，**在类型上就无法产出 `WorkflowError::InvalidInput`**
//! —— 而 `InvalidInput` / `SearchInputTooLong` / `SearchLimitExceeded` /
//! `EmbeddingDimensionMismatch` 四个变体的既有信封正是 `InvalidInput`。统一派发
//! 会把「提交方输入缺陷」降格成 `Permanent`，丢掉 L10/编排层对「调用方错误 vs
//! 系统故障」的区分能力，属可观察语义变更。因此本模块**逐变体保留旧信封**，
//! 只在旧信封与 `retry_class()` 派发结果的**变体类别本来就一致**时，才经
//! [`RetryClass::to_workflow_message`] 集中映射（文案规范化允许）。
//!
//! # 零行为变更承诺
//! 本波次的**强制**约束是「`WorkflowError` 变体类别必须与改动前逐变体一致」。
//! 裁决后 `retry_class()` 已与改动前信封在**除下列四项外的全部变体**上对齐，
//! 唯一不可对齐的正是上面那组 `InvalidInput` 信封变体：
//!
//! | `WikiError` | 改动前信封（权威） | `retry_class()` | 处置 |
//! |---|---|---|---|
//! | `InvalidInput` | `InvalidInput(reason)` | `Permanent` | **保留旧信封**（`RetryClass` 无 `InvalidInput` 分类） |
//! | `SearchInputTooLong` / `SearchLimitExceeded` / `EmbeddingDimensionMismatch` | `InvalidInput(display)` | `Permanent` | **保留旧信封**（同上） |
//!
//! 其余变体的旧信封与 `retry_class()` 派发结果**变体类别一致**，故直接经
//! [`RetryClass::to_workflow_message`] 集中映射（文案规范化允许）。
//!
//! # WHY 无通配臂
//! 新增 `WikiError` 变体而漏分类即**编译失败**；旧实现的
//! `other => WorkflowError::Transient(...)` 兜底曾把确定性失败判成可重试，
//! 重试策略于是反复重放必然失败的请求（ADR-359 D-15）。

use nexus_contracts::spec::l5_error::RetryClass;
use nexus_contracts::workflow_contract::WorkflowError;

use crate::WikiError;

/// `WikiError` → L0 工作流错误信封的**唯一**映射入口。
///
/// 本函数是**信封映射的唯一真值源**；`WikiError::retry_class()` 只提供调度重试
/// 建议，不得用它反推信封（`RetryClass` 五分类无法表达 `InvalidInput`）。
///
/// 分类口径（改动前语义，逐字保留）：
/// - 输入/契约类 → `InvalidInput`（同一请求重放必然同样被拒，fail-fast）
/// - 语义/数据类 → `Permanent`（确定性失败，重试无意义）
/// - 背压类 → `Transient`（写线程仍在消费，退避后可重试）
/// - 重建 fail-closed → `Permanent`（内部已耗尽有界重试）
/// - 存储/执行抖动 → `Transient`（SQLite busy、IO 抖动、事件发布失败等）
#[must_use]
pub fn wiki_error_to_workflow(error: WikiError) -> WorkflowError {
    match error {
        // —— 输入/契约类：重放必然同样被拒 ——
        // WHY 不用 RetryClass：`RetryClass` 五分类不含 `WorkflowError::InvalidInput`
        // 这一信封变体，经它派发会把「调用方输入非法」降格成 `Permanent`，
        // 丢失 L10/编排层对「提交方缺陷」的区分能力。
        WikiError::InvalidInput(reason) => WorkflowError::InvalidInput(reason),
        WikiError::SearchInputTooLong { .. }
        | WikiError::SearchLimitExceeded { .. }
        | WikiError::EmbeddingDimensionMismatch { .. } => {
            // Display 已含实际值/上限，直接复用，不再逐变体重列字段
            WorkflowError::InvalidInput(error.to_string())
        }

        // —— 语义/数据类：确定性失败，重试无意义 ——
        // 旧信封取 `reason` 字段本身（不含 Display 前缀），经 RetryClass 派发
        // 后变体类别同为 `Permanent`、文案逐字相同。
        WikiError::SensitiveContent(reason) | WikiError::InvalidEmbedding { reason, .. } => {
            RetryClass::Permanent.to_workflow_message(reason)
        }
        WikiError::TemporalStateRegression { .. }
        | WikiError::IdempotencyConflict(_)
        | WikiError::CorruptEntry { .. }
        | WikiError::Json1Unavailable { .. }
        | WikiError::EntryNotFound(_)
        | WikiError::AnchorDangling(_)
        | WikiError::SerializationError(_)
        | WikiError::SchemaMigration(_)
        | WikiError::CountOverflow { .. }
        | WikiError::WriteChannelClosed => {
            RetryClass::Permanent.to_workflow_message(error.to_string())
        }

        // —— 背压类：写线程仍在消费，退避后可重试 ——
        // `Backpressure` 经 `to_workflow_message` 仍落 `Transient` 变体（变体类别
        // 与改动前一致），仅在文案前加 `backpressure: ` 以便与真瞬态区分。
        WikiError::WriteQueueFull { .. } => {
            RetryClass::Backpressure.to_workflow_message(error.to_string())
        }

        // —— 重建 fail-closed：索引从未就绪，内部有界重试已耗尽 ——
        // 与 `retry_class()` 一致（`Permanent`）：改动前 doc 明确「外层再重试
        // 只是重放必然失败的重建；应等写入静默后重新提交运行」，`handler.rs`
        // 的既有测试亦断言其信封为 `Permanent`。
        WikiError::HnswRebuildExhausted { .. } => {
            RetryClass::Permanent.to_workflow_message(error.to_string())
        }

        // —— 存储/执行抖动：SQLite busy、IO 抖动、事件发布失败等 ——
        // 与 `retry_class()` 一致（`Transient`）：改动前**全部** `DatabaseError`
        // （含非忙/锁）走 `Transient`，故此处与 `retry_class()` 都不按
        // `is_sqlite_busy` 分流——分流会把确定性 SQLite 失败翻成 `Permanent`，
        // 属语义变更。`IoError` / `EventBusError` 为零构造点 GATED 变体，
        // 保留分类但不删变体。
        WikiError::DatabaseError(_)
        | WikiError::VectorIndexError(_)
        | WikiError::IoError(_)
        | WikiError::BlockingJoinError(_)
        | WikiError::EventBusError(_)
        | WikiError::WorkflowStorage(_) => {
            RetryClass::Transient.to_workflow_message(error.to_string())
        }
    }
}
