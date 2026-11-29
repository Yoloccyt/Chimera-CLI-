//! 形式化属性定义框架 — FormalVerifier L4 骨架的基础类型
//!
//! 对应架构层: L0 Contracts（纯类型定义，零逻辑）
//! 对应 ADR: ADR-033（L0 nexus-contracts 契约层）
//!
//! # 设计决策(WHY)
//!
//! - **纯类型 + 受控纯逻辑**（ADR-033 例外，已登记于 `lib.rs` 的
//!   `ADR_033_EXCEPTION_MODULES`）: 跨层共享类型 + 本文件内的结果归并（`collect_results`）
//!   与置信度分档（`from_result_with_auto_confidence`）；形式化验证的**实际执行**逻辑
//!   分布于各 owner crate 的 formal 模块（7 个验证器，聚合裁决在 L5 进化侧），本文件不承载。
//!   刻意不点名上层实现符号——对方更名即此句漂移（ADR-217 D-38 的文档面纪律）。
//! - **消费层**: 各 owner crate 的 formal 验证器 / L6 omega-learner
//!   （进化闭环中查询验证结果）/ L8 parliament（审议时参考属性满足状态）
//! - **属性类别封闭枚举**: 当前四类属性覆盖 GSOE 谱系、AEGIS 单调性、
//!   Parliament 共识、通用不变量；新增类别需扩展枚举并同步验证器
//! - **验证性质(C2,2026-09-04 口径诚实化)**: 现实实现为 proptest 统计性验证
//!   (见 `VerificationMethod::PropTest` 与 `VerificationResult::Satisfied`
//!   的 `samples_tested`),非数学证明——R2 解冻治理引用本框架时按统计置信度解读

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// 形式化属性类别 — 验证器按类别分派验证策略
///
/// WHY 封闭枚举而非字符串标签: 类别集合决定验证策略的分派路径，
/// 枚举提供编译期穷尽检查（`match` 必须覆盖所有变体），避免消费层
/// 字符串模糊匹配导致的遗漏。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PropertyCategory {
    /// 谱系完整性 — GSOE 谱系图必须保持 DAG 性质（无环、祖先闭包收敛）
    LineageIntegrity,
    /// 评分单调性 — AEGIS Critic 适应度→评分映射单调不减
    ScoreMonotonicity,
    /// 共识安全性 — Parliament 否决权不可被多数票覆盖（安全阀性质）
    ConsensusSafety,
    /// 不变量保持 — 通用不变量在状态转换后仍成立
    InvariantPreservation,
}

/// 验证方法 — 属性验证采用的技术手段
///
/// WHY 区分方法: 不同方法的可信度与成本差异显著；
/// PropTest 提供统计置信度，ManualProof 提供数学确定性，
/// Hybrid 结合两者优势（先 proptest 快速排除，再手动证明剩余路径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationMethod {
    /// proptest 属性测试 — 基于随机生成的统计验证
    PropTest,
    /// 手动证明 — 基于逻辑推理的确定性验证
    ManualProof,
    /// 混合方式 — proptest 快速排除 + 手动证明剩余路径
    Hybrid,
}

/// 验证结果 — 单次形式化验证的输出
///
/// # 语义
///
/// - `Satisfied`: 属性在采样范围内全部满足（`samples_tested` 记录采样数）
/// - `Violated`: 发现反例，属性被违反（`counterexample` 描述反例细节）
/// - `Skipped`: 验证因前置条件不满足而跳过（`reason` 说明跳过原因）
///
/// WHY 携带 `samples_tested`: proptest 结果为统计性质，
/// 消费方需知晓采样规模以评估置信度（100 次 vs 10000 次差异显著）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationResult {
    /// 验证通过 — 属性在 `samples_tested` 次采样中全部满足
    Satisfied {
        /// 采样测试次数
        samples_tested: u64,
    },
    /// 验证失败 — 发现反例
    Violated {
        /// 反例描述（人类可读，供调试与审计）
        counterexample: String,
        /// 采样测试次数（发现反例前已通过的采样数）
        samples_tested: u64,
    },
    /// 验证跳过 — 前置条件不满足
    Skipped {
        /// 跳过原因（如 "依赖模块未就绪" 或 "属性类别不适用"）
        reason: String,
    },
}

