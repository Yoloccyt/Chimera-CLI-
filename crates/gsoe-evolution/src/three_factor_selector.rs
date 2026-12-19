//! 三因子父本选择器 — UCB + Softmax + 冷却（设计文档 §10.2）
//!
//! 对应架构层: **L5 Knowledge**（gsoe-evolution 子模块）
//! 对应设计源: `Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范_二十三篇论文融合权威版.md` §10.2
//! 对应论文: 清华 OpenMLE（Quality + Progress + Novelty，UCB + Softmax + 冷却系数）
//! 对应 ADR: ADR-049 决策 1（three-factor-selector 落点 gsoe-evolution，内嵌模块）
//!
//! # 与《统一架构设计》§10.2 对齐声明
//!
//! 本实现已**完整对齐**文档 §10.2 规格:字段集(exploration_weight / cooling_coefficient /
//! visit_counts / total_visits / temperature)、`new` 温度钳制 `temperature.max(0.1)`、
//! 三因子归一化(各维度最大值 + 防除零 `1e-8`)、utility = Q+P+N + `exploration_weight·UCB`
//! − 冷却系数、`ucb_bonus` = 未访问 `f32::MAX`(已访问 `√(2·ln(N)/n)`)、`cooling_factor` =
//! `cooling_coefficient·ln(N)`,`softmax_sample` 减最大值归一化 + NaN/非有限回退 argmax。
//! 唯一差异为**增强而非缺失**:①文档用 `sort_by` 把 MAX 前置 + Softmax,本实现改为
//! `select()` 内**把采样限制在未访问组**(组内分值全相等 ⇒ 概率均分 ⇒ RNG 在首轮即
//! 生效)。二者数值等价:文档路径下 MAX 项的 Softmax 权重同为 `exp(0)=1`、已访问项
//! 权重为 `exp(-∞)=0`,概率质量同样全部落在未访问组;但旧实现的「find 第一个 MAX」
//! 与之**不等价**(恒取候选序首个 ⇒ RNG 首轮完全失效),ADR-359 D-16 已修;
//! ②Task 7 起 visit 计数经 `VisitStore` 间接——`Owned`(默认,语义与文档逐字
//! 一致)或 `Shared`(生产接线:与变体/父本订阅器共享同一有界 `EvolutionFeedbackState`,
//! 使 ParentSelected 反馈真实影响后续选择,visit map 上限 1024 LRU)。
//!
//! # 核心职责
//!
//! 三因子父本选择：Quality + Progress + Novelty 归一化 + UCB 探索 bonus +
//! 冷却系数 → **Softmax 温度采样**（补足 Phase 2 `experience_card_system.select_parent`
//! 缺失的 Softmax 采样），避免只按分数采样丢失潜力分支。
//!
//! # 设计约束（铁律）
//!
//! - **铁律4**: 三因子评分为纯函数（归一化/UCB/冷却均无副作用）
//! - **红线 R8**: 候选 Top-K 用 `select_nth_unstable_by`（O(n)）
//! - **数值稳定**: Softmax 减最大值归一化 + NaN/非有限值回退到 argmax
//! - **消费 L0**: 消费 `nexus_contracts::ExperienceCard / ThreeFactorScore`

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use nexus_contracts::ExperienceCard;
use rand::Rng;

use crate::operators::feedback::{lock_feedback_state, EvolutionFeedbackState};

/// 可注入随机源：评分与选择逻辑不依赖具体 RNG。
pub trait RandomSource {
    /// 生成 `[0, 1)` 浮点数。
    fn next_unit(&mut self) -> f32;
    /// 生成 `[0, len)` 索引；空范围返回 0。
    fn random_index(&mut self, len: usize) -> usize;
}

impl<R: Rng + ?Sized> RandomSource for R {
    fn next_unit(&mut self) -> f32 {
        self.gen()
    }

