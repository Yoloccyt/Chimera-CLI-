//! GEA 错误分类与观测快照契约。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use event_bus::EventBus;
use gea_activator::{ExpertProfile, GeaActivator, GeaConfig, GeaError, GeaErrorKind, TaskProfile};

#[test]
fn error_kind_and_retryability_mapping() {
    let cases = [
        (
            GeaError::InvalidGateValue { value: 1.5 },
            GeaErrorKind::Validation,
        ),
        (
            GeaError::ExpertNotFound {
                expert_id: "e".into(),
            },
            GeaErrorKind::NotFound,
        ),
        (
            GeaError::ConflictResolutionFailed {
                reason: "none".into(),
            },
            GeaErrorKind::Conflict,
        ),
        (
            GeaError::ConfigError {
                detail: "bad".into(),
            },
            GeaErrorKind::Config,
        ),
    ];
    for (error, expected) in cases {
        assert_eq!(error.kind(), expected);
        assert!(!error.is_retryable());
    }
}

#[tokio::test]
async fn observability_counts_hit_miss_and_activation() {
    let activator = GeaActivator::new(GeaConfig::default(), EventBus::new()).unwrap();
    activator.register_expert(ExpertProfile::new(
        "e-1",
        vec![0.5; 64],
        0.8,
        vec!["code-gen".into()],
    ));
    let task = TaskProfile::new(0.9, "code-gen", 30, vec![0.5; 64]);

    activator.activate(&task).await.unwrap();
    let first = activator.observability();
    assert_eq!(first.activations, 1);
    assert_eq!(first.cache_hits, 0);
    assert_eq!(first.cache_misses, 1);

    activator.activate(&task).await.unwrap();
    let second = activator.observability();
    assert_eq!(second.activations, 2);
    assert_eq!(second.cache_hits, 1);
    assert_eq!(second.cache_misses, 1);
    assert!((activator.cache_hit_rate() - 0.5).abs() < 1e-6);
}
