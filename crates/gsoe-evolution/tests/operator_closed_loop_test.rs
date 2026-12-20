//! L5 算子反馈与选择语义迁移对拍。
//!
//! 覆盖卡片双流反馈、策略热切换、轨迹导出、历史窗口、父本选择，
//! 以及增量聚合与全历史扫描的等价性。测试闭环不等于生产执行闭环。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use chrono::Utc;
use event_bus::{EventBus, ExperienceCardBus};
use gsoe_evolution::operators::card_feedback::spawn_card_feedback_loop;
use gsoe_evolution::operators::parent_context::ParentContextProvider;
use gsoe_evolution::operators::router::{
    EvolutionOperatorRouter, OperatorSelectionRecord, HISTORY_CAP,
};
use gsoe_evolution::operators::variant_subscriber::spawn_variant_event_subscriber;
use gsoe_evolution::{EvolutionFeedbackState, OperatorContext, ThreeFactorSelector};
use nexus_contracts::experience_card::{
    AtomicOperator, CardMetadata, ErrorSignature, ExecutionStatus, ThreeFactorScore,
};
use nexus_contracts::{ExperienceCard, OperatorSelectionStrategy};
use nexus_events::{EventMetadata, NexusEvent};
use proptest::prelude::*;

fn card(
    id: &str,
    family: &str,
    op: AtomicOperator,
    score: f32,
    status: ExecutionStatus,
) -> ExperienceCard {
    ExperienceCard {
        card_id: id.into(),
        task_id: "task-w4".into(),
        node_id: format!("node-{id}").into(),
        parent_id: None,
        created_at: Utc::now(),
        operator: op,
        score,
        delta_vs_parent: 0.1,
        method_family: family.into(),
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

fn default_context() -> OperatorContext {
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

#[tokio::test]
async fn card_feedback_loop_updates_router_stats() {
    let card_bus = ExperienceCardBus::new();
    let router = Arc::new(Mutex::new(EvolutionOperatorRouter::new(
        OperatorSelectionStrategy::Greedy,
    )));
    let handle = spawn_card_feedback_loop(&card_bus, router.clone());
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    card_bus.publish(card(
        "c-1",
        "code-gen",
        AtomicOperator::Draft,
        0.7,
        ExecutionStatus::Success,
    ));
    card_bus.publish(card(
        "c-2",
        "code-gen",
        AtomicOperator::Draft,
        0.6,
        ExecutionStatus::Success,
    ));
    card_bus.publish(card(
        "c-3",
        "code-gen",
        AtomicOperator::Improve,
        0.9,
        ExecutionStatus::Error,
    ));
    card_bus.publish(card(
        "c-4",
        "code-gen",
        AtomicOperator::Draft,
        0.9,
        ExecutionStatus::Success,
    ));

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    {
        let mut router = router.lock().expect("锁正常");
        let history = router.export_history();
        assert_eq!(history.len(), 4, "四张卡片全部驱动 record_result");
        let draft_stats = router
            .aggregates()
            .get(&("code-gen".to_string(), AtomicOperator::Draft))
            .expect("Draft 聚合存在");
        assert_eq!(draft_stats.visits, 3);
        assert_eq!(draft_stats.success_count, 3);
        let selected = router
            .select_operator("code-gen", &default_context())
            .expect("选择成功");
        assert_eq!(selected, AtomicOperator::Draft);
    }
    handle.abort();
}

#[tokio::test]
async fn strategy_hot_switch_preserves_stats() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    router.record_result("t", AtomicOperator::Draft, 0.9, ExecutionStatus::Success);
    router.record_result("t", AtomicOperator::Improve, 0.3, ExecutionStatus::Success);

    assert_eq!(
        router.selection_strategy(),
        OperatorSelectionStrategy::Greedy
    );
    router.apply_strategy(OperatorSelectionStrategy::Ucb);
    assert_eq!(router.selection_strategy(), OperatorSelectionStrategy::Ucb);
    assert_eq!(router.aggregates().len(), 2);
    let selected = router.select_operator("t", &default_context());
    assert_eq!(selected, Some(AtomicOperator::Draft));
}

#[tokio::test]
async fn export_trajectory_invariants() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    router.record_result("t", AtomicOperator::Draft, 0.8, ExecutionStatus::Success);
    router.record_result("t", AtomicOperator::Improve, 0.4, ExecutionStatus::Error);
    router.record_result("t", AtomicOperator::Debug, 0.6, ExecutionStatus::Timeout);

    let history: Vec<OperatorSelectionRecord> = router.export_history();
    assert_eq!(history.len(), 3, "原始形态");
    let trajectory = router.export_trajectory("episode-w4");
    assert_eq!(trajectory.len(), 3);
    assert_eq!(trajectory.states.len(), trajectory.actions.len());
    assert_eq!(trajectory.states.len(), trajectory.rewards.len());
    assert_eq!(trajectory.states.len(), trajectory.timestamps.len());
    assert_eq!(trajectory.actions[0].layer.as_ref(), "l6_operator_router");
    assert_eq!(trajectory.actions[0].action_code, 0);
    assert_eq!(trajectory.rewards[1], 0.4);
    assert_eq!(trajectory.states[1].layer_features[2], 1.0);
    assert_eq!(trajectory.states[2].layer_features[2], 5.0);
}

#[tokio::test]
async fn history_rolling_window_cap() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    for i in 0..(HISTORY_CAP + 10) {
        let op = if i % 2 == 0 {
            AtomicOperator::Draft
        } else {
            AtomicOperator::Improve
        };
        router.record_result("t", op, 0.5, ExecutionStatus::Success);
    }
    assert_eq!(router.export_history().len(), HISTORY_CAP, "窗口容量守恒");
    let draft_stats = router
        .aggregates()
        .get(&("t".to_string(), AtomicOperator::Draft))
        .expect("Draft 聚合");
    assert_eq!(
        draft_stats.visits as usize,
        HISTORY_CAP / 2 + 5,
        "聚合表全量统计"
    );
}

