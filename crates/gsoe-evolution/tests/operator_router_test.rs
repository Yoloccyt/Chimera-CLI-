//! 进化算子路由器集成测试 — 四策略 + L5 算子执行协同 + L0 契约接线。
//!
//! 覆盖：L5 API 可达性、四策略分派、select→execute、CardQuery 注入与错误传播、
//! 历史 append-only、ThreeFactorSelector Softmax 委托与计数不变量。
//! 执行测试只验证算子语义，不代表 L10 已建立生产执行闭环。

#![allow(clippy::unwrap_used, clippy::expect_used)]
#![forbid(unsafe_code)]

use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use gsoe_evolution::operators::router::{EvolutionOperatorRouter, OperatorSelectionRecord};
use gsoe_evolution::{
    CardQuery, CardQueryError, OperatorContext, OperatorError, ThreeFactorSelector,
};
use nexus_contracts::experience_card::{
    AtomicOperator, CardMetadata, ErrorSignature, ExecutionStatus, ThreeFactorScore,
};
use nexus_contracts::{ExperienceCard, OperatorSelectionStrategy};
use proptest::prelude::*;

fn context() -> OperatorContext {
    OperatorContext {
        task_id: "t-1".to_string(),
        task_type: "code_gen".to_string(),
        parent_card: None,
        error_signature: None,
        requirements: "build a parser".to_string(),
        code: None,
        card_query: None,
    }
}

#[test]
fn top_level_api_accessible() {
    let router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::default());
    assert_eq!(
        router.selection_strategy(),
        OperatorSelectionStrategy::ThreeFactor
    );
    assert_eq!(router.total_selections(), 0);
    assert!(router.export_history().is_empty());
}

#[test]
fn all_four_strategies_dispatch() {
    let strategies = [
        OperatorSelectionStrategy::Greedy,
        OperatorSelectionStrategy::ThreeFactor,
        OperatorSelectionStrategy::Ucb,
        OperatorSelectionStrategy::Cooling,
    ];
    for strategy in strategies {
        let mut router = EvolutionOperatorRouter::new(strategy);
        let selected = router.select_operator("code_gen", &context());
        assert!(selected.is_some(), "策略 {strategy:?} 应返回适用算子");
        assert_eq!(router.total_selections(), 1);
    }
}

#[tokio::test]
async fn select_then_execute_preserves_operator_semantics() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Ucb);
    let selected = router
        .select_operator("code_gen", &context())
        .expect("选择成功");
    let operator = router.get_operator(selected).expect("算子已注册");
    let result = operator.execute(&context()).await.expect("执行成功");
    assert_eq!(result.operator, selected);
    router.record_result("code_gen", selected, result.score, result.execution_status);
    assert_eq!(router.export_history().len(), 1);
}

struct MockCardQuery {
    cards: Vec<ExperienceCard>,
}

#[async_trait]
impl CardQuery for MockCardQuery {
    async fn query_by_error_signature(
        &self,
        _error_hash: &str,
        limit: usize,
    ) -> Result<Vec<ExperienceCard>, CardQueryError> {
        Ok(self.cards.iter().take(limit).cloned().collect())
    }

    async fn query_by_three_factor(
        &self,
        _task_id: &str,
        _min_quality: f32,
        k: usize,
    ) -> Result<Vec<ExperienceCard>, CardQueryError> {
        Ok(self.cards.iter().take(k).cloned().collect())
    }
}

struct FailingCardQuery;

#[async_trait]
impl CardQuery for FailingCardQuery {
    async fn query_by_error_signature(
        &self,
        _error_hash: &str,
        _limit: usize,
    ) -> Result<Vec<ExperienceCard>, CardQueryError> {
        Err(CardQueryError::QueryFailed(
            "router history unavailable".into(),
        ))
    }

    async fn query_by_three_factor(
        &self,
        _task_id: &str,
        _min_quality: f32,
        _k: usize,
    ) -> Result<Vec<ExperienceCard>, CardQueryError> {
        Err(CardQueryError::QueryFailed(
            "router history unavailable".into(),
        ))
    }
}

