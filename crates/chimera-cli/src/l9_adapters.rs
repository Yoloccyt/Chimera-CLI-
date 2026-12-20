//! L10 组合根 L9 运行时端口适配器。
//!
//! 保持 L9 不依赖 L8/L5/L2：由 L10 把真实 `parliament` / `ExperienceCardBus` 适配为
//! `StopPolicyPort` / `ExperienceCardSource`，缺省无真实输入时不合成事件。

use std::sync::Arc;

use event_bus::ExperienceCardBus;
use parliament::{StopRuling, ThreeFactorAdjudicator};
use quest_engine::{ExperienceCardSource, StopContext, StopDecision, StopPolicyPort};

/// 将 L9 停止上下文映射到 L8 `ThreeFactorAdjudicator::adjudicate_stop`。
///
/// 阈值由 L10 配置；attempts/score/stagnation 均来自真实 `step_rewards`，不伪造历史输入。
pub struct ParliamentStopPolicyAdapter {
    adjudicator: ThreeFactorAdjudicator,
    max_attempts: u32,
    stagnation_threshold: u32,
    score_gap_threshold: f32,
}

impl ParliamentStopPolicyAdapter {
    /// 构造适配器；阈值需由组合根显式给出。
    #[must_use]
    pub fn new(
        adjudicator: ThreeFactorAdjudicator,
        max_attempts: u32,
        stagnation_threshold: u32,
        score_gap_threshold: f32,
    ) -> Self {
        Self {
            adjudicator,
            max_attempts: max_attempts.max(1),
            stagnation_threshold,
            score_gap_threshold,
        }
    }
}

impl Default for ParliamentStopPolicyAdapter {
    fn default() -> Self {
        Self::new(ThreeFactorAdjudicator::new(0.5, 0.5, 0.5, 0.05), 16, 3, 0.8)
    }
}

impl StopPolicyPort for ParliamentStopPolicyAdapter {
    fn evaluate(&self, context: &StopContext) -> StopDecision {
        let attempts = context.step_rewards.len() as u32;
        let current_score = context.terminal_reward;
        let best_score = context
            .step_rewards
            .iter()
            .copied()
            .fold(current_score, f32::max);

        let mut stagnation_count = 0u32;
        let mut best_so_far = f32::NEG_INFINITY;
        for reward in &context.step_rewards {
            if *reward > best_so_far {
                best_so_far = *reward;
                stagnation_count = 0;
            } else if best_so_far.is_finite() {
                stagnation_count = stagnation_count.saturating_add(1);
            }
        }

        let l8_context = parliament::StopContext {
            attempts,
            max_attempts: self.max_attempts,
            stagnation_count,
            stagnation_threshold: self.stagnation_threshold,
            current_score,
            best_score,
            score_gap_threshold: self.score_gap_threshold,
            current_operator: nexus_contracts::experience_card::AtomicOperator::Improve,
            best_checkpoint: None,
        };
        match self.adjudicator.adjudicate_stop(&l8_context) {
            StopRuling::Stop {
                reason,
                preserve_best,
                ..
            } => StopDecision::Stop {
                reason,
                preserve_best,
            },
            StopRuling::Continue | StopRuling::SuggestSwitch { .. } => StopDecision::Continue,
        }
    }
}

/// 将 L1 `ExperienceCardBus` 的 task_id 索引适配为 `ExperienceCardSource`。
pub struct ExperienceCardBusSource {
    bus: Arc<ExperienceCardBus>,
}

impl ExperienceCardBusSource {
    /// 包装经验卡片总线。
    #[must_use]
    pub fn new(bus: Arc<ExperienceCardBus>) -> Self {
        Self { bus }
    }
}

impl ExperienceCardSource for ExperienceCardBusSource {
    fn cards_for(&self, quest_id: &str) -> Vec<nexus_contracts::ExperienceCard> {
        self.bus.get_cards_by_task(quest_id)
    }
}