/// 带证据强度的验证结果 — 用于报告与审计
///
/// WHY 新增此结构：当前 VerificationResult 仅有三态，缺少置信度信息；
/// 后续报告模块需展示"多少样本测试后通过"以及统计置信度。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifiedWithStrength {
    /// 验证结果三态
    pub result: VerificationResult,
    /// 置信度 (0.0~1.0)，样本量越大 confidence 越高
    pub confidence: f32,
    /// 证据数量（采样总数）
    pub evidence_count: usize,
}

impl VerifiedWithStrength {
    /// 构造带置信度的验证结果
    pub fn new(result: VerificationResult, confidence: f32, evidence_count: usize) -> Self {
        Self {
            result,
            confidence,
            evidence_count,
        }
    }

    /// 从 VerificationResult 构造（置信度基于样本数自动计算）
    ///
    /// WHY 自动计算：根据经验公式 confidence = min(1.0, samples_tested / 1000.0)
    /// 即 1000 次采样对应 100% 置信度，500 次对应 50%，以此类推。
    #[must_use]
    pub fn from_result_with_auto_confidence(result: VerificationResult) -> Self {
        let samples = match &result {
            VerificationResult::Satisfied { samples_tested } => *samples_tested as usize,
            VerificationResult::Violated { samples_tested, .. } => *samples_tested as usize,
            VerificationResult::Skipped { .. } => 0,
        };
        let confidence = (samples as f32 / 1000.0).min(1.0);
        Self::new(result, confidence, samples)
    }
}

impl VerificationResult {
    /// 验证是否通过（`Satisfied` 变体返回 `true`）
    #[must_use]
    pub fn is_satisfied(&self) -> bool {
        matches!(self, Self::Satisfied { .. })
    }

    /// 验证是否失败（`Violated` 变体返回 `true`）
    #[must_use]
    pub fn is_violated(&self) -> bool {
        matches!(self, Self::Violated { .. })
    }

    /// 验证是否被跳过（`Skipped` 变体返回 `true`）
    #[must_use]
    pub fn is_skipped(&self) -> bool {
        matches!(self, Self::Skipped { .. })
    }
}

/// 不变量规格 — 定义单个形式化不变量的元数据
///
/// # 核心语义
///
/// - `id`: 不变量唯一标识（建议 "inv-" 前缀 + kebab-case）
/// - `description`: 人类可读的自然语言描述
/// - `category`: 属性类别（决定 FormalVerifier 分派哪种验证策略）
/// - `owner_crate`: 不变量所属的 crate（验证逻辑的实现位置）
/// - `verification_method`: 验证方法（proptest / manual / hybrid）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantSpec {
    /// 不变量唯一标识（建议 "inv-" 前缀 + kebab-case）
    pub id: String,
    /// 人类可读描述（自然语言，供开发者与审计员阅读）
    pub description: String,
    /// 属性类别（决定验证策略分派）
    pub category: PropertyCategory,
    /// 所属 crate（验证逻辑的实现位置，如 "gsoe-evolution"）
    pub owner_crate: String,
    /// 验证方法（proptest / manual / hybrid）
    pub verification_method: VerificationMethod,
}

impl InvariantSpec {
    /// 构造不变量规格
    pub fn new(
        id: impl Into<String>,
        description: impl Into<String>,
        category: PropertyCategory,
        owner_crate: impl Into<String>,
        verification_method: VerificationMethod,
    ) -> Self {
        Self {
            id: id.into(),
            description: description.into(),
            category,
            owner_crate: owner_crate.into(),
            verification_method,
        }
    }
}

/// 形式化验证结果提供者 trait（仅测试夹具；生产必须使用候选绑定证据）
#[cfg(test)]
pub trait FormalResultProvider {
    /// 收集单个属性的验证结果（返回属性名 + 验证结果）
    fn collect_results(&self) -> Vec<(FormalPropertyId, VerificationResult)>;
}

/// 空实现 — 仅供测试证明无观测数据会被严格门禁拒绝。
#[cfg(test)]
#[derive(Debug, Default)]
pub struct EmptyFormalProvider;