#[tokio::test]
async fn parent_context_selects_from_card_bus() {
    let card_bus = ExperienceCardBus::new();
    card_bus.publish(card(
        "p-1",
        "f",
        AtomicOperator::Draft,
        0.7,
        ExecutionStatus::Success,
    ));
    card_bus.publish(card(
        "p-2",
        "f",
        AtomicOperator::Improve,
        0.6,
        ExecutionStatus::Success,
    ));
    card_bus.publish(card(
        "p-3",
        "f",
        AtomicOperator::Debug,
        0.6,
        ExecutionStatus::Success,
    ));

    let mut provider = ParentContextProvider::new(ThreeFactorSelector::new(1.414, 0.1, 1.0));
    let selection = provider
        .select_parent(&card_bus, "task-w4")
        .expect("候选充足应选出父本");
    assert_eq!(selection.candidate_count, 3);
    assert!(
        selection.parent_card_id.starts_with("p-"),
        "选中的是真实卡片(伪卡片不会进总线)"
    );
    assert!(provider.select_parent(&card_bus, "no-such-task").is_none());
    let mut strict = ParentContextProvider::new(ThreeFactorSelector::new(1.414, 0.1, 1.0))
        .with_min_candidates(4);
    assert!(
        strict.select_parent(&card_bus, "task-w4").is_none(),
        "3 < 4 降级"
    );
    assert_eq!(strict.min_candidates(), 4);
}

