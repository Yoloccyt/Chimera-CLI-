//! L9 终态契约回归测试（S1）
//!
//! 覆盖：
//! - `complete_quest` 双写 `ExecutionCompleted` → `QuestCompleted`（顺序/恰好一次/状态派生）
//! - 全 Completed / 含 Failed / 含 Cancelled / Quest 缺失（不伪造终态事件）
//! - `checkpoint_id` 单调回写、恢复回填、终态同步检查点
//! - proptest：随机任务终态序列的 `QuestStatus` 派生规则
//!
//! 对应架构层：L9 Quest（quest-engine 集成测试）

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)] // 测试代码惯用法；E-5 只约束生产码

use std::time::Duration;

use event_bus::{EventBus, EventReceiver};
use nexus_contracts::{MultimodalInput, TaskStatus, UserIntent};
use nexus_events::{NexusEvent, QuestStatus};
use proptest::prelude::*;
use quest_engine::{QuestConfig, QuestEngine};
use tempfile::tempdir;

fn make_intent(task_count: usize) -> UserIntent {
    let raw = (0..task_count)
        .map(|i| format!("任务{i}"))
        .collect::<Vec<_>>()
        .join("。")
        + "。";
    UserIntent {
        intent_id: "intent-terminal".into(),
        raw_text: raw,
        multimodal_inputs: vec![MultimodalInput::Text("...".into())],
        risk_level: 0,
    }
}

async fn recv_event(rx: &mut EventReceiver) -> NexusEvent {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("等待事件超时")
        .expect("接收事件失败")
}

/// 排空当前已入队事件（广播发送为同步入环，20ms 静默窗口仅防调度抖动）。
async fn drain_events(rx: &mut EventReceiver) -> Vec<NexusEvent> {
    let mut events = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_millis(20), rx.recv()).await {
            Ok(Ok(event)) => events.push(event),
            Ok(Err(error)) => panic!("接收事件失败: {error:?}"),
            Err(_) => break,
        }
    }
    events
}

fn quest_completed_status(events: &[NexusEvent]) -> Option<QuestStatus> {
    let mut found = None;
    for event in events {
        if let NexusEvent::QuestCompleted { status, .. } = event {
            assert!(found.is_none(), "同一终态路径不得重复发布 QuestCompleted");
            found = Some(*status);
        }
    }
    found
}

#[tokio::test]
async fn completed_quest_emits_execution_then_quest_completed() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = QuestEngine::new(bus);

    let quest = engine.create_quest(make_intent(2)).await.unwrap();
    for task_id in ["task-0", "task-1"] {
        engine
            .update_task_status(&quest.quest_id, task_id, TaskStatus::Running)
            .await
            .unwrap();
        engine
            .update_task_status(&quest.quest_id, task_id, TaskStatus::Completed)
            .await
            .unwrap();
    }

    let events = drain_events(&mut rx).await;
    let exec_idx = events
        .iter()
        .position(|e| matches!(e, NexusEvent::ExecutionCompleted { .. }))
        .expect("应收到 ExecutionCompleted");
    let quest_idx = events
        .iter()
        .position(|e| matches!(e, NexusEvent::QuestCompleted { .. }))
        .expect("应收到 QuestCompleted");
    assert!(
        exec_idx < quest_idx,
        "既有 ExecutionCompleted 必须先于 QuestCompleted 发布"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, NexusEvent::QuestCompleted { .. }))
            .count(),
        1,
        "终态 QuestCompleted 必须恰好一次"
    );
    assert_eq!(
        quest_completed_status(&events),
        Some(QuestStatus::Completed)
    );
}

#[tokio::test]
async fn failed_task_marks_quest_failed() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = QuestEngine::new(bus);

    let quest = engine.create_quest(make_intent(2)).await.unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-1", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-1", TaskStatus::Failed)
        .await
        .unwrap();

    let events = drain_events(&mut rx).await;
    assert_eq!(quest_completed_status(&events), Some(QuestStatus::Failed));
    assert!(events
        .iter()
        .any(|e| matches!(e, NexusEvent::ExecutionCompleted { .. })));
}