#[cfg(test)]
impl FormalResultProvider for EmptyFormalProvider {
    fn collect_results(&self) -> Vec<(FormalPropertyId, VerificationResult)> {
        vec![
            (
                FormalPropertyId::LineageDag,
                VerificationResult::Skipped {
                    reason: "no data".into(),
                },
            ),
            (
                FormalPropertyId::CriticMonotonicity,
                VerificationResult::Skipped {
                    reason: "no data".into(),
                },
            ),
            (
                FormalPropertyId::PreferenceConsistency,
                VerificationResult::Skipped {
                    reason: "no data".into(),
                },
            ),
            (
                FormalPropertyId::CausalConsistency,
                VerificationResult::Skipped {
                    reason: "no data".into(),
                },
            ),
            (
                FormalPropertyId::LearningMonotonicity,
                VerificationResult::Skipped {
                    reason: "no data".into(),
                },
            ),
            (
                FormalPropertyId::DecayConsistency,
                VerificationResult::Skipped {
                    reason: "no data".into(),
                },
            ),
            (
                FormalPropertyId::InvariantClosure,
                VerificationResult::Skipped {
                    reason: "no data".into(),
                },
            ),
        ]
    }
}

/// 七属性注册表的封闭标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FormalPropertyId {
    /// 谱系图保持 DAG。
    LineageDag,
    /// Critic 评分满足单调性与反奖励黑客约束。
    CriticMonotonicity,
    /// 偏好关系满足非对称与传递闭包。
    PreferenceConsistency,
    /// 事件因果顺序一致。
    CausalConsistency,
    /// 学习步数与奖励趋势满足单调约束。
    LearningMonotonicity,
    /// 能力衰减方向与边界一致。
    DecayConsistency,
    /// 不变量前置闭包与终端锚点成立。
    InvariantClosure,
}

impl std::fmt::Display for FormalPropertyId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FormalPropertyId {
    /// 稳定注册顺序，同时是 Strict 策略的完整集合。
    pub const ALL: [Self; 7] = [
        Self::LineageDag,
        Self::CriticMonotonicity,
        Self::PreferenceConsistency,
        Self::CausalConsistency,
        Self::LearningMonotonicity,
        Self::DecayConsistency,
        Self::InvariantClosure,
    ];

    /// 审计与序列化使用的稳定标识。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LineageDag => "lineage-dag",
            Self::CriticMonotonicity => "critic-monotonicity",
            Self::PreferenceConsistency => "preference-consistency",
            Self::CausalConsistency => "causal-consistency",
            Self::LearningMonotonicity => "learning-monotonicity",
            Self::DecayConsistency => "decay-consistency",
            Self::InvariantClosure => "invariant-closure",
        }
    }
}

/// 一次进化提议的稳定标识。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ProposalId(String);

impl ProposalId {
    /// 构造提议标识；空标识没有审计意义。
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 读取稳定字符串标识。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 候选策略规范化字节的 SHA-256 摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CandidateDigest([u8; 32]);

impl CandidateDigest {
    /// 构造 32 字节候选摘要。
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// 读取摘要字节。
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// 提议生成时消费的信号快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalCounts {
    /// 待处理议会共识信号数。
    pub consensus: u32,
    /// 待处理红队审计信号数。
    pub red_team: u32,
}

/// 把形式化证据绑定到唯一候选与引擎状态快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceBinding {
    /// 本次提议标识。
    pub proposal_id: ProposalId,
    /// 候选策略摘要。
    pub candidate_digest: CandidateDigest,
    /// 提议前的引擎世代。
    pub base_generation: u64,
    /// 提议时的信号计数快照。
    pub signal_counts: SignalCounts,
}

impl EvidenceBinding {
    /// 构造完整证据绑定。
    pub const fn new(
        proposal_id: ProposalId,
        candidate_digest: CandidateDigest,
        base_generation: u64,
        signal_counts: SignalCounts,
    ) -> Self {
        Self {
            proposal_id,
            candidate_digest,
            base_generation,
            signal_counts,
        }
    }
}

