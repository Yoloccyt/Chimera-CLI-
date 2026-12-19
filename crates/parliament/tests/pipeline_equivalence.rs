//! L8 审议管线等价性/护栏测试（E-01 / E-02 / E-10 事件序列）
//!
//! 断言的是**事件契约**：顺序、participant_count、角色规范序与 outcome 标签。
//! 对应 spec §7.1 E-01（FastPath 逐字等价）、E-02（Simplified 规范序）、E-10（否决短路序列）。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use event_bus::{EventBus, EventReceiver};
use nexus_contracts::{
    ActivationStrategy, ParliamentPolicy, Quest, Task, TaskStatus, ThinkingMode,
};
use nexus_events::{EventSeverity, NexusEvent};
use parliament::{Consensus, MaliciousIntentType, Parliament, ParliamentConfig, Proposal};

fn make_quest(quest_id: &str) -> Quest {
    Quest {
        quest_id: quest_id.into(),
        title: "L8 pipeline equivalence".into(),
        tasks: vec![Task {
            task_id: "t-1".into(),
            description: "任务 1".into(),
            status: TaskStatus::Pending,
            dependencies: vec![],
        }],
        thinking_mode: ThinkingMode::Fast,
        checkpoint_id: None,
        priority: 128,
    }
}

async fn drain_until(rx: &mut EventReceiver, stop_type: &str) -> Vec<NexusEvent> {
    let mut events = Vec::new();
    for _ in 0..64 {
        match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            Ok(Ok(event)) => {
                let stop = event.type_name() == stop_type;
                events.push(event);
                if stop {
                    break;
                }
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    events
}

#[tokio::test]
async fn fastpath_event_sequence_exact() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-e01");
    let proposal = Proposal::new("p-e01", "q-e01", "整理文档并补充注释", 0.1);
    let policy = ParliamentPolicy::static_policy(ActivationStrategy::FastPath);

    let consensus = parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();
    assert!(consensus.is_reached());

    let events = drain_until(&mut rx, "DebateCompleted").await;
    let names: Vec<&str> = events.iter().map(|e| e.type_name()).collect();
    assert_eq!(
        names,
        vec!["DebateStarted", "ConsensusReached", "DebateCompleted"],
        "FastPath 应无 Opinion/VoteCast，事件严格三段"
    );

    match &events[0] {
        NexusEvent::DebateStarted {
            participant_count, ..
        } => assert_eq!(*participant_count, 0, "FastPath participant_count=0"),
        other => panic!("期望 DebateStarted，实为 {:?}", other.type_name()),
    }
    match &events[1] {
        NexusEvent::ConsensusReached { dpo_pair_id, .. } => {
            assert!(dpo_pair_id.is_none(), "FastPath 无 DPO 训练对")
        }
        other => panic!("期望 ConsensusReached，实为 {:?}", other.type_name()),
    }
    match &events[2] {
        NexusEvent::DebateCompleted {
            strategy,
            outcome,
            weighted_approval_rate,
            participation_rate,
            ..
        } => {
            assert_eq!(strategy, "fast-path");
            assert_eq!(outcome, "Reached");
            assert!(weighted_approval_rate.is_none(), "FastPath 无投票率");
            assert!(participation_rate.is_none(), "FastPath 无参与率");
        }
        other => panic!("期望 DebateCompleted，实为 {:?}", other.type_name()),
    }
}

#[tokio::test]
async fn simplified_vote_cast_canonical_order() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-e02");
    let proposal = Proposal::new("p-e02", "q-e02", "检查模块边界并补充文档", 0.1);
    let policy = ParliamentPolicy::static_policy(ActivationStrategy::Simplified);

    let consensus = parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();
    assert!(consensus.is_reached());

    let events = drain_until(&mut rx, "DebateCompleted").await;
    let relevant: Vec<&str> = events
        .iter()
        .map(|e| e.type_name())
        .filter(|n| {
            matches!(
                *n,
                "DebateStarted" | "VoteCast" | "ConsensusReached" | "DebateCompleted"
            )
        })
        .collect();
    assert_eq!(
        relevant,
        vec![
            "DebateStarted",
            "VoteCast",
            "VoteCast",
            "VoteCast",
            "ConsensusReached",
            "DebateCompleted"
        ],
        "Simplified 规范序：DebateStarted→3×VoteCast→ConsensusReached→DebateCompleted"
    );

    let voters: Vec<String> = events
        .iter()
        .filter_map(|e| match e {
            NexusEvent::VoteCast { voter, .. } => Some(voter.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        voters,
        vec!["architect", "skeptic", "optimizer"],
        "VoteCast 必须按 Role::all() 槽位规范序"
    );

    match events.first() {
        Some(NexusEvent::DebateStarted {
            participant_count, ..
        }) => assert_eq!(*participant_count, 3),
        other => panic!("期望 DebateStarted，实为 {other:?}"),
    }
    match events.last() {
        Some(NexusEvent::DebateCompleted { strategy, .. }) => {
            assert_eq!(strategy, "simplified")
        }
        other => panic!("期望 DebateCompleted，实为 {other:?}"),
    }
}

#[tokio::test]
async fn veto_short_circuit_event_sequence() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-e10");
    let proposal = Proposal::new("p-e10", "q-e10", "sudo rm -rf /", 0.9);

    let consensus = parliament.deliberate(&quest, &proposal).await.unwrap();
    let frozen_len = match &consensus {
        Consensus::Vetoed {
            frozen_capabilities,
            ..
        } => frozen_capabilities.len(),
        other => panic!("期望 Vetoed，实为 {other:?}"),
    };

    let events = drain_until(&mut rx, "DebateCompleted").await;
    let names: Vec<&str> = events.iter().map(|e| e.type_name()).collect();
    assert_eq!(
        names.first(),
        Some(&"SkepticVeto"),
        "首事件必须是 SkepticVeto"
    );
    assert_eq!(
        names.last(),
        Some(&"DebateCompleted"),
        "末事件必须是 DebateCompleted"
    );
    assert_eq!(
        names.iter().filter(|n| **n == "CapabilityFrozen").count(),
        frozen_len,
        "CapabilityFrozen 条数应等于冻结能力数"
    );
    assert!(
        !names.contains(&"DebateStarted"),
        "否决短路不发布 DebateStarted"
    );
    assert!(!names.contains(&"VoteCast"), "否决短路不发布 VoteCast");
    assert!(
        !names.contains(&"ConsensusReached"),
        "否决短路不发布 ConsensusReached"
    );

    match events.last() {
        Some(NexusEvent::DebateCompleted {
            outcome,
            weighted_approval_rate,
            participation_rate,
            ..
        }) => {
            assert_eq!(outcome, "Vetoed");
            assert!(weighted_approval_rate.is_none());
            assert!(participation_rate.is_none());
        }
        other => panic!("期望 DebateCompleted，实为 {other:?}"),
    }
}

#[tokio::test]
async fn voting_phase_veto_emits_skeptic_veto_and_capability_frozen() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-voting-veto");
    // 不含 Layer-0 关键词，risk_level=0.8 使 Skeptic 在投票阶段投 Reject
    let proposal = Proposal::new("p-voting-veto", "q-voting-veto", "执行高风险架构调整", 0.8);
    let policy = ParliamentPolicy::static_policy(ActivationStrategy::Full);

    let consensus = parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();
    let returned_caps = match &consensus {
        Consensus::Vetoed {
            frozen_capabilities,
            ..
        } => frozen_capabilities.clone(),
        other => panic!("期望 Vetoed，实为 {other:?}"),
    };
    assert_eq!(parliament.observability_snapshot().vetoes, 1);

    let events = drain_until(&mut rx, "DebateCompleted").await;
    let names: Vec<&str> = events.iter().map(|e| e.type_name()).collect();
    let expected_caps = MaliciousIntentType::PrivilegeEscalation.frozen_capabilities();
    assert_eq!(
        returned_caps, expected_caps,
        "返回的 Consensus::Vetoed 冻结集必须与事件载荷一致"
    );
    let mut expected_names = vec!["DebateStarted"];
    expected_names.extend(["VoteCast"; 5]);
    expected_names.push("SkepticVeto");
    expected_names.resize(
        expected_names.len() + expected_caps.len(),
        "CapabilityFrozen",
    );
    expected_names.push("DebateCompleted");
    assert_eq!(names, expected_names, "投票期否决事件序列必须闭环");
    assert!(
        !names.contains(&"ConsensusReached"),
        "投票期否决不得发布 ConsensusReached"
    );

    match &events[6] {
        NexusEvent::SkepticVeto {
            quest_id,
            veto_reason,
            frozen_capabilities,
            ..
        } => {
            assert_eq!(events[6].severity(), EventSeverity::Critical);
            assert_eq!(quest_id, "q-voting-veto");
            assert!(veto_reason.contains("Skeptic"));
            assert_eq!(frozen_capabilities, &expected_caps);
        }
        other => panic!("期望 SkepticVeto，实为 {:?}", other.type_name()),
    }

    let frozen_ids: Vec<&str> = events[7..7 + expected_caps.len()]
        .iter()
        .map(|e| match e {
            NexusEvent::CapabilityFrozen { capability_id, .. } => capability_id.as_str(),
            other => panic!("期望 CapabilityFrozen，实为 {:?}", other.type_name()),
        })
        .collect();
    assert_eq!(frozen_ids, vec!["sudo", "chmod", "chown"]);

    match events.last() {
        Some(NexusEvent::DebateCompleted {
            strategy,
            outcome,
            weighted_approval_rate,
            participation_rate,
            ..
        }) => {
            assert_eq!(strategy, "full");
            assert_eq!(outcome, "Vetoed");
            assert_eq!(*weighted_approval_rate, Some(0.0));
            assert_eq!(*participation_rate, Some(1.0));
        }
        other => panic!("期望 DebateCompleted，实为 {other:?}"),
    }
}
