//! 进化算子路由器 — Greedy/ThreeFactor/UCB/Cooling 四策略。
//!
//! 对应架构层：L5 Knowledge（gsoe-evolution 内嵌模块）。
//! 对应设计源：统一架构设计 §11.2；对应 ADR：ADR-049 内嵌哲学。
//!
//! # 核心职责
//!
//! - 按任务上下文选择 Draft/Improve/Debug/Crossover 原子算子。
//! - 用有界历史与增量聚合表驱动 Greedy、ThreeFactor、UCB、Cooling 策略。
//! - 通过组合根注入的记忆合成与卡片查询端口执行按需上下文合成和历史查询。
//!
//! # 状态边界
//!
//! 本模块提供选择、执行与反馈记录能力，但 L10 在没有真实执行消费者前不得
//! 宣称生产执行闭环。生产装配面保持 GATED，测试与基准可继续验证路由语义。

use std::collections::{HashMap, VecDeque};

use chrono::{DateTime, Utc};
use nexus_contracts::experience_card::{
    AtomicOperator, CardMetadata, ExecutionStatus, ThreeFactorScore,
};
use nexus_contracts::rl_hooks::{RLActionVector, RLStateVector, RLTrajectory};
use nexus_contracts::{ExperienceCard, OperatorSelectionStrategy};

use crate::four_operators::{
    AtomicOperatorTrait, CardQuery, CrossoverOperator, DebugOperator, DraftOperator,
    ImproveOperator, OperatorContext, OperatorError, OperatorResult,
};
use crate::three_factor_selector::ThreeFactorSelector;

/// 选择历史滚动窗口容量；聚合表保留全量统计，窗口仅限制导出粒度。
pub const HISTORY_CAP: usize = 4096;

/// 按需记忆合成端口，由 L10 组合根注入 L2 实现。
pub trait MemorySynthesizer: Send + Sync {
    /// 为任务与算子合成上下文提示；`None` 表示无可合成上下文。
    fn synthesize_context(&self, task_id: &str, operator: AtomicOperator) -> Option<String>;
}

/// per-(task_type, operator) 增量聚合统计。
#[derive(Clone, Debug, Default)]
pub struct OperatorAggregate {
    /// 总访问次数。
    pub visits: u32,
    /// 全记录评分总和。
    pub score_sum: f32,
    /// 全记录最高分。
    pub score_max: f32,
    /// Success 状态记录数。
    pub success_count: u32,
    /// Success 状态评分总和。
    pub success_score_sum: f32,
}

/// 算子选择历史记录。
#[derive(Clone, Debug)]
pub struct OperatorSelectionRecord {
    /// 任务类型。
    pub task_type: String,
    /// 被选中的算子。
    pub selected_operator: AtomicOperator,
    /// 执行结果评分。
    pub result_score: f32,
    /// 执行状态。
    pub execution_status: ExecutionStatus,
    /// 记录时间戳。
    pub timestamp: DateTime<Utc>,
}

/// 锁内选择产物 — 持有克隆出的算子实例与已注入查询的上下文（Task 7 锁纪律）。
///
/// WHY 独立类型：`SharedOperatorRouter` 调用方在互斥锁保护下完成
/// 选择/克隆/统计更新后必须先释放锁，再经 [`Self::execute`] 在锁外 await
/// 算子执行（§4.4-1 禁止持锁跨 await，faae-router 先例）。`EvolutionOperatorRouter::
/// execute(&mut self)` 的既有便利路径内部即本类型的两段式组合，成功路径语义不变。
pub struct PreparedExecution {
    operator: std::sync::Arc<dyn AtomicOperatorTrait>,
    context: OperatorContext,
}

impl PreparedExecution {
    /// 锁外执行算子（不持有路由器互斥锁）。
    pub async fn execute(&self) -> Result<OperatorResult, OperatorError> {
        self.operator.execute(&self.context).await
    }

    /// 已选算子类型（观测与测试断言用）。
    pub fn operator_type(&self) -> AtomicOperator {
        self.operator.operator_type()
    }
}

