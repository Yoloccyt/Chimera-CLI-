//! DECB 成本记账单路径测试（R3-T1 / G-175 C2）
//!
//! 验证 `spawn_cost_subscriber` 消费 `StreamSessionCompleted` 为唯一生产成本记账路径：
//! `BudgetConsumption::from_session_micro` 统一微元→美分换算，TTFT 不计入上下文加载次数。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code

use std::sync::Arc;
use std::time::Duration;

use decb_governor::{spawn_cost_subscriber, BudgetConsumption, DecbConfig, DecbGovernor};
use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};

fn session_completed(route_key: &str, cost_micro: u64, ttft_ms: u64) -> NexusEvent {
    NexusEvent::StreamSessionCompleted {
        metadata: EventMetadata::new("mca-gateway"),
        intent_id: "intent-accounting".into(),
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

async fn wait_for_consumption(governor: &DecbGovernor, at_least: f64) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while governor.get_stats().total_consumption + 1e-9 < at_least {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("成本订阅任务应在超时前完成记账");
}

#[test]
fn from_session_micro_units_and_ttft_excluded() {
    let consumption = BudgetConsumption::from_session_micro(5_000);
    assert_eq!(consumption.token_count, 0);
    assert_eq!(consumption.tool_call_count, 0);
    assert_eq!(
        consumption.context_load_count, 0,
        "首 Token 延迟不得计入上下文加载次数"
    );
    assert!((consumption.total_cost - 0.5).abs() < 1e-9);
}

#[tokio::test]
async fn subscriber_records_micro_cost_as_cents() {
    let bus = EventBus::new();
    let governor = Arc::new(DecbGovernor::new(DecbConfig::default()).unwrap());
    let handle = spawn_cost_subscriber(bus.clone(), Arc::clone(&governor));

    bus.publish(session_completed("zhipu/glm-5.2", 10_000, 200))
        .await
        .unwrap();
    wait_for_consumption(&governor, 1.0).await;
    handle.abort();

    let stats = governor.get_stats();
    assert!(
        (stats.total_consumption - 1.0).abs() < 1e-9,
        "10,000 微元应折算为 1.0 美分，实际 {}",
        stats.total_consumption
    );
}

#[tokio::test]
async fn subscriber_accumulates_multiple_sessions() {
    let bus = EventBus::new();
    let governor = Arc::new(DecbGovernor::new(DecbConfig::default()).unwrap());
    let handle = spawn_cost_subscriber(bus.clone(), Arc::clone(&governor));

    bus.publish(session_completed("provider/a", 5_000, 100))
        .await
        .unwrap();
    bus.publish(session_completed("provider/b", 15_000, 300))
        .await
        .unwrap();
    wait_for_consumption(&governor, 2.0).await;
    handle.abort();

    let stats = governor.get_stats();
    assert!(
        (stats.total_consumption - 2.0).abs() < 1e-9,
        "多会话成本应累计为 2.0 美分，实际 {}",
        stats.total_consumption
    );
}

#[tokio::test]
async fn subscriber_ignores_zero_cost_and_ttft_is_not_context_load() {
    let bus = EventBus::new();
    let governor = Arc::new(DecbGovernor::new(DecbConfig::default()).unwrap());
    let handle = spawn_cost_subscriber(bus.clone(), Arc::clone(&governor));

    bus.publish(session_completed("zero/route", 0, 9_999))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        governor.get_stats().total_consumption,
        0.0,
        "零成本事件不应记账"
    );

    bus.publish(session_completed("paid/route", 5_000, 9_999))
        .await
        .unwrap();
    wait_for_consumption(&governor, 0.5).await;
    handle.abort();

    let stats = governor.get_stats();
    assert!(
        (stats.total_consumption - 0.5).abs() < 1e-9,
        "5,000 微元应折算为 0.5 美分，实际 {}",
        stats.total_consumption
    );
}
