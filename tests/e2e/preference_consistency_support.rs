//! FormalVerifier M1 — 偏好对一致性验证器（测试夹具）
//!
//! 对应架构层: L4 FormalVerifier
//! 对应 ADR: ADR-047(M1 Property #3 偏好对一致性) / ADR-331 W-L4-2(本文件兑现)
//!
//! # 为什么住在测试侧而不是生产 crate
//!
//! 原 `PreferenceConsistencyChecker` 的宿主 auto-dpo 已随 ADR-172 退役
//! （v2.28.3-omega P0 批次），本属性此后在
//! `scripts/check_formal_property_ledger.py` 登记为 NO-CHECKER 错配，
//! 其消解出口明示「补真 checker」且须走新 ADR——本文件即 ADR-331 W-L4-2 的兑现。
//! 按 L1-B-3 波次对 causal checker 的同一口径：本 checker 的唯一消费方是
//! 根 E2E 门禁采集（`formal_verifier_gate_e2e.rs`），生产 crate 内零消费
//! ⇒ 住测试夹具，生产面零新增，验证能力补齐。
//!
//! # 为什么不依赖 auto-dpo 遗留类型
//!
//! 偏好对的**采集**（真实 DPO 偏好数据）属 RL 域，仍按 RL 开发闸门冻结；
//! 本验证器只承载偏好的**数学性质判定**（非对称性 + 传递闭包无环），
//! 输入是通用 `PreferencePair`，与采集源解耦——RL 解冻后任何采集方
//! 都能直接喂真实偏好流。

use nexus_contracts::formal_props::VerificationResult;
use std::collections::{HashMap, HashSet};

/// 单条偏好判定:`preferred` 优于 `dispreferred`(A ≻ B)
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PreferencePair {
    pub preferred: String,
    pub dispreferred: String,
}

impl PreferencePair {
    /// 构造一条 A ≻ B 判定
    pub fn new(preferred: impl Into<String>, dispreferred: impl Into<String>) -> Self {
        Self {
            preferred: preferred.into(),
            dispreferred: dispreferred.into(),
        }
    }
}

/// 偏好对一致性验证器
///
/// 所有方法为纯函数,不修改内部状态,可在 FormalVerifier 管线中并发调用。
#[derive(Debug, Default, Clone, Copy)]
pub struct PreferenceConsistencyChecker;

impl PreferenceConsistencyChecker {
    /// 创建偏好一致性验证器实例
    pub fn new() -> Self {
        Self
    }

    /// 验证偏好关系非对称:A ≻ B 与 B ≻ A 不得并存;A ≻ A 自反判定不合法
    ///
    /// # 返回
    /// - `Skipped`: 偏好集为空(无判定可验证)
    #[must_use]
    pub fn verify_preference_asymmetry(&self, pairs: &[PreferencePair]) -> VerificationResult {
        if pairs.is_empty() {
            return VerificationResult::Skipped {
                reason: "偏好集为空,无判定可验证".into(),
            };
        }

        let mut seen: HashSet<(&str, &str)> = HashSet::with_capacity(pairs.len());
        let mut violations: Vec<String> = Vec::new();
        for (i, p) in pairs.iter().enumerate() {
            if p.preferred == p.dispreferred {
                violations.push(format!(
                    "位置 {i}: 自反判定 {} ≻ {} 不合法",
                    p.preferred, p.dispreferred
                ));
                continue;
            }
            let reverse = (p.dispreferred.as_str(), p.preferred.as_str());
            if seen.contains(&reverse) {
                violations.push(format!(
                    "位置 {i}: {} ≻ {} 与既有 {} ≻ {} 双向并存(非对称违反)",
                    p.preferred, p.dispreferred, p.dispreferred, p.preferred
                ));
            }
            seen.insert((p.preferred.as_str(), p.dispreferred.as_str()));
        }

        Self::to_result(violations, pairs.len() as u64)
    }

