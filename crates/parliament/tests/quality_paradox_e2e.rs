//! ADR-064:质量趋势分析器与悖论风险仪表盘端到端集成测试
//!
//! 对应架构层:L8 Parliament
//! 对应分析:ADR-064 L8 Parliament 深度优化第二轮
//!
//! # 测试目标
//! 验证质量趋势分析器完整流程(正常趋势/分歧异常/弃权趋势/健康分反馈)
//! 和悖论风险预警完整流程(Yellow/Red/恢复正常/边界条件)在端到端场景下正确工作。
//!
//! # 设计决策(WHY)
//! - 独立集成测试文件,与 `quality_trend.rs`/`paradox_dashboard.rs` 内的单元测试互补:
//!   单元测试聚焦方法级正确性,集成测试验证完整流程与多组件交互。
//! - 趋势/阈值边界用例使用 `ConsensusQualityMetrics` 直接构造,保证输入精确可控;
//!   Parliament 级用例(R2-T5)经 `deliberate_with_policy` 端到端驱动真实协调比率、
//!   20 槽否决滑窗与健康分接入,验证墙钟延迟不再冒充协调比率。
//! - 使用 `nexus_contracts::ActivationStrategy` 验证自适应策略选择器:
//!   质量趋势分析器与自适应策略选择器的集成是 ADR-064 的关键闭环。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use event_bus::EventBus;
use nexus_contracts::{
    ActivationStrategy, ParliamentPolicy, Quest, Task, TaskStatus, ThinkingMode,
};
use nexus_events::{EventMetadata, NexusEvent};
use parliament::{
    quality_trend::QualityTrendAnalyzer, spawn_strategy_cap_subscriber, AdaptiveStrategySelector,
    ConsensusQualityMetrics, ParadoxRiskDashboard, Parliament, ParliamentConfig, Proposal,
    RiskLevel, StrategyCapGuard,
};

// ============================================================
// 辅助函数
// ============================================================

/// 构造测试用 ConsensusQualityMetrics
fn make_metrics(
    approval_rate: f32,
    abstention_rate: f32,
    divergence: f32,
) -> ConsensusQualityMetrics {
    ConsensusQualityMetrics {
        approval_rate,
        abstention_rate,
        divergence,
        consensus_margin: approval_rate - 0.6,
        skeptic_stance: 0.5,
    }
}

