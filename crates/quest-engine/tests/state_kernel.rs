//! W1 状态内核红测：单写者、取消 tombstone 与终态幂等。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use event_bus::{EventBus, EventReceiver};
use nexus_contracts::safety::errors::{Recoverable, RecoveryStrategy};
use nexus_contracts::{MultimodalInput, TaskStatus, UserIntent};
use nexus_events::{NexusEvent, QuestStatus};
use quest_engine::{QuestEngine, QuestError};
use tempfile::tempdir;
use tokio::sync::Barrier;

fn intent() -> UserIntent {
    UserIntent {
        intent_id: "intent-state-kernel".into(),
        raw_text: "分析需求。".into(),
        multimodal_inputs: vec![MultimodalInput::Text("分析需求".into())],
        risk_level: 0,
    }
}

async fn drain_events(rx: &mut EventReceiver) -> Vec<NexusEvent> {
    let mut events = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
            Ok(Ok(event)) => events.push(event),
            Ok(Err(error)) => panic!("接收事件失败: {error:?}"),
            Err(_) => break,
        }
    }
    events
}

#[tokio::test]
async fn checkpoint_capability_view_shares_registry() {
    let tmp = tempdir().unwrap();
    let base = QuestEngine::new(EventBus::new());
    let quest = base.create_quest(intent()).await.unwrap();
    let view = base.with_checkpoint_capability(tmp.path().to_path_buf());
    view.save_checkpoint(&quest.quest_id).await.unwrap();

    assert!(view.get_quest(&quest.quest_id).is_some());
    assert!(
        base.get_quest(&quest.quest_id)
            .unwrap()
            .checkpoint_id
            .is_some(),
        "检查点视图回写必须对共享基础引擎可见"
    );
}

#[test]
fn quest_errors_expose_recovery_strategy() {
    assert_eq!(
        QuestError::InvalidStatus("bad".into()).recovery_strategy(),
        RecoveryStrategy::FailFast
    );
    assert_eq!(
        QuestError::CheckpointSaveFailed("io".into()).recovery_strategy(),
        RecoveryStrategy::RetryWithBackoff
    );
    assert_eq!(
        QuestError::CheckpointCorrupted.recovery_strategy(),
        RecoveryStrategy::FailFast
    );
}

#[tokio::test]
async fn cancel_keeps_tombstone_and_emits_both_terminal_events_once() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = QuestEngine::new(bus);
    let quest = engine.create_quest(intent()).await.unwrap();
    rx.recv().await.unwrap(); // QuestCreated

    engine
        .cancel_quest(&quest.quest_id, "operator")
        .await
        .unwrap();

    assert!(
        engine.get_quest(&quest.quest_id).is_some(),
        "取消后必须保留可查询的终态 tombstone"
    );

    // 幂等重试不得再次发事件。
    engine
        .cancel_quest(&quest.quest_id, "operator")
        .await
        .unwrap();

    let events = drain_events(&mut rx).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, NexusEvent::QuestCancelled { .. }))
            .count(),
        1,
        "QuestCancelled 必须恰好一次"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e,
                NexusEvent::QuestCompleted {
                    status: QuestStatus::Cancelled,
                    ..
                }
            ))
            .count(),
        1,
        "取消必须产生恰好一次 QuestCompleted{{Cancelled}}"
    );
}

#[tokio::test]
async fn concurrent_complete_quest_emits_terminal_events_once() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = Arc::new(QuestEngine::new(bus));
    let quest = engine.create_quest(intent()).await.unwrap();
    rx.recv().await.unwrap(); // QuestCreated

    // 先跑完唯一任务，使 Quest 具备终态条件。
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
        .await
        .unwrap();
    let initial = drain_events(&mut rx).await;
    assert_eq!(
        initial
            .iter()
            .filter(|e| matches!(e, NexusEvent::ExecutionCompleted { .. }))
            .count(),
        1,
        "首次终态应发出一次 ExecutionCompleted"
    );

    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let engine = Arc::clone(&engine);
        let barrier = Arc::clone(&barrier);
        let quest_id = quest.quest_id.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            engine.complete_quest(&quest_id).await
        }));
    }
    for handle in handles {
        handle.await.unwrap().unwrap();
    }

    let events = drain_events(&mut rx).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, NexusEvent::ExecutionCompleted { .. }))
            .count(),
        0,
        "并发 complete_quest 不得重复发出 ExecutionCompleted"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, NexusEvent::QuestCompleted { .. }))
            .count(),
        0,
        "并发 complete_quest 不得重复发出 QuestCompleted"
    );
}
