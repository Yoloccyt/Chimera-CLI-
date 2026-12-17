//! Variant Pool — Harness 变体隔离池与规则式任务路由(polish-v2.7 P3-3)
//!
//! 对应架构层:L8 Parliament(子模块)
//! 对应 ADR:ADR-051 决策 1/2/4(落点/规则路由/池容量)
//! 对应设计源:`chimera_ultimate_polish_v2.7.md` §12.3(小米变体隔离)
//!
//! # 设计决策(WHY)
//!
//! - **池只存 VariantContract**:变体本体(HarnessSpec)在 L5 SpecRegistry,
//!   本池仅存契约引用(ADR-051 否决"双份存储"方案,单一事实源)
//! - **规则式路由非 RL**:确定性三级匹配(精确 → 兜底 → None),
//!   R2 冻结约束下路由升级须走 omega-learner 接缝 + 新 ADR
//! - **容量淘汰**:每任务类型 ≤4 变体 + 全池 ≤64,超限淘汰性能最低者
//!   (防无界增长,小米变体池经验值)

use nexus_contracts::{VariantContract, VariantId};
use tracing::debug;

use crate::error::ParliamentError;

/// 每任务类型的变体数上限(ADR-051 决策 4,小米变体池经验值)
const PER_TASK_TYPE_LIMIT: usize = 4;

/// 全池变体总数上限(ADR-051 决策 4,防无界增长)
const POOL_TOTAL_LIMIT: usize = 64;

/// 变体入池审议凭证 — 仅 L8 审议/裁决通过后可签发（字段私有，外部不可伪造）
///
/// WHY 凭证模式：将「审议通过」与「入池」在类型层面绑定，生产路径应经
/// [`VariantReview::review_with_ticket`](crate::variant_review::VariantReview::review_with_ticket)
/// 或 [`ThreeFactorAdjudicator::adjudicate_variant_with_ticket`](crate::ThreeFactorAdjudicator::adjudicate_variant_with_ticket)
/// 获取凭证后调用 [`VariantPool::register_reviewed`]。
#[derive(Clone, Debug)]
pub struct VariantAdmissionTicket {
    variant_id: VariantId,
    _private: (),
}

impl VariantAdmissionTicket {
    /// 签发入池凭证（仅限 parliament crate 内部审议/裁决器调用）
    pub(crate) fn issue(variant_id: VariantId) -> Self {
        Self {
            variant_id,
            _private: (),
        }
    }

    /// 凭证授权入池的变体标识
    pub fn variant_id(&self) -> &VariantId {
        &self.variant_id
    }
}

/// 变体隔离池 — 按任务类型隔离的变体契约集合
///
/// # 线程安全
/// 本类型无内部可变性,调用方按 parliament 既有模式以 `RwLock`/`Mutex`
/// 包装共享(与 `RoleRegistry` 同款使用方式)。
#[derive(Debug, Default)]
pub struct VariantPool {
    /// 池内变体契约(Vec 而非 HashMap:池上限 64,线性扫描开销可忽略,
    /// 且路由需按 expected_performance 比较,Vec 遍历语义更直接)
    contracts: Vec<VariantContract>,
}

impl VariantPool {
    /// 创建空变体池
    pub fn new() -> Self {
        Self::default()
    }

    /// 池内变体总数
    pub fn len(&self) -> usize {
        self.contracts.len()
    }

    /// 池是否为空
    pub fn is_empty(&self) -> bool {
        self.contracts.is_empty()
    }

    /// 按变体标识查询契约
    pub fn get(&self, id: &VariantId) -> Option<&VariantContract> {
        self.contracts.iter().find(|c| &c.variant_id == id)
    }

