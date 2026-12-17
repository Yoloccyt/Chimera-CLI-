#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use efficiency_monitor::RuntimeAuditor;
use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};

fn cache_hit() -> NexusEvent {
    NexusEvent::CacheHit {
        metadata: EventMetadata::new("auditor-snapshot-test"),
        cache_key: "key".into(),
    }
}

#[test]
fn snapshot_returns_counters_without_publishing() {
    let bus = EventBus::new();
    let mut receiver = bus.subscribe();
    let auditor = RuntimeAuditor::with_event_bus(bus);
    auditor.record_event(&cache_hit());
    auditor.record_event(&cache_hit());
    auditor.register_capability("wiki");
    auditor.record_capability_use("wiki");

    let snapshot = auditor.snapshot();
    assert_eq!(snapshot.event_counts.get("CacheHit"), Some(&2));
    assert_eq!(snapshot.capability_uses.get("wiki"), Some(&1));
    assert_eq!(snapshot.registered_capabilities, 1);
    let event = receiver.try_recv();
    assert!(
        !matches!(event, Ok(Some(_))),
        "snapshot 不得发布事件: {event:?}"
    );
}

#[test]
fn concurrent_snapshots_are_monotonic_and_bounded_by_final_count() {
    let auditor = Arc::new(RuntimeAuditor::new());
    let mut handles = Vec::new();
    for _ in 0..4 {
        let auditor = Arc::clone(&auditor);
        handles.push(std::thread::spawn(move || {
            for _ in 0..1_000 {
                auditor.record_event(&cache_hit());
            }
        }));
    }

    let mut previous: BTreeMap<&'static str, u64> = BTreeMap::new();
    for _ in 0..1_000 {
        let snapshot = auditor.snapshot();
        if let Some(count) = snapshot.event_counts.get("CacheHit") {
            assert!(*count <= 4_000);
            if let Some(previous_count) = previous.get("CacheHit") {
                assert!(*count >= *previous_count);
            }
            previous.insert("CacheHit", *count);
        }
    }
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(
        auditor.snapshot().event_counts.get("CacheHit"),
        Some(&4_000)
    );
}