/// 进化算子路由器。
pub struct EvolutionOperatorRouter {
    operators: HashMap<AtomicOperator, std::sync::Arc<dyn AtomicOperatorTrait>>,
    selection_strategy: OperatorSelectionStrategy,
    history: VecDeque<OperatorSelectionRecord>,
    aggregates: HashMap<(String, AtomicOperator), OperatorAggregate>,
    ucb_constant: f32,
    cooling_rate: f32,
    total_selections: u32,
    three_factor_selector: Option<ThreeFactorSelector>,
    synthesizer: Option<std::sync::Arc<dyn MemorySynthesizer>>,
    card_query: Option<std::sync::Arc<dyn CardQuery>>,
    last_synthesis: Option<String>,
}

const OPERATOR_ORDER: [AtomicOperator; 4] = [
    AtomicOperator::Draft,
    AtomicOperator::Improve,
    AtomicOperator::Debug,
    AtomicOperator::Crossover,
];

impl EvolutionOperatorRouter {
    /// 创建路由器并注册四个原子算子。
    pub fn new(strategy: OperatorSelectionStrategy) -> Self {
        let mut operators: HashMap<AtomicOperator, std::sync::Arc<dyn AtomicOperatorTrait>> =
            HashMap::new();
        operators.insert(AtomicOperator::Draft, std::sync::Arc::new(DraftOperator));
        operators.insert(
            AtomicOperator::Improve,
            std::sync::Arc::new(ImproveOperator),
        );
        operators.insert(AtomicOperator::Debug, std::sync::Arc::new(DebugOperator));
        operators.insert(
            AtomicOperator::Crossover,
            std::sync::Arc::new(CrossoverOperator),
        );
        Self {
            operators,
            selection_strategy: strategy,
            history: VecDeque::new(),
            aggregates: HashMap::new(),
            ucb_constant: 1.414,
            cooling_rate: 0.01,
            total_selections: 0,
            three_factor_selector: None,
            synthesizer: None,
            card_query: None,
            last_synthesis: None,
        }
    }

    /// 热切换选择策略，保留全部统计。
    pub fn apply_strategy(&mut self, strategy: OperatorSelectionStrategy) {
        self.selection_strategy = strategy;
    }

    /// 注入 ThreeFactor Softmax 委托选择器。
    pub fn with_three_factor_selector(mut self, selector: ThreeFactorSelector) -> Self {
        self.three_factor_selector = Some(selector);
        self
    }

    /// 注入按需记忆合成器。
    pub fn with_synthesizer(mut self, synthesizer: std::sync::Arc<dyn MemorySynthesizer>) -> Self {
        self.synthesizer = Some(synthesizer);
        self
    }

    /// 注入历史卡片查询端口。
    pub fn with_card_query(mut self, query: std::sync::Arc<dyn CardQuery>) -> Self {
        self.card_query = Some(query);
        self
    }

    /// 替换历史卡片查询端口。
    pub fn set_card_query(&mut self, query: std::sync::Arc<dyn CardQuery>) {
        self.card_query = Some(query);
    }

    /// 替换按需记忆合成器（组合根启动期注入，与 `set_card_query` 对称）。
    pub fn set_synthesizer(&mut self, synthesizer: std::sync::Arc<dyn MemorySynthesizer>) {
        self.synthesizer = Some(synthesizer);
    }

    /// 当前历史卡片查询端口。
    pub fn card_query(&self) -> Option<&std::sync::Arc<dyn CardQuery>> {
        self.card_query.as_ref()
    }

    /// 选择并执行算子，同时注入路由器配置的卡片查询。
    ///
    /// 等价于 `prepare_execute` + [`PreparedExecution::execute`] 的内联组合；
    /// 无共享句柄的调用方（测试/基准）继续持有 `&mut self` 便利面。
    /// 生产共享路径（`SharedOperatorRouter`）必须用两段式，保证锁外 await。
    pub async fn execute(
        &mut self,
        task_type: &str,
        context: &OperatorContext,
    ) -> Result<OperatorResult, OperatorError> {
        self.prepare_execute(task_type, context)?.execute().await
    }