    /// 注册变体契约（兼容入口，免审议凭证）
    ///
    /// # 容量淘汰(ADR-051 决策 4)
    /// - 同 VariantId 重复注册 → 覆盖旧契约(幂等更新)，并照常执行桶级/全池容量检查
    /// - 任务类型桶超过 4 → 淘汰该桶内 expected_performance 最低者(同分优先保留现役)
    /// - 全池超过 64 → 淘汰全池 expected_performance 最低者
    /// - `expected_performance` 非有限(NaN/±inf) → fail-closed 拒绝入池并记录告警
    ///
    /// 生产路径请优先使用 [`Self::register_reviewed`] 并出示审议通过的
    /// [`VariantAdmissionTicket`]，确保入池变体均经 Security 否决门与多数审议。
    pub fn register(&mut self, contract: VariantContract) {
        if let Err(err) = self.try_register(contract) {
            tracing::warn!(error = %err, "变体池拒绝非法契约注册");
        }
    }

    /// 凭审议凭证注册变体契约（生产推荐入口）
    ///
    /// 校验凭证与契约 `variant_id` 一致、`expected_performance` 有限后，
    /// 委托与 [`Self::register`] 相同的统一容量淘汰逻辑（容量超限属正常淘汰，
    /// 若新变体自身性能最低则自身出局，仍返回 `Ok(())`）。
    ///
    /// # Errors
    /// - [`ParliamentError::InvalidInput`]：凭证与契约 `variant_id` 不匹配，
    ///   或 `expected_performance` 为 NaN/±inf。
    pub fn register_reviewed(
        &mut self,
        contract: VariantContract,
        ticket: VariantAdmissionTicket,
    ) -> Result<(), ParliamentError> {
        if ticket.variant_id != contract.variant_id {
            return Err(ParliamentError::InvalidInput {
                field: "variant_id",
                detail: format!(
                    "admission ticket for {} does not match contract {}",
                    ticket.variant_id, contract.variant_id
                ),
            });
        }
        self.try_register(contract)
    }

    fn try_register(&mut self, contract: VariantContract) -> Result<(), ParliamentError> {
        if !contract.expected_performance.is_finite() {
            return Err(ParliamentError::InvalidInput {
                field: "expected_performance",
                detail: format!(
                    "expected_performance must be finite, got {}",
                    contract.expected_performance
                ),
            });
        }

        let admitted_id = contract.variant_id.clone();
        // 同 ID 幂等更新：覆盖旧契约；新旧 task_types 的并集都需检查容量，
        // 防止更新把变体迁入已满桶时绕过桶上限
        let mut affected_task_types = contract.task_types.clone();
        if let Some(existing) = self
            .contracts
            .iter_mut()
            .find(|c| c.variant_id == admitted_id)
        {
            let old = std::mem::replace(existing, contract);
            affected_task_types.extend(old.task_types);
        } else {
            self.contracts.push(contract);
        }
        affected_task_types.sort_unstable();
        affected_task_types.dedup();

        // 桶级淘汰:涉及的任务类型桶逐一检查容量；若新变体在某桶自身最低，
        // 则自身出局（移除后其余桶不再超限），不会误删其他桶中更高性能的现役变体
        for task_type in &affected_task_types {
            self.evict_lowest_if_over(
                &admitted_id,
                |c| c.task_types.iter().any(|t| t == task_type),
                PER_TASK_TYPE_LIMIT,
            );
        }

        // 全池淘汰
        self.evict_lowest_if_over(&admitted_id, |_| true, POOL_TOTAL_LIMIT);
        Ok(())
    }

    /// 规则式任务路由(ADR-051 决策 2,三级匹配)
    ///
    /// 1. 精确匹配:task_types 含该类型的变体中 expected_performance 最高者
    /// 2. 兜底:task_types 为空的通用变体中 expected_performance 最高者
    /// 3. 无匹配:None(调用方沿用当前活跃 spec)
    pub fn route(&self, task_type: &str) -> Option<&VariantContract> {
        // 级别 1:精确匹配
        let exact: Vec<&VariantContract> = self
            .contracts
            .iter()
            .filter(|c| !c.task_types.is_empty() && c.matches_task_type(task_type))
            .collect();
        if !exact.is_empty() {
            return best_by_perf(exact);
        }

        // 级别 2:通用兜底
        let universal: Vec<&VariantContract> = self
            .contracts
            .iter()
            .filter(|c| c.task_types.is_empty())
            .collect();
        best_by_perf(universal)
    }

