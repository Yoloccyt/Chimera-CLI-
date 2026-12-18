//! Quest Engine 错误类型 — 库层 thiserror enum
//!
//! 遵循 §4.1:库层用自定义 thiserror enum,应用层才用 anyhow
//! 对应架构层:L9 Quest

use thiserror::Error;

/// Quest Engine 错误分类 — 供上层按类别决策（不依赖字符串匹配）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum QuestErrorKind {
    /// 输入/图/字段校验失败
    Validation,
    /// 目标不存在（任务/Quest/检查点）
    NotFound,
    /// 非法状态转换
    InvalidState,
    /// 任务分解失败
    Decomposition,
    /// 事件总线瞬时失败
    EventBus,
    /// 编解码失败
    Serialization,
    /// 检查点/WAL 持久化 IO 失败
    Persistence,
    /// 完整性校验失败
    Corrupted,
    /// 配置非法
    Config,
    /// 预算/思考模式约束拒绝
    Budget,
    /// 轨迹导出失败
    Trajectory,
    /// 内部不可恢复错误
    Internal,
}

/// Quest Engine 错误枚举 — 覆盖 DAG 校验、任务生命周期、检查点与事件总线
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum QuestError {
    /// 任务图存在循环依赖 — Kahn 算法检测到剩余节点无法消解
    #[error("cyclic dependency detected in task graph")]
    CyclicDependency,

    /// 任务不存在 — 按 task_id 查找时未找到
    #[error("task not found: {0}")]
    TaskNotFound(String),

    /// Quest 不存在 — 按 quest_id 查找时未找到
    #[error("quest not found: {0}")]
    QuestNotFound(String),

    /// 非法状态转换 — 违反 Pending→Running→Completed/Failed 单向流转
    #[error("invalid task status transition: {0}")]
    InvalidStatus(String),

    /// 任务分解失败 — 输入意图无法被规则分解器处理
    #[error("task decomposition failed: {0}")]
    DecompositionFailed(String),

    /// 配置非法 — 引擎构造参数校验失败
    #[error("invalid quest config: {0}")]
    InvalidConfig(String),

    /// 组件不变量违背（如 LongTaskMap 引用失效/越界）
    #[error("task map invariant violated: {0}")]
    TaskMapInvariant(String),

    /// 事件总线错误 — 发布或订阅失败时包装底层 EventBusError
    #[error("event bus error: {0}")]
    EventBusError(#[from] event_bus::EventBusError),

    /// 序列化/反序列化失败 — JSON 或 MessagePack 编解码错误
    #[error("serialization error: {0}")]
    SerializationError(String),

    /// 检查点损坏 — 恢复时哈希校验失败,状态可能已漂移
    #[error("checkpoint corrupted: hash mismatch")]
    CheckpointCorrupted,

    /// 检查点保存失败 — IO 或序列化错误
    #[error("checkpoint save failed: {0}")]
    CheckpointSaveFailed(String),

    /// 检查点加载失败 — 读取/解码/阻塞池执行错误（不得伪装为保存失败）
    #[error("checkpoint load failed: {0}")]
    CheckpointLoadFailed(String),

    /// 检查点不存在 — 按 checkpoint_id 查找时未找到
    #[error("checkpoint not found: {0}")]
    CheckpointNotFound(String),

    /// WAL 记录超长 — 长度前缀校验失败，拒绝分配
    #[error("wal record too large: {size} > {max}")]
    WalRecordTooLarge {
        /// 记录声明/实际大小
        size: usize,
        /// 单条记录上限
        max: usize,
    },

    /// WAL(写前日志)错误 — append/commit/recover 失败(P2-W7.2.4)
    ///
    /// WHY 独立变体:WAL 错误需与普通 CheckpointSaveFailed 区分,
    /// 便于调用方针对性处理(如重试 WAL append 而非整个 save 流程)
    #[error("wal error: {0}")]
    WalError(String),

    /// TTG 手动覆盖被拒绝 — 当前预算档位不允许切换到目标思考模式
    ///
    /// WHY:Degraded 档位下预算接近耗尽,Deep 模式会消耗更多 token,
    /// 强制覆盖将导致预算溢出。此约束为架构红线(§6 架构红线:预算优先)。
    #[error("ttg override rejected: quest {quest_id} requested {requested_mode} under tier {current_tier}: {reason}")]
    TtgOverrideRejected {
        /// 所属 Quest ID
        quest_id: String,
        /// 请求的目标思考模式(Fast/Standard/Deep)
        requested_mode: String,
        /// 当前预算档位(high_tier/low_tier/degraded)
        current_tier: String,
        /// 拒绝原因(人类可读)
        reason: String,
    },

    /// 轨迹导出失败 — P4-W16.1.3 捕获点 2
    ///
    /// WHY 独立变体:与 SerializationError 区分,便于上层(L5 omega-learner)
    /// 针对性处理(如跳过单条轨迹而非终止整个回放池填充流程)。
    /// 触发场景:Checkpoint 序列化状态损坏、Quest 字段缺失等。
    #[error("trajectory export failed: {0}")]
    TrajectoryExportFailed(String),
}

impl QuestError {
    /// 返回稳定错误分类，供上层分支处理而不解析 Display 文本。
    #[must_use]
    pub fn kind(&self) -> QuestErrorKind {
        match self {
            Self::CyclicDependency => QuestErrorKind::Validation,
            Self::TaskNotFound(_) | Self::QuestNotFound(_) | Self::CheckpointNotFound(_) => {
                QuestErrorKind::NotFound
            }
            Self::InvalidStatus(_) => QuestErrorKind::InvalidState,
            Self::DecompositionFailed(_) => QuestErrorKind::Decomposition,
            Self::InvalidConfig(_) => QuestErrorKind::Config,
            Self::TaskMapInvariant(_) => QuestErrorKind::Validation,
            Self::EventBusError(_) => QuestErrorKind::EventBus,
            Self::SerializationError(_) => QuestErrorKind::Serialization,
            Self::CheckpointCorrupted => QuestErrorKind::Corrupted,
            Self::CheckpointSaveFailed(_)
            | Self::CheckpointLoadFailed(_)
            | Self::WalError(_)
            | Self::WalRecordTooLarge { .. } => QuestErrorKind::Persistence,
            Self::TtgOverrideRejected { .. } => QuestErrorKind::Budget,
            Self::TrajectoryExportFailed(_) => QuestErrorKind::Trajectory,
        }
    }

    /// 是否可重试：仅瞬时事件总线与 IO 持久化错误可重试。
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(
            self.kind(),
            QuestErrorKind::EventBus | QuestErrorKind::Persistence
        )
    }
}

