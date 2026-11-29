//! Provider request-rate limiting with an integer token bucket.

use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::types::ToolError;

const NS_PER_TOKEN: u128 = 1_000_000_000;

#[derive(Debug)]
struct BucketState {
    tokens_ns: u128,
    updated_at: Instant,
}

/// Token bucket for one provider. `max_rps == 0` or `burst == 0` disables limiting.
#[derive(Debug)]
pub struct ProviderRateLimiter {
    max_rps: u32,
    capacity_ns: u128,
    state: Mutex<BucketState>,
}

impl ProviderRateLimiter {
    /// Create a limiter, or return `None` when either value is zero.
    #[must_use]
    pub fn new(max_rps: u32, burst: u32) -> Option<Self> {
        if max_rps == 0 || burst == 0 {
            return None;
        }
        Some(Self {
            max_rps,
            capacity_ns: u128::from(burst) * NS_PER_TOKEN,
            state: Mutex::new(BucketState {
                tokens_ns: u128::from(burst) * NS_PER_TOKEN,
                updated_at: Instant::now(),
            }),
        })
    }

    /// Wait for one provider token, or return `Cancelled` without consuming one.
    pub async fn acquire(&self, cancel: CancellationToken) -> Result<(), ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(
                "provider rate acquisition cancelled".into(),
            ));
        }
        loop {
            let wait_ns = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                let elapsed_ns = now.duration_since(state.updated_at).as_nanos();
                let refill_ns = elapsed_ns.saturating_mul(u128::from(self.max_rps));
                state.tokens_ns = state
                    .tokens_ns
                    .saturating_add(refill_ns)
                    .min(self.capacity_ns);
                state.updated_at = now;
                if state.tokens_ns >= NS_PER_TOKEN {
                    state.tokens_ns -= NS_PER_TOKEN;
                    0
                } else {
                    let deficit = NS_PER_TOKEN - state.tokens_ns;
                    let rate = u128::from(self.max_rps);
                    deficit.div_ceil(rate).max(1) as u64
                }
            };
            if wait_ns == 0 {
                return Ok(());
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_nanos(wait_ns)) => {}
                _ = cancel.cancelled() => {
                    return Err(ToolError::Cancelled("provider rate wait cancelled".into()));
                }
            }
        }
    }
}
