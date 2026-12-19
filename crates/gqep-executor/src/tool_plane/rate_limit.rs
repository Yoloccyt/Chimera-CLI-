//! Provider request-rate limiting — x-23 Task 9 起为共享内核的兼容薄包装
//!
//! token bucket 本体已下沉 L0-B [`nexus_compute::workflow::ExecutionLimiter`]
//! （L5 工作流与 L7 共用,关 C-08);本模块保留 `ProviderRateLimiter` 兼容面
//! （既有调用方 `tool_plane::scheduler` + `tests/a12_rate_limit` 零改动),
//! 仅做 `LimitOutcome` → `ToolError` 的错误映射。

use tokio_util::sync::CancellationToken;

use nexus_compute::workflow::{ExecutionLimiter, LimitOutcome};

use super::types::ToolError;

/// Token bucket for one provider. `max_rps == 0` or `burst == 0` disables limiting.
#[derive(Debug)]
pub struct ProviderRateLimiter {
    inner: ExecutionLimiter,
}

impl ProviderRateLimiter {
    /// Create a limiter, or return `None` when either value is zero.
    #[must_use]
    pub fn new(max_rps: u32, burst: u32) -> Option<Self> {
        ExecutionLimiter::new(max_rps, burst).map(|inner| Self { inner })
    }

    /// Wait for one provider token, or return `Cancelled` without consuming one.
    pub async fn acquire(&self, cancel: CancellationToken) -> Result<(), ToolError> {
        match self.inner.acquire(cancel).await {
            LimitOutcome::Ready => Ok(()),
            LimitOutcome::Cancelled => Err(ToolError::Cancelled(
                "provider rate acquisition cancelled".into(),
            )),
        }
    }
}
