//! Parliament 错误类型 — 库层错误用 thiserror enum(§4.1)
//!
//! 对应架构层:L8 Parliament
//! 对应创新点:AHIRT(Anti-Hack Intelligent Red Team,反黑客红队)

use thiserror::Error;

/// Parliament 错误归因分类（供上层统一映射/重试/告警）
///
/// 加性类型：不改变既有 `ParliamentError` 变体与 Display 文案。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ParliamentErrorKind {
    /// 角色不存在/角色注册失败
    Role,
    /// 辩论超时
    Timeout,
    /// 法定人数不足
    Quorum,
    /// 否决相关失败
    Veto,
    /// 行为契约违反
    Contract,
    /// 配置非法（含配置校验、角色注册权重非法与调用方输入参数非法）
    Config,
    /// 事件发布失败（保留）
    EventPublish,
    /// 内部状态异常（如 RwLock 中毒）
    Internal,
}

/// Parliament 错误类型
///
/// WHY thiserror:库层错误用自定义 enum(§4.1),应用层才用 anyhow。
/// 所有变体携带足够上下文,便于调用方定位问题。
#[derive(Debug, Error)]
pub enum ParliamentError {
    /// 指定角色未在注册表中找到
    #[error("role not found: {role_id}")]
    RoleNotFound {
        /// 未找到的角色 ID
        role_id: String,
    },

    /// 辩论超时(5 角色未在 timeout_ms 内全部完成)
    ///
    /// WHY:对应架构红线"所有异步操作必须有 GQEP 聚集/超时处理",
    /// 辩论超时视为拒绝(避免孤儿调用)
    #[error("debate timed out after {timeout_ms}ms")]
    DebateTimeout {
        /// 超时阈值(毫秒)
        timeout_ms: u64,
    },

    /// 法定人数不足(参与率 < quorum_threshold)
    #[error("quorum not met: participation {participation} < required {required}")]
    QuorumNotMet {
        /// 实际参与率
        participation: f32,
        /// 要求的参与率
        required: f32,
    },

    /// 否决失败(如 Skeptic 角色不存在或无否决权)
    #[error("veto failed: {reason}")]
    VetoFailed {
        /// 否决失败原因
        reason: String,
    },

    /// 配置错误(如权重和不为 1.0、阈值为负等)
    #[error("config error: {detail}")]
    ConfigError {
        /// 配置错误详情
        detail: String,
    },

    /// 行为契约违反 — 候选在审议前被否决（Milestone B-3c 生产接线，P1-4）
    #[error("行为契约违反: {0}")]
    ContractViolated(String),

    /// 输入参数非法（非有限浮点、越界等）
    #[error("invalid input `{field}`: {detail}")]
    InvalidInput {
        /// 非法字段名
        field: &'static str,
        /// 非法原因详情
        detail: String,
    },

    /// 内部状态异常（如同步锁中毒）
    #[error("internal error: {detail}")]
    Internal {
        /// 内部异常详情
        detail: String,
    },
}

impl ParliamentError {
    /// 稳定错误归因（上层可按 kind 分类/重试/告警，无需匹配具体字段）
    pub fn kind(&self) -> ParliamentErrorKind {
        match self {
            Self::RoleNotFound { .. } => ParliamentErrorKind::Role,
            Self::DebateTimeout { .. } => ParliamentErrorKind::Timeout,
            Self::QuorumNotMet { .. } => ParliamentErrorKind::Quorum,
            Self::VetoFailed { .. } => ParliamentErrorKind::Veto,
            Self::ConfigError { .. } | Self::InvalidInput { .. } => ParliamentErrorKind::Config,
            Self::ContractViolated(_) => ParliamentErrorKind::Contract,
            Self::Internal { .. } => ParliamentErrorKind::Internal,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_role_not_found_display() {
        let err = ParliamentError::RoleNotFound {
            role_id: "role-1".into(),
        };
        assert!(err.to_string().contains("role-1"));
    }

    #[test]
    fn test_debate_timeout_display() {
        let err = ParliamentError::DebateTimeout { timeout_ms: 5000 };
        assert!(err.to_string().contains("5000"));
    }

    #[test]
    fn test_quorum_not_met_display() {
        let err = ParliamentError::QuorumNotMet {
            participation: 0.4,
            required: 0.6,
        };
        let msg = err.to_string();
        assert!(msg.contains("0.4"));
        assert!(msg.contains("0.6"));
    }

    #[test]
    fn test_veto_failed_display() {
        let err = ParliamentError::VetoFailed {
            reason: "skeptic missing".into(),
        };
        assert!(err.to_string().contains("skeptic missing"));
    }

    #[test]
    fn test_config_error_display() {
        let err = ParliamentError::ConfigError {
            detail: "weights sum != 1.0".into(),
        };
        assert!(err.to_string().contains("weights sum != 1.0"));
    }

    #[test]
    fn error_kind_maps_all_parliament_variants() {
        let cases = [
            (
                ParliamentError::RoleNotFound {
                    role_id: "r".into(),
                },
                ParliamentErrorKind::Role,
            ),
            (
                ParliamentError::DebateTimeout { timeout_ms: 1 },
                ParliamentErrorKind::Timeout,
            ),
            (
                ParliamentError::QuorumNotMet {
                    participation: 0.1,
                    required: 0.6,
                },
                ParliamentErrorKind::Quorum,
            ),
            (
                ParliamentError::VetoFailed { reason: "x".into() },
                ParliamentErrorKind::Veto,
            ),
            (
                ParliamentError::ConfigError { detail: "x".into() },
                ParliamentErrorKind::Config,
            ),
            (
                ParliamentError::ContractViolated("x".into()),
                ParliamentErrorKind::Contract,
            ),
            (
                ParliamentError::InvalidInput {
                    field: "position",
                    detail: "must be finite".into(),
                },
                ParliamentErrorKind::Config,
            ),
            (
                ParliamentError::Internal {
                    detail: "registry lock poisoned".into(),
                },
                ParliamentErrorKind::Internal,
            ),
        ];
        for (err, expected) in cases {
            assert_eq!(err.kind(), expected);
        }
    }

    #[test]
    fn invalid_input_and_internal_display() {
        let invalid = ParliamentError::InvalidInput {
            field: "position",
            detail: "must be finite and in [0.0, 1.0], got NaN".into(),
        };
        let msg = invalid.to_string();
        assert!(msg.contains("position"), "Display 应含字段名, 实际: {msg}");
        assert!(msg.contains("NaN"), "Display 应含详情, 实际: {msg}");

        let internal = ParliamentError::Internal {
            detail: "registry lock poisoned".into(),
        };
        let msg = internal.to_string();
        assert!(
            msg.contains("registry lock poisoned"),
            "Display 应含内部错误详情, 实际: {msg}"
        );
    }
}