/// 一次进化提交的形式化证据集合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormalEvidence {
    binding: EvidenceBinding,
    // 保留输入顺序与重复项，严格校验才能观察并拒绝重复证据。
    results: Vec<(FormalPropertyId, VerificationResult)>,
}

/// 证据构造或校验失败。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormalEvidenceError {
    /// 同一属性被重复提交。
    #[error("duplicate formal property: {0}")]
    Duplicate(FormalPropertyId),
    /// 缺少一个或多个注册属性。
    #[error("missing formal properties: {properties:?}")]
    Missing {
        /// 缺失的属性集合。
        properties: Vec<FormalPropertyId>,
    },
    /// Satisfied 结果没有实际采样证据。
    #[error("zero samples for satisfied property: {0}")]
    ZeroSamples(FormalPropertyId),
    /// Strict 策略不接受跳过证据。
    #[error("skipped formal property: {0}")]
    Skipped(FormalPropertyId),
    /// 形式化属性被违反。
    #[error("violated formal property {property}: {counterexample}")]
    Violated {
        /// 被违反的属性。
        property: FormalPropertyId,
        /// 验证器反例。
        counterexample: String,
    },
}

impl FormalEvidence {
    /// 构造候选绑定证据；完整性由 [`Self::validate_strict`] 统一裁决。
    pub fn from_results(
        binding: EvidenceBinding,
        results: impl IntoIterator<Item = (FormalPropertyId, VerificationResult)>,
    ) -> Self {
        Self {
            binding,
            results: results.into_iter().collect(),
        }
    }

    /// Strict 要求七属性唯一、齐全、Violated/Skipped 拒绝且 Satisfied 样本数大于零。
    pub fn validate_strict(&self) -> Result<(), FormalEvidenceError> {
        self.validate(false)
    }

    /// Shadow 允许 Skipped，但完整性、唯一性、违规和零样本仍 fail-closed。
    pub fn validate_shadow(&self) -> Result<(), FormalEvidenceError> {
        self.validate(true)
    }

    fn validate(&self, allow_skipped: bool) -> Result<(), FormalEvidenceError> {
        let mut seen = BTreeSet::new();
        for (property, result) in &self.results {
            if !seen.insert(*property) {
                return Err(FormalEvidenceError::Duplicate(*property));
            }
            match result {
                VerificationResult::Satisfied { samples_tested: 0 } => {
                    return Err(FormalEvidenceError::ZeroSamples(*property));
                }
                VerificationResult::Skipped { .. } if !allow_skipped => {
                    return Err(FormalEvidenceError::Skipped(*property));
                }
                VerificationResult::Violated { counterexample, .. } => {
                    return Err(FormalEvidenceError::Violated {
                        property: *property,
                        counterexample: counterexample.clone(),
                    });
                }
                VerificationResult::Satisfied { .. } | VerificationResult::Skipped { .. } => {}
            }
        }
        let missing: Vec<_> = FormalPropertyId::ALL
            .into_iter()
            .filter(|property| !seen.contains(property))
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(FormalEvidenceError::Missing {
                properties: missing,
            })
        }
    }

    /// 读取证据绑定。
    #[must_use]
    pub const fn binding(&self) -> &EvidenceBinding {
        &self.binding
    }

    /// 读取单个属性的首个验证结果。
    #[must_use]
    pub fn get(&self, property: FormalPropertyId) -> Option<&VerificationResult> {
        self.results
            .iter()
            .find_map(|(candidate, result)| (*candidate == property).then_some(result))
    }

    /// 按采集顺序迭代证据，包括重复项。
    pub fn iter(&self) -> impl Iterator<Item = (FormalPropertyId, &VerificationResult)> {
        self.results
            .iter()
            .map(|(property, result)| (*property, result))
    }
}

/// 形式化属性 — 不变量规格与最近验证结果的聚合体
///
/// # 核心语义
///
/// - `spec`: 不变量的元数据规格（类别、所属 crate、验证方法等）
/// - `last_result`: 最近一次验证的结果（`None` 表示尚未执行验证）
///
/// WHY 聚合 `last_result`: FormalVerifier 在每次验证后更新此字段，
/// 消费方（Parliament 审议、omega-learner 进化决策）可直接查询最新状态，
/// 无需额外存储层。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormalProperty {
    /// 不变量规格
    pub spec: InvariantSpec,
    /// 最近验证结果（`None` = 尚未执行验证）
    pub last_result: Option<VerificationResult>,
}