#[tokio::test]
async fn parent_error_signature_routes_debug_operator() {
    let card_bus = ExperienceCardBus::new();
    let mut with_error = card(
        "e-1",
        "f",
        AtomicOperator::Debug,
        0.6,
        ExecutionStatus::Error,
    );
    with_error.error_signature = Some(ErrorSignature {
        error_type: "compile_error".into(),
        error_location: "src/main.rs:42".into(),
        error_summary: "borrow of moved value".into(),
        error_hash: "0123456789abcdef".into(),
    });
    card_bus.publish(with_error);

    let mut provider = ParentContextProvider::new(ThreeFactorSelector::new(1.414, 0.1, 1.0));
    let selection = provider
        .select_parent(&card_bus, "task-w4")
        .expect("单候选可选");
    let signature = selection.error_signature.expect("错误签名透传");
    assert_eq!(signature.error_type.as_ref(), "compile_error");
    assert_eq!(signature.error_hash.len(), 16, "SHA-256 前 16 位");
}

fn legacy_greedy(
    history: &[OperatorSelectionRecord],
    task: &str,
    ops: &[AtomicOperator],
) -> AtomicOperator {
    let mut best = ops[0];
    let mut best_score = -1.0f32;
    for op in ops {
        let scores: Vec<f32> = history
            .iter()
            .filter(|r| {
                r.task_type == task
                    && r.selected_operator == *op
                    && r.execution_status == ExecutionStatus::Success
            })
            .map(|r| r.result_score)
            .collect();
        let score = if scores.is_empty() {
            0.0
        } else {
            scores.iter().sum::<f32>() / scores.len() as f32
        };
        if score > best_score {
            best_score = score;
            best = *op;
        }
    }
    best
}

fn legacy_three_factor(
    history: &[OperatorSelectionRecord],
    task: &str,
    ops: &[AtomicOperator],
) -> AtomicOperator {
    let mut best = ops[0];
    let mut best_utility = -1.0f32;
    for op in ops {
        let records: Vec<&OperatorSelectionRecord> = history
            .iter()
            .filter(|r| r.task_type == task && r.selected_operator == *op)
            .collect();
        if records.is_empty() {
            return *op;
        }
        let quality = records.iter().map(|r| r.result_score).sum::<f32>() / records.len() as f32;
        let progress = records
            .iter()
            .map(|r| r.result_score)
            .fold(0.0f32, f32::max)
            - quality;
        let novelty = 1.0 / (records.len() as f32 + 1.0);
        let utility = quality + progress + novelty;
        if utility > best_utility {
            best_utility = utility;
            best = *op;
        }
    }
    best
}

proptest! {
    #[test]
    fn aggregate_equivalent_to_full_scan(
        records in proptest::collection::vec(
            (0usize..2, 0usize..4, proptest::num::f32::ANY),
            0..64
        ),
    ) {
        let task_keys = ["task-a", "task-b"];
        let ops = [
            AtomicOperator::Draft, AtomicOperator::Improve,
            AtomicOperator::Debug, AtomicOperator::Crossover,
        ];
        // 无 card_query 时 Crossover 不再适用（is_applicable 能力守卫）→ 适用集只剩
        // Draft；给上下文注入 query 才能让对拍的适用集回到 [Draft, Crossover]。
        let applicable = [AtomicOperator::Draft, AtomicOperator::Crossover];
        let mut ctx = default_context();
        ctx.card_query = Some(Arc::new(NoopCardQuery));

        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        for (task_idx, op_idx, raw_score) in &records {
            let score = raw_score.clamp(0.0, 1.0);
            let status = if score >= 0.5 { ExecutionStatus::Success } else { ExecutionStatus::Error };
            router.record_result(task_keys[*task_idx], ops[*op_idx], score, status);
        }
        let history = router.export_history();

        for task in &task_keys {
            router.apply_strategy(OperatorSelectionStrategy::Greedy);
            let got = router.select_operator(task, &ctx);
            prop_assert_eq!(got, Some(legacy_greedy(&history, task, &applicable)));

            router.apply_strategy(OperatorSelectionStrategy::ThreeFactor);
            let got = router.select_operator(task, &ctx);
            prop_assert_eq!(got, Some(legacy_three_factor(&history, task, &applicable)));
        }
    }
}

/// 空查询替身：只用于满足 is_applicable 的 `card_query` 能力判定（对拍不执行查询）。
struct NoopCardQuery;

