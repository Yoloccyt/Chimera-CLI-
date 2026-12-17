//! QEEP 错误类型定义
//!
//! 遵循 §4.1 规范:库层用自定义 `thiserror` enum,不使用 `anyhow`。
//! 这些错误覆盖 QEEP 协议在纠缠调用生命周期中可能遇到的所有失败场景。

use thiserror::Error;

/// QEEP 协议错误枚举
///
/// 每个变体对应一种纠缠调用失败模式,所有错误均不可恢复(需调用者决定重试或降级)。
///
/// WHY 只有 3 个变体(W3-A / P-8 契约面收缩,2026-11):历史上曾存在
/// `Cancelled`/`AlreadyCompleted`/`AckMissing`/`ReceiptMissing` 4 个变体,
/// 但全仓零生产构造点——协议实现中 Ack 置位即完成、不存在 Ack/Receipt
/// 超时检测路径,这 4 个变体是对外宣称却不存在的检测能力,构成契约误导。
/// 收缩后由负契约测试 `qeep_error_enum_surface_lock` 钉住(新增第 4 个
/// 变体即编译失败),防回潮。
#[derive(Debug, Clone, Error)]
pub enum QeepError {
    /// 调用超时:future 在 `timeout` 窗口内未完成。
    /// 对应尸检教训:5.4% 孤儿调用中,部分源于无超时控制导致永久挂起。
    #[error("调用超时:future 在超时窗口内未完成")]
    Timeout,

    /// 孤儿调用:future 被 drop 但未完成(void Promise 无 await)。
    /// 这是 QEEP 的核心检测目标,对应 Claude Code 尸检中 5.4% 孤儿调用。
    #[error("孤儿调用:future 被 drop 但未完成")]
    Orphaned,

    /// 通用错误载体:future 自身返回的错误经 GQEP 映射层(gatherer.rs
    /// `map_gqep_to_qeep`)汇入,或协议序列化失败时携带原始原因字符串。
    #[error("协议错误: {0}")]
    SerializationError(String),
}
