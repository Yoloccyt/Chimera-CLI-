//! Tool execution plane contracts.
//!
//! These types are intentionally local to L7 `gqep-executor`: the execution
//! plane is a runtime concern, not a cross-layer protocol. L0 `ToolPlan` stays
//! the declarative plan contract; `ToolInvocation`/`ToolOutcome` are the
//! imperative single-call carrier used by schedulers, providers and the LLM
//! tool loop.

use nexus_contracts::spec::tool_access::{AccessSet, ToolClass};
use nexus_contracts::tool_plan::SideEffectDecl;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// Scheduling lane / fairness hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolPriority {
    /// User-facing calls that should not wait behind background work.
    Interactive,
    /// Default lane.
    #[default]
    Normal,
    /// Batch/background work.
    Background,
}

/// Where the invocation originated (observability / audit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolOrigin {
    /// Non-interactive CLI command.
    #[default]
    Cli,
    /// TUI action or chat.
    Tui,
    /// `nexus-app-server` protocol host.
    AppServer,
    /// Quest executor.
    Quest,
    /// Lifecycle hook.
    Hook,
    /// Sub-agent runtime.
    Subagent,
    /// LLM tool loop.
    Llm,
}

/// One imperative tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInvocation {
    /// Correlation id (unique per call; used by the LLM loop to match results).
    pub call_id: String,
    /// Fully-qualified tool name (`provider.tool`).
    pub tool: String,
    /// Raw JSON arguments. Kept as text to avoid an extra parse layer in L7/L10.
    pub args_json: String,
    /// Per-call timeout override (ms). `None` uses the descriptor/default.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Scheduling lane hint.
    #[serde(default)]
    pub priority: ToolPriority,
    /// Origin of the call.
    #[serde(default)]
    pub origin: ToolOrigin,
    /// Quest attribution (optional).
    #[serde(default)]
    pub quest_id: Option<String>,
    /// Task attribution (optional).
    #[serde(default)]
    pub task_id: Option<String>,
    /// Explicit approval for Ask-policy tools (write tools in the LLM loop).
    #[serde(default)]
    pub approved: bool,
}

/// Terminal status of one tool call. Never panics; every failure is a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// Provider returned a payload.
    Ok,
    /// Call was intentionally skipped by the caller.
    Skipped,
    /// No provider registered for the tool name.
    NotFound,
    /// Invocation/descriptor invalid.
    InvalidArgs,
    /// ExecPolicy denied.
    Denied,
    /// ExecPolicy asked for approval but no approval was supplied.
    AskRequired,
    /// Deadline exceeded.
    Timeout,
    /// Cancellation token fired.
    Cancelled,
    /// Scheduler/waiter limit exceeded.
    Overloaded,
    /// Provider failed (transport/protocol/internal).
    ProviderError,
}

impl ToolStatus {
    /// Whether the call produced a usable payload.
    #[must_use]
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

/// Provider 清理确认状态。远程或无法观测的 provider 必须保持 `Unknown`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum CleanupState {
    /// 没有启动需要清理的 provider 工作。
    #[default]
    NotRequired,
    /// provider 已明确确认清理完成。
    Completed,
    /// 已尝试清理，但无法确认远端/进程状态。
    Unknown,
}

/// Result of one tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOutcome {
    /// Correlation id copied from the invocation.
    pub call_id: String,
    /// Tool name copied from the invocation.
    pub tool: String,
    /// Provider that handled (or would have handled) the call.
    pub provider: String,
    /// Terminal status.
    pub status: ToolStatus,
    /// Payload, if any.
    #[serde(default)]
    pub payload: Option<String>,
    /// Human-readable error, if any.
    #[serde(default)]
    pub error: Option<String>,
    /// Wall-clock duration.
    pub duration_ms: u64,
    /// Number of provider attempts (1 in Phase 1; retries are provider-owned).
    pub attempts: u8,
    /// Whether the payload was truncated to the runtime budget.
    pub truncated: bool,
    /// 取消/超时后的 provider 清理确认状态。
    #[serde(default)]
    pub cleanup: CleanupState,
}

impl ToolOutcome {
    pub(crate) fn ok(
        inv: &ToolInvocation,
        provider: &str,
        payload: String,
        truncated: bool,
        duration_ms: u64,
    ) -> Self {
        Self {
            call_id: inv.call_id.clone(),
            tool: inv.tool.clone(),
            provider: provider.to_string(),
            status: ToolStatus::Ok,
            payload: Some(payload),
            error: None,
            duration_ms,
            attempts: 1,
            truncated,
            cleanup: CleanupState::NotRequired,
        }
    }

