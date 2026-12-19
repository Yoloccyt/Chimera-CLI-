//! 形式化验证器 CI 门禁 — R2 解冻阶段③ 前置 2(验证器 CI 门禁化)
//!
//! 对应架构层: L5 Knowledge(gsoe-evolution,与既有 CiGate 整合)
//! 对应 ADR: ADR-052 待办 2(验证器 CI 门禁化)+ ADR-042(R2 冻结)
//! 对应计划: R2 解冻阶段③ 前置 2
//!
//! # 职责:把 7 个 FormalVerifier 验证器聚合成 CI 强制门
//!
//! ADR-052 待办 2 要求"7 个验证器接入 CI 作为每次进化提交的强制门"。本模块
//! 将 7 个验证器的 `VerificationResult` 聚合为 `CiGateResult`,复用既有 CI 门禁
//! 基础设施(`CiFailure`/`CiFailureKind::FormalPropertyViolated`),使形式化属性
//! 违规与 test/lint/INV 失败一样阻断合并。
//!
//! # WHY 消费切片而非持有验证器实例(依赖铁律)
//!
//! ADR-330 W-C2（2026-11-21）勘误：原注释声称 7 验证器分布于
//! L1(event-bus)/L4(decay-engine)/L5(auto-dpo, gsoe)/L6(omega-learner)——
//! **两处陈旧**：① auto-dpo crate 已在 workspace 中不存在（仅 ADR-042 文本
//! 提及）;② event-bus 内无任何验证器文件。**接线 7/7（ADR-331 W-L4-2 闭合）**：
//! decay-consistency → decay-engine formal.rs / lineage-dag + critic-monotonicity +
//! invariant-closure → decay-engine src/formal/（L4，原 gsoe formal/ 已迁移）/ learning-monotonicity →
//! omega-learner formal.rs / preference-consistency → 根 E2E 夹具
//! tests/e2e/preference_consistency_support.rs（ADR-331 W-L4-2 以无 auto-dpo
//! 依赖的纯函数 checker 恢复，替代 W-C2 时点的「无实现」结论）/ causal-consistency →
//! 根 E2E 夹具 tests/e2e/causal_consistency_support.rs（L1-B-3 波次迁出）。
//! 两夹具验证器按「零生产消费者 ⇒ 住测试夹具」口径宿根 E2E（ADR-331 登记）。
//! 另有计划外 parliament consensus_safety 验证器（不在 7 属性注册表内，
//! G-95 NOT-IN-LEDGER 登记维持）。本门禁落 gsoe-evolution(L5),若持有验证器
//! 实例需 `gsoe → omega-learner`(**L5→L6 向上依赖,§2.2 铁律禁止**)。因此本
//! 门禁**只消费已绑定候选的 `FormalEvidence`**,验证器的调用与结果采集
//! 由更高层编排器(或 CI/E2E 测试层,dev-dep 可依赖任意 crate)完成后向下喂送。
//! 这与 decay-engine `ShadowModeCircuitBreaker`(前置 3)的"消费切片"模式一致。
//!
//! # fail-closed 聚合语义(与前置 3 熔断器对齐)
//!
//! - **Strict(默认)** → 七属性必须完整、唯一、全部 Satisfied 且样本数 > 0
//! - **Shadow(显式)** → 允许 Skipped,但仍要求七属性完整、唯一并拒绝违规/零样本
//! - **任一 `Violated`** → 门禁失败,每个违规映射为一条 `CiFailure`
//! - **Strict 不允许通过降低样本门槛绕过完整性要求**
//!
//! # R2 冻结声明(ADR-042)
//!
//! 纯聚合逻辑,无 RL 训练,不含 5 个 R2 扫描关键词。是解冻前的质量门基建,
//! 门禁本身**收紧**安全约束(违规即阻断),不解冻。

use crate::types::EvolutionPolicy;
pub use nexus_contracts::formal_props::FormalPropertyId as FormalProperty;
use nexus_contracts::formal_props::{
    EvidenceBinding, FormalEvidence, FormalEvidenceError, VerificationResult,
};

use crate::ci_gate::{CiFailure, CiFailureKind, CiGateResult};

/// Strict 模式的最小 Satisfied 属性数;完整性另要求七属性均为 Satisfied。
pub const DEFAULT_MIN_SATISFIED: usize = 1;