fn card(id: &str, score: f32) -> ExperienceCard {
    ExperienceCard {
        card_id: id.into(),
        task_id: "t-1".into(),
        node_id: format!("node-{id}").into(),
        parent_id: None,
        created_at: Utc::now(),
        operator: AtomicOperator::Draft,
        score,
        delta_vs_parent: 0.0,
        method_family: "test".into(),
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

#[tokio::test]
async fn execute_skips_history_operators_without_router_query() {
    // router 未注入 card_query 时注入阶段置 None（覆盖语义：context 自带的会被丢弃，
    // 见 execute_injects_router_query_and_propagates_failures）：
    // 历史类算子（Crossover/Debug）不满足 `is_applicable`，即使历史聚合分更高也不会
    // 被选中——回退到可执行的 Draft，而非选中后必然 HistoryUnavailable（旧 flaky 根因）。
    let mut crossover_router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    crossover_router.record_result("t", AtomicOperator::Draft, 0.1, ExecutionStatus::Success);
    crossover_router.record_result(
        "t",
        AtomicOperator::Crossover,
        0.9,
        ExecutionStatus::Success,
    );
    let mut crossover_ctx = context();
    crossover_ctx.card_query = Some(Arc::new(MockCardQuery {
        cards: vec![card("c1", 0.8), card("c2", 0.7)],
    }));
    let result = crossover_router
        .execute("t", &crossover_ctx)
        .await
        .expect("无历史查询应回退到可执行的 Draft");
    assert_eq!(
        result.operator,
        AtomicOperator::Draft,
        "Crossover 需要 card_query 能力，无查询时不得被选中"
    );

    let mut debug_router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    debug_router.record_result("t", AtomicOperator::Draft, 0.1, ExecutionStatus::Success);
    debug_router.record_result("t", AtomicOperator::Debug, 0.9, ExecutionStatus::Success);
    let mut debug_ctx = context();
    debug_ctx.parent_card = Some(card("parent", 0.4));
    debug_ctx.error_signature = Some(ErrorSignature {
        error_type: "compile_error".into(),
        error_location: "src/x.rs".into(),
        error_summary: "E0308".into(),
        error_hash: "hash-x".into(),
    });
    let result = debug_router
        .execute("t", &debug_ctx)
        .await
        .expect("无历史查询应回退到可执行的 Draft");
    assert_eq!(
        result.operator,
        AtomicOperator::Draft,
        "Debug 需要 card_query 能力，无查询时不得被选中"
    );
}

#[tokio::test]
async fn execute_injects_router_query_and_propagates_failures() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy)
        .with_card_query(Arc::new(MockCardQuery {
            cards: vec![card("c1", 0.8), card("c2", 0.7)],
        }));
    router.record_result("t", AtomicOperator::Draft, 0.1, ExecutionStatus::Success);
    router.record_result(
        "t",
        AtomicOperator::Crossover,
        0.9,
        ExecutionStatus::Success,
    );
    let mut ctx = context();
    ctx.card_query = Some(Arc::new(FailingCardQuery));
    let result = router
        .execute("t", &ctx)
        .await
        .expect("路由器查询应覆盖上下文查询");
    assert_eq!(result.operator, AtomicOperator::Crossover);

    router.set_card_query(Arc::new(FailingCardQuery));
    let error = router
        .execute("t", &ctx)
        .await
        .err()
        .expect("查询错误必须可见");
    assert!(matches!(
        error,
        OperatorError::CardQueryFailed(CardQueryError::QueryFailed(reason))
            if reason == "router history unavailable"
    ));
}

#[test]
fn history_append_only_preserves_records() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    router.record_result("t", AtomicOperator::Draft, 0.5, ExecutionStatus::Success);
    router.record_result("t", AtomicOperator::Debug, 0.2, ExecutionStatus::Error);
    router.record_result("t", AtomicOperator::Draft, 0.9, ExecutionStatus::Success);
    let history: Vec<OperatorSelectionRecord> = router.export_history();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].result_score, 0.5);
    assert_eq!(history[1].execution_status, ExecutionStatus::Error);
    assert_eq!(history[2].result_score, 0.9);
}

#[test]
fn greedy_learns_from_history() {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    for _ in 0..3 {
        router.record_result("t", AtomicOperator::Draft, 0.9, ExecutionStatus::Success);
        router.record_result(
            "t",
            AtomicOperator::Crossover,
            0.2,
            ExecutionStatus::Success,
        );
    }
    let mut draft_count = 0;
    for _ in 0..10 {
        if router.select_operator("t", &context()) == Some(AtomicOperator::Draft) {
            draft_count += 1;
        }
    }
    assert_eq!(draft_count, 10, "Greedy 应稳定偏好高分算子");
}

#[test]
fn three_factor_softmax_delegation_returns_applicable_operator() {
    let selector = ThreeFactorSelector::new(1.414, 0.1, 1.0);
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::ThreeFactor)
        .with_three_factor_selector(selector);
    for _ in 0..30 {
        let selected = router.select_operator("t", &context());
        assert!(matches!(
            selected,
            Some(AtomicOperator::Draft) | Some(AtomicOperator::Crossover)
        ));
    }
    assert_eq!(router.total_selections(), 30);
}

proptest! {
    #[test]
    fn counting_invariants(
        n_selects in 0u32..20,
        n_records in 0usize..20,
        score in 0.0f32..1.0,
    ) {
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        for _ in 0..n_selects {
            router.select_operator("t", &context());
        }
        prop_assert_eq!(router.total_selections(), n_selects);
        for i in 0..n_records {
            router.record_result("t", AtomicOperator::Draft, score, ExecutionStatus::Success);
            prop_assert_eq!(router.export_history().len(), i + 1);
        }
    }
}