    /// 验证偏好传递闭包无环:A ≻ B、B ≻ C ⇒ 不得出现 C ≻ … ≻ A 的回边
    ///
    /// WHY Kahn 拓扑排序而非 DFS 找环:偏好图节点数小、边稀疏,
    /// Kahn 实现无递归(无栈深风险)且能直接报出全部环成员。
    /// 自反判定(A ≻ A)不计入图——该违规由非对称性判据负责,本判据只管跨节点环。
    ///
    /// # 返回
    /// - `Skipped`: 有效偏好对 < 2(无法构成链)
    #[must_use]
    pub fn verify_preference_transitive_closure(
        &self,
        pairs: &[PreferencePair],
    ) -> VerificationResult {
        let valid: Vec<&PreferencePair> = pairs
            .iter()
            .filter(|p| p.preferred != p.dispreferred)
            .collect();
        if valid.len() < 2 {
            return VerificationResult::Skipped {
                reason: format!("有效偏好对 {} < 2,无法构成链", valid.len()),
            };
        }

        // 邻接表 + 入度表(键借用自 pairs,生命周期覆盖本函数)
        let mut adjacency: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut indegree: HashMap<&str, usize> = HashMap::new();
        let mut nodes: HashSet<&str> = HashSet::new();
        for p in &valid {
            nodes.insert(p.preferred.as_str());
            nodes.insert(p.dispreferred.as_str());
            adjacency
                .entry(p.preferred.as_str())
                .or_default()
                .push(p.dispreferred.as_str());
            *indegree.entry(p.dispreferred.as_str()).or_insert(0) += 1;
        }

        // Kahn 拓扑排序:排序覆盖全部节点 ⇔ 无环;入度残留 > 0 的节点即环成员
        let mut queue: Vec<&str> = nodes
            .iter()
            .copied()
            .filter(|n| indegree.get(*n).copied().unwrap_or(0) == 0)
            .collect();
        while let Some(node) = queue.pop() {
            if let Some(neighbors) = adjacency.get(node) {
                for next in neighbors {
                    let degree = indegree.get_mut(*next).expect("邻接边必已登记入度");
                    *degree -= 1;
                    if *degree == 0 {
                        queue.push(next);
                    }
                }
            }
        }
        let cycle_members: Vec<&str> = nodes
            .iter()
            .copied()
            .filter(|n| indegree.get(*n).copied().unwrap_or(0) > 0)
            .collect();

        let violations = if cycle_members.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "偏好传递闭包成环,环成员: {}",
                cycle_members.join(" → ")
            )]
        };
        Self::to_result(violations, valid.len() as u64)
    }

    /// 违规列表 → VerificationResult(与 causal 夹具同形的收敛逻辑)
    fn to_result(violations: Vec<String>, samples_tested: u64) -> VerificationResult {
        if violations.is_empty() {
            VerificationResult::Satisfied { samples_tested }
        } else {
            VerificationResult::Violated {
                counterexample: violations.join("; "),
                samples_tested,
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // ============================================================
    // 非对称性
    // ============================================================

    #[test]
    fn test_asymmetry_satisfied_on_acyclic_pairs() {
        let checker = PreferenceConsistencyChecker::new();
        let pairs = [
            PreferencePair::new("traj-a", "traj-b"),
            PreferencePair::new("traj-b", "traj-c"),
            PreferencePair::new("traj-a", "traj-c"),
        ];
        assert!(checker.verify_preference_asymmetry(&pairs).is_satisfied());
    }

    #[test]
    fn test_asymmetry_violated_on_bidirectional_pair() {
        let checker = PreferenceConsistencyChecker::new();
        let pairs = [PreferencePair::new("a", "b"), PreferencePair::new("b", "a")];
        match checker.verify_preference_asymmetry(&pairs) {
            VerificationResult::Violated { counterexample, .. } => {
                assert!(counterexample.contains("非对称违反"), "{counterexample}");
            }
            other => panic!("期望 Violated,实际: {other:?}"),
        }
    }

    #[test]
    fn test_asymmetry_violated_on_self_pair() {
        let checker = PreferenceConsistencyChecker::new();
        let pairs = [PreferencePair::new("a", "a")];
        match checker.verify_preference_asymmetry(&pairs) {
            VerificationResult::Violated { counterexample, .. } => {
                assert!(counterexample.contains("自反判定"), "{counterexample}");
            }
            other => panic!("期望 Violated,实际: {other:?}"),
        }
    }

    #[test]
    fn test_asymmetry_empty_skipped() {
        let checker = PreferenceConsistencyChecker::new();
        assert!(matches!(
            checker.verify_preference_asymmetry(&[]),
            VerificationResult::Skipped { .. }
        ));
    }

    // ============================================================
    // 传递闭包无环
    // ============================================================

    #[test]
    fn test_transitive_satisfied_on_chain() {
        let checker = PreferenceConsistencyChecker::new();
        // A ≻ B ≻ C ≻ D:链式偏好无环
        let pairs = [
            PreferencePair::new("a", "b"),
            PreferencePair::new("b", "c"),
            PreferencePair::new("c", "d"),
        ];
        assert!(checker
            .verify_preference_transitive_closure(&pairs)
            .is_satisfied());
    }

    #[test]
    fn test_transitive_violated_on_cycle() {
        let checker = PreferenceConsistencyChecker::new();
        // A ≻ B、B ≻ C、C ≻ A:传递闭包成环
        let pairs = [
            PreferencePair::new("a", "b"),
            PreferencePair::new("b", "c"),
            PreferencePair::new("c", "a"),
        ];
        match checker.verify_preference_transitive_closure(&pairs) {
            VerificationResult::Violated { counterexample, .. } => {
                assert!(counterexample.contains("环成员"), "{counterexample}");
            }
            other => panic!("期望 Violated,实际: {other:?}"),
        }
    }

    #[test]
    fn test_transitive_skipped_on_single_pair() {
        let checker = PreferenceConsistencyChecker::new();
        let pairs = [PreferencePair::new("a", "b")];
        assert!(matches!(
            checker.verify_preference_transitive_closure(&pairs),
            VerificationResult::Skipped { .. }
        ));
    }

    #[test]
    fn test_transitive_skipped_on_self_pairs_only() {
        // 自反判定不计入图:有效偏好对 < 2 ⇒ Skipped(该违规归非对称判据)
        let checker = PreferenceConsistencyChecker::new();
        let pairs = [PreferencePair::new("a", "a"), PreferencePair::new("b", "b")];
        assert!(matches!(
            checker.verify_preference_transitive_closure(&pairs),
            VerificationResult::Skipped { .. }
        ));
    }

    // ============================================================
    // 综合:合法偏好流双判据全满足
    // ============================================================

    #[test]
    fn test_all_checks_pass_on_legal_preference_stream() {
        let checker = PreferenceConsistencyChecker::new();
        let pairs = [
            PreferencePair::new("traj-9", "traj-3"),
            PreferencePair::new("traj-3", "traj-1"),
            PreferencePair::new("traj-9", "traj-1"),
        ];
        assert!(checker.verify_preference_asymmetry(&pairs).is_satisfied());
        assert!(checker
            .verify_preference_transitive_closure(&pairs)
            .is_satisfied());
    }
}
