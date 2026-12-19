//! 调度器错误 — 库层 thiserror 标准（§4.1）

use crate::types::TaskId;
use nexus_contracts::safety::errors::{Recoverable, RecoveryStrategy};
use thiserror::Error;

/// mas-sched 错误
///
/// `#[non_exhaustive]`：控制面错误随契约演进而追加变体（如 `LeaseExpired` /
/// `HandoffQuotaExceeded`），下游匹配须保留通配分支以保持客户端无感升级。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SchedError {
    /// 任务不存在（claim 前 renew/handoff/should_run）
    #[error("task not found: {0}")]
    TaskNotFound(TaskId),
    /// 租约已存在（重复 claim）
    #[error("task already claimed: {0}")]
    AlreadyClaimed(TaskId),
    /// 租约归属错误（handoff 目标不符 / renew 主体不符）
    #[error("lease holder mismatch: task={0} holder={1} caller={2}")]
    LeaseHolderMismatch(TaskId, String, String),
    /// 租约已过期（具名 handoff 拒绝；过期租约需重新 claim 或由 reap 清理）
    #[error("lease expired: {0}")]
    LeaseExpired(TaskId),
    /// handoff 目标 peer 已达并发配额上限（调用失败时调度器状态完全不变）
    #[error("handoff quota exceeded: task={task_id} peer={peer_id} active={active} limit={limit}")]
    HandoffQuotaExceeded {
        /// 被移交任务
        task_id: TaskId,
        /// 目标 peer
        peer_id: String,
        /// 目标 peer 当前未过期活跃租约数
        active: usize,
        /// 目标 peer 当前生效的并发上限
        limit: usize,
    },
    /// 影子日志序列化失败
    #[error("shadow log encode/decode error: {0}")]
    ShadowLog(String),
}

impl Recoverable for SchedError {
    fn recovery_strategy(&self) -> RecoveryStrategy {
        match self {
            Self::ShadowLog(_) => RecoveryStrategy::RetryWithBackoff,
            _ => RecoveryStrategy::FailFast,
        }
    }
}