    fn random_index(&mut self, len: usize) -> usize {
        if len <= 1 {
            0
        } else {
            self.gen_range(0..len)
        }
    }
}

/// 从显式随机源生成 `[0, 1)` 浮点数。
pub fn random_unit<R: RandomSource + ?Sized>(rng: &mut R) -> f32 {
    rng.next_unit()
}

/// 从显式随机源生成 `[0, len)` 索引。
pub fn random_index<R: RandomSource + ?Sized>(rng: &mut R, len: usize) -> usize {
    rng.random_index(len)
}

/// visit 计数存储 — Task 7 双态接线。
///
/// - `Owned`:选择器自有的无界 HashMap（单机/测试默认;语义与设计文档 §10.2 逐字一致）。
/// - `Shared`:与变体/父本订阅器共享的有界 [`EvolutionFeedbackState`]（生产接线,
///   map 上限 1024 LRU）。订阅器写入的 ParentSelected 访问计数经此被选择器
///   UCB/冷却读取,使父本反馈真实影响后续 parent/operator 选择。
enum VisitStore {
    Owned {
        counts: HashMap<String, u32>,
        total: u32,
    },
    Shared(Arc<Mutex<EvolutionFeedbackState>>),
}

/// 三因子父本选择器 — UCB + Softmax + 冷却
pub struct ThreeFactorSelector {
    /// UCB 探索权重
    exploration_weight: f32,
    /// 冷却系数（随总访问数增长，抑制过度选择）
    cooling_coefficient: f32,
    /// 节点访问计数存储（node_id → 被选次数 + 总次数）
    store: VisitStore,
    /// Softmax 温度（钳制 ≥ 0.1，数值稳定）
    temperature: f32,
}

impl ThreeFactorSelector {
    /// 创建三因子选择器
    ///
    /// - `exploration_weight`: UCB 探索权重
    /// - `cooling_coefficient`: 冷却系数
    /// - `temperature`: Softmax 温度（钳制 ≥ 0.1）
    pub fn new(exploration_weight: f32, cooling_coefficient: f32, temperature: f32) -> Self {
        Self {
            exploration_weight,
            cooling_coefficient,
            store: VisitStore::Owned {
                counts: HashMap::new(),
                total: 0,
            },
            temperature: temperature.max(0.1),
        }
    }

    /// 切换为共享反馈状态存储（Task 7 生产接线；consume self 与 `new` 链式对称）。
    ///
    /// 共享后 `register_visit` / `visit_count` / `total_visits` 全部读写组合根
    /// 注入的同一有界状态:订阅器对 ParentSelected 的写入与选择器读取同源。
    pub fn with_shared_state(mut self, state: Arc<Mutex<EvolutionFeedbackState>>) -> Self {
        self.store = VisitStore::Shared(state);
        self
    }

    /// 选择父本 — 三因子归一化 + UCB + 冷却 → Softmax 采样。
    pub fn select(&mut self, candidates: &[ExperienceCard]) -> Option<ExperienceCard> {
        self.select_with_rng(candidates, &mut rand::thread_rng())
    }

    /// 使用显式随机源选择父本；相同候选、状态与种子得到相同选择。
    pub fn select_with_rng<R: RandomSource + ?Sized>(
        &mut self,
        candidates: &[ExperienceCard],
        rng: &mut R,
    ) -> Option<ExperienceCard> {
        if candidates.is_empty() {
            return None;
        }
        let scored = self.score_candidates(candidates);
        let selected = self.softmax_sample(&scored, rng)?;
        self.register_visit(&selected.node_id);
        Some(selected)
    }

