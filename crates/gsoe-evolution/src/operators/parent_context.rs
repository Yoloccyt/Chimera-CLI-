//! 父本上下文提供者 — 卡片总线与三因子选择器的 L5 组合。
//!
//! 候选不足时诚实降级；选择结果保留父本算子与错误签名，供 Debug 路由使用。

use event_bus::ExperienceCardBus;
use nexus_contracts::experience_card::{AtomicOperator, ErrorSignature};
use nexus_contracts::ExperienceCard;

use crate::three_factor_selector::ThreeFactorSelector;

/// 父本选择结果。
#[derive(Clone, Debug)]
pub struct ParentSelection {
    /// 选中的父本卡片 ID。
    pub parent_card_id: String,
    /// 父本产生的算子。
    pub parent_operator: AtomicOperator,
    /// 父本错误签名。
    pub error_signature: Option<ErrorSignature>,
    /// 父本评分。
    pub score: f32,
    /// 候选池规模。
    pub candidate_count: usize,
}

/// 父本上下文提供者。
pub struct ParentContextProvider {
    selector: ThreeFactorSelector,
    min_candidates: usize,
}

impl ParentContextProvider {
    /// 创建提供者，默认最小候选数为 1。
    pub fn new(selector: ThreeFactorSelector) -> Self {
        Self {
            selector,
            min_candidates: 1,
        }
    }

    /// 设置最小候选数阈值。
    pub fn with_min_candidates(mut self, min: usize) -> Self {
        self.min_candidates = min;
        self
    }

    /// 从任务卡片索引选择父本；候选不足时返回 `None`。
    pub fn select_parent(
        &mut self,
        card_bus: &ExperienceCardBus,
        task_id: &str,
    ) -> Option<ParentSelection> {
        let candidates = card_bus.get_cards_by_task(task_id);
        if candidates.len() < self.min_candidates.max(1) {
            return None;
        }
        let candidate_count = candidates.len();
        let parent: ExperienceCard = self.selector.select(&candidates)?;
        Some(ParentSelection {
            parent_card_id: parent.card_id.to_string(),
            parent_operator: parent.operator,
            error_signature: parent.error_signature.clone(),
            score: parent.score,
            candidate_count,
        })
    }

    /// 最小候选数只读访问。
    pub fn min_candidates(&self) -> usize {
        self.min_candidates
    }
}
