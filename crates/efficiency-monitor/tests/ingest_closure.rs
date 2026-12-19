//! W4 监控闭环红测：订阅路径必须触发悖论告警与周期规则告警。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use efficiency_monitor::types::{AlertRule, AlertSeverity, Comparison};
use efficiency_monitor::{EfficiencyMonitor, MonitorConfig};
use event_bus::{EventBus, EventReceiver};
use nexus_events::{EventMetadata, NexusEvent};

fn ratio_event(is_paradox: bool) -> NexusEvent {
    NexusEvent::CoordinationRatioReported {
        metadata: EventMetadata::new("test"),
        coordination_cost_ms: 10.0,
        inference_gain: 0.5,
        cost_index: 0.5,
        gain_index: 0.5,
        ratio: if is_paradox { 2.0 } else { 0.5 },
        is_paradox_risk: is_paradox,
        threshold: 1.0,
        sample_count: 20,
    }
}

async fn recv_matching(
    rx: &mut EventReceiver,
    predicate: impl Fn(&NexusEvent) -> bool,
) -> NexusEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let event = tokio::time::timeout(remaining, rx.recv())
            .await
            .expect("等待匹配事件超时")
            .expect("接收事件失败");
        if predicate(&event) {
            return event;
        }
    }
}

#[tokio::test]
async fn subscriber_path_emits_paradox_alert() {
    let bus = EventBus::new();
    let monitor = EfficiencyMonitor::with_event_bus(
        MonitorConfig {
            collect_interval_ms: 50,
            ..Default::default()
        },
        bus.clone(),
    );
    let mut rx = bus.subscribe();
    monitor.start_event_subscriber().unwrap();

    bus.publish(ratio_event(true)).await.unwrap();

    let event = recv_matching(&mut rx, |e| {
        matches!(
            e,
            NexusEvent::EfficiencyAlertTriggered { rule_id, .. }
                if rule_id == "paradox-risk-coordination-ratio"
        )
    })
    .await;
    assert!(matches!(event, NexusEvent::EfficiencyAlertTriggered { .. }));
}

#[tokio::test]
async fn periodic_tick_evaluates_alert_rules() {
    let bus = EventBus::new();
    let monitor = EfficiencyMonitor::with_event_bus(
        MonitorConfig {
            collect_interval_ms: 50,
            ..Default::default()
        },
        bus.clone(),
    );
    monitor.add_alert_rule(AlertRule::new(
        "periodic-event-count",
        "nexus_event_total",
        0.5,
        Comparison::GreaterThan,
        AlertSeverity::Warning,
    ));
    let mut rx = bus.subscribe();
    monitor.start_event_subscriber().unwrap();

    bus.publish(ratio_event(false)).await.unwrap();

    let event = recv_matching(&mut rx, |e| {
        matches!(
            e,
            NexusEvent::EfficiencyAlertTriggered { rule_id, .. }
                if rule_id == "periodic-event-count"
        )
    })
    .await;
    assert!(matches!(event, NexusEvent::EfficiencyAlertTriggered { .. }));
}