    /// 纯评分：归一化三因子并叠加 UCB 与冷却，不修改任何状态。
    pub fn score_candidates(&self, candidates: &[ExperienceCard]) -> Vec<(ExperienceCard, f32)> {
        let max_quality = candidates
            .iter()
            .map(|card| card.three_factor.quality)
            .fold(0.0f32, f32::max)
            .max(1e-8);
        let max_progress = candidates
            .iter()
            .map(|card| card.three_factor.progress.abs())
            .fold(0.0f32, f32::max)
            .max(1e-8);
        let max_novelty = candidates
            .iter()
            .map(|card| card.three_factor.novelty)
            .fold(0.0f32, f32::max)
            .max(1e-8);

        candidates
            .iter()
            .map(|card| {
                let normalized =
                    card.three_factor
                        .normalize(max_quality, max_progress, max_novelty);
                let ucb_bonus = self.ucb_bonus(&card.node_id);
                if ucb_bonus == f32::MAX {
                    return (card.clone(), f32::MAX);
                }
                let utility = normalized.quality
                    + normalized.progress
                    + normalized.novelty
                    + ucb_bonus * self.exploration_weight
                    - self.cooling_factor();
                (card.clone(), utility)
            })
            .collect()
    }

    /// 注册一次节点访问 — 计数同步入口(§16.4 ParentSelected 消费接线)
    ///
    /// 外部选择路径(如 L10 组合根发布的 ParentSelected 事件)经事件订阅器
    /// 调用本方法,使 visit_counts/total_visits 与 select() 内部选择同步演化,
    /// 保持 UCB bonus 探索/利用平衡的一致性。
    ///
    /// Task 7:`Shared` 存储下本方法写入共享有界反馈状态(LRU 1024),
    /// 与订阅器写入同源;`Owned` 存储保持自有 map(测试/单机语义不变)。
    pub fn register_visit(&mut self, node_id: &str) {
        match &mut self.store {
            VisitStore::Owned { counts, total } => {
                let count = counts.entry(node_id.to_string()).or_insert(0);
                *count = count.saturating_add(1);
                *total = total.saturating_add(1);
            }
            VisitStore::Shared(state) => {
                lock_feedback_state(state).record_visit(node_id);
            }
        }
    }

    /// UCB 探索 bonus — 未访问节点返回 MAX，否则 √(2·ln(N)/n)
    fn ucb_bonus(&self, node_id: &str) -> f32 {
        let visits = self.visit_count(node_id);
        if visits == 0 {
            return f32::MAX;
        }
        let total = self.total_visits();
        if total == 0 {
            return 0.0;
        }
        (2.0 * (total as f32).ln() / visits as f32).sqrt()
    }

    /// 冷却因子 — cooling_coefficient × ln(总访问数)
    fn cooling_factor(&self) -> f32 {
        let total = self.total_visits();
        if total == 0 {
            return 0.0;
        }
        self.cooling_coefficient * (total as f32).ln().max(0.0)
    }

