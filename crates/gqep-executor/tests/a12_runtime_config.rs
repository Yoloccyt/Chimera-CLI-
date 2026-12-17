//! A12 runtime configuration keeps scheduler limits in one place.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use gqep_executor::tool_plane::{SchedulerLimits, ToolRuntimeConfig};

#[test]
fn runtime_config_contains_no_scheduler_mirrors() {
    let cfg = ToolRuntimeConfig {
        default_timeout_ms: 1234,
        max_payload_bytes: 2048,
        max_batch: 32,
        cleanup_timeout_ms: 500,
    };
    assert_eq!(cfg.default_timeout_ms, 1234);
    assert_eq!(SchedulerLimits::default().max_provider_inflight, 8);
}