    /// 锁内阶段：选择算子、克隆算子实例、注入卡片查询并更新统计。
    ///
    /// 返回的 [`PreparedExecution`] 持有 `Arc<dyn AtomicOperatorTrait>` 与已注入
    /// 查询的上下文，可在**释放路由器锁之后**再 `await` 执行——满足"禁止持锁跨
    /// await"红线（§4.4-1，faae-router 先例）。本方法为纯同步短临界区。
    ///
    /// WHY 先注入后选择：`Debug/Crossover` 的 `is_applicable` 要求 `card_query`
    /// 可用；旧顺序用未注入的 `context` 选算子，注入的查询对适用性判定不可见，
    /// 且无查询时 ThreeFactor softmax 会随机采到必败的 Crossover（HistoryUnavailable）。
    /// 注入语义不变：路由器查询覆盖（未注入则置 None，不保留 context 自带的）。
    pub fn prepare_execute(
        &mut self,
        task_type: &str,
        context: &OperatorContext,
    ) -> Result<PreparedExecution, OperatorError> {
        let mut injected = context.clone();
        injected.card_query = self.card_query.clone();
        let selected = self
            .select_operator(task_type, &injected)
            .ok_or_else(|| OperatorError::ExecutionFailed("No applicable operator".to_string()))?;
        let operator = self.operators.get(&selected).cloned().ok_or_else(|| {
            OperatorError::ExecutionFailed(format!("Operator not registered: {selected:?}"))
        })?;
        Ok(PreparedExecution {
            operator,
            context: injected,
        })
    }

    /// 设置 UCB 探索常数。
    pub fn with_ucb_constant(mut self, c: f32) -> Self {
        self.ucb_constant = c;
        self
    }

    /// 设置 Cooling 退火率。
    pub fn with_cooling_rate(mut self, rate: f32) -> Self {
        self.cooling_rate = rate;
        self
    }

    /// 选择算子；无适用算子时返回 `None`。
    pub fn select_operator(
        &mut self,
        task_type: &str,
        context: &OperatorContext,
    ) -> Option<AtomicOperator> {
        self.select_operator_with_rng(task_type, context, &mut rand::thread_rng())
    }

    /// 使用显式随机源选择算子，供固定种子测试与确定性调用方使用。
    pub fn select_operator_with_rng<R: crate::three_factor_selector::RandomSource + ?Sized>(
        &mut self,
        task_type: &str,
        context: &OperatorContext,
        rng: &mut R,
    ) -> Option<AtomicOperator> {
        let applicable: Vec<AtomicOperator> = OPERATOR_ORDER
            .iter()
            .filter(|op| {
                self.operators
                    .get(*op)
                    .map(|operator| operator.is_applicable(context))
                    .unwrap_or(false)
            })
            .copied()
            .collect();
        if applicable.is_empty() {
            return None;
        }
        let selected = match self.selection_strategy {
            OperatorSelectionStrategy::Greedy => self.select_greedy(task_type, &applicable),
            OperatorSelectionStrategy::ThreeFactor => {
                self.select_three_factor(task_type, &applicable, rng)
            }
            OperatorSelectionStrategy::Ucb => self.select_ucb(task_type, &applicable),
            OperatorSelectionStrategy::Cooling => self.select_cooling(task_type, &applicable, rng),
        };
        self.total_selections = self.total_selections.saturating_add(1);
        if let (Some(synth), Some(op)) = (&self.synthesizer, selected) {
            self.last_synthesis = synth.synthesize_context(task_type, op);
        }
        selected
    }

    /// 追加执行反馈并同步增量聚合；窗口仅限制导出历史。
    pub fn record_result(
        &mut self,
        task_type: &str,
        operator: AtomicOperator,
        score: f32,
        status: ExecutionStatus,
    ) {
        let aggregate = self
            .aggregates
            .entry((task_type.to_string(), operator))
            .or_default();
        aggregate.visits = aggregate.visits.saturating_add(1);
        aggregate.score_sum += score;
        aggregate.score_max = aggregate.score_max.max(score);
        if status == ExecutionStatus::Success {
            aggregate.success_count = aggregate.success_count.saturating_add(1);
            aggregate.success_score_sum += score;
        }
        self.history.push_back(OperatorSelectionRecord {
            task_type: task_type.to_string(),
            selected_operator: operator,
            result_score: score,
            execution_status: status,
            timestamp: Utc::now(),
        });
        if self.history.len() > HISTORY_CAP {
            self.history.pop_front();
        }
    }