#[async_trait::async_trait]
impl gsoe_evolution::CardQuery for NoopCardQuery {
    async fn query_by_error_signature(
        &self,
        _error_hash: &str,
        _limit: usize,
    ) -> Result<Vec<ExperienceCard>, gsoe_evolution::CardQueryError> {
        Ok(Vec::new())
    }

    async fn query_by_three_factor(
        &self,
        _task_id: &str,
        _min_quality: f32,
        _k: usize,
    ) -> Result<Vec<ExperienceCard>, gsoe_evolution::CardQueryError> {
        Ok(Vec::new())
    }
}

// === Task 7 测试:反馈状态收敛与订阅器接线(D-08/D-09) ===

/// 事件反馈影响后续 parent 选择(共享状态接线证据):
/// 订阅器把 ParentSelected 写入共享反馈状态;共享存储选择器读取同一状态,
/// 已访问父本 UCB 退火、未访问父本保持 MAX 优先 —— 选择结果确定性改变。
#[tokio::test]
async fn parent_event_feedback_influences_subsequent_parent_selection() {
    let bus = EventBus::new();
    let state = Arc::new(Mutex::new(EvolutionFeedbackState::new()));
    let handle = spawn_variant_event_subscriber(&bus, Arc::clone(&state));

    // 生产同款事件流:node-hot 被外部路径重复选为父本(quest_loop 终局场景)
    for _ in 0..4 {
        bus.publish(NexusEvent::ParentSelected {
            metadata: EventMetadata::new("chimera-cli"),
            task_id: "task-w4".to_string(),
            parent_node_id: "node-hot".to_string(),
            quality: 0.9,
            progress: 1.0,
            novelty: 0.0,
        })
        .await
        .expect("发布成功");
    }
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(
        state.lock().unwrap().visit_count("node-hot"),
        4,
        "订阅器写入共享状态"
    );

    // 对照组:未接线共享状态的选择器(两个候选都未访问)→ 选候选池首个
    let card_bus = ExperienceCardBus::new();
    card_bus.publish(card(
        "hot",
        "f",
        AtomicOperator::Draft,
        0.9,
        ExecutionStatus::Success,
    ));
    card_bus.publish(card(
        "new",
        "f",
        AtomicOperator::Draft,
        0.3,
        ExecutionStatus::Success,
    ));
    // 未接线 ⇒ 选择器读不到共享状态 ⇒ node-hot 与 node-new 同为未访问 ⇒ 首轮在
    // 未访问组内**均匀采样**(ADR-359 D-16),不再恒取候选池首个。
    let mut baseline_hits = Vec::new();
    for _ in 0..20 {
        let mut unwired = ParentContextProvider::new(ThreeFactorSelector::new(1.414, 0.0, 1.0));
        let baseline = unwired
            .select_parent(&card_bus, "task-w4")
            .expect("候选充足应选出父本");
        baseline_hits.push(baseline.parent_card_id);
    }
    assert!(
        baseline_hits.iter().all(|id| id == "hot" || id == "new"),
        "未接线基线只能命中候选池成员,实际 {baseline_hits:?}"
    );
    assert!(
        baseline_hits.iter().any(|id| id == "hot"),
        "未接线基线必须能命中 node-hot(它对 node-hot 的 4 次访问一无所知);实际 {baseline_hits:?}"
    );

    // 接线组:共享存储选择器读到 node-hot 已访问 → UCB MAX 让位未访问的 node-new
    let mut wired = ParentContextProvider::new(
        ThreeFactorSelector::new(1.414, 0.0, 1.0).with_shared_state(Arc::clone(&state)),
    );
    let influenced = wired
        .select_parent(&card_bus, "task-w4")
        .expect("候选充足应选出父本");
    assert_eq!(
        influenced.parent_card_id, "new",
        "父本事件反馈必须影响后续选择:已访问父本退火,未访问父本优先"
    );
    handle.abort();
}

