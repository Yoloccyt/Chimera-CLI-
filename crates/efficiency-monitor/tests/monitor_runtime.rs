//! MonitorHandle 生命周期、标准规则与冷却原子化契约。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use efficiency_monitor::{EfficiencyMonitor, MonitorConfig};
use event_bus::{EventBus, EventMetadata};
use nexus_events::NexusEvent;

fn cache_hit() -> NexusEvent {
    NexusEvent::CacheHit {
        metadata: EventMetadata::new("test"),
        cache_key: "k".into(),
    }
}

#[tokio::test]
async fn subscriber_handle_tracks_running_and_shutdown() {
    let bus = EventBus::new();
    let monitor = Arc::new(EfficiencyMonitor::with_event_bus(
        MonitorConfig {
            collect_interval_ms: 20,
            ..MonitorConfig::default()
        },
        bus.clone(),
    ));
    let handle = monitor.start_event_subscriber().unwrap();
    assert!(monitor.observability().subscriber_running);

    bus.publish(cache_hit()).await.unwrap();
    let mut consumed = false;
    for _ in 0..100 {
        if monitor.observability().events_consumed > 0 {
            consumed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(consumed);

    assert!(handle.shutdown().await);
    assert!(!monitor.observability().subscriber_running);
}

#[tokio::test]
async fn standard_rules_are_idempotent_and_trigger_once() {
    let monitor = EfficiencyMonitor::new(MonitorConfig {
        collect_interval_ms: 20,
        ..MonitorConfig::default()
    });
    let ids = monitor.install_standard_rules();
    assert_eq!(ids.len(), 3);
    let ids2 = monitor.install_standard_rules();
    assert_eq!(ids, ids2);
    assert_eq!(monitor.observability().rules_installed, 3);

    monitor.collectors().record_critical_dropped(1);
    let first = monitor.check_alerts();
    assert!(first
        .iter()
        .any(|a| a.rule_id == "standard-critical-dropped"));
    assert!(monitor.observability().rule_triggers >= 1);

    let second = monitor.check_alerts();
    assert!(
        !second
            .iter()
            .any(|a| a.rule_id == "standard-critical-dropped"),
        "cooldown 内不得重复触发"
    );
}

#[test]
fn concurrent_check_alerts_triggers_rule_exactly_once() {
    let monitor = Arc::new(EfficiencyMonitor::new(MonitorConfig {
        collect_interval_ms: 20,
        ..MonitorConfig::default()
    }));
    monitor.install_standard_rules();
    monitor.collectors().record_critical_dropped(1);

    let mut handles = Vec::new();
    for _ in 0..8 {
        let monitor = Arc::clone(&monitor);
        handles.push(std::thread::spawn(move || {
            monitor
                .check_alerts()
                .into_iter()
                .filter(|a| a.rule_id == "standard-critical-dropped")
                .count()
        }));
    }
    let total: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(total, 1, "并发 check_alerts 只允许一次触发");
}
