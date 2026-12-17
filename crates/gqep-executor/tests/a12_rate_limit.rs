//! A12 provider token-bucket limiter contract.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use gqep_executor::tool_plane::rate_limit::ProviderRateLimiter;
use tokio_util::sync::CancellationToken;

#[tokio::test(start_paused = true)]
async fn burst_is_immediate_then_refill_is_rate_limited() {
    let limiter = ProviderRateLimiter::new(50, 2).unwrap();
    limiter.acquire(CancellationToken::new()).await.unwrap();
    limiter.acquire(CancellationToken::new()).await.unwrap();
    let started = tokio::time::Instant::now();
    limiter.acquire(CancellationToken::new()).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(19));
}

#[tokio::test(start_paused = true)]
async fn cancelled_waiter_consumes_no_token() {
    let limiter = Arc::new(ProviderRateLimiter::new(50, 1).unwrap());
    limiter.acquire(CancellationToken::new()).await.unwrap();
    let cancel = CancellationToken::new();
    let waiter_cancel = cancel.clone();
    let waiter_limiter = Arc::clone(&limiter);
    let waiter = tokio::spawn(async move { waiter_limiter.acquire(waiter_cancel).await });
    tokio::task::yield_now().await;
    cancel.cancel();
    assert!(waiter.await.unwrap().is_err());
    tokio::time::advance(Duration::from_millis(25)).await;
    limiter.acquire(CancellationToken::new()).await.unwrap();
}

#[tokio::test]
async fn pre_cancelled_limiter_consumes_no_token() {
    let limiter = ProviderRateLimiter::new(50, 1).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(limiter.acquire(cancel).await.is_err());
    limiter.acquire(CancellationToken::new()).await.unwrap();
}

#[test]
fn zero_configuration_means_disabled() {
    assert!(ProviderRateLimiter::new(0, 0).is_none());
}

use async_trait::async_trait;
use gqep_executor::tool_plane::{ToolClass, ToolDescriptor, ToolProvider, ToolRegistry};
use nexus_contracts::tool_plan::SideEffectDecl;

struct RateProvider;

#[async_trait]
impl ToolProvider for RateProvider {
    fn provider_id(&self) -> &str {
        "rate"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![
            descriptor("rate.fast", 20, 5),
            descriptor("rate.slow", 10, 3),
        ]
    }

    async fn invoke(
        &self,
        _inv: &gqep_executor::tool_plane::ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, gqep_executor::tool_plane::ToolError> {
        Ok("ok".into())
    }
}

fn descriptor(name: &str, max_rps: u32, max_burst: u32) -> ToolDescriptor {
    ToolDescriptor {
        name: name.into(),
        provider: "rate".into(),
        description: "rate".into(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 1000,
        max_concurrency: 0,
        max_rps,
        max_burst,
        tool_class: ToolClass::Io,
        access: nexus_contracts::spec::tool_access::AccessSet::unknown(),
        input_schema: None,
    }
}

#[test]
fn registry_aggregates_provider_rate_to_most_restrictive_declaration() {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(RateProvider)).unwrap();
    assert_eq!(registry.provider_rate_limit("rate"), Some((10, 3)));
    assert_eq!(registry.provider_rate_limit("missing"), None);
}