impl FormalProperty {
    /// 构造形式化属性（初始无验证结果）
    pub fn new(spec: InvariantSpec) -> Self {
        Self {
            spec,
            last_result: None,
        }
    }

    /// 更新验证结果（FormalVerifier 在每次验证后调用）
    #[must_use]
    pub fn with_result(mut self, result: VerificationResult) -> Self {
        self.last_result = Some(result);
        self
    }

    /// 属性是否已验证通过
    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.last_result
            .as_ref()
            .is_some_and(VerificationResult::is_satisfied)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;

    fn binding() -> EvidenceBinding {
        EvidenceBinding::new(
            ProposalId::new("unit-proposal"),
            CandidateDigest::new([0; 32]),
            0,
            SignalCounts::default(),
        )
    }

    fn complete_evidence() -> FormalEvidence {
        FormalEvidence::from_results(
            binding(),
            FormalPropertyId::ALL.into_iter().map(|property| {
                (
                    property,
                    VerificationResult::Satisfied { samples_tested: 1 },
                )
            }),
        )
    }

    #[test]
    fn formal_property_registry_is_closed_and_stable() {
        assert_eq!(FormalPropertyId::ALL.len(), 7);
        assert_eq!(
            FormalPropertyId::ALL.map(FormalPropertyId::as_str),
            [
                "lineage-dag",
                "critic-monotonicity",
                "preference-consistency",
                "causal-consistency",
                "learning-monotonicity",
                "decay-consistency",
                "invariant-closure",
            ]
        );
        for property in FormalPropertyId::ALL {
            let json = serde_json::to_string(&property).expect("serialize property");
            assert_eq!(json, format!("\"{}\"", property.as_str()));
            assert_eq!(
                serde_json::from_str::<FormalPropertyId>(&json).expect("deserialize property"),
                property
            );
        }
        assert!(serde_json::from_str::<FormalPropertyId>("\"unknown\"").is_err());
    }

    #[test]
    fn formal_evidence_rejects_duplicate_properties() {
        let result = FormalEvidence::from_results(
            binding(),
            [
                (
                    FormalPropertyId::LineageDag,
                    VerificationResult::Satisfied { samples_tested: 1 },
                ),
                (
                    FormalPropertyId::LineageDag,
                    VerificationResult::Satisfied { samples_tested: 2 },
                ),
            ],
        );
        assert_eq!(
            result.validate_strict(),
            Err(FormalEvidenceError::Duplicate(FormalPropertyId::LineageDag))
        );
    }

    #[test]
    fn strict_evidence_requires_all_seven_properties() {
        let evidence = FormalEvidence::from_results(
            binding(),
            [(
                FormalPropertyId::LineageDag,
                VerificationResult::Satisfied { samples_tested: 1 },
            )],
        );
        assert!(matches!(
            evidence.validate_strict(),
            Err(FormalEvidenceError::Missing { properties }) if properties.len() == 6
        ));
        assert!(complete_evidence().validate_strict().is_ok());
    }

    #[test]
    fn strict_evidence_rejects_zero_sample_satisfaction() {
        let evidence = FormalEvidence::from_results(
            binding(),
            FormalPropertyId::ALL.into_iter().map(|p| {
                (
                    p,
                    VerificationResult::Satisfied {
                        samples_tested: if p == FormalPropertyId::LineageDag {
                            0
                        } else {
                            1
                        },
                    },
                )
            }),
        );
        assert_eq!(
            evidence.validate_strict(),
            Err(FormalEvidenceError::ZeroSamples(
                FormalPropertyId::LineageDag
            ))
        );
    }

    // ── PropertyCategory 测试 ──

    #[test]
    fn test_property_category_debug_clone_eq() {
        let cat = PropertyCategory::LineageIntegrity;
        let cloned = cat;
        assert_eq!(cat, cloned);
        // 确保 Debug 实现不 panic
        let debug_str = format!("{cat:?}");
        assert!(debug_str.contains("LineageIntegrity"));
    }