    pub(crate) fn failed(
        inv: &ToolInvocation,
        provider: &str,
        status: ToolStatus,
        error: String,
        duration_ms: u64,
    ) -> Self {
        Self {
            call_id: inv.call_id.clone(),
            tool: inv.tool.clone(),
            provider: provider.to_string(),
            status,
            payload: None,
            error: Some(error),
            duration_ms,
            attempts: 1,
            truncated: false,
            cleanup: CleanupState::NotRequired,
        }
    }
}

fn default_unknown_access() -> AccessSet {
    AccessSet::unknown()
}

/// Static descriptor registered by a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    /// Fully-qualified tool name (`provider.tool`).
    pub name: String,
    /// Provider id.
    pub provider: String,
    /// Human description (also used as the LLM tool description).
    pub description: String,
    /// Side-effect declaration (read-only vs write).
    pub side_effect: SideEffectDecl,
    /// Default timeout (ms; `0` = runtime default).
    pub timeout_ms: u64,
    /// per-provider 并发上限声明值（**已生效**，ADR-234 D4 治理裁决 + W5a 落地）：
    /// 调度器以 `min(config::max_provider_inflight, 本声明值)` 作为该 provider
    /// 的信号量容量（`scheduler.rs` 的 `provider_semaphore`，`declared_cap`
    /// 读取点在 :157-159）。`0` = 不声明，回落纯 config 值。
    /// WHY 保留机器锁：本值经历「声明即生效(设计) → 全库无读取方(NOT-ENFORCED
    /// 实测) → W5a 翻转为已强制(c61ce4d4)」三阶段，行为锁
    /// `tests/tool_descriptor_concurrency_not_enforced.rs`（文件名保留历史锁名，
    /// 内容已是生效断言）防止它静默腐烂回任何一侧。
    pub max_concurrency: usize,
    /// Provider request-rate limit; `0` disables rate limiting.
    #[serde(default)]
    pub max_rps: u32,
    /// Provider token-bucket burst; `0` disables rate limiting.
    #[serde(default)]
    pub max_burst: u32,
    /// Scheduling/resource class for this tool.
    #[serde(default)]
    pub tool_class: ToolClass,
    /// Declared resources. Unknown remains conservative for existing providers.
    #[serde(default = "default_unknown_access")]
    pub access: AccessSet,
    /// Optional JSON-schema text for the input.
    #[serde(default)]
    pub input_schema: Option<String>,
}

/// Typed provider/runtime error. All variants are non-panicking by contract.
#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
pub enum ToolError {
    /// Tool name not registered.
    #[error("tool not found: {0}")]
    NotFound(String),
    /// Invalid arguments or duplicate registration.
    #[error("invalid args: {0}")]
    InvalidArgs(String),
    /// ExecPolicy denied the call.
    #[error("denied: {0}")]
    Denied(String),
    /// ExecPolicy asked for approval, but none was supplied.
    #[error("ask_required: {0}")]
    AskRequired(String),
    /// Deadline exceeded.
    #[error("timeout: {operation_id} after {timeout_ms}ms")]
    Timeout {
        /// Correlation id.
        operation_id: String,
        /// Effective timeout.
        timeout_ms: u64,
    },
    /// Cancellation token fired.
    #[error("cancelled: {0}")]
    Cancelled(String),
    /// Scheduler/waiter limit exceeded.
    #[error("overloaded: {waiters} waiters")]
    Overloaded {
        /// Number of waiters observed when the limit was hit.
        waiters: usize,
    },
    /// Provider not available (e.g. missing MCP endpoint, missing feature).
    #[error("provider unavailable: {0}")]
    ProviderUnavailable(String),
    /// Provider failed while executing.
    #[error("provider error: {0}")]
    Provider(String),
}

