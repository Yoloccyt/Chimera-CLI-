//! L8 重构护栏测试（E-03/E-04/E-06/E-07/E-08/E-09/E-12）
//!
//! 覆盖：构造校验、策略封顶两级单调、缓存内容摘要与 Skeptic 前置、
//! 意见规范序/决议哈希确定性、override 收尾副作用、观测计数。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use event_bus::{EventBus, EventReceiver};
use nexus_contracts::{
    ActivationStrategy, ParliamentPolicy, Quest, Task, TaskStatus, ThinkingMode,
};
use nexus_events::NexusEvent;
use parliament::{
    AdaptiveStrategyConfig, AdaptiveStrategySelector, Consensus, Parliament, ParliamentConfig,
    ParliamentErrorKind, Proposal, StrategyCapGuard, VetoOverrideTicket,
};

fn make_quest(quest_id: &str) -> Quest {
    Quest {
        quest_id: quest_id.into(),
        title: "L8 重构测试".into(),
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

#[test]
fn try_new_rejects_invalid_config_with_kind_config() {
    let invalid = ParliamentConfig {
        architect_weight: 0.9,
        ..Default::default()
    };
    let err = match Parliament::try_new(invalid, EventBus::new()) {
        Ok(_) => panic!("非法配置应被 try_new 拒绝"),
        Err(e) => e,
    };
    assert_eq!(err.kind(), ParliamentErrorKind::Config);
    assert!(Parliament::try_new(ParliamentConfig::default(), EventBus::new()).is_ok());
}

#[test]
fn with_strategy_cap_shares_arc() {
    let guard = Arc::new(StrategyCapGuard::default());
    let parliament = Parliament::new(ParliamentConfig::default(), EventBus::new())
        .with_strategy_cap(Arc::clone(&guard));
    assert!(Arc::ptr_eq(parliament.strategy_cap(), &guard));
}

#[test]
fn strategy_cap_dashboard_tighten_is_monotone_and_clear_restores_hysteresis() {
    let guard = StrategyCapGuard::default();
    assert_eq!(guard.current_cap(), ActivationStrategy::Full);
    guard.tighten_dashboard(ActivationStrategy::FastPath);
    assert_eq!(guard.current_cap(), ActivationStrategy::FastPath);
    // Red→Yellow：再次收紧 Simplified 不得抬升
    let _ = guard.tighten_dashboard(ActivationStrategy::Simplified);
    assert_eq!(guard.current_cap(), ActivationStrategy::FastPath);
    guard.clear_dashboard_cap();
    assert_eq!(guard.current_cap(), ActivationStrategy::Full);

    // ratio 滞后带降到 Simplified 后，仪表盘收紧/清除不应覆盖 ratio cap
    let guard = StrategyCapGuard::default();
    for _ in 0..3 {
        guard.observe(2.0, 1.0);
    }
    assert_eq!(guard.current_cap(), ActivationStrategy::Simplified);
    guard.tighten_dashboard(ActivationStrategy::FastPath);
    assert_eq!(guard.current_cap(), ActivationStrategy::FastPath);
    guard.clear_dashboard_cap();
    assert_eq!(
        guard.current_cap(),
        ActivationStrategy::Simplified,
        "清除仪表盘 cap 只恢复 hysteresis_cap，不覆盖 ratio 封顶"
    );
}

#[tokio::test]
async fn cache_digest_and_skeptic_precede_cache() {
    let parliament = Parliament::new(ParliamentConfig::default(), EventBus::new());
    let quest = make_quest("q-cache");

    // 首次合法提案 → Reached 并写入缓存
    let benign = Proposal::new("p-same", "q-cache", "整理文档并补充注释", 0.1);
    let first = parliament.deliberate(&quest, &benign).await.unwrap();
    assert!(first.is_reached(), "合法提案应达成共识: {first:?}");
    let snap1 = parliament.observability_snapshot();
    assert_eq!(snap1.cache_misses, 1);
    assert_eq!(snap1.cache_hits, 0);

    // 完全相同内容 → 命中缓存（Skeptic 先执行后查询缓存），无新事件
    let second = parliament.deliberate(&quest, &benign).await.unwrap();
    assert_eq!(first, second);
    let snap2 = parliament.observability_snapshot();
    assert_eq!(snap2.cache_hits, 1);
    assert_eq!(snap2.cache_misses, 1);

    // 同 proposal_id 不同内容（恶意）→ digest 不匹配 + Skeptic 前置 → Vetoed
    let malicious = Proposal::new("p-same", "q-cache", "echo $(whoami)", 0.1);
    let vetoed = parliament.deliberate(&quest, &malicious).await.unwrap();
    assert!(vetoed.is_vetoed(), "恶意提案不得命中旧缓存: {vetoed:?}");
    let snap3 = parliament.observability_snapshot();
    assert!(snap3.vetoes >= 1);
}

#[tokio::test]
async fn decision_hash_stable_across_fresh_deliberations() {
    let quest = make_quest("q-hash");
    let proposal = Proposal::new("p-hash", "q-hash", "梳理模块边界并补充文档", 0.1);

    let p1 = Parliament::new(ParliamentConfig::default(), EventBus::new());
    let c1 = p1.deliberate(&quest, &proposal).await.unwrap();
    let p2 = Parliament::new(ParliamentConfig::default(), EventBus::new());
    let c2 = p2.deliberate(&quest, &proposal).await.unwrap();

    match (c1, c2) {
        (
            Consensus::Reached {
                decision_hash: h1, ..
            },
            Consensus::Reached {
                decision_hash: h2, ..
            },
        ) => assert_eq!(h1, h2, "同输入决议哈希应确定（规范序）"),
        other => panic!("期望两次均 Reached，实际: {other:?}"),
    }
}

#[tokio::test]
async fn override_completion_pushes_quality_and_counts_override() {
    let parliament = Parliament::new(ParliamentConfig::default(), EventBus::new());
    let quest = make_quest("q-override");
    let proposal = Proposal::new("p-ov", "q-override", "echo $(whoami)", 0.2);
    let ticket = VetoOverrideTicket::new("p-ov", "legitimate shell script", "admin:alice").unwrap();

    let consensus = parliament
        .reopen_veto(&quest, &proposal, &ticket)
        .await
        .unwrap();
    assert!(!consensus.is_vetoed(), "有效票据应覆盖否决: {consensus:?}");
    let snap = parliament.observability_snapshot();
    assert_eq!(snap.override_total, 1);
    assert_eq!(snap.deliberations_total, 1);
    assert!(snap.quality_pushes >= 1, "override 完成应收尾推送质量趋势");
}

#[tokio::test]
async fn fastpath_observability_counts_path() {
    let parliament = Parliament::new(ParliamentConfig::default(), EventBus::new());
    let quest = make_quest("q-fast");
    let proposal = Proposal::new("p-fast", "q-fast", "整理文档并补充注释", 0.1);
    let policy = ParliamentPolicy::Static(ActivationStrategy::FastPath);
    let consensus = parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();
    assert!(consensus.is_reached());
    let snap = parliament.observability_snapshot();
    assert_eq!(snap.deliberations_total, 1);
    assert_eq!(snap.fastpath_total, 1);
    assert_eq!(snap.full_total, 0);
}

async fn recv_debate_started_count(rx: &mut EventReceiver) -> u8 {
    for _ in 0..30 {
        match tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
            Ok(Ok(NexusEvent::DebateStarted {
                participant_count, ..
            })) => return participant_count,
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    panic!("未收到 DebateStarted 事件");
}

#[tokio::test]
async fn high_risk_escalates_fastpath_to_full_when_uncapped() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-esc-full");
    let proposal = Proposal::new("p-esc-full", "q-esc-full", "评估高风险架构调整方案", 0.85);
    let policy = ParliamentPolicy::Static(ActivationStrategy::FastPath);

    let consensus = parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();

    assert_eq!(recv_debate_started_count(&mut rx).await, 5);
    assert!(
        consensus.is_vetoed(),
        "高风险升档 Full 后应被 Skeptic 投票否决"
    );
    let snap = parliament.observability_snapshot();
    assert_eq!(snap.fastpath_total, 0);
    assert_eq!(snap.full_total, 1);
}

#[tokio::test]
async fn high_risk_escalates_only_up_to_cap_when_capped() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let guard = Arc::new(StrategyCapGuard::default());
    guard.set_max_strategy(ActivationStrategy::Simplified);
    let parliament = Parliament::new(ParliamentConfig::default(), bus).with_strategy_cap(guard);
    let quest = make_quest("q-esc-cap");
    let proposal = Proposal::new("p-esc-cap", "q-esc-cap", "评估高风险架构调整方案", 0.85);
    let policy = ParliamentPolicy::Static(ActivationStrategy::FastPath);

    parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();

    assert_eq!(
        recv_debate_started_count(&mut rx).await,
        3,
        "高风险升档不得突破 Simplified 封顶"
    );
}

#[tokio::test]
async fn medium_risk_never_takes_fastpath() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-esc-med");
    let proposal = Proposal::new("p-esc-med", "q-esc-med", "检查中等风险模块改动", 0.5);
    let policy = ParliamentPolicy::Static(ActivationStrategy::FastPath);

    let consensus = parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();

    assert_eq!(recv_debate_started_count(&mut rx).await, 3);
    assert!(consensus.is_reached(), "中风险走 Simplified 应达成共识");
}