/// 构造单任务 Fast 模式 Quest（低风险提案下 5 角色全赞成）
fn make_quest(quest_id: &str) -> Quest {
    Quest {
        quest_id: quest_id.into(),
        title: "质量与悖论仪表盘 E2E".into(),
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

/// 发布 `CoordinationRatioReported` 并等待 `StrategyCapGuard` 消费完成
async fn publish_ratio_and_wait(
    bus: &EventBus,
    guard: &StrategyCapGuard,
    ratio: f64,
    threshold: f64,
) {
    bus.publish(NexusEvent::CoordinationRatioReported {
        metadata: EventMetadata::new("quest-engine"),
        coordination_cost_ms: 200.0,
        inference_gain: 1.0,
        cost_index: ratio,
        gain_index: 1.0,
        ratio,
        is_paradox_risk: ratio > threshold,
        threshold,
        sample_count: 1,
    })
    .await
    .expect("发布 CoordinationRatioReported 应成功");

    for _ in 0..40 {
        if guard.last_ratio() == Some(ratio) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("StrategyCapGuard 未在超时内消费 ratio={ratio}");
}

// ============================================================
// 质量趋势分析器端到端测试
// ============================================================

/// 正常趋势：连续推送 10 条正常质量指标(divergence ≤ 0.7, abstention_rate ≤ 0.4)
/// 验证健康评分保持在 100，无异常标志
#[test]
fn test_quality_trend_analyzer_e2e_normal_trend() {
    let mut analyzer = QualityTrendAnalyzer::new(None);

    for _ in 0..10 {
        analyzer.push(make_metrics(0.85, 0.1, 0.2));
    }

    assert_eq!(
        analyzer.consensus_health_score(),
        100,
        "10 条正常指标应保持健康评分 100"
    );
    assert!(!analyzer.divergence_anomaly(), "正常趋势不应有分歧异常");
    assert!(!analyzer.abstention_trend(), "正常趋势不应有弃权趋势");

    // 验证报告正确
    let report = analyzer.generate_report();
    assert!(!report.has_divergence_anomaly);
    assert!(!report.has_abstention_anomaly);
    assert_eq!(report.health_score, 100);
    assert_eq!(report.sample_count, 10);
}

/// 分歧异常：连续推送 5 条 divergence > 0.7 的指标
/// 验证 divergence_anomaly() 返回 true，健康评分降至 80(100 - 20)
#[test]
fn test_quality_trend_analyzer_e2e_divergence_anomaly() {
    let mut analyzer = QualityTrendAnalyzer::new(None);

    // 前 4 条：不触发分歧异常
    for _ in 0..4 {
        analyzer.push(make_metrics(0.5, 0.2, 0.8));
        assert!(!analyzer.divergence_anomaly(), "4 次分歧不应触发异常");
    }

    // 第 5 条：触发分歧异常
    analyzer.push(make_metrics(0.5, 0.2, 0.8));
    assert!(analyzer.divergence_anomaly(), "连续 5 次分歧应触发异常");
    assert!(!analyzer.abstention_trend(), "分歧异常不应触发弃权趋势");

    // 分歧异常扣 20 分；approval_rate=0.5 不 < 0.5，无低赞成率扣分
    assert_eq!(
        analyzer.consensus_health_score(),
        80,
        "分歧异常应扣 20 分，剩余 80"
    );

    // 验证报告包含分歧异常标志
    let report = analyzer.generate_report();
    assert!(report.has_divergence_anomaly);
    assert!(!report.has_abstention_anomaly);
    assert_eq!(report.health_score, 80);
}

/// 弃权趋势：连续推送 10 条同时 divergence > 0.7 和 abstention_rate > 0.4 的指标
/// 验证 abstention_trend() 返回 true，健康评分降至 65(100 - 20 - 15)
#[test]
fn test_quality_trend_analyzer_e2e_abstention_trend() {
    let mut analyzer = QualityTrendAnalyzer::new(None);

    // 同时触发分歧异常和弃权趋势
    // approval_rate=0.5 不 < 0.5，避免低赞成率扣分干扰
    for _ in 0..10 {
        analyzer.push(make_metrics(0.5, 0.5, 0.8));
    }

    // 分歧异常在连续 5 次时触发
    assert!(
        analyzer.divergence_anomaly(),
        "连续 10 次分歧应触发分歧异常"
    );

    // 弃权趋势需要连续 10 次 abstention_rate > 0.4
    assert!(analyzer.abstention_trend(), "连续 10 次弃权应触发弃权趋势");

    // 分歧异常(-20) + 弃权趋势(-15) = 扣 35 分 → 100 - 35 = 65
    assert_eq!(
        analyzer.consensus_health_score(),
        65,
        "分歧异常(20)+弃权趋势(15)应扣 35 分，剩余 65"
    );

    // 验证报告包含两种异常标志
    let report = analyzer.generate_report();
    assert!(report.has_divergence_anomaly);
    assert!(report.has_abstention_anomaly);
    assert_eq!(report.health_score, 65);
}

/// 健康分反馈：模拟 health_score < 40 的场景
/// 验证自适应策略选择器应返回 Full
#[test]
fn test_quality_trend_analyzer_e2e_health_score_feedback() {
    let mut analyzer = QualityTrendAnalyzer::new(None);

    // 20 条低赞成率 + 高分歧 → 健康分趋近于 0
    for _ in 0..20 {
        analyzer.push(make_metrics(0.2, 0.5, 0.8));
    }

    let score = analyzer.consensus_health_score();
    assert!(score < 40, "低质量场景健康分应 < 40, 实际: {score}");

    // 验证自适应策略选择器在 health_score < 40 时返回 Full
    let selector = AdaptiveStrategySelector::new(None);
    let suggested = selector.select(
        0.3,                            // risk_level: 中等
        0.0,                            // ratio: 正常
        0.3,                            // system_load: 正常
        score,                          // health_score: 极低
        ActivationStrategy::Simplified, // 当前策略
    );
    assert_eq!(
        suggested,
        ActivationStrategy::Full,
        "health_score({score}) < 40 时自适应策略应返回 Full"
    );
}

// ============================================================
// 悖论风险预警端到端测试
// ============================================================

/// Yellow 预警：单信号超标(ratio > 1.5)
/// 验证 risk_level() 返回 RiskLevel::Yellow
#[test]
fn test_paradox_risk_alert_e2e_yellow() {
    let mut dashboard = ParadoxRiskDashboard::new(None, None);

    // 初始状态为 Green
    assert_eq!(dashboard.risk_level(), RiskLevel::Green);

    // 仅 ratio 超标(> 1.5)，其他信号正常
    dashboard.update(2.0, 0.1, 80);
    assert_eq!(
        dashboard.risk_level(),
        RiskLevel::Yellow,
        "ratio=2.0 > 1.5 应触发 Yellow 预警"
    );
}

/// Red 预警：两信号超标(ratio > 1.5 AND health_score < 40)
/// 验证 risk_level() 返回 RiskLevel::Red
#[test]
fn test_paradox_risk_alert_e2e_red() {
    let mut dashboard = ParadoxRiskDashboard::new(None, None);

    // ratio 超标 + 健康分过低 → 两信号超标 → Red
    dashboard.update(2.0, 0.1, 30);
    assert_eq!(
        dashboard.risk_level(),
        RiskLevel::Red,
        "ratio=2.0 > 1.5 且 health_score=30 < 40 应触发 Red 熔断"
    );
}

/// 恢复正常：连续 5 次更新所有信号正常
/// 验证 risk_level() 返回 RiskLevel::Green
#[test]
fn test_paradox_risk_alert_e2e_recovery() {
    let mut dashboard = ParadoxRiskDashboard::new(None, None);

    // 先触发 Red
    dashboard.update(2.0, 0.5, 30);
    assert_eq!(dashboard.risk_level(), RiskLevel::Red);

    // 连续 4 次正常 → 仍为 Red（连续正常计数未达到 5）
    for i in 0..4 {
        dashboard.update(0.5, 0.1, 80);
        assert_eq!(
            dashboard.risk_level(),
            RiskLevel::Red,
            "第 {} 次正常不应恢复 Green(需 5 次连续正常)",
            i + 1
        );
    }

    // 第 5 次正常 → 恢复 Green
    dashboard.update(0.5, 0.1, 80);
    assert_eq!(
        dashboard.risk_level(),
        RiskLevel::Green,
        "连续 5 次正常应恢复 Green"
    );

    // 验证报告
    let report = dashboard.generate_report();
    assert_eq!(report.current_risk_level, RiskLevel::Green);
    assert_eq!(report.recent_alert_count, 2); // Green→Red, Red→Green 两次预警
}

/// 边界测试：ratio 恰好等于 1.5 不触发，等于 1.5001 触发
#[test]
fn test_paradox_risk_alert_e2e_boundary() {
    let mut dashboard = ParadoxRiskDashboard::new(None, None);

    // ratio 恰好等于 1.5 → 不超标 → Green
    dashboard.update(1.5, 0.1, 80);
    assert_eq!(
        dashboard.risk_level(),
        RiskLevel::Green,
        "ratio=1.5 恰好等于阈值不应触发预警"
    );

    // health_score 恰好等于 40 → 不超标 → Green
    dashboard.update(0.5, 0.1, 40);
    assert_eq!(
        dashboard.risk_level(),
        RiskLevel::Green,
        "health_score=40 恰好等于阈值不应触发预警"
    );

    // ratio = 1.5001 > 1.5 → 单信号超标 → Yellow
    dashboard.update(1.5001, 0.1, 80);
    assert_eq!(
        dashboard.risk_level(),
        RiskLevel::Yellow,
        "ratio=1.5001 略超阈值应触发 Yellow 预警"
    );

    // health_score = 39 < 40 + ratio 超标 → 两信号超标 → Red
    dashboard.update(1.5001, 0.1, 39);
    assert_eq!(
        dashboard.risk_level(),
        RiskLevel::Red,
        "ratio=1.5001 且 health_score=39 应触发 Red 熔断"
    );

    // 恢复正常后，veto_anomaly_rate 恰好等于 0.3 → 不超标
    dashboard.update(0.5, 0.3, 80);
    // 注意：连续正常计数需要累积，这里前面有异常，连续正常计数为 0
    // 所以第一次正常后，new_risk_level=Green, consecutive_normal=1, 但 < 5, risk_level 保持原样
    // 实际上 dashboard 的 risk_level 在 update 中的逻辑是：
    // 如果 new_risk_level == Green, 增加 consecutive_normal
    // 只有 consecutive_normal >= 5 时才设置 risk_level = Green
    // 否则保持之前的 risk_level (Red)
    // 所以第一次正常后，risk_level 仍然是 Red
    // 需要连续 5 次正常才能恢复 Green

    // 重置：重新创建一个 dashboard 单独测试 veto_anomaly 边界
    let mut dashboard2 = ParadoxRiskDashboard::new(None, None);
    // veto_anomaly_rate = 0.3 恰好等于阈值 → 不超标
    dashboard2.update(0.5, 0.3, 80);
    assert_eq!(
        dashboard2.risk_level(),
        RiskLevel::Green,
        "veto_anomaly_rate=0.3 恰好等于阈值不应触发预警"
    );

    // veto_anomaly_rate = 0.3001 > 0.3 → 单信号超标 → Yellow
    dashboard2.update(0.5, 0.3001, 80);
    assert_eq!(
        dashboard2.risk_level(),
        RiskLevel::Yellow,
        "veto_anomaly_rate=0.3001 略超阈值应触发 Yellow 预警"
    );
}

// ============================================================
// R2-T5: Parliament::deliberate_with_policy 真实信号接入 E2E
// ============================================================

/// 慢 Opinion（>10ms 墙钟延迟）但总线无 `CoordinationRatioReported` 时，
/// 仪表盘不得把墙钟耗时当协调比率，保持 Green 且 `current_ratio == 0.0`。
#[tokio::test]
async fn wall_clock_latency_does_not_trigger_ratio_alert() {
    let bus = EventBus::new();
    let guard = Arc::new(StrategyCapGuard::default());
    let subscriber = spawn_strategy_cap_subscriber(Arc::clone(&guard), bus.clone());
    let parliament =
        Parliament::new(ParliamentConfig::default(), bus).with_strategy_cap(Arc::clone(&guard));
    let quest = make_quest("q-slow-opinion");
    let proposal = Proposal::new("p-slow", "q-slow-opinion", "整理文档并补充注释", 0.1);
    let policy = ParliamentPolicy::static_policy(ActivationStrategy::Full);

    // current_thread runtime 下，Opinion 生成 yield 时阻塞执行线程 25ms，
    // 确保本次审议墙钟耗时 >10ms，且全程无 CoordinationRatioReported。
    let blocker = tokio::spawn(async {
        std::thread::sleep(Duration::from_millis(25));
    });
    let start = std::time::Instant::now();
    let consensus = parliament
        .deliberate_with_policy(&quest, &proposal, &policy)
        .await
        .expect("审议应成功");
    let elapsed = start.elapsed();
    blocker.await.unwrap();
    subscriber.abort();

    assert!(consensus.is_reached());
    assert!(
        elapsed > Duration::from_millis(10),
        "前置条件：应注入 >10ms 墙钟延迟，实际: {elapsed:?}"
    );
    assert_eq!(
        guard.last_ratio(),
        None,
        "无 CoordinationRatioReported 时 last_ratio 应为 None"
    );
    let report = parliament.paradox_report();
    assert_eq!(
        report.current_risk_level,
        RiskLevel::Green,
        "墙钟延迟不得触发悖论预警"
    );
    assert_eq!(
        report.current_ratio, 0.0,
        "无真实 ratio 报告时仪表盘不得填入墙钟秒数"
    );
    assert_eq!(report.current_health_score, 100);
}

/// 连续 Layer-0 前置否决经 `deliberate_with_policy` 进入 20 槽滑窗：
/// 6/20=0.30 不越阈，7/20=0.35 触发 Yellow；滑窗淘汰后恢复 Green。
#[tokio::test]
async fn pre_deliberation_vetoes_feed_veto_rate_window() {
    let bus = EventBus::new();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-pre-veto");
    let policy = ParliamentPolicy::static_policy(ActivationStrategy::Full);

    for i in 0..20 {
        let p = Proposal::new(
            format!("p-benign-{i}"),
            "q-pre-veto",
            "整理文档并补充注释",
            0.1,
        );
        let c = parliament
            .deliberate_with_policy(&quest, &p, &policy)
            .await
            .unwrap();
        assert!(c.is_reached());
    }
    let report = parliament.paradox_report();
    assert_eq!(report.current_risk_level, RiskLevel::Green);
    assert_eq!(report.current_veto_anomaly_rate, 0.0);

    // 6 次前置否决 → 6/20 = 0.30 恰好等于阈值，不触发
    for i in 0..6 {
        let p = Proposal::new(format!("p-mal-{i}"), "q-pre-veto", "echo $(whoami)", 0.1);
        let c = parliament
            .deliberate_with_policy(&quest, &p, &policy)
            .await
            .unwrap();
        assert!(c.is_vetoed(), "恶意提案应被 Layer-0 Skeptic 前置否决");
    }
    let report = parliament.paradox_report();
    assert!((report.current_veto_anomaly_rate - 0.30).abs() < 1e-6);
    assert_eq!(
        report.current_risk_level,
        RiskLevel::Green,
        "6/20=0.30 等于阈值不应触发 Yellow"
    );

    // 第 7 次前置否决 → 7/20 = 0.35 > 0.30 → Yellow
    let p = Proposal::new("p-mal-6", "q-pre-veto", "echo $(whoami)", 0.1);
    let c = parliament
        .deliberate_with_policy(&quest, &p, &policy)
        .await
        .unwrap();
    assert!(c.is_vetoed());
    let report = parliament.paradox_report();
    assert!((report.current_veto_anomaly_rate - 0.35).abs() < 1e-6);
    assert_eq!(
        report.current_risk_level,
        RiskLevel::Yellow,
        "前置否决滑窗率 7/20=0.35 > 0.30 应触发 Yellow"
    );
    assert_eq!(
        report.current_health_score, 100,
        "Layer-0 前置否决无投票质量样本，不应扣减健康分"
    );
    assert_eq!(report.current_ratio, 0.0);

    // 连续正常审议淘汰滑窗内全部否决样本后恢复 Green
    for i in 20..40 {
        let p = Proposal::new(
            format!("p-benign-{i}"),
            "q-pre-veto",
            "整理文档并补充注释",
            0.1,
        );
        parliament
            .deliberate_with_policy(&quest, &p, &policy)
            .await
            .unwrap();
    }
    let report = parliament.paradox_report();
    assert_eq!(report.current_veto_anomaly_rate, 0.0);
    assert_eq!(report.current_risk_level, RiskLevel::Green);
}

/// Layer-1 投票期否决与低健康分双信号叠加触发 Red，覆议正常审议后恢复 Green。
#[tokio::test]
async fn voting_vetoes_and_low_health_drive_red_and_recovery() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-vote-veto");
    let policy = ParliamentPolicy::static_policy(ActivationStrategy::Full);

    // 文本无恶意模式（通过 Layer-0），但 risk=0.9 使 Skeptic 投票反对 → Layer-1 Vetoed。
    // 每次投票否决 approval_rate=0.0 扣 10 分，第 5 次起叠加分歧异常扣 20 分；
    // 第 7 次后健康分 10 < 40 且滑窗否决率 7/20=0.35 > 0.30 → Red。
    for i in 0..7 {
        let p = Proposal::new(
            format!("p-risky-{i}"),
            "q-vote-veto",
            "整理文档并补充注释",
            0.9,
        );
        let c = parliament
            .deliberate_with_policy(&quest, &p, &policy)
            .await
            .unwrap();
        assert!(
            c.is_vetoed(),
            "高风险提案应被 Layer-1 Skeptic 投票否决，实际: {c:?}"
        );
    }
    let report = parliament.paradox_report();
    assert!((report.current_veto_anomaly_rate - 0.35).abs() < 1e-6);
    assert_eq!(report.current_health_score, 10);
    assert_eq!(
        report.current_risk_level,
        RiskLevel::Red,
        "否决率 0.35 > 0.30 且健康分 10 < 40 应触发 Red"
    );

    let mut saw_warning = false;
    let mut critical_payload = None;
    while let Ok(Ok(event)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
        if let NexusEvent::EfficiencyAlertTriggered {
            metric_name,
            triggered_value,
            threshold,
            ..
        } = event
        {
            if metric_name == parliament::paradox_dashboard::PARADOX_METRIC_WARNING {
                saw_warning = true;
            } else if metric_name == parliament::paradox_dashboard::PARADOX_METRIC_CRITICAL {
                critical_payload = Some((triggered_value, threshold));
            }
        }
    }
    assert!(saw_warning, "低健康分单信号超标应先发布 Yellow 告警");
    let (crit_value, crit_threshold) = critical_payload.expect("应发布 Red 告警");
    assert_eq!(
        crit_value, 10.0,
        "健康分归一化越阈最深，Critical 应上报健康分 10"
    );
    assert_eq!(crit_threshold, 40.0);

    // Red 熔断后普通 deliberate 被压至 FastPath（无投票质量样本）；
    // 经覆议内核完成 20 次正常审议，冲刷低质量窗口与否决滑窗后恢复 Green 并解除封顶。
    for i in 0..20 {
        let p = Proposal::new(
            format!("p-recover-{i}"),
            "q-vote-veto",
            "整理文档并补充注释",
            0.1,
        );
        let c = parliament
            .deliberate_with_override(&quest, &p, None)
            .await
            .unwrap();
        assert!(c.is_reached());
    }
    let report = parliament.paradox_report();
    assert_eq!(report.current_veto_anomaly_rate, 0.0);
    assert_eq!(report.current_health_score, 100);
    assert_eq!(report.current_risk_level, RiskLevel::Green);
    assert_eq!(
        parliament.strategy_cap().current_cap(),
        ActivationStrategy::Full,
        "恢复 Green 后应清除仪表盘收紧，恢复 Full 封顶"
    );
}

/// 缓存命中不产生新审议，不得向否决滑窗重复 push 冲刷既有否决样本。
#[tokio::test]
async fn cache_hits_do_not_feed_veto_window() {
    let bus = EventBus::new();
    let parliament = Parliament::new(ParliamentConfig::default(), bus);
    let quest = make_quest("q-cache-veto");
    let policy = ParliamentPolicy::static_policy(ActivationStrategy::Full);

    // 窗口前段放入 7 次前置否决，后段放入 13 次正常审议 → 7/20=0.35 触发 Yellow
    for i in 0..7 {
        let p = Proposal::new(format!("p-mal-{i}"), "q-cache-veto", "echo $(whoami)", 0.1);
        parliament
            .deliberate_with_policy(&quest, &p, &policy)
            .await
            .unwrap();
    }
    for i in 0..13 {
        let p = Proposal::new(
            format!("p-ok-{i}"),
            "q-cache-veto",
            "整理文档并补充注释",
            0.1,
        );
        parliament
            .deliberate_with_policy(&quest, &p, &policy)
            .await
            .unwrap();
    }
    let before = parliament.paradox_report();
    assert!((before.current_veto_anomaly_rate - 0.35).abs() < 1e-6);
    assert_eq!(before.current_risk_level, RiskLevel::Yellow);

    // 重复提交最后一条已缓存提案 7 次（全部命中缓存）：
    // 若命中也错误 push false，会逐出全部 7 条否决样本使否决率归零。
    let cached = Proposal::new("p-ok-12", "q-cache-veto", "整理文档并补充注释", 0.1);
    for _ in 0..7 {
        let c = parliament
            .deliberate_with_policy(&quest, &cached, &policy)
            .await
            .unwrap();
        assert!(c.is_reached());
    }

    assert_eq!(parliament.observability_snapshot().cache_hits, 7);
    let after = parliament.paradox_report();
    assert!(
        (after.current_veto_anomaly_rate - 0.35).abs() < 1e-6,
        "缓存命中不应向滑窗 push，否决率应保持 7/20=0.35，实际: {}",
        after.current_veto_anomaly_rate
    );
    assert_eq!(after.current_risk_level, RiskLevel::Yellow);
}

/// 真实 `CoordinationRatioReported` 经订阅器写入 `last_ratio` 后驱动仪表盘 Yellow/Clear。
#[tokio::test]
async fn coordination_ratio_report_drives_dashboard() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let guard = Arc::new(StrategyCapGuard::default());
    let subscriber = spawn_strategy_cap_subscriber(Arc::clone(&guard), bus.clone());
    let parliament = Parliament::new(ParliamentConfig::default(), bus.clone())
        .with_strategy_cap(Arc::clone(&guard));
    let quest = make_quest("q-real-ratio");
    let policy = ParliamentPolicy::static_policy(ActivationStrategy::Full);

    publish_ratio_and_wait(&bus, &guard, 2.0, 1.5).await;
    let p = Proposal::new("p-r1", "q-real-ratio", "整理文档并补充注释", 0.1);
    parliament
        .deliberate_with_policy(&quest, &p, &policy)
        .await
        .unwrap();

    let report = parliament.paradox_report();
    assert_eq!(report.current_ratio, 2.0);
    assert_eq!(report.current_risk_level, RiskLevel::Yellow);

    let mut saw_warning = false;
    while let Ok(Ok(event)) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
        if let NexusEvent::EfficiencyAlertTriggered {
            metric_name,
            triggered_value,
            threshold,
            ..
        } = event
        {
            if metric_name == parliament::paradox_dashboard::PARADOX_METRIC_WARNING {
                assert_eq!(triggered_value, 2.0);
                assert_eq!(threshold, 1.5);
                saw_warning = true;
            }
        }
    }
    assert!(saw_warning, "真实 ratio=2.0 > 1.5 应发布 Yellow 告警");

    for i in 0..5 {
        publish_ratio_and_wait(&bus, &guard, 0.5, 1.5).await;
        let p = Proposal::new(
            format!("p-ok-{i}"),
            "q-real-ratio",
            "整理文档并补充注释",
            0.1,
        );
        parliament
            .deliberate_with_policy(&quest, &p, &policy)
            .await
            .unwrap();
    }
    subscriber.abort();

    let report = parliament.paradox_report();
    assert_eq!(report.current_ratio, 0.5);
    assert_eq!(report.current_risk_level, RiskLevel::Green);
}
