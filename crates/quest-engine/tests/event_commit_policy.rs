//! 事件提交与可观测计数：失败不伪造成功、终态单写者、检查点失败计数。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use event_bus::EventBus;
use nexus_contracts::{MultimodalInput, TaskStatus, UserIntent};
use quest_engine::{CheckpointManager, QuestEngine, QuestRuntimePhase};
use tempfile::tempdir;

fn intent() -> UserIntent {
    UserIntent {
        intent_id: "intent-commit".into(),
        raw_text: "任务。".into(),
        multimodal_inputs: vec![MultimodalInput::Text("任务".into())],
        risk_level: 0,
    }
}

#[tokio::test]
async fn complete_quest_is_single_winner_under_concurrency() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = Arc::new(QuestEngine::new(bus));
    let quest = engine.create_quest(intent()).await.unwrap();

    let e1 = Arc::clone(&engine);
    let e2 = Arc::clone(&engine);
    let q1 = quest.quest_id.clone();
    let q2 = quest.quest_id.clone();
    let (r1, r2) = tokio::join!(e1.complete_quest(&q1), e2.complete_quest(&q2));
    assert!(r1.is_ok());
    assert!(r2.is_ok());

    // 排空：QuestCreated + ExecutionCompleted + QuestCompleted (+ 可选 CoordinationRatioReported)
    let mut execution = 0;
    let mut completed = 0;
    while let Ok(Ok(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
    {
        match event {
            nexus_events::NexusEvent::ExecutionCompleted { .. } => execution += 1,
            nexus_events::NexusEvent::QuestCompleted { .. } => completed += 1,
            _ => {}
        }
    }
    assert_eq!(execution, 1, "并发 complete_quest 只允许一个提交者");
    assert_eq!(completed, 1, "QuestCompleted 必须恰好一次");
    assert_eq!(
        engine.runtime_phase(&quest.quest_id),
        Some(QuestRuntimePhase::Failed),
        "未终态任务被直接 complete 时按既有口径派生 Failed"
    );
}

#[tokio::test]
async fn cancel_marks_terminal_and_rejects_followup_updates() {
    let engine = QuestEngine::new(EventBus::new());
    let quest = engine.create_quest(intent()).await.unwrap();
    engine
        .cancel_quest(&quest.quest_id, "tester")
        .await
        .unwrap();
    assert_eq!(
        engine.runtime_phase(&quest.quest_id),
        Some(QuestRuntimePhase::Cancelled)
    );
    let err = engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap_err();
    assert!(matches!(err, quest_engine::QuestError::InvalidStatus(_)));
    // 取消后重复 complete 不再伪造 ExecutionCompleted/QuestCompleted
    engine.complete_quest(&quest.quest_id).await.unwrap();
}

#[tokio::test]
async fn checkpoint_save_failure_is_counted_without_breaking_completion() {
    let tmp = tempdir().unwrap();
    // 让 checkpoint 根目录是一个普通文件，mkdir 必失败。
    let blocker = tmp.path().join("not-a-dir");
    std::fs::write(&blocker, b"x").unwrap();
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = QuestEngine::with_checkpoints(
        bus,
        quest_engine::QuestConfig {
            checkpoint_interval: 1,
            checkpoint_async: false,
            ..quest_engine::QuestConfig::default()
        },
        blocker,
    );
    let quest = engine.create_quest(intent()).await.unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
        .await
        .unwrap();

    assert_eq!(engine.observability().checkpoint_save_failures, 1);
    let mut saw_completed = false;
    while let Ok(Ok(event)) =
        tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await
    {
        if matches!(event, nexus_events::NexusEvent::QuestCompleted { .. }) {
            saw_completed = true;
        }
    }
    assert!(saw_completed, "检查点失败不得阻断终态事件");
    assert_eq!(
        engine.runtime_phase(&quest.quest_id),
        Some(QuestRuntimePhase::Completed)
    );
}

#[test]
fn checkpoint_manager_public_policy_is_constructible() {
    let tmp = tempdir().unwrap();
    let cm = CheckpointManager::with_policy(tmp.path(), Default::default()).unwrap();
    assert_eq!(cm.max_keep(), 5);
}