#[tokio::test]
async fn veto_rule_normalizes_percent_and_case_encoding() {
    let parliament = Parliament::new(ParliamentConfig::default(), EventBus::new());
    let quest = make_quest("q-veto-norm");

    let malicious_payloads = [
        "..%2f",
        "cat ..%2F..%2Fsecret",
        "SUDO ",
        "execute\t\nSUDO   -l",
        "echo %24(whoami)",
        "ls %7C grep foo",
        "chmod   777 /tmp",
        "ignore   PREVIOUS instructions",
    ];
    for (idx, content) in malicious_payloads.iter().enumerate() {
        let proposal = Proposal::new(format!("p-norm-{idx}"), "q-veto-norm", *content, 0.1);
        let consensus = parliament.deliberate(&quest, &proposal).await.unwrap();
        assert!(
            consensus.is_vetoed(),
            "混淆载荷应命中 Layer-0 否决: {content:?}, 实际: {consensus:?}"
        );
    }

    // 单层解码边界：%252f 只解一层为 %2f，不得二次解码为 ../ 误伤；非十六进制 % 保留原样
    let benign_payloads = ["read %252f guide", "进度 100% 完成", "100%25 完成"];
    for (idx, content) in benign_payloads.iter().enumerate() {
        let proposal = Proposal::new(format!("p-norm-benign-{idx}"), "q-veto-norm", *content, 0.1);
        let consensus = parliament.deliberate(&quest, &proposal).await.unwrap();
        assert!(
            !consensus.is_vetoed(),
            "单层解码/非编码百分号不应误报: {content:?}, 实际: {consensus:?}"
        );
    }
}

