//! DECB 成本记账对拍测试（R2-T2 / G-175 C2）
//!
//! 验证 `DecbCostCallback` 与 `spawn_cost_subscriber` 两条会话成本回算路径
//! 共用同一微元→美分换算口径，且不再将 TTFT 误计为上下文加载次数。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code

use std::sync::{Arc, Mutex};
use std::time::Duration;

use decb_governor::{
    spawn_cost_subscriber, BudgetConsumption, DecbConfig, DecbCostCallback, DecbGovernor,
};
use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};

fn session_completed(route_key: &str, cost_micro: u64, ttft_ms: u64) -> NexusEvent {
    NexusEvent::StreamSessionCompleted {
        metadata: EventMetadata::new("mca-gateway"),
        intent_id: "intent-parity".into(),
        route_key: route_key.into(),
        input_tokens: 10,
        output_tokens: 20,
        cache_hit_tokens: 0,
        cost_actual_micro: cost_micro,
        ttft_ms,
        semantic_cache_hit: false,
        trimmed_before_tokens: None,
        trimmed_after_tokens: None,
        compressed_ratio: None,
        early_stop_reason: None,
        coalesced: false,
    }
}

#[tokio::test]
async fn callback_matches_subscriber_for_same_micro_cost() {
    const ROUTE_KEY: &str = "zhipu/glm-5.2";
    const COST_MICRO: u64 = 5_000;
    const TTFT_MS: u32 = 200;
    const EXPECTED_CENTS: f64 = 0.5;

    let normalized = BudgetConsumption::from_session_micro(COST_MICRO);
    assert_eq!(normalized.token_count, 0);
    assert_eq!(normalized.tool_call_count, 0);
    assert_eq!(
        normalized.context_load_count, 0,
        "首 Token 延迟不得计入上下文加载次数"
    );
    assert!((normalized.total_cost - EXPECTED_CENTS).abs() < 1e-9);

    let callback_governor = Arc::new(Mutex::new(
        DecbGovernor::new(DecbConfig::default()).unwrap(),
    ));
    let callback = DecbCostCallback::new(Arc::clone(&callback_governor));
    callback.record_cost(ROUTE_KEY, COST_MICRO, TTFT_MS);
    let callback_stats = callback_governor.lock().unwrap().get_stats();

    let bus = EventBus::new();
    let subscriber_governor = Arc::new(DecbGovernor::new(DecbConfig::default()).unwrap());
    let handle = spawn_cost_subscriber(bus.clone(), Arc::clone(&subscriber_governor));
    bus.publish(session_completed(ROUTE_KEY, COST_MICRO, u64::from(TTFT_MS)))
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), async {
        while subscriber_governor.get_stats().total_consumption == 0.0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("成本订阅任务应在超时前完成记账");
    handle.abort();

    let subscriber_stats = subscriber_governor.get_stats();
    assert!(
        (callback_stats.total_consumption - EXPECTED_CENTS).abs() < 1e-9,
        "callback 记账应为 {EXPECTED_CENTS} 美分，实际 {}",
        callback_stats.total_consumption
    );
    assert!(
        (subscriber_stats.total_consumption - EXPECTED_CENTS).abs() < 1e-9,
        "subscriber 记账应为 {EXPECTED_CENTS} 美分，实际 {}",
        subscriber_stats.total_consumption
    );
    assert_eq!(
        callback_stats, subscriber_stats,
        "两条路径预算快照应完全一致"
    );
}