    /// 导出窗口内选择历史。
    pub fn export_history(&self) -> Vec<OperatorSelectionRecord> {
        self.history.iter().cloned().collect()
    }

    /// 导出 RLTrajectory；layer 名保持旧序列化契约以支持迁移对拍。
    pub fn export_trajectory(&self, episode_id: &str) -> RLTrajectory {
        let states: Vec<RLStateVector> = self
            .history
            .iter()
            .map(|r| {
                let mut state = RLStateVector::zeros();
                state.layer_features[0] = operator_code(r.selected_operator) as f32;
                state.layer_features[1] = r.result_score;
                state.layer_features[2] = status_code(r.execution_status) as f32;
                state.layer_features[3] = self
                    .aggregates
                    .get(&(r.task_type.clone(), r.selected_operator))
                    .map(|a| a.visits)
                    .unwrap_or(0) as f32;
                state
            })
            .collect();
        let actions: Vec<RLActionVector> = self
            .history
            .iter()
            .map(|r| {
                RLActionVector::new(
                    "l6_operator_router",
                    operator_code(r.selected_operator),
                    vec![r.result_score],
                )
            })
            .collect();
        let rewards: Vec<f32> = self.history.iter().map(|r| r.result_score).collect();
        let timestamps: Vec<u64> = self
            .history
            .iter()
            .map(|r| r.timestamp.timestamp_millis().max(0) as u64)
            .collect();
        RLTrajectory::new(episode_id, states, actions, rewards, timestamps)
    }

    /// 聚合表只读访问。
    pub fn aggregates(&self) -> &HashMap<(String, AtomicOperator), OperatorAggregate> {
        &self.aggregates
    }

    /// 累计选择次数。
    pub fn total_selections(&self) -> u32 {
        self.total_selections
    }

    /// 当前选择策略。
    pub fn selection_strategy(&self) -> OperatorSelectionStrategy {
        self.selection_strategy
    }

    /// 最近一次合成摘要。
    pub fn last_synthesis(&self) -> Option<&str> {
        self.last_synthesis.as_deref()
    }

    /// 获取已注册算子实例。
    pub fn get_operator(
        &self,
        op: AtomicOperator,
    ) -> Option<&std::sync::Arc<dyn AtomicOperatorTrait>> {
        self.operators.get(&op)
    }

    fn select_greedy(
        &self,
        task_type: &str,
        applicable: &[AtomicOperator],
    ) -> Option<AtomicOperator> {
        let mut best_operator = *applicable.first()?;
        let mut best_score = -1.0;
        for op in applicable {
            let score = self
                .aggregates
                .get(&(task_type.to_string(), *op))
                .filter(|a| a.success_count > 0)
                .map(|a| a.success_score_sum / a.success_count as f32)
                .unwrap_or(0.0);
            if score > best_score {
                best_score = score;
                best_operator = *op;
            }
        }
        Some(best_operator)
    }

    fn select_three_factor<R: crate::three_factor_selector::RandomSource + ?Sized>(
        &mut self,
        task_type: &str,
        applicable: &[AtomicOperator],
        rng: &mut R,
    ) -> Option<AtomicOperator> {
        if let Some(selector) = self.three_factor_selector.as_mut() {
            return softmax_delegate(selector, &self.aggregates, task_type, applicable, rng);
        }
        let mut best_operator = *applicable.first()?;
        let mut best_utility = -1.0;
        for op in applicable {
            let Some(aggregate) = self.aggregates.get(&(task_type.to_string(), *op)) else {
                return Some(*op);
            };
            let quality = aggregate.score_sum / aggregate.visits.max(1) as f32;
            let progress = aggregate.score_max - quality;
            let novelty = 1.0 / (aggregate.visits as f32 + 1.0);
            let utility = quality + progress + novelty;
            if utility > best_utility {
                best_utility = utility;
                best_operator = *op;
            }
        }
        Some(best_operator)
    }