/// 事件反馈影响 operator 选择面(共享 LRU 闭环):
/// router 经共享存储选择器持有 op-* 探索账目;父本事件洪流灌满共享 1024
/// LRU 后,op-* 键被淘汰 —— 算子选择回到全部未访问态(MAX 竞争),
/// 这是 parent visit 影响 operator 探索/利用平衡的具体机制。
#[tokio::test]
async fn parent_event_flood_rejuvenates_operator_exploration() {
    let bus = EventBus::new();
    let state = Arc::new(Mutex::new(EvolutionFeedbackState::new()));
    let handle = spawn_variant_event_subscriber(&bus, Arc::clone(&state));

    // router 挂共享存储选择器;首次选择给 op-Draft 注册访问(共享状态内)
    let selector = ThreeFactorSelector::new(1.414, 0.0, 1.0).with_shared_state(Arc::clone(&state));
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::ThreeFactor)
        .with_three_factor_selector(selector);
    let first = router
        .select_operator("t", &default_context())
        .expect("首次选择成功");
    // 空账目 ⇒ 适用算子全未访问 ⇒ 首轮在未访问组内均匀采样(ADR-359 D-16),
    // 命中哪一个由 RNG 决定 ⇒ 断言集合而非具体算子。
    assert!(
        matches!(first, AtomicOperator::Draft | AtomicOperator::Crossover),
        "首次选择必须命中适用算子,实际 {first:?}"
    );
    assert_eq!(
        state.lock().unwrap().visit_count(&format!("op-{first:?}")),
        1,
        "router 选择经共享选择器注册访问"
    );

    // 父本事件洪流:1024 个不同 node_id 灌满共享 LRU → 淘汰最旧的 op-Draft
    for i in 0..gsoe_evolution::VISIT_MAP_CAP {
        bus.publish(NexusEvent::ParentSelected {
            metadata: EventMetadata::new("chimera-cli"),
            task_id: "task-flood".to_string(),
            parent_node_id: format!("node-flood-{i}"),
            quality: 0.5,
            progress: 0.0,
            novelty: 1.0,
        })
        .await
        .expect("发布成功");
    }
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    {
        let state = state.lock().unwrap();
        assert_eq!(
            state.visit_map_len(),
            gsoe_evolution::VISIT_MAP_CAP,
            "共享 visit map 容量守恒(D-09)"
        );
        assert_eq!(
            state.visit_count("op-Draft"),
            0,
            "算子探索账目被父本洪流淘汰 → operator 选择回到未访问态"
        );
        assert_eq!(
            state.total_visits(),
            (gsoe_evolution::VISIT_MAP_CAP + 1) as u32,
            "total_visits 单调含算子侧写入"
        );
    }

    // 再选择:全部算子在共享状态中未访问 → 全部 MAX ⇒ 回到未访问组(组内均匀采样),
    // 与首次选择同路径 —— 证明父本事件真正重塑了算子探索账目。
    let second = router
        .select_operator("t", &default_context())
        .expect("二次选择成功");
    assert!(
        matches!(second, AtomicOperator::Draft | AtomicOperator::Crossover),
        "二次选择必须命中适用算子,实际 {second:?}"
    );
    handle.abort();
}

/// 锁纪律(§4.4-1):prepare_execute 返回即释放路由器锁,
/// PreparedExecution 不得在锁内 await —— try_lock 是确定性证据。
#[tokio::test]
async fn prepare_execute_releases_router_lock_before_operator_await() {
    let router = Arc::new(Mutex::new(EvolutionOperatorRouter::new(
        OperatorSelectionStrategy::Greedy,
    )));
    let prepared = router
        .lock()
        .unwrap()
        .prepare_execute("code_gen", &default_context())
        .expect("准备成功");
    assert!(
        router.try_lock().is_ok(),
        "prepare_execute 返回后锁必须已释放(不得持锁跨 await)"
    );
    assert_eq!(prepared.operator_type(), AtomicOperator::Draft);
    let result = prepared.execute().await.expect("锁外执行成功");
    assert_eq!(result.operator, AtomicOperator::Draft);
    assert!(router.try_lock().is_ok(), "锁外执行不重新持锁");
}