/// Provider abstraction — the only way the runtime executes a tool.
#[async_trait::async_trait]
pub trait ToolProvider: Send + Sync {
    /// Stable provider id (must match every descriptor's `provider` field).
    fn provider_id(&self) -> &str;
    /// Tools exposed by this provider. Names must be globally unique.
    fn descriptors(&self) -> Vec<ToolDescriptor>;
    /// Execute one call. Must honor `cancel` at await points and return a typed error.
    async fn invoke(
        &self,
        inv: &ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<String, ToolError>;

    /// 在 provider future 已 abort/drain 后执行清理。
    ///
    /// 默认 `Unknown`：仅取消 token 或丢弃本地 future 不能证明远端副作用已停止。
    /// 能确认清理完成的 provider 必须显式返回 `Completed`。
    async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
        CleanupState::Unknown
    }
}

/// [`ToolOutcome`] 终态 → L0 类型化结果 —— **单一映射真值**（W4b / ADR-325 D6）。
///
/// L7 持有 [`ToolOutcome`]（tool_plane 执行的终态），L0 持有
/// `ToolExecResult`（执行器边界的 typed 终点）；本函数是两者之间唯一的
/// 变体映射：`truncated` / `call_id` 直传（零解析损失——层间熔断细粒度
/// 判定的数据面），`AskRequired` 的审批文案在此定形（归 Policy 层）。
///
/// WHY 放 L7 而非 L0：[`ToolOutcome`] 是 L7 类型，L0 不得上探（依赖铁律）；
/// WHY `pub`：chimera-cli 统一适配器（L10）同源复用——两份映射迟早漂移。
pub fn tool_outcome_to_exec_result(
    outcome: ToolOutcome,
    call_id: &str,
) -> nexus_contracts::tool_result::ToolExecResult {
    use nexus_contracts::tool_result::ToolExecStatus;
    let (status, payload) = match outcome.status {
        ToolStatus::Ok => (ToolExecStatus::Ok, outcome.payload),
        ToolStatus::NotFound => (
            ToolExecStatus::Routed(nexus_contracts::tool_dispatch::DispatchError::Route(
                format!("tool not found: {}", outcome.tool),
            )),
            None,
        ),
        ToolStatus::InvalidArgs => (
            ToolExecStatus::InvalidArgs {
                tool: outcome.tool.clone(),
                reason: outcome.error.clone().unwrap_or_default(),
            },
            None,
        ),
        ToolStatus::Denied => (
            ToolExecStatus::Denied(nexus_contracts::tool_dispatch::DispatchError::Policy(
                outcome.error.clone().unwrap_or_default(),
            )),
            None,
        ),
        ToolStatus::AskRequired => (
            ToolExecStatus::Denied(nexus_contracts::tool_dispatch::DispatchError::Policy(
                // WHY 保留 outcome.error 而非代换通用文案：error 是 runtime/
                // provider 自算的拦截原因（policy 层 `ask_required: execpolicy…` /
                // provider 层 `mcp tool requires explicit approval`）——代换会把
                // 真归因丢在映射边界（V11 教训，run_plan_invocation 实测红）。
                // error 缺席时才回退通用文案（fail-closed 方向不变）。
                outcome.error.clone().unwrap_or_else(|| {
                    format!(
                        "approval required for {} (write-class or undeclared MCP tool)",
                        outcome.tool
                    )
                }),
            )),
            None,
        ),
        ToolStatus::Timeout => (
            ToolExecStatus::Timeout {
                tool: outcome.tool.clone(),
                deadline_ms: outcome.duration_ms,
            },
            None,
        ),
        ToolStatus::Cancelled => (
            ToolExecStatus::Cancelled {
                tool: outcome.tool.clone(),
            },
            None,
        ),
        ToolStatus::Overloaded => (
            ToolExecStatus::Routed(nexus_contracts::tool_dispatch::DispatchError::Route(
                format!(
                    "overloaded for {}: {}",
                    outcome.tool,
                    outcome.error.unwrap_or_default()
                ),
            )),
            None,
        ),
        ToolStatus::Skipped => (
            ToolExecStatus::Routed(nexus_contracts::tool_dispatch::DispatchError::Route(
                format!("tool call skipped: {}", outcome.tool),
            )),
            None,
        ),
        ToolStatus::ProviderError => (
            ToolExecStatus::Provider(nexus_contracts::tool_dispatch::DispatchError::Transport(
                outcome.error.clone().unwrap_or_default(),
            )),
            None,
        ),
    };
    if let ToolExecStatus::Ok = status {
        nexus_contracts::tool_result::ToolExecResult::ok(call_id, payload.unwrap_or_default())
            .with_truncated(outcome.truncated)
    } else {
        nexus_contracts::tool_result::ToolExecResult::failed(call_id, status)
    }
}
