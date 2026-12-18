//! 订阅者 Lag 韧性集成测试：控制/度量订阅器 Lag 后继续工作。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use event_bus::{EventBus, EventMetadata};
use nexus_contracts::{MultimodalInput, UserIntent};
use nexus_events::NexusEvent;
use quest_engine::{
    spawn_control_subscriber_with_receiver, spawn_metrics_subscriber_with_receiver, QuestEngine,
};

fn intent() -> UserIntent {
    UserIntent {
        intent_id: "intent-lag".into(),
        raw_text: "任务。".into(),
        multimodal_inputs: vec![MultimodalInput::Text("任务".into())],
        risk_level: 0,
    }
}

fn cache_hit(tag: &str) -> NexusEvent {
    NexusEvent::CacheHit {
        metadata: EventMetadata::new("test"),
        cache_key: tag.into(),
    }
}

async fn overflow_rx(bus: &EventBus) {
    for i in 0..8 {
        bus.publish(cache_hit(&format!("overflow-{i}")))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn control_subscriber_survives_lag_and_processes_followup_request() {
    let bus = EventBus::with_capacity(4);
    let engine = std::sync::Arc::new(QuestEngine::new(bus.clone()));
    let quest = engine.create_quest(intent()).await.unwrap();
    let rx = bus.subscribe();
    overflow_rx(&bus).await;

    let handle = spawn_control_subscriber_with_receiver(std::sync::Arc::clone(&engine), rx);
    bus.publish(NexusEvent::QuestPauseRequested {
        metadata: EventMetadata::new("test"),
        quest_id: quest.quest_id.clone(),
        requested_by: "lag-test".into(),
    })
    .await
    .unwrap();

    let mut paused = false;
    for _ in 0..100 {
        if engine.is_paused(&quest.quest_id) {
            paused = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    handle.abort();
    assert!(paused, "Lag 后控制订阅者必须继续处理后续暂停请求");
    assert!(
        engine.observability().subscriber_lag_events >= 1,
        "Lag 必须计入 observability"
    );
}

#[tokio::test]
async fn metrics_subscriber_survives_lag_and_ingests_followup_event() {
    let bus = EventBus::with_capacity(4);
    let engine = std::sync::Arc::new(QuestEngine::new(bus.clone()));
    let rx = bus.subscribe();
    overflow_rx(&bus).await;

    let handle = spawn_metrics_subscriber_with_receiver(std::sync::Arc::clone(&engine), rx);
    bus.publish(NexusEvent::DebateCompleted {
        metadata: EventMetadata::new("test"),
        quest_id: "q-after-lag".into(),
        proposal_id: "p-1".into(),
        debate_latency_ms: 12.5,
        strategy: "full".into(),
        weighted_approval_rate: Some(0.9),
        participation_rate: Some(1.0),
        divergence: Some(0.1),
        abstention_rate: Some(0.0),
        consensus_margin: Some(0.3),
        outcome: "Reached".into(),
    })
    .await
    .unwrap();

    let mut ingested = false;
    for _ in 0..100 {
        if engine.pending_coordination_sample("q-after-lag").is_some() {
            ingested = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    handle.abort();
    assert!(ingested, "Lag 后度量订阅者必须继续 ingest 事件");
    assert!(engine.observability().subscriber_lag_events >= 1);
}