    fn select_ucb(&self, task_type: &str, applicable: &[AtomicOperator]) -> Option<AtomicOperator> {
        let mut best_operator = *applicable.first()?;
        let mut best_score = -f32::MAX;
        for op in applicable {
            let ucb = match self.aggregates.get(&(task_type.to_string(), *op)) {
                Some(a) if a.visits > 0 && self.total_selections > 0 => {
                    let avg_reward = a.score_sum / a.visits as f32;
                    avg_reward
                        + self.ucb_constant
                            * ((2.0 * (self.total_selections as f32).ln()) / a.visits as f32).sqrt()
                }
                _ => f32::MAX,
            };
            if ucb > best_score {
                best_score = ucb;
                best_operator = *op;
            }
        }
        Some(best_operator)
    }

    fn select_cooling<R: crate::three_factor_selector::RandomSource + ?Sized>(
        &self,
        task_type: &str,
        applicable: &[AtomicOperator],
        rng: &mut R,
    ) -> Option<AtomicOperator> {
        let epsilon = (-self.cooling_rate * self.total_selections as f32).exp();
        if crate::three_factor_selector::random_unit(rng) < epsilon {
            let index = crate::three_factor_selector::random_index(rng, applicable.len());
            return applicable.get(index).copied();
        }
        self.select_greedy(task_type, applicable)
    }
}

fn softmax_delegate<R: crate::three_factor_selector::RandomSource + ?Sized>(
    selector: &mut ThreeFactorSelector,
    aggregates: &HashMap<(String, AtomicOperator), OperatorAggregate>,
    task_type: &str,
    applicable: &[AtomicOperator],
    rng: &mut R,
) -> Option<AtomicOperator> {
    let pseudo_cards: Vec<ExperienceCard> = applicable
        .iter()
        .map(|op| {
            let aggregate = aggregates
                .get(&(task_type.to_string(), *op))
                .cloned()
                .unwrap_or_default();
            let quality = if aggregate.visits == 0 {
                0.0
            } else {
                aggregate.score_sum / aggregate.visits as f32
            };
            let progress = if aggregate.visits == 0 {
                0.0
            } else {
                aggregate.score_max - quality
            };
            let novelty = 1.0 / (aggregate.visits as f32 + 1.0);
            ExperienceCard {
                card_id: format!("pseudo-{op:?}").into(),
                task_id: task_type.into(),
                node_id: format!("op-{op:?}").into(),
                parent_id: None,
                created_at: Utc::now(),
                operator: *op,
                score: quality,
                delta_vs_parent: progress,
                method_family: "operator-routing".into(),
                error_signature: None,
                three_factor: ThreeFactorScore {
                    quality,
                    progress,
                    novelty,
                },
                execution_status: ExecutionStatus::Success,
                token_evidence_ids: Vec::new(),
                segment_id: None,
                metadata: CardMetadata::default(),
            }
        })
        .collect();
    let selected_card = selector.select_with_rng(&pseudo_cards, rng)?;
    applicable
        .iter()
        .find(|op| format!("op-{op:?}") == selected_card.node_id.as_ref())
        .copied()
}

fn operator_code(op: AtomicOperator) -> u32 {
    match op {
        AtomicOperator::Draft => 0,
        AtomicOperator::Improve => 1,
        AtomicOperator::Debug => 2,
        AtomicOperator::Crossover => 3,
    }
}