    #[test]
    fn test_property_category_all_variants_distinct() {
        let variants = [
            PropertyCategory::LineageIntegrity,
            PropertyCategory::ScoreMonotonicity,
            PropertyCategory::ConsensusSafety,
            PropertyCategory::InvariantPreservation,
        ];
        for (i, a) in variants.iter().enumerate() {
            for (j, b) in variants.iter().enumerate() {
                if i != j {
                    assert_ne!(a, b);
                }
            }
        }
    }

    #[test]
    fn test_property_category_serde_roundtrip() {
        let cat = PropertyCategory::ConsensusSafety;
        let json = serde_json::to_string(&cat).expect("序列化失败");
        let back: PropertyCategory = serde_json::from_str(&json).expect("反序列化失败");
        assert_eq!(cat, back);
        // snake_case 约定
        assert!(json.contains("consensus_safety"));
    }

    // ── VerificationMethod 测试 ──

    #[test]
    fn test_verification_method_debug_clone_eq() {
        let method = VerificationMethod::PropTest;
        let cloned = method;
        assert_eq!(method, cloned);
        let debug_str = format!("{method:?}");
        assert!(debug_str.contains("PropTest"));
    }

    #[test]
    fn test_verification_method_serde_roundtrip() {
        let method = VerificationMethod::Hybrid;
        let json = serde_json::to_string(&method).expect("序列化失败");
        let back: VerificationMethod = serde_json::from_str(&json).expect("反序列化失败");
        assert_eq!(method, back);
        assert!(json.contains("hybrid"));
    }

    // ── VerificationResult 测试 ──

    #[test]
    fn test_verification_result_satisfied() {
        let result = VerificationResult::Satisfied {
            samples_tested: 1000,
        };
        assert!(result.is_satisfied());
        assert!(!result.is_violated());
        assert!(!result.is_skipped());
    }

    #[test]
    fn test_verification_result_violated() {
        let result = VerificationResult::Violated {
            counterexample: "cycle detected in lineage graph".into(),
            samples_tested: 42,
        };
        assert!(!result.is_satisfied());
        assert!(result.is_violated());
        assert!(!result.is_skipped());
    }

    #[test]
    fn test_verification_result_skipped() {
        let result = VerificationResult::Skipped {
            reason: "dependency not ready".into(),
        };
        assert!(!result.is_satisfied());
        assert!(!result.is_violated());
        assert!(result.is_skipped());
    }

    #[test]
    fn test_verification_result_serde_roundtrip() {
        let satisfied = VerificationResult::Satisfied {
            samples_tested: 500,
        };
        let json = serde_json::to_string(&satisfied).expect("序列化失败");
        let back: VerificationResult = serde_json::from_str(&json).expect("反序列化失败");
        assert_eq!(satisfied, back);

        let violated = VerificationResult::Violated {
            counterexample: "monotonicity broken at x=5".into(),
            samples_tested: 100,
        };
        let json = serde_json::to_string(&violated).expect("序列化失败");
        let back: VerificationResult = serde_json::from_str(&json).expect("反序列化失败");
        assert_eq!(violated, back);
    }

    // ── InvariantSpec 测试 ──

    #[test]
    fn test_invariant_spec_construction() {
        let spec = InvariantSpec::new(
            "inv-lineage-dag",
            "谱系图必须保持 DAG 性质",
            PropertyCategory::LineageIntegrity,
            "gsoe-evolution",
            VerificationMethod::PropTest,
        );
        assert_eq!(spec.id, "inv-lineage-dag");
        assert_eq!(spec.category, PropertyCategory::LineageIntegrity);
        assert_eq!(spec.owner_crate, "gsoe-evolution");
        assert_eq!(spec.verification_method, VerificationMethod::PropTest);
    }

    #[test]
    fn test_invariant_spec_serde_roundtrip() {
        let spec = InvariantSpec::new(
            "inv-score-mono",
            "评分单调不减",
            PropertyCategory::ScoreMonotonicity,
            "gsoe-evolution",
            VerificationMethod::Hybrid,
        );
        let json = serde_json::to_string(&spec).expect("序列化失败");
        let back: InvariantSpec = serde_json::from_str(&json).expect("反序列化失败");
        assert_eq!(spec, back);
    }

