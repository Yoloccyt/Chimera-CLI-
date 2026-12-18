//! 组件不变量契约：搜索树单根/重复/自环、任务地图单地图/陈旧引用。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::Utc;
use nexus_contracts::experience_card::{
    AtomicOperator, CardMetadata, ExecutionStatus, ThreeFactorScore,
};
use nexus_contracts::{ExperienceCard, Quest, Task, TaskStatus, ThinkingMode};
use quest_engine::{LongTaskMap, QuestError, SearchTreeManager, StepResult, TreeError};
use uuid::Uuid;

fn card(node_id: &str, parent_id: Option<&str>, score: f32) -> ExperienceCard {
    ExperienceCard {
        card_id: Box::from(format!("card_{node_id}")),
        task_id: Box::from("q"),
        node_id: Box::from(node_id),
        parent_id: parent_id.map(Box::from),
        created_at: Utc::now(),
        operator: AtomicOperator::Improve,
        score,
        delta_vs_parent: 0.1,
        method_family: Box::from("test"),
        error_signature: None,
        three_factor: ThreeFactorScore {
            quality: score,
            progress: 0.1,
            novelty: 0.5,
        },
        execution_status: ExecutionStatus::Success,
        token_evidence_ids: Vec::new(),
        segment_id: None,
        metadata: CardMetadata::default(),
    }
}

fn quest() -> Quest {
    Quest {
        quest_id: "q-map".into(),
        title: "map".into(),
        tasks: vec![Task {
            task_id: "t-1".into(),
            description: "d".into(),
            status: TaskStatus::Pending,
            dependencies: vec![],
        }],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

fn step(state: &str) -> StepResult {
    StepResult {
        state: state.into(),
        detail: format!("detail-{state}"),
        next_action: "next".into(),
        action: "act".into(),
        success: true,
    }
}

#[test]
fn search_tree_rejects_duplicate_and_self_parent_and_resets_root() {
    let mut tree = SearchTreeManager::new(10);
    let root = tree.create_root("t1");
    let n1 = tree
        .expand_node(&root, card("n1", Some(&root), 0.5))
        .unwrap();

    let err = tree
        .expand_node(&root, card("n1", Some(&root), 0.6))
        .unwrap_err();
    assert_eq!(err, TreeError::DuplicateNode("n1".into()));
    assert_eq!(tree.get_stats().total_nodes, 2, "失败不得修改树");

    let err = tree
        .expand_node(&n1, card("n1", Some(&n1), 0.7))
        .unwrap_err();
    assert_eq!(err, TreeError::SelfParent("n1".into()));

    let new_root = tree.create_root("t2");
    assert_ne!(new_root, root);
    assert_eq!(tree.get_stats().total_nodes, 1, "新根必须替换旧树");
    assert!(tree.get_node("n1").is_none());
    assert!(tree
        .expand_node(&root, card("n2", Some(&root), 0.5))
        .is_err());
}

#[test]
fn long_task_map_single_map_and_stale_ref_rejected() {
    let mut map = LongTaskMap::default();
    let first = map.create_map(&quest());
    map.try_record_step(&first, &step("s1")).unwrap();
    let second = map.create_map(&quest());
    assert_eq!(map.node_count(), 1, "create_map 必须替换旧地图");
    assert_eq!(map.edge_count(), 0);

    let err = map.try_record_step(&first, &step("stale")).unwrap_err();
    assert!(matches!(err, QuestError::TaskMapInvariant(_)));
    assert_eq!(map.node_count(), 1, "陈旧引用不得写入");

    // 旧签名只告警、不 panic、不改状态
    map.record_step(&first, &step("stale-compat"));
    assert_eq!(map.node_count(), 1);

    map.try_record_step(&second, &step("s2")).unwrap();
    assert_eq!(map.node_count(), 2);

    let mut context = "ctx".to_string();
    map.inject_map_to_context(&first, &mut context);
    assert_eq!(context, "ctx", "陈旧引用不得注入上下文");
    map.inject_map_to_context(&second, &mut context);
    assert!(context.contains("[1] s2 → next"));
}

#[test]
fn long_task_map_snapshot_preserves_current_map_id() {
    let mut map = LongTaskMap::default();
    let map_ref = map.create_map(&quest());
    map.try_record_step(&map_ref, &step("s1")).unwrap();
    let bytes = map.to_bytes().unwrap();
    let mut restored = LongTaskMap::from_bytes(&bytes).unwrap();
    let stale = quest_engine::TaskMapRef {
        map_id: Uuid::now_v7().to_string(),
        root_id: "root".into(),
    };
    assert!(matches!(
        restored.try_record_step(&stale, &step("bad")),
        Err(QuestError::TaskMapInvariant(_))
    ));
    restored.try_record_step(&map_ref, &step("s2")).unwrap();
    assert_eq!(restored.node_count(), 3);
}