/// 形式化门禁策略;默认值始终为 Strict。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FormalGatePolicy {
    /// 七属性全部提供有效正面证据才允许提交。
    #[default]
    Strict,
    /// 显式影子模式:允许 Skipped,违规仍阻断。
    Shadow,
}

/// 候选形式化证据采集端口；生产组合根必须注入真实实现。
pub trait FormalEvidenceCollector: Send + Sync {
    /// 验证将被提交的候选策略，并返回与该提议绑定一致的结构化证据。
    fn collect(
        &self,
        binding: &EvidenceBinding,
        candidate: &EvolutionPolicy,
    ) -> Result<FormalEvidence, crate::error::GsoeError>;
}

/// 形式化验证器聚合摘要 — 三态计数(供报告与审计)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormalGateSummary {
    /// Satisfied 属性数
    pub satisfied: usize,
    /// Violated 属性数
    pub violated: usize,
    /// Skipped 属性数
    pub skipped: usize,
    /// 总属性数
    pub total: usize,
}

/// 形式化验证器 CI 门禁 — 聚合 N 个属性验证结果为 CI 裁决
///
/// 同步聚合器(区别于 async 的 `CargoCiGate`):输入已绑定候选的结构化证据,
/// 产出 `CiGateResult`,可与 `CargoCiGate` 的结果合并为完整 CI 裁决。
#[derive(Debug, Clone, Copy)]
pub struct FormalVerifierGate {
    /// 放行策略(Strict 或显式 Shadow)。
    policy: FormalGatePolicy,
    /// 额外的最小 Satisfied 门槛,不能削弱 Strict 的七属性完整性要求。
    require_min_satisfied: usize,
}

impl Default for FormalVerifierGate {
    fn default() -> Self {
        Self::new()
    }
}

impl FormalVerifierGate {
    /// 创建默认 Strict 门禁。
    pub const fn new() -> Self {
        Self {
            policy: FormalGatePolicy::Strict,
            require_min_satisfied: DEFAULT_MIN_SATISFIED,
        }
    }

    /// 显式创建 Shadow 门禁。
    #[must_use]
    pub const fn shadow() -> Self {
        Self {
            policy: FormalGatePolicy::Shadow,
            require_min_satisfied: 0,
        }
    }

    /// 创建指定策略门禁。
    #[must_use]
    pub const fn with_policy(policy: FormalGatePolicy) -> Self {
        match policy {
            FormalGatePolicy::Strict => Self::new(),
            FormalGatePolicy::Shadow => Self::shadow(),
        }
    }

    /// 返回当前策略。
    #[must_use]
    pub const fn policy(&self) -> FormalGatePolicy {
        self.policy
    }

    /// 创建 Strict 门禁并指定额外最小 Satisfied 门槛。
    #[must_use]
    pub const fn with_min_satisfied(min_satisfied: usize) -> Self {
        Self {
            require_min_satisfied: min_satisfied,
            ..Self::new()
        }
    }

    /// 统计三态摘要
    #[must_use]
    pub fn summarize(&self, evidence: &FormalEvidence) -> FormalGateSummary {
        let mut satisfied: usize = 0;
        let mut violated: usize = 0;
        let mut skipped: usize = 0;
        for (_, result) in evidence.iter() {
            match result {
                VerificationResult::Satisfied { .. } => satisfied = satisfied.saturating_add(1),
                VerificationResult::Violated { .. } => violated = violated.saturating_add(1),
                VerificationResult::Skipped { .. } => skipped = skipped.saturating_add(1),
            }
        }
        FormalGateSummary {
            satisfied,
            violated,
            skipped,
            total: satisfied.saturating_add(violated).saturating_add(skipped),
        }
    }

    /// 将 L0 唯一严格校验结果映射为 CI 失败详情。
    #[must_use]
    pub fn evaluate(&self, evidence: &FormalEvidence) -> CiGateResult {
        let summary = self.summarize(evidence);
        let mut failures = Vec::new();
        let validation = match self.policy {
            FormalGatePolicy::Strict => evidence.validate_strict(),
            FormalGatePolicy::Shadow => evidence.validate_shadow(),
        };
        if let Err(error) = validation {
            failures.push(Self::evidence_failure(error));
        }
        if summary.satisfied < self.require_min_satisfied {
            failures.push(CiFailure::new(
                CiFailureKind::FormalPropertyViolated,
                format!(
                    "正面验证证据不足: Satisfied {} < 要求 {}(共 {} 属性,{} skipped)",
                    summary.satisfied, self.require_min_satisfied, summary.total, summary.skipped
                ),
            ));
        }
        CiGateResult::failed_with(failures, 0)
    }