    // ── FormalProperty 测试 ──

    #[test]
    fn test_formal_property_new_has_no_result() {
        let spec = InvariantSpec::new(
            "inv-test",
            "test invariant",
            PropertyCategory::InvariantPreservation,
            "test-crate",
            VerificationMethod::ManualProof,
        );
        let prop = FormalProperty::new(spec);
        assert!(prop.last_result.is_none());
        assert!(!prop.is_verified());
    }

    #[test]
    fn test_formal_property_with_satisfied_result() {
        let spec = InvariantSpec::new(
            "inv-test",
            "test invariant",
            PropertyCategory::InvariantPreservation,
            "test-crate",
            VerificationMethod::PropTest,
        );
        let prop = FormalProperty::new(spec).with_result(VerificationResult::Satisfied {
            samples_tested: 1000,
        });
        assert!(prop.is_verified());
        assert!(prop.last_result.is_some());
    }

    #[test]
    fn test_formal_property_with_violated_result_not_verified() {
        let spec = InvariantSpec::new(
            "inv-test",
            "test invariant",
            PropertyCategory::ConsensusSafety,
            "parliament",
            VerificationMethod::PropTest,
        );
        let prop = FormalProperty::new(spec).with_result(VerificationResult::Violated {
            counterexample: "veto overridden".into(),
            samples_tested: 50,
        });
        assert!(!prop.is_verified());
        assert!(prop.last_result.is_some());
    }

    #[test]
    fn test_formal_property_serde_roundtrip() {
        let spec = InvariantSpec::new(
            "inv-consensus-veto",
            "Parliament 否决权不可覆盖",
            PropertyCategory::ConsensusSafety,
            "parliament",
            VerificationMethod::ManualProof,
        );
        let prop = FormalProperty::new(spec)
            .with_result(VerificationResult::Satisfied { samples_tested: 1 });
        let json = serde_json::to_string(&prop).expect("序列化失败");
        let back: FormalProperty = serde_json::from_str(&json).expect("反序列化失败");
        assert_eq!(prop, back);
    }

    // ── Hash trait 测试（PropertyCategory / VerificationMethod 可用于 HashMap key） ──

    #[test]
    fn test_property_category_as_hashmap_key() {
        use std::collections::HashMap;
        let mut map = HashMap::new();
        map.insert(PropertyCategory::LineageIntegrity, "gsoe");
        map.insert(PropertyCategory::ConsensusSafety, "parliament");
        assert_eq!(map.get(&PropertyCategory::LineageIntegrity), Some(&"gsoe"));
        assert_eq!(
            map.get(&PropertyCategory::ConsensusSafety),
            Some(&"parliament")
        );
    }
}

