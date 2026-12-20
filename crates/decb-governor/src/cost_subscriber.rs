//! DECB 成本事件订阅器 — 消费 `StreamSessionCompleted` 的 `cost_actual_micro`
//!
//! 对应架构层:L8 Parliament（decb-governor）
//!
//! # 职责
//! 将 mca-gateway 会话完成事件中的真实成本回写到 DECB 预算消耗：
//! `total_cost(美分) = cost_actual_micro / MICRO_PER_CENT`。
//! 不新增配置开关：无事件即零行为变化；不直接依赖 L10（只订阅 L1 EventBus）。

use std::sync::Arc;

use event_bus::{EventBus, EventBusError};
use nexus_events::NexusEvent;

use crate::governor::DecbGovernor;
use crate::types::BudgetConsumption;

/// 1 美分 = 10,000 微元（1 美元 = 100 美分 = 1,000,000 微元）
pub const MICRO_PER_CENT: f64 = 10_000.0;

/// 启动 DECB 成本事件订阅任务
///
/// 先 `subscribe` 再 `spawn`（避免启动窗口丢事件）；`SlowConsumerDropped`
/// （broadcast lag）继续消费；通道关闭才退出。返回 `JoinHandle` 供上层收容/取消。
pub fn spawn_cost_subscriber(
    bus: EventBus,
    governor: Arc<DecbGovernor>,
) -> tokio::task::JoinHandle<()> {
    let mut rx = bus.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(NexusEvent::StreamSessionCompleted {
                    cost_actual_micro, ..
                }) => {
                    if cost_actual_micro == 0 {
                        // 语义缓存命中/零成本：不记账，避免零成本空转
                        continue;
                    }
                    let consumption = BudgetConsumption::from_session_micro(cost_actual_micro);
                    if let Err(e) = governor.record_consumption(&consumption) {
                        tracing::warn!(error = %e, cost_actual_micro, "DECB 成本记账失败");
                    }
                }
                Ok(_) => {}
                Err(EventBusError::SlowConsumerDropped { lag, .. }) => {
                    tracing::warn!(lag, "DECB 成本订阅者滞后丢帧，继续消费");
                }
                Err(e) => {
                    tracing::error!(error = %e, "DECB 成本订阅通道关闭，退出");
                    break;
                }
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::config::DecbConfig;
    use nexus_events::{EventMetadata, NexusEvent};
    use tokio::time::{sleep, Duration};

    fn session_completed_event(cost_actual_micro: u64) -> NexusEvent {
        NexusEvent::StreamSessionCompleted {
            metadata: EventMetadata::new("mca-gateway"),
            intent_id: "i-1".into(),
            route_key: "provider/model".into(),
            input_tokens: 10,
            output_tokens: 20,
            cache_hit_tokens: 0,
            cost_actual_micro,
            ttft_ms: 42,
            semantic_cache_hit: false,
            trimmed_before_tokens: None,
            trimmed_after_tokens: None,
            compressed_ratio: None,
            early_stop_reason: None,
            coalesced: false,
        }
    }

    #[test]
    fn micro_to_cent_conversion() {
        // 10_000 微元 = 1 美分；1_000_000 微元 = 100 美分
        assert!((10_000f64 / MICRO_PER_CENT - 1.0).abs() < f64::EPSILON);
        assert!((1_000_000f64 / MICRO_PER_CENT - 100.0).abs() < f64::EPSILON);
        assert!(
            (BudgetConsumption::from_session_micro(10_000).total_cost - 1.0).abs() < f64::EPSILON
        );
        assert!(
            (BudgetConsumption::from_session_micro(1_000_000).total_cost - 100.0).abs()
                < f64::EPSILON
        );
    }

    #[tokio::test]
    async fn zero_cost_event_is_skipped() {
        let bus = EventBus::new();
        let governor = Arc::new(DecbGovernor::new(DecbConfig::default()).unwrap());
        let handle = spawn_cost_subscriber(bus.clone(), Arc::clone(&governor));
        bus.publish_blocking(session_completed_event(0)).unwrap();
        sleep(Duration::from_millis(50)).await;
        assert_eq!(governor.get_stats().total_consumption, 0.0);
        handle.abort();
    }

    #[tokio::test]
    async fn cost_event_updates_total_consumption() {
        let bus = EventBus::new();
        let governor = Arc::new(DecbGovernor::new(DecbConfig::default()).unwrap());
        let handle = spawn_cost_subscriber(bus.clone(), Arc::clone(&governor));
        bus.publish_blocking(session_completed_event(10_000))
            .unwrap();
        sleep(Duration::from_millis(50)).await;
        let stats = governor.get_stats();
        assert!((stats.total_consumption - 1.0).abs() < 1e-9);
        handle.abort();
    }
}
