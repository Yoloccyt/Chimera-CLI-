use nexus_contracts::spec::l5_error::{ClassifiedError, RetryClass};
use thiserror::Error;

/// GSOE 状态存储错误 — 库层 thiserror enum(§4.1)。
#[derive(Debug, Error)]
pub enum GsoeStateError {
    /// 存储不可用(文件损坏/权限不足/SQL 失败/编解码失败)。
    #[error("GSOE 状态存储不可用: {reason}")]
    Unavailable {
        /// 失败原因。
        reason: String,
    },

    /// 修订号 CAS 冲突 — `expected_revision` 与库内实际值不符。
    ///
    /// 触发场景:两个进程共享同一状态文件并发写;或加载后外部改写。
    /// 处理策略:调用方显式失败(fail-closed),不得静默以内存态继续。
    #[error("修订号 CAS 冲突: expected={expected}, actual={actual}")]
    RevisionConflict {
        /// 调用方持有的预期修订号。
        expected: u64,
        /// 库内实际修订号。
        actual: u64,
    },

    /// 快照超出字节/条目预算 — 显式拒绝,**绝不静默截断谱系**(Ω₉-Preserve)。
    #[error("快照超出预算: {limit},实际 {actual}")]
    BudgetExceeded {
        /// 预算上限(人类可读)。
        limit: String,
        /// 实际值(人类可读)。
        actual: String,
    },

    /// 状态文件 schema 版本高于当前代码 — 旧二进制不打开新文件(回滚安全)。
    #[error("状态文件 schema 版本过新: found={found}, supported={supported}(请升级 chimera)")]
    FutureSchema {
        /// 文件中的 schema 版本。
        found: u32,
        /// 当前代码支持的最新版本。
        supported: u32,
    },
}

/// L5 错误分类契约（W-V7 P3 / spec §5.2.1）。
///
/// # WHY 这样分类
/// - `Unavailable` → [`RetryClass::Transient`]：文件损坏/权限/SQL 失败/编解码
///   失败在共享状态文件上多为**瞬时**（另一个进程持锁、磁盘抖动），退避重试
///   是唯一能自愈的路径。
/// - `RevisionConflict` → [`RetryClass::Transient`]：CAS 冲突意味着「别人先写
///   了」，调用方重新 load 最新 revision 后再提交即可成功，不是语义拒绝。
/// - `BudgetExceeded` → [`RetryClass::Permanent`]：快照超出字节/条目预算属
///   **确定性**拒绝——重试同一快照必然同样超界，且契约明令绝不静默截断谱系
///   （Ω₉-Preserve）。
/// - `FutureSchema` → [`RetryClass::Permanent`]：旧二进制不打开新文件是回滚
///   安全设计；重试不会让版本降下来，只能升级 chimera。
///
/// # WHY `error_code()` 是逐变体字面量
/// 审计/指标按错误码分桶；`format!` 动态生成会让码随文案演进漂移，历史面板
/// 静默断链。故每个变体一个 `&'static str` 字面量，编译期固定。
impl ClassifiedError for GsoeStateError {
    fn retry_class(&self) -> RetryClass {
        match self {
            Self::Unavailable { .. } | Self::RevisionConflict { .. } => RetryClass::Transient,
            Self::BudgetExceeded { .. } | Self::FutureSchema { .. } => RetryClass::Permanent,
        }
    }

    fn error_code(&self) -> &'static str {
        match self {
            Self::Unavailable { .. } => "gsoe_state.unavailable",
            Self::RevisionConflict { .. } => "gsoe_state.revision_conflict",
            Self::BudgetExceeded { .. } => "gsoe_state.budget_exceeded",
            Self::FutureSchema { .. } => "gsoe_state.future_schema",
        }
    }
}