// ================================================================
// proptest 属性测试 — InvariantSpec / VerificationResult / PropertyCategory 不变量
//
// 对应任务: T6-6 proptest 属性测试集成
// 验证的不变量:
// 1. InvariantSpec serde roundtrip(任意字符串输入)
// 2. VerificationResult::Satisfied serde roundtrip
// 3. VerificationResult::Violated serde roundtrip(任意字符串)
// 4. PropertyCategory Hash 一致性(相等值 → 相等 hash)
// ================================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod proptests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    /// 辅助: 将 u8 索引映射到 PropertyCategory 枚举变体
    fn category_from_idx(idx: u8) -> PropertyCategory {
        match idx % 4 {
            0 => PropertyCategory::LineageIntegrity,
            1 => PropertyCategory::ScoreMonotonicity,
            2 => PropertyCategory::ConsensusSafety,
            _ => PropertyCategory::InvariantPreservation,
        }
    }

    /// 辅助: 将 u8 索引映射到 VerificationMethod 枚举变体
    fn method_from_idx(idx: u8) -> VerificationMethod {
        match idx % 3 {
            0 => VerificationMethod::PropTest,
            1 => VerificationMethod::ManualProof,
            _ => VerificationMethod::Hybrid,
        }
    }

    fn calc_hash<T: Hash>(val: &T) -> u64 {
        let mut hasher = DefaultHasher::new();
        val.hash(&mut hasher);
        hasher.finish()
    }

    proptest! {
        /// 不变量 1: InvariantSpec JSON serde roundtrip — 任意字符串输入后
        /// 反序列化结果与原始值相等(id / description / owner_crate 字段保持)
        #[test]
        fn prop_invariant_spec_json_roundtrip(
            id in "[a-z]{1,20}",
            desc in "[A-Za-z ]{1,100}",
            cat_idx in 0u8..16u8,
            owner in "[a-z\\-]{1,30}",
            method_idx in 0u8..12u8,
        ) {
            let spec = InvariantSpec {
                id: id.clone(),
                description: desc.clone(),
                category: category_from_idx(cat_idx),
                owner_crate: owner.clone(),
                verification_method: method_from_idx(method_idx),
            };
            let json = serde_json::to_string(&spec)?;
            let parsed: InvariantSpec = serde_json::from_str(&json)?;
            prop_assert_eq!(spec.id, parsed.id);
            prop_assert_eq!(spec.description, parsed.description);
            prop_assert_eq!(spec.category, parsed.category);
            prop_assert_eq!(spec.owner_crate, parsed.owner_crate);
            prop_assert_eq!(spec.verification_method, parsed.verification_method);
        }

        /// 不变量 2: VerificationResult::Satisfied serde roundtrip —
        /// 任意 samples_tested 值经 JSON 序列化/反序列化后保持不变
        #[test]
        fn prop_verification_result_satisfied_roundtrip(
            samples in 0u64..1_000_000u64,
        ) {
            let result = VerificationResult::Satisfied { samples_tested: samples };
            let json = serde_json::to_string(&result)?;
            let parsed: VerificationResult = serde_json::from_str(&json)?;
            prop_assert!(parsed.is_satisfied());
            prop_assert_eq!(result, parsed);
        }

        /// 不变量 3: VerificationResult::Violated serde roundtrip —
        /// 任意 counterexample 字符串与 samples_tested 值保持不变
        #[test]
        fn prop_verification_result_violated_roundtrip(
            counterexample in "[A-Za-z0-9 _\\-]{1,200}",
            samples in 0u64..1_000_000u64,
        ) {
            let result = VerificationResult::Violated {
                counterexample: counterexample.clone(),
                samples_tested: samples,
            };
            let json = serde_json::to_string(&result)?;
            let parsed: VerificationResult = serde_json::from_str(&json)?;
            prop_assert!(parsed.is_violated());
            prop_assert_eq!(result, parsed);
        }

        /// 不变量 4: PropertyCategory Hash 一致性 —
        /// 相等的 PropertyCategory 值必须产生相等的 hash(HashMap key 安全性)
        #[test]
        fn prop_property_category_hash_consistency(
            idx_a in 0u8..16u8,
            idx_b in 0u8..16u8,
        ) {
            let cat_a = category_from_idx(idx_a);
            let cat_b = category_from_idx(idx_b);
            // 如果两个 category 相等,它们的 hash 必须相等
            if cat_a == cat_b {
                prop_assert_eq!(
                    calc_hash(&cat_a),
                    calc_hash(&cat_b),
                    "equal PropertyCategory values must have equal hashes"
                );
            }
        }

        /// 不变量 5: FormalProperty serde roundtrip — 含可选 last_result
        #[test]
        fn prop_formal_property_roundtrip(
            id in "[a-z]{1,20}",
            desc in "[A-Za-z ]{1,80}",
            cat_idx in 0u8..8u8,
            owner in "[a-z\\-]{1,20}",
            method_idx in 0u8..6u8,
            has_result in proptest::bool::ANY,
            samples in 0u64..10_000u64,
        ) {
            let spec = InvariantSpec {
                id,
                description: desc,
                category: category_from_idx(cat_idx),
                owner_crate: owner,
                verification_method: method_from_idx(method_idx),
            };
            let prop = if has_result {
                FormalProperty::new(spec).with_result(VerificationResult::Satisfied {
                    samples_tested: samples,
                })
            } else {
                FormalProperty::new(spec)
            };
            let json = serde_json::to_string(&prop)?;
            let parsed: FormalProperty = serde_json::from_str(&json)?;
            prop_assert_eq!(prop, parsed);
        }
    }
}
