//! A9 契约：进化算子路由归位 L5，卡片反馈与父本/变体消费保持原行为。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use chrono::Utc;
use event_bus::ExperienceCardBus;
use gsoe_evolution::operators::card_feedback::spawn_card_feedback_loop;
use gsoe_evolution::operators::parent_context::ParentContextProvider;
use gsoe_evolution::operators::router::{
    EvolutionOperatorRouter, OperatorSelectionRecord, HISTORY_CAP,
};
use gsoe_evolution::operators::variant_subscriber::{
    spawn_variant_event_subscriber, ApprovedVariantRegistry, ParentSelectionHistory,
};
use gsoe_evolution::{OperatorContext, ThreeFactorSelector};
use nexus_contracts::experience_card::{
    AtomicOperator, CardMetadata, ExecutionStatus, ThreeFactorScore,
};
use nexus_contracts::{ExperienceCard, OperatorSelectionStrategy};

fn context() -> OperatorContext {
    OperatorContext {
        task_id: "t-1".to_string(),
        task_type: "code_gen".to_string(),
        parent_card: None,
        error_signature: None,
        requirements: "build".to_string(),
        code: None,
        card_query: None,
    }
}

fn card(id: &str, score: f32, status: ExecutionStatus) -> ExperienceCard {
    ExperienceCard {
        card_id: id.into(),
        task_id: "task-w4".into(),
        node_id: format!("node-{id}").into(),
        parent_id: None,
        created_at: Utc::now(),
        operator: AtomicOperator::Draft,
        score,
        delta_vs_parent: 0.1,
        method_family: "code-gen".into(),
        error_signature: None,
        three_factor: ThreeFactorScore {
            quality: score,
            progress: 0.1,
            novelty: 0.1,
        },
        execution_status: status,
        token_evidence_ids: Vec::new(),
        segment_id: None,
        metadata: CardMetadata::default(),
    }
}

#[test]
fn migrated_router_preserves_history_and_aggregates() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    router.record_result(
        "code-gen",
        AtomicOperator::Draft,
        0.9,
        ExecutionStatus::Success,
    );
    router.record_result(
        "code-gen",
        AtomicOperator::Improve,
        0.2,
        ExecutionStatus::Error,
    );

    assert_eq!(
        router.select_operator("code-gen", &context()),
        Some(AtomicOperator::Draft)
    );
    assert_eq!(router.total_selections(), 1);
    let history: Vec<OperatorSelectionRecord> = router.export_history();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].result_score, 0.9);
    assert_eq!(history[1].execution_status, ExecutionStatus::Error);
}

#[tokio::test]
async fn migrated_card_feedback_preserves_dual_stream_consumption() {
    let card_bus = ExperienceCardBus::new();
    let router = Arc::new(Mutex::new(EvolutionOperatorRouter::new(
        OperatorSelectionStrategy::Greedy,
    )));
    let handle = spawn_card_feedback_loop(&card_bus, Arc::clone(&router));

    card_bus.publish(card("normal", 0.7, ExecutionStatus::Success));
    card_bus.publish(card("critical", 0.9, ExecutionStatus::Success));
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let router = router.lock().unwrap();
    assert_eq!(router.export_history().len(), 2);
    let aggregate = router
        .aggregates()
        .get(&("code-gen".to_string(), AtomicOperator::Draft))
        .unwrap();
    assert_eq!(aggregate.visits, 2);
    assert_eq!(aggregate.success_count, 2);
    handle.abort();
}

#[test]
fn migrated_parent_provider_preserves_descendant_selection_surface() {
    let card_bus = ExperienceCardBus::new();
    card_bus.publish(card("parent", 0.8, ExecutionStatus::Success));
    let mut provider = ParentContextProvider::new(ThreeFactorSelector::new(1.414, 0.1, 1.0));
    let selection = provider.select_parent(&card_bus, "task-w4").unwrap();
    assert_eq!(selection.parent_card_id, "parent");
    assert_eq!(selection.candidate_count, 1);
}

#[tokio::test]
async fn migrated_variant_subscriber_preserves_event_consumption() {
    let bus = event_bus::EventBus::new();
    let registry = Arc::new(Mutex::new(ApprovedVariantRegistry::default()));
    let selector = Arc::new(Mutex::new(ThreeFactorSelector::new(1.414, 0.1, 1.0)));
    let history = Arc::new(Mutex::new(ParentSelectionHistory::default()));
    let handle = spawn_variant_event_subscriber(
        &bus,
        Arc::clone(&registry),
        Some(Arc::clone(&selector)),
        Arc::clone(&history),
    );

    bus.publish(nexus_events::NexusEvent::ParentSelected {
        metadata: nexus_events::EventMetadata::new("gsoe-evolution"),
        task_id: "task-w4".to_string(),
        parent_node_id: "node-parent".to_string(),
        quality: 0.8,
        progress: 0.1,
        novelty: 0.1,
    })
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(selector.lock().unwrap().visit_count("node-parent"), 1);
    assert_eq!(history.lock().unwrap().len(), 1);
    handle.abort();
}

#[test]
fn migrated_history_window_remains_bounded() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    for index in 0..(HISTORY_CAP + 1) {
        router.record_result(
            "code-gen",
            if index % 2 == 0 {
                AtomicOperator::Draft
            } else {
                AtomicOperator::Improve
            },
            0.5,
            ExecutionStatus::Success,
        );
    }
    assert_eq!(router.export_history().len(), HISTORY_CAP);
}
