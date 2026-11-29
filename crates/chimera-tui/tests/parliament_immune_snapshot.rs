#![allow(clippy::unwrap_used)]

use chimera_tui::data::sync::ParliamentSync;
use chimera_tui::types::{ImmuneProbeSnapshot, ParliamentAlertSeverity};
use nexus_events::{EventMetadata, NexusEvent};

fn alert(metric_name: &str, value: f64) -> NexusEvent {
    NexusEvent::EfficiencyAlertTriggered {
        metadata: EventMetadata::new("parliament-test"),
        rule_id: "paradox_risk_dashboard".into(),
        metric_name: metric_name.into(),
        triggered_value: value,
        threshold: 1.5,
    }
}

#[test]
fn paradox_alert_updates_immune_snapshot() {
    let mut sync = ParliamentSync::new();
    sync.apply_event(&alert("paradox_risk_warning", 1.75));
    assert_eq!(
        sync.state().immune,
        Some(ImmuneProbeSnapshot {
            risk_ratio: 1.75,
            threshold: 1.5,
            severity: ParliamentAlertSeverity::Warning,
        })
    );
}

#[test]
fn cleared_alert_replaces_previous_warning() {
    let mut sync = ParliamentSync::new();
    sync.apply_event(&alert("paradox_risk_critical", 2.0));
    sync.apply_event(&alert("paradox_risk_cleared", 0.4));
    assert_eq!(
        sync.state().immune.unwrap().severity,
        ParliamentAlertSeverity::Clear
    );
}

#[test]
fn unrelated_and_non_finite_alerts_are_ignored() {
    let mut sync = ParliamentSync::new();
    sync.apply_event(&alert("paradox_risk_warning", 1.75));
    let before = sync.state().immune;
    sync.apply_event(&alert("disk_usage", 99.0));
    sync.apply_event(&alert("paradox_risk_critical", f64::NAN));
    sync.apply_event(&alert("paradox_risk_critical", f64::INFINITY));
    assert_eq!(sync.state().immune, before);
}