/// 锁纪律压力(faae-router lock_holding 同款模式):
/// 并发两段式 execute(锁内 prepare + 锁外 await)与卡片反馈写入,
/// 若任一路径持锁跨 await,10s 内必死锁超时。
#[tokio::test]
async fn shared_router_concurrent_prepare_and_feedback_no_deadlock() {
    const DEADLOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
    let card_bus = ExperienceCardBus::new();
    let router = Arc::new(Mutex::new(EvolutionOperatorRouter::new(
        OperatorSelectionStrategy::ThreeFactor,
    )));
    let handle = spawn_card_feedback_loop(&card_bus, Arc::clone(&router));
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let result = tokio::time::timeout(DEADLOCK_TIMEOUT, async {
        let mut handles = Vec::new();
        for _ in 0..30 {
            let router = Arc::clone(&router);
            handles.push(tokio::spawn(async move {
                for _ in 0..10 {
                    let prepared = router
                        .lock()
                        .unwrap()
                        .prepare_execute("code_gen", &default_context())
                        .expect("准备成功");
                    let _ = prepared.execute().await;
                }
            }));
        }
        for i in 0..60 {
            card_bus.publish(card(
                &format!("stress-{i}"),
                "code_gen",
                AtomicOperator::Draft,
                0.7,
                ExecutionStatus::Success,
            ));
        }
        for h in handles {
            let _ = h.await;
        }
    })
    .await;
    handle.abort();
    assert!(
        result.is_ok(),
        "两段式锁纪律回归:并发 prepare/execute 与反馈写入死锁(10 秒超时)"
    );
}

/// 容量上限(D-09 端到端):经生产订阅路径写入超容事件流,
/// 三类容器全部有界 —— 生产订阅状态不再无界增长(D-08)。
#[tokio::test]
async fn subscriber_writes_are_bounded_by_feedback_caps() {
    let bus = EventBus::new();
    let state = Arc::new(Mutex::new(EvolutionFeedbackState::new()));
    let handle = spawn_variant_event_subscriber(&bus, Arc::clone(&state));

    // 事件洪流超过 broadcast 容量:分批发布并留白,避免接收端持续 Lagged
    // 导致事件在总线侧被丢弃(lagged 语义本身由 feedback 单测覆盖)。
    for (i, event) in (0..(gsoe_evolution::VISIT_MAP_CAP + 50))
        .map(|i| NexusEvent::ParentSelected {
            metadata: EventMetadata::new("chimera-cli"),
            task_id: format!("task-{i}"),
            parent_node_id: format!("node-{i}"),
            quality: 0.5,
            progress: 0.0,
            novelty: 1.0,
        })
        .chain(
            (0..(gsoe_evolution::APPROVED_CAP + 50)).map(|i| NexusEvent::VariantApproved {
                metadata: EventMetadata::new("parliament"),
                variant_id: format!("spec-{i}@1.0"),
                score: 0.8,
            }),
        )
        .enumerate()
    {
        bus.publish(event).await.expect("发布成功");
        if i % 128 == 127 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let state = state.lock().unwrap();
    assert_eq!(
        state.visit_map_len(),
        gsoe_evolution::VISIT_MAP_CAP,
        "visit map 有界 1024"
    );
    assert_eq!(
        state.approved_len(),
        gsoe_evolution::APPROVED_CAP,
        "approved 注册表有界 1024"
    );
    assert!(
        state.parent_history_len() <= gsoe_evolution::PARENT_HISTORY_CAP,
        "父本历史窗口有界 4096"
    );
    assert_eq!(
        state.total_visits(),
        (gsoe_evolution::VISIT_MAP_CAP + 50) as u32,
        "total_visits 单调全量"
    );
    assert!(
        state.metrics().evicted_entries >= 100,
        "超容写入触发淘汰计数(实际 {})",
        state.metrics().evicted_entries
    );
    handle.abort();
}
