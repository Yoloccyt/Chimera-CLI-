//! QuestConfig 校验/归一化与构造器事件总线一致性。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use event_bus::EventBus;
use nexus_contracts::{MultimodalInput, TaskStatus, UserIntent};
use nexus_events::NexusEvent;
use quest_engine::{QuestConfig, QuestEngine, QuestError, QuestErrorKind, TtgConfig, TtgGovernor};
use tempfile::tempdir;

fn intent(text: &str) -> UserIntent {
    UserIntent {
        intent_id: "intent-parity".into(),
        raw_text: text.into(),
        multimodal_inputs: vec![MultimodalInput::Text(text.into())],
        risk_level: 0,
    }
}

#[test]
fn try_with_config_rejects_invalid_max_tasks() {
    let cfg = QuestConfig {
        max_tasks_per_quest: 0,
        ..QuestConfig::default()
    };
    let err = match QuestEngine::try_with_config(EventBus::new(), cfg) {
        Ok(_) => panic!("非法配置应被拒绝"),
        Err(err) => err,
    };
    assert!(matches!(err, QuestError::InvalidConfig(_)));
    assert_eq!(err.kind(), QuestErrorKind::Config);
}

#[tokio::test]
async fn auto_decompose_false_creates_single_task() {
    let cfg = QuestConfig {
        auto_decompose: false,
        ..QuestConfig::default()
    };
    let engine = QuestEngine::try_with_config(EventBus::new(), cfg).unwrap();
    let quest = engine
        .create_quest(intent("第一句。第二句。第三句。"))
        .await
        .unwrap();
    assert_eq!(quest.tasks.len(), 1);
    assert_eq!(quest.tasks[0].description, "第一句。第二句。第三句。");
}

async fn assert_metrics_bus_bound(engine: QuestEngine) {
    let mut rx = engine.metrics().event_bus().cloned().unwrap().subscribe();
    let quest = engine.create_quest(intent("唯一任务。")).await.unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
        .await
        .unwrap();

    let mut saw_ratio = false;
    for _ in 0..32 {
        match tokio::time::timeout(Duration::from_secs(2), rx.recv()).await {
            Ok(Ok(NexusEvent::CoordinationRatioReported { .. })) => {
                saw_ratio = true;
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(e)) => panic!("事件接收失败: {e:?}"),
            Err(_) => break,
        }
    }
    assert!(saw_ratio, "构造器必须把 metrics 绑定到引擎 EventBus");
}

#[tokio::test]
async fn all_constructors_bind_metrics_bus() {
    assert_metrics_bus_bound(QuestEngine::new(EventBus::new())).await;
    assert_metrics_bus_bound(QuestEngine::with_config(
        EventBus::new(),
        QuestConfig::new(4, 1),
    ))
    .await;

    let tmp = tempdir().unwrap();
    assert_metrics_bus_bound(QuestEngine::with_checkpoints(
        EventBus::new(),
        QuestConfig::new(4, 1),
        tmp.path().join("a"),
    ))
    .await;
    assert_metrics_bus_bound(QuestEngine::with_checkpoints_and_max_keep(
        EventBus::new(),
        QuestConfig::new(4, 1),
        tmp.path().join("b"),
        2,
    ))
    .await;
    assert_metrics_bus_bound(QuestEngine::full(
        EventBus::new(),
        QuestConfig::new(4, 1),
        tmp.path().join("c"),
        TtgGovernor::new(TtgConfig::default()),
    ))
    .await;
}