    /// 池内指定任务类型的现役最高性能(Skeptic 审议基准)
    pub fn best_performance_for(&self, task_type: &str) -> Option<f32> {
        self.contracts
            .iter()
            .filter(|c| c.matches_task_type(task_type))
            .map(|c| c.expected_performance)
            .fold(None, |acc, p| Some(acc.map_or(p, |a: f32| a.max(p))))
    }

    /// 变体隔离视图（Milestone D-1：弱模型变体隔离评估的 Rust 侧载体）
    ///
    /// 按变体 ID 标签隔离（约定：ID 含标签子串，如 "weak-qwen3.5-9b-*"），
    /// 返回匹配变体列表；不修改池本身。隔离语义：弱模型变体与强模型
    /// 变体分开评估（不交叉污染性能基线——D-1 变体隔离测试）。
    pub fn isolated(&self, tag: &str) -> Vec<&VariantContract> {
        self.contracts
            .iter()
            .filter(|c| c.variant_id.spec_name.contains(tag))
            .collect()
    }
    /// 谓词命中集合超限时，循环淘汰其中 expected_performance 最低者直至 ≤ limit
    ///
    /// 同分决胜优先淘汰本次注册的 `admitted_id`（同分新变体不挤走现役变体）；
    /// 每轮仅淘汰 1 个并重新评估，确保淘汰数恰为超出上限的部分。
    fn evict_lowest_if_over<F: Fn(&VariantContract) -> bool>(
        &mut self,
        admitted_id: &VariantId,
        pred: F,
        limit: usize,
    ) {
        loop {
            let hits: Vec<usize> = self
                .contracts
                .iter()
                .enumerate()
                .filter(|(_, c)| pred(c))
                .map(|(i, _)| i)
                .collect();
            if hits.len() <= limit {
                break;
            }
            // 找命中集合中性能最低者的池内索引（同分时本次注册者视为更小，优先出局）
            let lowest_idx = hits.iter().copied().min_by(|&a, &b| {
                let ca = &self.contracts[a];
                let cb = &self.contracts[b];
                ca.expected_performance
                    .partial_cmp(&cb.expected_performance)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        let a_is_new = &ca.variant_id == admitted_id;
                        let b_is_new = &cb.variant_id == admitted_id;
                        b_is_new.cmp(&a_is_new)
                    })
            });
            if let Some(lowest_idx) = lowest_idx {
                let evicted = self.contracts.remove(lowest_idx);
                debug!(variant = %evicted.variant_id, "变体池容量淘汰(性能最低者出局)");
            } else {
                break;
            }
        }
    }
}