fn status_code(status: ExecutionStatus) -> u32 {
    match status {
        ExecutionStatus::Success => 0,
        ExecutionStatus::Error => 1,
        ExecutionStatus::MissingCode => 2,
        ExecutionStatus::NoSubmit => 3,
        ExecutionStatus::ScoreFailed => 4,
        ExecutionStatus::Timeout => 5,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn context(requirements: &str) -> OperatorContext {
        OperatorContext {
            task_id: "t-1".to_string(),
            task_type: "code_gen".to_string(),
            parent_card: None,
            error_signature: None,
            requirements: requirements.to_string(),
            code: None,
            card_query: None,
        }
    }

    #[test]
    fn new_registers_all_four_operators() {
        let router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        assert!(router.get_operator(AtomicOperator::Draft).is_some());
        assert!(router.get_operator(AtomicOperator::Improve).is_some());
        assert!(router.get_operator(AtomicOperator::Debug).is_some());
        assert!(router.get_operator(AtomicOperator::Crossover).is_some());
    }

    #[test]
    fn select_operator_returns_applicable() {
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        let selected = router.select_operator("code_gen", &context("build parser"));
        assert!(selected.is_some());
        assert_eq!(router.total_selections(), 1);
    }

    #[test]
    fn greedy_prefers_high_success_average() {
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        router.record_result("t", AtomicOperator::Draft, 0.9, ExecutionStatus::Success);
        router.record_result("t", AtomicOperator::Improve, 0.3, ExecutionStatus::Success);
        let selected = router.select_greedy("t", &[AtomicOperator::Draft, AtomicOperator::Improve]);
        assert_eq!(selected, Some(AtomicOperator::Draft));
    }

    #[test]
    fn three_factor_unvisited_operator_priority() {
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::ThreeFactor);
        router.record_result("t", AtomicOperator::Draft, 0.9, ExecutionStatus::Success);
        let selected = {
            let applicable = [AtomicOperator::Draft, AtomicOperator::Improve];
            router.select_three_factor("t", &applicable, &mut rand::thread_rng())
        };
        assert_eq!(selected, Some(AtomicOperator::Improve));
    }

    #[test]
    fn ucb_unvisited_operator_max_priority() {
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Ucb);
        router.record_result("t", AtomicOperator::Draft, 0.9, ExecutionStatus::Success);
        router.total_selections = 1;
        let selected = router.select_ucb("t", &[AtomicOperator::Draft, AtomicOperator::Improve]);
        assert_eq!(selected, Some(AtomicOperator::Improve));
    }

    #[test]
    fn cooling_high_rate_explores_eventually_exploits() {
        let mut router =
            EvolutionOperatorRouter::new(OperatorSelectionStrategy::Cooling).with_cooling_rate(0.5);
        router.record_result("t", AtomicOperator::Draft, 0.9, ExecutionStatus::Success);
        router.total_selections = 100;
        let mut draft_count = 0;
        for _ in 0..50 {
            if router.select_cooling(
                "t",
                &[AtomicOperator::Draft, AtomicOperator::Improve],
                &mut rand::thread_rng(),
            ) == Some(AtomicOperator::Draft)
            {
                draft_count += 1;
            }
        }
        assert!(
            draft_count > 40,
            "退火后应主导利用高分算子（实际 {draft_count}/50）"
        );
    }

    #[test]
    fn record_result_append_only() {
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        router.record_result("t", AtomicOperator::Draft, 0.5, ExecutionStatus::Success);
        router.record_result("t", AtomicOperator::Draft, 0.8, ExecutionStatus::Success);
        let history = router.export_history();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].result_score, 0.5);
        assert_eq!(history[1].result_score, 0.8);
    }

    #[test]
    fn three_factor_softmax_delegation_returns_valid_operator() {
        let selector = ThreeFactorSelector::new(1.414, 0.1, 1.0);
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::ThreeFactor)
            .with_three_factor_selector(selector);
        for _ in 0..20 {
            let selected = router.select_operator("t", &context("build parser"));
            assert!(matches!(
                selected,
                Some(AtomicOperator::Draft) | Some(AtomicOperator::Crossover)
            ));
        }
    }

    #[test]
    fn without_synthesizer_no_synthesis_recorded() {
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        let selected = router.select_operator("code_gen", &context("build parser"));
        assert!(selected.is_some());
        assert_eq!(router.last_synthesis(), None);
    }

    #[test]
    fn selection_and_feedback_counters_saturate() {
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        router.total_selections = u32::MAX;
        router.record_result("t", AtomicOperator::Draft, 0.9, ExecutionStatus::Success);
        let aggregate = router
            .aggregates
            .get_mut(&("t".to_string(), AtomicOperator::Draft))
            .expect("聚合存在");
        aggregate.visits = u32::MAX;
        aggregate.success_count = u32::MAX;

        assert!(router.select_operator("t", &context("build")).is_some());
        router.record_result("t", AtomicOperator::Draft, 0.8, ExecutionStatus::Success);

        assert_eq!(router.total_selections(), u32::MAX);
        let aggregate = router
            .aggregates
            .get(&("t".to_string(), AtomicOperator::Draft))
            .expect("聚合存在");
        assert_eq!(aggregate.visits, u32::MAX);
        assert_eq!(aggregate.success_count, u32::MAX);
    }

    #[test]
    fn with_synthesizer_invoked_after_selection() {
        struct FakeSynthesizer;
        impl MemorySynthesizer for FakeSynthesizer {
            fn synthesize_context(
                &self,
                task_id: &str,
                operator: AtomicOperator,
            ) -> Option<String> {
                Some(format!("synth[{task_id}:{operator:?}]"))
            }
        }
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy)
            .with_synthesizer(std::sync::Arc::new(FakeSynthesizer));
        let selected = router.select_operator("code_gen", &context("build parser"));
        assert!(selected.is_some());
        let synthesis = router.last_synthesis().expect("选择后应调用合成器");
        assert!(synthesis.starts_with("synth[code_gen:"));
    }

    #[tokio::test]
    async fn prepare_execute_updates_stats_inside_and_runs_operator_outside() {
        // 两段式锁纪律的语义对拍:prepare(锁内选择/克隆/统计) + execute(锁外 await)
        // 与单段 execute 的成功路径语义必须一致。
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
        let prepared = router
            .prepare_execute("code_gen", &context("build parser"))
            .expect("准备成功");
        assert_eq!(prepared.operator_type(), AtomicOperator::Draft);
        assert_eq!(router.total_selections(), 1, "统计在锁内阶段更新");
        let result = prepared.execute().await.expect("锁外执行成功");
        assert_eq!(result.operator, AtomicOperator::Draft);
        assert_eq!(result.execution_status, ExecutionStatus::Success);
    }

    struct EmptyCardQuery;

    #[async_trait::async_trait]
    impl CardQuery for EmptyCardQuery {
        async fn query_by_error_signature(
            &self,
            _error_hash: &str,
            _limit: usize,
        ) -> Result<Vec<ExperienceCard>, crate::four_operators::CardQueryError> {
            Ok(Vec::new())
        }

        async fn query_by_three_factor(
            &self,
            _task_id: &str,
            _min_quality: f32,
            _k: usize,
        ) -> Result<Vec<ExperienceCard>, crate::four_operators::CardQueryError> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn prepare_execute_without_query_never_picks_history_operators() {
        // 回归：ThreeFactor + softmax 委托在空历史下曾 50% 采到 Crossover
        // （is_applicable 恒 true 但 execute 需 card_query → HistoryUnavailable），
        // 是 evolve_gated_surfaces 两个 orchestrator 测试 flaky 的根因。
        // 无 card_query 能力时 Crossover/Debug 不适用，恒选 Draft 且执行成功。
        let selector = ThreeFactorSelector::new(1.414, 0.1, 1.0);
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::ThreeFactor)
            .with_three_factor_selector(selector);
        for _ in 0..20 {
            let prepared = router
                .prepare_execute("code_gen", &context("build parser"))
                .expect("无历史查询时仍应有可执行算子");
            assert_eq!(prepared.operator_type(), AtomicOperator::Draft);
            let result = prepared.execute().await.expect("Draft 恒可执行");
            assert_eq!(result.operator, AtomicOperator::Draft);
        }
    }

    #[test]
    fn prepare_execute_injects_router_query_before_applicability_check() {
        // 先注入后选择：router 注入的 query 对 is_applicable 可见，Crossover 重新可选。
        let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy)
            .with_card_query(std::sync::Arc::new(EmptyCardQuery));
        router.record_result(
            "code_gen",
            AtomicOperator::Draft,
            0.1,
            ExecutionStatus::Success,
        );
        router.record_result(
            "code_gen",
            AtomicOperator::Crossover,
            0.9,
            ExecutionStatus::Success,
        );
        let prepared = router
            .prepare_execute("code_gen", &context("build parser"))
            .expect("准备成功");
        assert_eq!(prepared.operator_type(), AtomicOperator::Crossover);
    }
}