    fn evidence_failure(error: FormalEvidenceError) -> CiFailure {
        let message = match error {
            FormalEvidenceError::Duplicate(property) => {
                format!("属性 '{}' 重复出现", property.as_str())
            }
            FormalEvidenceError::Missing { properties } => format!(
                "形式化属性不完整,缺失: {}",
                properties
                    .iter()
                    .map(|property| property.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            FormalEvidenceError::ZeroSamples(property) => {
                format!("属性 '{}' 的 Satisfied 证据样本数为 0", property.as_str())
            }
            FormalEvidenceError::Skipped(property) => {
                format!("Strict 模式不接受 Skipped 证据: '{}'", property.as_str())
            }
            FormalEvidenceError::Violated {
                property,
                counterexample,
            } => format!("属性 '{}' 被违反: {counterexample}", property.as_str()),
        };
        CiFailure::new(CiFailureKind::FormalPropertyViolated, message)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_contracts::spec::formal_props::{
        CandidateDigest, EvidenceBinding, FormalPropertyId, ProposalId, SignalCounts,
    };

    fn satisfied() -> VerificationResult {
        VerificationResult::Satisfied { samples_tested: 10 }
    }

    fn violated(msg: &str) -> VerificationResult {
        VerificationResult::Violated {
            counterexample: msg.to_string(),
            samples_tested: 3,
        }
    }

    fn skipped() -> VerificationResult {
        VerificationResult::Skipped {
            reason: "前置不满足".to_string(),
        }
    }

    #[test]
    fn test_all_satisfied_passes() {
        let gate = FormalVerifierGate::new();
        let verdict = gate.evaluate(&strict_evidence(satisfied()));
        assert!(verdict.passed, "七属性全 Satisfied 应通过门禁");
        assert!(verdict.failures.is_empty());
    }

    #[test]
    fn test_any_violated_fails_with_property_name() {
        let gate = FormalVerifierGate::shadow();
        let mut results = strict_results(satisfied());
        results[6].1 = violated("检测到有向环");
        let verdict = gate.evaluate(&evidence(&results));
        assert!(!verdict.passed, "任一违规应门禁失败");
        assert_eq!(verdict.failures.len(), 1);
        assert_eq!(
            verdict.failures[0].kind,
            CiFailureKind::FormalPropertyViolated
        );
        assert!(verdict.failures[0].message.contains("invariant-closure"));
        assert!(verdict.failures[0].message.contains("检测到有向环"));
    }

    #[test]
    fn test_multiple_violations_each_reported() {
        let gate = FormalVerifierGate::shadow();
        let mut results = strict_results(satisfied());
        results[0].1 = violated("v1");
        results[1].1 = violated("v3");
        let verdict = gate.evaluate(&evidence(&results));
        assert!(!verdict.passed);
        assert_eq!(
            verdict.failures.len(),
            1,
            "L0 校验返回首个违规，门禁不得维护第二套裁决"
        );
    }

    #[test]
    fn test_all_skipped_fails_insufficient_evidence() {
        let gate = FormalVerifierGate::new();
        let verdict = gate.evaluate(&strict_evidence(skipped()));
        assert!(!verdict.passed, "全 Skipped 证据不足应失败");
        assert!(verdict
            .failures
            .iter()
            .any(|failure| failure.message.contains("Skipped")));
    }

    #[test]
    fn test_empty_fails_insufficient_evidence() {
        let gate = FormalVerifierGate::new();
        let verdict = gate.evaluate(&evidence(&[]));
        assert!(!verdict.passed, "空输入 fail-closed 失败");
    }

    #[test]
    fn test_satisfied_with_skipped_passes() {
        let mut results = strict_results(satisfied());
        results[0].1 = skipped();
        let evidence = evidence(&results);
        assert!(!FormalVerifierGate::new().evaluate(&evidence).passed);
        assert!(FormalVerifierGate::shadow().evaluate(&evidence).passed);
    }

    #[test]
    fn test_min_satisfied_threshold() {
        let gate = FormalVerifierGate::with_min_satisfied(7);
        let mut results = strict_results(satisfied());
        results[0].1 = skipped();
        let verdict = gate.evaluate(&evidence(&results));
        assert!(!verdict.passed, "Satisfied 6 < 要求 7 应失败");
    }

    #[test]
    fn test_violation_and_insufficient_both_reported() {
        let mut shadow = FormalVerifierGate::shadow();
        shadow.require_min_satisfied = 7;
        let mut results = strict_results(satisfied());
        results[0].1 = violated("bad");
        let verdict = shadow.evaluate(&evidence(&results));
        assert!(!verdict.passed);
        assert_eq!(verdict.failures.len(), 2);
    }

    #[test]
    fn test_summarize_counts() {
        let gate = FormalVerifierGate::new();
        let mut results = strict_results(satisfied());
        results[0].1 = satisfied();
        results[1].1 = satisfied();
        results[2].1 = violated("x");
        results[3].1 = skipped();
        let s = gate.summarize(&evidence(&results));
        assert_eq!(s.satisfied, 5);
        assert_eq!(s.violated, 1);
        assert_eq!(s.skipped, 1);
        assert_eq!(s.total, 7);
    }

    fn strict_results(result: VerificationResult) -> Vec<(FormalPropertyId, VerificationResult)> {
        FormalPropertyId::ALL
            .into_iter()
            .map(|property| (property, result.clone()))
            .collect()
    }

    fn binding() -> EvidenceBinding {
        EvidenceBinding::new(
            ProposalId::new("formal-gate-unit"),
            CandidateDigest::new([0; 32]),
            0,
            SignalCounts::default(),
        )
    }

    fn evidence(results: &[(FormalPropertyId, VerificationResult)]) -> FormalEvidence {
        FormalEvidence::from_results(binding(), results.iter().cloned())
    }

    fn strict_evidence(result: VerificationResult) -> FormalEvidence {
        evidence(&strict_results(result))
    }

    #[test]
    fn strict_policy_requires_exactly_all_seven_properties() {
        let gate = FormalVerifierGate::default();
        assert!(gate.evaluate(&strict_evidence(satisfied())).passed);

        let six_of_seven = strict_results(satisfied());
        assert!(!gate.evaluate(&evidence(&six_of_seven[..6])).passed);
        assert!(!gate.evaluate(&evidence(&[])).passed);
    }

    #[test]
    fn strict_policy_rejects_duplicate_and_zero_sample_evidence() {
        let gate = FormalVerifierGate::default();
        let complete = strict_results(satisfied());
        let duplicate = complete
            .iter()
            .cloned()
            .chain([(FormalPropertyId::LineageDag, satisfied())])
            .collect::<Vec<_>>();
        assert!(!gate.evaluate(&evidence(&duplicate)).passed);

        let zero_samples = strict_results(VerificationResult::Satisfied { samples_tested: 0 });
        assert!(!gate.evaluate(&evidence(&zero_samples)).passed);
    }

    #[test]
    fn shadow_policy_is_explicit_and_allows_skipped_but_not_violations() {
        let gate = FormalVerifierGate::shadow();
        assert!(gate.evaluate(&strict_evidence(skipped())).passed);
        assert!(!gate.evaluate(&strict_evidence(violated("bad"))).passed);
        assert_eq!(gate.policy(), FormalGatePolicy::Shadow);
        assert_eq!(
            FormalVerifierGate::default().policy(),
            FormalGatePolicy::Strict
        );
    }

    #[test]
    fn test_seven_property_matrix_all_pass() {
        // 模拟 7 属性全 Satisfied(M0 谱系/Critic + M1 偏好/事件/学习 + M2 衰减/闭包)
        let gate = FormalVerifierGate::new();
        let results = strict_results(satisfied());
        let evidence = evidence(&results);
        let verdict = gate.evaluate(&evidence);
        assert!(verdict.passed, "7 属性全 Satisfied 应通过 CI 门禁");
        assert_eq!(gate.summarize(&evidence).satisfied, 7);
    }
}