/// 候选集内取性能最高者;性能相同取 spec 版本较新者(确定性决胜)
///
/// WHY 独立函数而非闭包:返回引用需显式生命周期标注('a 绑定输入切片),
/// 闭包推断会将引用限制在闭包局部作用域导致编译错误。
fn best_by_perf(candidates: Vec<&VariantContract>) -> Option<&VariantContract> {
    // 线性 Top-1（避免 sort_by O(n log n) 与中间排序开销；性能降序→spec_version 降序）
    candidates.into_iter().max_by(|a, b| {
        a.expected_performance
            .partial_cmp(&b.expected_performance)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.variant_id.spec_version.cmp(&b.variant_id.spec_version))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn contract(name: &str, version: u32, task_types: Vec<&str>, perf: f32) -> VariantContract {
        VariantContract::new(
            VariantId::new(name, version),
            task_types.into_iter().map(String::from).collect(),
            perf,
            0.1,
        )
    }

    #[test]
    fn test_route_exact_match_prefers_highest_performance() {
        let mut pool = VariantPool::new();
        pool.register(contract("s-a", 1, vec!["code_fix"], 0.7));
        pool.register(contract("s-b", 1, vec!["code_fix"], 0.9));
        pool.register(contract("s-c", 1, vec!["doc_gen"], 0.95));

        let routed = pool.route("code_fix").expect("应命中精确匹配");
        assert_eq!(routed.variant_id.spec_name, "s-b");
    }

    #[test]
    fn test_route_falls_back_to_universal_variant() {
        let mut pool = VariantPool::new();
        pool.register(contract("universal", 2, vec![], 0.6));
        pool.register(contract("specific", 1, vec!["doc_gen"], 0.9));

        // code_fix 无精确匹配 → 兜底通用变体
        let routed = pool.route("code_fix").expect("应命中通用兜底");
        assert_eq!(routed.variant_id.spec_name, "universal");
    }

    #[test]
    fn test_route_none_when_no_match() {
        let mut pool = VariantPool::new();
        pool.register(contract("specific", 1, vec!["doc_gen"], 0.9));
        assert!(pool.route("code_fix").is_none());
    }

    #[test]
    fn test_register_idempotent_update_same_id() {
        let mut pool = VariantPool::new();
        pool.register(contract("s", 1, vec!["a"], 0.5));
        pool.register(contract("s", 1, vec!["a"], 0.8));
        assert_eq!(pool.len(), 1);
        assert_eq!(
            pool.get(&VariantId::new("s", 1))
                .unwrap()
                .expected_performance,
            0.8
        );
    }

    #[test]
    fn test_per_task_type_capacity_evicts_lowest() {
        let mut pool = VariantPool::new();
        // 注册 5 个同任务类型变体(超 4 上限),性能 0.5 最低者应被淘汰
        for (i, perf) in [0.9f32, 0.8, 0.5, 0.7, 0.6].iter().enumerate() {
            pool.register(contract(&format!("s{i}"), 1, vec!["code_fix"], *perf));
        }
        assert_eq!(pool.len(), PER_TASK_TYPE_LIMIT);
        // 性能最低的 s2(0.5)被淘汰
        assert!(pool.get(&VariantId::new("s2", 1)).is_none());
        assert!(pool.get(&VariantId::new("s0", 1)).is_some());
    }

    #[test]
    fn same_id_update_runs_bucket_capacity_check() {
        let mut pool = VariantPool::new();
        for (i, perf) in [0.9f32, 0.8, 0.7, 0.6].iter().enumerate() {
            pool.register(contract(&format!("b{i}"), 1, vec!["task_b"], *perf));
        }
        pool.register(contract("mover", 1, vec!["task_a"], 0.85));

        // 同 ID 更新改挂到已满的 task_b：桶内变 5 个，必须触发容量检查淘汰 b3(0.6)，
        // 全池由 5 降为 4（b0/b1/b2 + mover）
        pool.register(contract("mover", 1, vec!["task_b"], 0.95));
        assert_eq!(
            pool.len(),
            PER_TASK_TYPE_LIMIT,
            "同 ID 更新不得绕过桶容量上限"
        );
        assert_eq!(
            pool.contracts
                .iter()
                .filter(|c| c.task_types.iter().any(|t| t == "task_b"))
                .count(),
            PER_TASK_TYPE_LIMIT
        );
        assert!(
            pool.get(&VariantId::new("b3", 1)).is_none(),
            "最低性能 b3(0.6) 应被淘汰"
        );
        assert!(pool.get(&VariantId::new("mover", 1)).is_some());

        // 原地同 ID 更新为低性能但桶仍 4 ≤ 4：不触发淘汰，mover 保留
        pool.register(contract("mover", 1, vec!["task_b"], 0.5));
        assert_eq!(pool.len(), PER_TASK_TYPE_LIMIT);
        assert!(pool.get(&VariantId::new("mover", 1)).is_some());

        // mover 先迁往 task_c，补回 b3 使 task_b 重新满员；再由 task_c 以最低性能迁入 task_b：
        // mover 自身最低被淘汰，不得挤掉 task_b 内更高性能的现役变体
        pool.register(contract("mover", 1, vec!["task_c"], 0.95));
        pool.register(contract("b3", 1, vec!["task_b"], 0.6));
        pool.register(contract("mover", 1, vec!["task_b"], 0.5));
        assert_eq!(pool.len(), PER_TASK_TYPE_LIMIT);
        assert!(pool.get(&VariantId::new("mover", 1)).is_none());
        for i in 0..4 {
            assert!(pool.get(&VariantId::new(format!("b{i}"), 1)).is_some());
        }
    }

    #[test]
    fn new_lowest_variant_does_not_evict_better_incumbents() {
        let mut pool = VariantPool::new();
        for (i, perf) in [0.9f32, 0.8, 0.7, 0.6].iter().enumerate() {
            pool.register(contract(&format!("x{i}"), 1, vec!["x"], *perf));
        }
        // 新变体跨 x/y 两桶且在 x 桶最低：自身出局，不得误删 x 桶更高性能现役
        pool.register(contract("multi", 1, vec!["x", "y"], 0.5));
        assert!(pool.get(&VariantId::new("multi", 1)).is_none());
        assert_eq!(pool.isolated("x").len(), PER_TASK_TYPE_LIMIT);
        assert_eq!(pool.len(), PER_TASK_TYPE_LIMIT);
    }

    #[test]
    fn pool_total_capacity_evicts_lowest_and_keeps_incumbents_on_tie() {
        let mut pool = VariantPool::new();
        // 16 任务类型 × 4 变体 = 64 满池；最低性能为 t0-v0(0.50)
        for t in 0..16 {
            for v in 0..4 {
                pool.register(contract(
                    &format!("t{t}-v{v}"),
                    1,
                    vec![&format!("task-{t}")],
                    0.5 + (t * 4 + v) as f32 * 0.005,
                ));
            }
        }
        assert_eq!(pool.len(), POOL_TOTAL_LIMIT);

        // 新任务类型变体且全池最低(0.40) → 自身出局，64 个现役全保留
        pool.register(contract("new-low", 1, vec!["task-new"], 0.4));
        assert_eq!(pool.len(), POOL_TOTAL_LIMIT);
        assert!(pool.get(&VariantId::new("new-low", 1)).is_none());
        assert!(pool.get(&VariantId::new("t0-v0", 1)).is_some());

        // 新任务类型变体且全池同分最低(0.50) → 同分优先淘汰新入池者，现役 t0-v0 保留
        pool.register(contract("new-tie", 1, vec!["task-new"], 0.5));
        assert_eq!(pool.len(), POOL_TOTAL_LIMIT);
        assert!(pool.get(&VariantId::new("new-tie", 1)).is_none());
        assert!(pool.get(&VariantId::new("t0-v0", 1)).is_some());

        // 新变体高性能(0.99) → 淘汰全池最低 t0-v0(0.50)，池总数仍 64
        pool.register(contract("new-high", 1, vec!["task-new"], 0.99));
        assert_eq!(pool.len(), POOL_TOTAL_LIMIT);
        assert!(pool.get(&VariantId::new("new-high", 1)).is_some());
        assert!(pool.get(&VariantId::new("t0-v0", 1)).is_none());
    }

    #[test]
    fn test_best_performance_for_task_type() {
        let mut pool = VariantPool::new();
        pool.register(contract("s-a", 1, vec!["code_fix"], 0.7));
        pool.register(contract("s-b", 1, vec![], 0.85)); // 通用变体也计入
        assert_eq!(pool.best_performance_for("code_fix"), Some(0.85));
        assert_eq!(pool.best_performance_for("unseen"), Some(0.85));
    }
}