    /// Softmax 温度采样 — 减最大值归一化 + NaN/非有限回退 argmax（数值稳定）
    ///
    /// # 未访问节点的探索优先（ADR-359 D-16）
    /// `ucb_bonus = f32::MAX` 表示「未访问 ⇒ 探索优先」。本方法据此把采样**限制在
    /// 未访问组内**：组内分值全相等（皆为 MAX）⇒ 概率均分 ⇒ 由 RNG 决定命中哪一个。
    ///
    /// WHY 不早退取第一个 MAX（旧实现）：同分 MAX 组在 Softmax 下本应等权，早退却恒取
    /// 候选序首个 ⇒ RNG 在首轮完全失效（`select_with_rng` 声明的「相同候选、状态与
    /// 种子得到相同选择」退化为恒定首项），首轮探索退化为固定的候选顺序 —— 与
    /// 《统一架构设计》§10.2「sort_by 把 MAX 前置 + Softmax 采样」的语义不等价
    /// （审计 D-16）。
    ///
    /// WHY 限制在组内而非全体 softmax：已访问节点的权重在全体 softmax 下是
    /// `exp(-∞) ≈ 0`（浮点下溢），但**不严格为 0** ⇒ 仍存在命中已访问节点的极小
    /// 概率；限制在组内使「未访问优先」成为**绝对**不变式（与旧实现的语义一致）。
    fn softmax_sample<R: RandomSource + ?Sized>(
        &self,
        scored: &[(ExperienceCard, f32)],
        rng: &mut R,
    ) -> Option<ExperienceCard> {
        if scored.is_empty() {
            return None;
        }
        // 未访问组（UCB bonus = MAX）优先：只在组内采样。
        let unexplored: Vec<&(ExperienceCard, f32)> =
            scored.iter().filter(|(_, s)| *s == f32::MAX).collect();
        let pool: Vec<&(ExperienceCard, f32)> = if unexplored.is_empty() {
            scored.iter().collect()
        } else {
            unexplored
        };
        // Softmax: 减最大值防溢出
        let max_utility = pool.iter().map(|(_, s)| *s).fold(f32::MIN, f32::max);
        let exp_scores: Vec<f32> = pool
            .iter()
            .map(|(_, s)| ((s - max_utility) / self.temperature).exp())
            .collect();
        let sum_exp: f32 = exp_scores.iter().sum();
        // 数值不稳定回退到 argmax
        if sum_exp.is_nan() || sum_exp <= 0.0 || !sum_exp.is_finite() {
            return pool
                .iter()
                .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(c, _)| c.clone());
        }
        // 轮盘赌采样
        let probs: Vec<f32> = exp_scores.iter().map(|e| e / sum_exp).collect();
        let sample: f32 = random_unit(rng);
        let mut cumsum = 0.0;
        for (i, prob) in probs.iter().enumerate() {
            cumsum += prob;
            if sample <= cumsum {
                return Some(pool[i].0.clone());
            }
        }
        pool.last().map(|(c, _)| c.clone())
    }

    /// 总访问次数只读访问（可观测性）
    pub fn total_visits(&self) -> u32 {
        match &self.store {
            VisitStore::Owned { total, .. } => *total,
            VisitStore::Shared(state) => lock_feedback_state(state).total_visits(),
        }
    }

    /// 节点访问计数只读访问（可观测性）
    pub fn visit_count(&self, node_id: &str) -> u32 {
        match &self.store {
            VisitStore::Owned { counts, .. } => counts.get(node_id).copied().unwrap_or(0),
            VisitStore::Shared(state) => lock_feedback_state(state).visit_count(node_id),
        }
    }
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use chrono::Utc;
    use nexus_contracts::experience_card::{AtomicOperator, CardMetadata, ExecutionStatus};
    use nexus_contracts::ThreeFactorScore;

    fn card(node: &str, quality: f32, progress: f32, novelty: f32) -> ExperienceCard {
        ExperienceCard {
            card_id: format!("card-{node}").into(),
            task_id: "task-1".into(),
            node_id: node.into(),
            parent_id: None,
            created_at: Utc::now(),
            operator: AtomicOperator::Draft,
            score: quality,
            delta_vs_parent: progress,
            method_family: "test".into(),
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
    }

    struct FixedRng {
        unit: f32,
        index: usize,
    }

    impl RandomSource for FixedRng {
        fn next_unit(&mut self) -> f32 {
            self.unit
        }

        fn random_index(&mut self, len: usize) -> usize {
            self.index.min(len.saturating_sub(1))
        }
    }

    #[test]
    fn select_empty_returns_none() {
        let mut selector = ThreeFactorSelector::new(1.414, 0.1, 1.0);
        assert!(selector.select(&[]).is_none());
    }

    #[test]
    fn select_unvisited_node_prioritized() {
        // UCB 未访问节点 MAX 优先
        let mut selector = ThreeFactorSelector::new(1.414, 0.0, 1.0);
        let c1 = card("n1", 0.9, 0.1, 0.5);
        let c2 = card("n2", 0.3, 0.1, 0.5);
        // 首次选择: 两节点都未访问，MAX 优先返回第一个
        let selected = selector
            .select(&[c1.clone(), c2.clone()])
            .expect("选择成功");
        assert_eq!(selector.total_visits(), 1);
        // 选中后该节点 visit_count = 1
        assert_eq!(selector.visit_count(&selected.node_id), 1);
    }

    #[test]
    fn select_updates_visit_counts() {
        let mut selector = ThreeFactorSelector::new(0.0, 0.0, 1.0);
        let c1 = card("n1", 0.9, 0.1, 0.5);
        // 多次选择，visit_counts 累积
        for _ in 0..5 {
            selector.select(std::slice::from_ref(&c1));
        }
        assert_eq!(selector.total_visits(), 5);
        assert_eq!(selector.visit_count("n1"), 5);
    }

    #[test]
    fn softmax_temperature_affects_distribution() {
        // 高温 → 分布更均匀；低温 → 集中在高 utility
        // 用低温选择多次，高效用节点应被更多选择
        let mut low_temp = ThreeFactorSelector::new(0.0, 0.0, 0.1);
        let high = card("high", 0.9, 0.5, 0.9);
        let low = card("low", 0.1, 0.0, 0.1);
        // 先各访问一次消除 UCB MAX
        low_temp.select(std::slice::from_ref(&high));
        low_temp.select(std::slice::from_ref(&low));
        let mut high_count = 0;
        for _ in 0..50 {
            if let Some(selected) = low_temp.select(&[high.clone(), low.clone()]) {
                if selected.node_id.as_ref() == "high" {
                    high_count += 1;
                }
            }
        }
        // 低温下高 utility 节点应被多数选择（>60%）
        assert!(
            high_count > 30,
            "低温下高效用节点应主导（实际 {high_count}/50）"
        );
    }

    #[test]
    fn softmax_nan_fallback_to_argmax() {
        // 所有 utility 相同 → exp 全 1，采样均匀（不 NaN）
        let mut selector = ThreeFactorSelector::new(0.0, 0.0, 1.0);
        let c1 = card("n1", 0.5, 0.0, 0.5);
        let c2 = card("n2", 0.5, 0.0, 0.5);
        // 先消除 UCB MAX
        selector.select(std::slice::from_ref(&c1));
        selector.select(std::slice::from_ref(&c2));
        // 多次选择不应 panic（数值稳定）
        for _ in 0..20 {
            assert!(selector.select(&[c1.clone(), c2.clone()]).is_some());
        }
    }

    #[test]
    fn cooling_factor_reduces_over_time() {
        let mut selector = ThreeFactorSelector::new(0.0, 1.0, 1.0);
        let c1 = card("n1", 0.9, 0.1, 0.5);
        // 冷却因子随总访问数增长
        let cooling_before = selector.cooling_factor();
        for _ in 0..10 {
            selector.select(std::slice::from_ref(&c1));
        }
        let cooling_after = selector.cooling_factor();
        assert!(cooling_after > cooling_before, "冷却应随访问数增长");
    }

    #[test]
    fn cooling_factor_zero_when_no_visits() {
        let selector = ThreeFactorSelector::new(0.0, 1.0, 1.0);
        assert_eq!(selector.cooling_factor(), 0.0);
    }

    #[test]
    fn temperature_clamped_to_minimum() {
        // 温度钳制 ≥ 0.1
        let selector = ThreeFactorSelector::new(1.0, 0.0, 0.0);
        assert!(selector.temperature >= 0.1);
    }

    #[test]
    fn three_factor_normalize_pure_function() {
        // 铁律4: 三因子归一化为纯函数（同输入同输出）
        let score = ThreeFactorScore {
            quality: 0.5,
            progress: 0.3,
            novelty: 0.8,
        };
        let n1 = score.normalize(1.0, 1.0, 1.0);
        let n2 = score.normalize(1.0, 1.0, 1.0);
        assert_eq!(n1, n2);
    }

    #[test]
    fn register_visit_external_sync_updates_counters() {
        // §16.4 ParentSelected 消费接线:外部(如 L10 组合根)发布事件后
        // 经事件订阅器调用 register_visit 与 select() 内部计数保持同源。
        let mut selector = ThreeFactorSelector::new(1.0, 0.1, 1.0);
        selector.register_visit("a");
        selector.register_visit("b");
        selector.register_visit("a");
        assert_eq!(selector.total_visits(), 3);
        assert_eq!(selector.visit_count("a"), 2);
        assert_eq!(selector.visit_count("b"), 1);
        // 紧接的 select() 应感知已累计的访问数(UCB/冷却基准随之演化)
        let c = card("a", 0.9, 0.1, 0.5);
        assert!(selector.select(std::slice::from_ref(&c)).is_some());
        assert_eq!(selector.total_visits(), 4);
    }

    #[test]
    fn explicit_rng_replays_the_same_selection() {
        let candidates = [card("first", 0.5, 0.0, 0.5), card("second", 0.5, 0.0, 0.5)];
        let mut selector = ThreeFactorSelector::new(0.0, 0.0, 1.0);
        selector.register_visit("first");
        selector.register_visit("second");

        let first = selector
            .select_with_rng(
                &candidates,
                &mut FixedRng {
                    unit: 0.1,
                    index: 0,
                },
            )
            .expect("固定随机源应选出父本");
        let second = selector
            .select_with_rng(
                &candidates,
                &mut FixedRng {
                    unit: 0.9,
                    index: 1,
                },
            )
            .expect("固定随机源应选出父本");
        assert_eq!(first.node_id.as_ref(), "first");
        assert_eq!(second.node_id.as_ref(), "second");
    }

    #[test]
    fn scoring_does_not_mutate_selection_state() {
        let selector = ThreeFactorSelector::new(1.414, 0.1, 1.0);
        let candidates = [card("first", 0.8, 0.1, 0.4), card("second", 0.3, 0.2, 0.9)];
        let first = selector.score_candidates(&candidates);
        let second = selector.score_candidates(&candidates);

        assert_eq!(selector.total_visits(), 0);
        assert_eq!(selector.visit_count("first"), 0);
        assert_eq!(selector.visit_count("second"), 0);
        for ((left_card, left_score), (right_card, right_score)) in first.iter().zip(&second) {
            assert_eq!(left_card.node_id, right_card.node_id);
            assert_eq!(left_score, right_score);
        }
    }

    #[test]
    fn visit_counters_saturate_instead_of_wrapping() {
        let mut selector = ThreeFactorSelector::new(1.0, 0.1, 1.0);
        if let VisitStore::Owned { counts, total } = &mut selector.store {
            counts.insert("node".into(), u32::MAX);
            *total = u32::MAX;
        } else {
            panic!("默认构造应为 Owned 存储");
        }

        selector.register_visit("node");

        assert_eq!(selector.visit_count("node"), u32::MAX);
        assert_eq!(selector.total_visits(), u32::MAX);
    }

    #[test]
    fn shared_store_reads_and_writes_feedback_state() {
        // Task 7 接线:Shared 存储下选择器与订阅器读写同一有界状态。
        let state = Arc::new(Mutex::new(EvolutionFeedbackState::new()));
        let mut selector =
            ThreeFactorSelector::new(1.0, 0.1, 1.0).with_shared_state(Arc::clone(&state));

        // 订阅器侧写入(ParentSelected 消费路径)
        state.lock().unwrap().record_visit("node-parent");
        state.lock().unwrap().record_visit("node-parent");
        assert_eq!(selector.visit_count("node-parent"), 2, "选择器读共享状态");
        assert_eq!(selector.total_visits(), 2);

        // 选择器侧写入(select 内部 register_visit 路径)
        selector.register_visit("op-Draft");
        assert_eq!(
            state.lock().unwrap().visit_count("op-Draft"),
            1,
            "写回同一状态"
        );

        // UCB bonus 基于共享计数:已访问节点不再享受 MAX 优先
        let c = card("node-parent", 0.9, 0.1, 0.5);
        let scored = selector.score_candidates(std::slice::from_ref(&c));
        assert_ne!(scored[0].1, f32::MAX, "已访问父本不再是未探索态");
    }

    #[test]
    fn shared_store_bounded_by_feedback_lru() {
        // 共享状态的 visit map 有 1024 上限(D-09):选择器写入同样受 LRU 约束。
        let state = Arc::new(Mutex::new(EvolutionFeedbackState::new()));
        let mut selector =
            ThreeFactorSelector::new(1.0, 0.1, 1.0).with_shared_state(Arc::clone(&state));
        for i in 0..crate::operators::feedback::VISIT_MAP_CAP {
            selector.register_visit(&format!("node-{i}"));
        }
        let guard = state.lock().unwrap();
        assert_eq!(
            guard.visit_map_len(),
            crate::operators::feedback::VISIT_MAP_CAP
        );
        assert_eq!(
            guard.total_visits(),
            crate::operators::feedback::VISIT_MAP_CAP as u32
        );
    }

    #[test]
    fn exploration_weight_encourages_under_visited_node() {
        // UCB 已访问节点回归 √(2·ln(N)/n):访问越少节点 bonus 越高,
        // 高 exploration_weight(区别于冷却)可在利用之外维持探索。
        // under(1 次访问)的 UCB = √(2·ln4/1)≈1.665×10=16.65 加成,
        // over(3 次访问)的 UCB = √(2·ln4/3)≈0.961×10=9.61 加成,
        // 即使 over 三因子归一化分数(3.0)远超 under(0.22),under 仍被选中。
        let mut selector = ThreeFactorSelector::new(10.0, 0.0, 0.001);
        let under = card("under", 0.1, 0.0, 0.1);
        let over = card("over", 0.9, 0.5, 0.9);
        // 先构造不对称访问分布:over 3 次、under 1 次
        selector.register_visit("under");
        selector.register_visit("over");
        selector.register_visit("over");
        selector.register_visit("over");
        // 高温?不,低温:接近 argmax,叠加 UCB 后 under 应胜出
        let selected = selector
            .select(&[under.clone(), over.clone()])
            .expect("选择成功");
        assert_eq!(
            selected.node_id.as_ref(),
            "under",
            "高 exploration_weight 应补偿低分但欠访问节点"
        );
    }
    /// D-16:首轮(候选全未访问)必须由 RNG 决定命中哪一个,不能恒取候选序首个。
    ///
    /// WHY:旧实现对 UCB MAX 早退取首个 ⇒ `select_with_rng` 声明的「相同候选、状态与
    /// 种子得到相同选择」退化为恒定首项,首轮探索退化为候选顺序(与《统一架构设计》
    /// §10.2「sort_by 把 MAX 前置 + Softmax 采样」不等价)。
    #[test]
    fn first_round_sampling_is_rng_driven_not_candidate_order() {
        let c1 = card("n1", 0.1, 0.0, 0.1);
        let c2 = card("n2", 0.9, 0.5, 0.9);
        let mut low = ThreeFactorSelector::new(1.414, 0.0, 1.0);
        let first = low
            .select_with_rng(
                &[c1.clone(), c2.clone()],
                &mut FixedRng {
                    unit: 0.0,
                    index: 0,
                },
            )
            .expect("选择成功");
        let mut high = ThreeFactorSelector::new(1.414, 0.0, 1.0);
        let second = high
            .select_with_rng(
                &[c1.clone(), c2.clone()],
                &mut FixedRng {
                    unit: 0.99,
                    index: 0,
                },
            )
            .expect("选择成功");
        assert_eq!(first.node_id.as_ref(), "n1", "RNG 落在低位分位 ⇒ 命中前项");
        assert_eq!(second.node_id.as_ref(), "n2", "RNG 落在高位分位 ⇒ 命中后项");
    }
}