#[tokio::test]
async fn cancelled_task_is_terminal_and_marks_quest_cancelled() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = QuestEngine::new(bus);

    let quest = engine.create_quest(make_intent(2)).await.unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-1", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-1", TaskStatus::Cancelled)
        .await
        .unwrap();

    let events = drain_events(&mut rx).await;
    // 混合 Completed + Cancelled：任一 Cancelled 即判 Cancelled（Failed 优先规则由 proptest 覆盖）
    assert_eq!(
        quest_completed_status(&events),
        Some(QuestStatus::Cancelled)
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, NexusEvent::ExecutionCompleted { .. })));
}

#[tokio::test]
async fn idempotent_same_status_update_does_not_reemit_terminal_events() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = QuestEngine::new(bus);

    let quest = engine.create_quest(make_intent(1)).await.unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
        .await
        .unwrap();
    let first = drain_events(&mut rx).await;
    assert_eq!(quest_completed_status(&first), Some(QuestStatus::Completed));

    // 同状态幂等更新（Completed→Completed 合法）：不得再次触发终态双写。
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
        .await
        .unwrap();
    let second = drain_events(&mut rx).await;
    assert!(
        !second
            .iter()
            .any(|e| matches!(e, NexusEvent::ExecutionCompleted { .. })),
        "幂等重复更新不得重复发布 ExecutionCompleted"
    );
    assert!(
        !second
            .iter()
            .any(|e| matches!(e, NexusEvent::QuestCompleted { .. })),
        "幂等重复更新不得重复发布 QuestCompleted"
    );
}

#[tokio::test]
async fn complete_quest_for_missing_quest_does_not_fabricate_quest_completed() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = QuestEngine::new(bus);

    engine.complete_quest("ghost-quest").await.unwrap();
    let events = drain_events(&mut rx).await;
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, NexusEvent::ExecutionCompleted { .. }))
            .count(),
        1
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, NexusEvent::QuestCompleted { .. })),
        "Quest 不在注册表时不得伪造 QuestCompleted"
    );
}

#[tokio::test]
async fn save_checkpoint_writes_back_checkpoint_id_monotonically() {
    let tmp = tempdir().unwrap();
    let bus = EventBus::new();
    let engine =
        QuestEngine::with_checkpoints(bus, QuestConfig::default(), tmp.path().to_path_buf());
    let quest = engine.create_quest(make_intent(1)).await.unwrap();
    assert_eq!(quest.checkpoint_id, None, "新 Quest 尚无检查点");

    let cp1 = engine.save_checkpoint(&quest.quest_id).await.unwrap();
    assert_eq!(
        engine.get_quest(&quest.quest_id).unwrap().checkpoint_id,
        Some(cp1.checkpoint_id.clone()),
        "保存后应回写最新 checkpoint_id"
    );

    let cp2 = engine.save_checkpoint(&quest.quest_id).await.unwrap();
    assert!(
        cp2.checkpoint_id > cp1.checkpoint_id,
        "UUIDv7 检查点 ID 应单调递增: {} vs {}",
        cp2.checkpoint_id,
        cp1.checkpoint_id
    );
    assert_eq!(
        engine.get_quest(&quest.quest_id).unwrap().checkpoint_id,
        Some(cp2.checkpoint_id.clone())
    );
}

#[tokio::test]
async fn restore_backfills_checkpoint_id_from_loaded_checkpoint() {
    let tmp = tempdir().unwrap();
    let engine = QuestEngine::with_checkpoints(
        EventBus::new(),
        QuestConfig::default(),
        tmp.path().to_path_buf(),
    );
    let quest = engine.create_quest(make_intent(1)).await.unwrap();
    let checkpoint = engine.save_checkpoint(&quest.quest_id).await.unwrap();

    let restored_engine = QuestEngine::with_checkpoints(
        EventBus::new(),
        QuestConfig::default(),
        tmp.path().to_path_buf(),
    );
    let restored = restored_engine
        .restore_from_checkpoint(&quest.quest_id)
        .await
        .unwrap();
    assert_eq!(
        restored.checkpoint_id,
        Some(checkpoint.checkpoint_id.clone()),
        "恢复返回值应回填实际加载的 checkpoint_id"
    );
    assert_eq!(
        restored_engine
            .get_quest(&quest.quest_id)
            .unwrap()
            .checkpoint_id,
        Some(checkpoint.checkpoint_id)
    );
}