/// 从 serde_json 错误转换 — 检查点序列化等场景
impl From<serde_json::Error> for QuestError {
    fn from(err: serde_json::Error) -> Self {
        Self::SerializationError(format!("json: {err}"))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_cyclic_dependency_display() {
        let e = QuestError::CyclicDependency;
        assert!(e.to_string().contains("cyclic"));
    }

    #[test]
    fn test_task_not_found_display() {
        let e = QuestError::TaskNotFound("t-1".into());
        assert!(e.to_string().contains("t-1"));
    }

    #[test]
    fn test_invalid_status_display() {
        let e = QuestError::InvalidStatus("Running->Pending".into());
        assert!(e.to_string().contains("Running->Pending"));
    }

    #[test]
    fn test_from_serde_json_error() {
        let json_err = serde_json::from_str::<serde_json::Value>("{invalid}").unwrap_err();
        let quest_err: QuestError = json_err.into();
        assert!(matches!(quest_err, QuestError::SerializationError(_)));
    }

    #[test]
    fn test_ttg_override_rejected_display() {
        let e = QuestError::TtgOverrideRejected {
            quest_id: "quest-1".into(),
            requested_mode: "Deep".into(),
            current_tier: "degraded".into(),
            reason: "budget degraded".into(),
        };
        let msg = e.to_string();
        assert!(msg.contains("quest-1"));
        assert!(msg.contains("Deep"));
        assert!(msg.contains("degraded"));
        assert!(msg.contains("budget degraded"));
    }

    #[test]
    fn test_trajectory_export_failed_display() {
        let e = QuestError::TrajectoryExportFailed("msgpack decode failed".into());
        let msg = e.to_string();
        assert!(msg.contains("trajectory export failed"));
        assert!(msg.contains("msgpack decode failed"));
    }
}