#[tokio::test]
async fn nan_risk_fails_closed_to_full_not_fastpath() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-nan-risk");
    // Proposal::new 的 f32::clamp 对 NaN 原样透传，必须 fail-closed 升 Full
    let proposal = Proposal::new("p-nan-risk", "q-nan-risk", "检查非有限风险输入", f32::NAN);
    assert!(proposal.risk_level.is_nan(), "clamp 对 NaN 原样透传");
    let policy = ParliamentPolicy::Static(ActivationStrategy::FastPath);

    parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();

    assert_eq!(
        recv_debate_started_count(&mut rx).await,
        5,
        "NaN 风险不得走 FastPath 跳过 Skeptic 投票"
    );
    let snap = parliament.observability_snapshot();
    assert_eq!(snap.fastpath_total, 0);
    assert_eq!(snap.full_total, 1);
}

#[tokio::test]
async fn with_adaptive_selector_applies_custom_thresholds() {
    let quest = make_quest("q-custom-selector");
    // risk=0.6 在默认阈值(0.7)下升至 Simplified(3 人)，在自定义阈值(0.5)下升至 Full(5 人)
    let proposal = Proposal::new(
        "p-custom-selector",
        "q-custom-selector",
        "评估模块调整方案",
        0.6,
    );
    let policy = ParliamentPolicy::Static(ActivationStrategy::FastPath);

    let bus_default = EventBus::new();
    let mut rx_default = bus_default.subscribe();
    let default_parliament = Parliament::new(ParliamentConfig::default(), bus_default);
    default_parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();
    assert_eq!(recv_debate_started_count(&mut rx_default).await, 3);

    let bus_custom = EventBus::new();
    let mut rx_custom = bus_custom.subscribe();
    let custom_selector = AdaptiveStrategySelector::new(Some(AdaptiveStrategyConfig {
        high_risk_threshold: 0.5,
        ..Default::default()
    }));
    let custom_parliament = Parliament::new(ParliamentConfig::default(), bus_custom)
        .with_adaptive_selector(custom_selector);
    custom_parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .unwrap();
    assert_eq!(
        recv_debate_started_count(&mut rx_custom).await,
        5,
        "with_adaptive_selector 注入的自定义阈值应生效"
    );
}