#[tokio::test]
async fn terminal_sync_checkpoint_sets_checkpoint_id() {
    let tmp = tempdir().unwrap();
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let config = QuestConfig {
        checkpoint_interval: 1,
        checkpoint_async: false,
        ..QuestConfig::default()
    };
    let engine = QuestEngine::with_checkpoints(bus, config, tmp.path().to_path_buf());

    let quest = engine.create_quest(make_intent(1)).await.unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
        .await
        .unwrap();

    let events = drain_events(&mut rx).await;
    let checkpoint_id = engine
        .get_quest(&quest.quest_id)
        .unwrap()
        .checkpoint_id
        .expect("终态同步检查点后应回写 checkpoint_id");
    let saved = events
        .iter()
        .find_map(|e| match e {
            NexusEvent::CheckpointSaved { checkpoint_id, .. } => Some(checkpoint_id.clone()),
            _ => None,
        })
        .expect("应收到 CheckpointSaved");
    assert_eq!(checkpoint_id, saved);
    assert_eq!(
        quest_completed_status(&events),
        Some(QuestStatus::Completed)
    );
}

#[tokio::test]
async fn failed_terminal_saves_checkpoint_and_reports_failed() {
    let tmp = tempdir().unwrap();
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let config = QuestConfig {
        checkpoint_interval: 1,
        checkpoint_async: false,
        ..QuestConfig::default()
    };
    let engine = QuestEngine::with_checkpoints(bus, config, tmp.path().to_path_buf());
    let quest = engine.create_quest(make_intent(1)).await.unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
        .await
        .unwrap();
    engine
        .update_task_status(&quest.quest_id, "task-0", TaskStatus::Failed)
        .await
        .unwrap();

    let events = drain_events(&mut rx).await;
    assert_eq!(quest_completed_status(&events), Some(QuestStatus::Failed));
    assert!(
        engine
            .get_quest(&quest.quest_id)
            .unwrap()
            .checkpoint_id
            .is_some(),
        "Failed 终态同样必须同步落盘检查点并回写 checkpoint_id"
    );
    assert!(engine
        .checkpoint_manager()
        .unwrap()
        .load_latest(&quest.quest_id)
        .await
        .unwrap()
        .is_some());
}

async fn run_terminal_case(statuses: &[u8]) -> (usize, Option<QuestStatus>) {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let engine = QuestEngine::new(bus);
    let quest = engine
        .create_quest(make_intent(statuses.len()))
        .await
        .unwrap();

    for (idx, code) in statuses.iter().enumerate() {
        let task_id = format!("task-{idx}");
        engine
            .update_task_status(&quest.quest_id, &task_id, TaskStatus::Running)
            .await
            .unwrap();
        let terminal = match code {
            0 => TaskStatus::Completed,
            1 => TaskStatus::Failed,
            _ => TaskStatus::Cancelled,
        };
        engine
            .update_task_status(&quest.quest_id, &task_id, terminal)
            .await
            .unwrap();
    }

    // 每个任务 2 条 Progress + QuestCreated + ExecutionCompleted + QuestCompleted
    // = 2N + 3 条确定性事件；其后可能跟着 CoordinationRatioReported（不纳入本断言）。
    let expected_count = statuses.len() * 2 + 3;
    let mut events = Vec::with_capacity(expected_count);
    for _ in 0..expected_count {
        events.push(recv_event(&mut rx).await);
    }
    let completed_count = events
        .iter()
        .filter(|e| matches!(e, NexusEvent::QuestCompleted { .. }))
        .count();
    (completed_count, quest_completed_status(&events))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// 随机任务终态序列：QuestStatus 派生满足 Failed > Cancelled > Completed。
    #[test]
    fn proptest_terminal_status_derivation(statuses in prop::collection::vec(0u8..=2, 1..=5)) {
        let expected = if statuses.contains(&1) {
            QuestStatus::Failed
        } else if statuses.contains(&2) {
            QuestStatus::Cancelled
        } else {
            QuestStatus::Completed
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (count, status) = runtime.block_on(run_terminal_case(&statuses));
        prop_assert_eq!(count, 1, "终态 QuestCompleted 必须恰好一次");
        prop_assert_eq!(status, Some(expected));
    }
}
