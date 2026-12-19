//! EvolutionSnapshot — GSOE 核心状态的持久化快照 schema(计划 §3.7,Task 6 / D-07)
//!
//! # 职责
//!
//! 定义独立 SQLite 状态库(`~/.chimera/gsoe/state.db`)中唯一快照行
//! (`state` 表)的载荷结构。快照覆盖进化编排器的全部可变状态:
//!
//! - 引擎核心:`policy` / `generation` / `signal_counts`
//! - SpecRegistry 谱系:`specs`(扁平化,append-only)+ `active` 指针
//! - 通道 B 显著性:`significance`(回归 streak + 观测次数)
//! - Ω₉ 历史最佳:`best_checkpoints`
//! - RTL Shadow 影子统计:`rtl_shadow`(仅留档,见下)
//!
//! # 刻意的排除项(WHY)
//!
//! - **pending proposal 不持久化**:重启后必须重新 propose/collect,
//!   防止陈旧 proposal token 跨重启重放(绑定校验虽会拒绝,但失效 token
//!   不应获得第二次验证机会)。
//! - **registry candidate 不持久化**:候选绑定的 CI 证据物化在临时工作区,
//!   重启后证据指纹必然漂移;persist 它只会留下必然失败的 promote 入口。
//!   候选须以新鲜证据重新 set_candidate。
//!
//! # RTL Shadow 只留档、不重 hydrate(WHY)
//!
//! `rtl_shadow` 字段持续写入(会话内留档:行随快照落盘,但重启后不重放进
//! `AsyncFeedbackCollector`:影子统计的 EWMA 先验无法从聚合行精确还原
//! (损失函数不可逆),近似重放会污染议会审阅数据;且 RTL Shadow 是纯观测
//! 面(R2 红线:转正须议会审批 ADR-142),无任何安全门依赖它,重启清零
//! 只损失周度报告的连续性。待 rtl_shadow 提供显式 restore API 后补齐。
//!
//! # 预算上限(计划 Assumption 3 首版值,待真实数据校准)
//!
//! `MAX_SNAPSHOT_BYTES`(8 MiB)与 `MAX_SPEC_VERSIONS`(10_000)为
//! **显式拒绝**边界:超限返回 `GsoeStateError::BudgetExceeded`,
//! **绝不静默截断谱系**——截断会破坏谱系完整性(rollback/lineage 依赖
//! 完整 parent 链),违背 Ω₉-Preserve 与 append-only 审计语义。

use nexus_contracts::spec::formal_props::SignalCounts;
use nexus_contracts::HarnessSpec;
use serde::{Deserialize, Serialize};

use crate::types::EvolutionPolicy;

use super::store::GsoeStateError;

/// 快照字节预算 — 8 MiB(计划 Assumption 3 首版值,**待真实 `~/.chimera` 数据校准**)。
pub const MAX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;

/// spec 版本条目预算 — 10,000 条(name, version) 谱系记录(同上,待校准)。
pub const MAX_SPEC_VERSIONS: usize = 10_000;

/// 单个持久化 spec 条目 — `SpecRegistry` specs 表的扁平化形态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedSpec {
    /// spec 名称(谱系命名空间)。
    pub name: String,
    /// 版本号(name 内单调递增)。
    pub version: u32,
    /// spec 本体(不可进化面校验过的 HarnessSpec)。
    pub spec: HarnessSpec,
    /// 注册来源(`spec-registry` / `rhi-cg-channel-b` / `manual` / `ab-test`)。
    pub source: String,
}

/// SpecRegistry 谱系快照视图 — specs 扁平列表 + active 指针。
///
/// `candidates` 刻意不含(见模块文档):候选 CI 证据物化于临时目录,
/// 重启后必然漂移,持久化只会留下必然 promote 失败的陈旧入口。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RegistrySnapshot {
    /// 全部已注册 spec(扁平化,append-only)。
    pub specs: Vec<PersistedSpec>,
    /// name → 当前 active 版本号。
    pub active: std::collections::HashMap<String, u32>,
}

/// 显著性检测器持久化状态 — 通道 B 否决证据的累积器。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignificanceState {
    /// 当前连续回归次数(streak)。
    pub regression_streak: u32,
    /// 总观察运行次数(二项检验的 n 参数)。
    pub observed_runs: u32,
}

/// 历史最佳 checkpoint 持久化形态 — `CheckpointPreserver.best_checkpoints`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedCheckpoint {
    /// 任务类型(key)。
    pub task_type: String,
    /// 归一化质量分(持久化值必有限——写入侧只接受有限分数)。
    pub score: f64,
    /// 自由描述元数据。
    pub metadata: String,
}

/// RTL Shadow 影子行持久化形态(会话内留档,不重 hydrate)。
///
/// `candidate` 用字符串承载(`rtl_shadow` 的 `CandidateKind` 未派生 serde,
/// 本模块用显式映射保持该文件零改动)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersistedShadowRow {
    /// 任务类型。
    pub task_type: String,
    /// 阶段。
    pub phase: String,
    /// 候选类型(`route-preference` / `compress-threshold` / `approval-autonomy`)。
    pub candidate: String,
    /// 累计反馈数。
    pub feedback_count: u64,
    /// 累计奖励和。
    pub reward_sum: f64,
    /// 指数加权成功率先验。
    pub success_prior: f64,
}

/// 完整进化状态快照 — `state` 表单行载荷(MessagePack,rmp-serde/ADR-004)。
///
/// `revision` 为单调递增修订号,由 store 在 CAS 成功后置为
/// `expected_revision + 1`;调用方组装快照时填写的值仅作文档,
/// store 侧以 CAS 结果为准(单一写者权威)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvolutionSnapshot {
    /// 快照载荷自身的 schema 版本(独立于库迁移版本语义上同构;
    /// ≤ 当前代码 `SCHEMA_VERSION` 才可加载,大于则打开时被拒)。
    pub schema_version: u32,
    /// 修订号(store CAS 后权威值)。
    pub revision: u64,
    /// 当前进化策略。
    pub policy: EvolutionPolicy,
    /// 当前世代数。
    pub generation: u64,
    /// 待处理信号快照。
    pub signal_counts: SignalCounts,
    /// SpecRegistry 谱系(specs + active)。
    pub registry: RegistrySnapshot,
    /// 历史最佳 checkpoint(按 task_type 去重)。
    pub best_checkpoints: Vec<PersistedCheckpoint>,
    /// 通道 B 显著性累积状态。
    pub significance: SignificanceState,
    /// RTL Shadow 影子统计(仅留档)。
    pub rtl_shadow: Vec<PersistedShadowRow>,
}

impl EvolutionSnapshot {
    /// 编码为 MessagePack 字节(ADR-004),并执行预算预检。
    ///
    /// # 错误
    /// - `BudgetExceeded`:spec 版本条目数或编码字节数超限(显式拒绝,不截断)。
    /// - `Unavailable`:MessagePack 编码失败(理论上不应发生)。
    pub fn encode(&self) -> Result<Vec<u8>, GsoeStateError> {
        if self.registry.specs.len() > MAX_SPEC_VERSIONS {
            return Err(GsoeStateError::BudgetExceeded {
                limit: format!("spec versions ≤ {MAX_SPEC_VERSIONS}"),
                actual: format!("{} entries", self.registry.specs.len()),
            });
        }
        let bytes = rmp_serde::to_vec_named(self).map_err(|error| GsoeStateError::Unavailable {
            reason: format!("快照 MessagePack 编码失败: {error}"),
        })?;
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(GsoeStateError::BudgetExceeded {
                limit: format!("snapshot ≤ {MAX_SNAPSHOT_BYTES} bytes"),
                actual: format!("{} bytes", bytes.len()),
            });
        }
        Ok(bytes)
    }

    /// 从 MessagePack 字节解码快照(加载侧)。
    ///
    /// # 错误
    /// - `Unavailable`:解码失败(载荷损坏或 schema 不兼容)。
    pub fn decode(bytes: &[u8]) -> Result<Self, GsoeStateError> {
        rmp_serde::from_slice(bytes).map_err(|error| GsoeStateError::Unavailable {
            reason: format!("快照 MessagePack 解码失败: {error}"),
        })
    }
}

impl SignificanceState {
    /// 把持久化状态精确还原进 `SignificanceDetector`(纯公开 API 重放,不改 significance.rs)。
    ///
    /// 重放序列:`observed_runs - regression_streak` 次 pass(清零 streak 并累计
    /// 观测数)+ `regression_streak` 次 regression(连续累计)——最终
    /// `(regression_streak, observed_runs)` 与持久化值逐项相等(精确还原,
    /// 非近似)。u32 饱和语义与 record_* 一致,任意持久化值均安全。
    pub fn apply_to(&self, detector: &mut crate::significance::SignificanceDetector) {
        detector.reset();
        for _ in 0..self.observed_runs.saturating_sub(self.regression_streak) {
            detector.record_pass();
        }
        for _ in 0..self.regression_streak {
            detector.record_regression();
        }
    }

    /// 从检测器捕获当前状态。
    #[must_use]
    pub fn capture(detector: &crate::significance::SignificanceDetector) -> Self {
        Self {
            regression_streak: detector.regression_streak(),
            observed_runs: detector.observed_runs(),
        }
    }
}

/// RTL Shadow 候选类型的字符串映射(`CandidateKind` 未派生 serde 的显式编解码)。
fn shadow_candidate_to_string(kind: crate::rtl_shadow::CandidateKind) -> &'static str {
    match kind {
        crate::rtl_shadow::CandidateKind::RoutePreference => "route-preference",
        crate::rtl_shadow::CandidateKind::CompressThreshold => "compress-threshold",
        crate::rtl_shadow::CandidateKind::ApprovalAutonomy => "approval-autonomy",
    }
}

impl PersistedShadowRow {
    /// 从 RTL Shadow 报告行捕获持久化形态(组合根 save 专用,D-07)。
    #[must_use]
    pub fn from_shadow_row(row: &crate::rtl_shadow::ShadowRow) -> Self {
        Self {
            task_type: row.task_type.clone(),
            phase: row.phase.clone(),
            candidate: shadow_candidate_to_string(row.candidate).to_string(),
            feedback_count: row.feedback_count,
            reward_sum: row.reward_sum,
            success_prior: row.success_prior,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn sample_snapshot() -> EvolutionSnapshot {
        EvolutionSnapshot {
            schema_version: super::super::migration::SCHEMA_VERSION,
            revision: 7,
            policy: EvolutionPolicy::default(),
            generation: 3,
            signal_counts: SignalCounts {
                consensus: 1,
                red_team: 2,
            },
            registry: RegistrySnapshot::default(),
            best_checkpoints: vec![PersistedCheckpoint {
                task_type: "bugfix".into(),
                score: 0.9,
                metadata: "v1".into(),
            }],
            significance: SignificanceState {
                regression_streak: 2,
                observed_runs: 5,
            },
            rtl_shadow: vec![],
        }
    }

    #[test]
    fn encode_decode_roundtrip() {
        let snapshot = sample_snapshot();
        let bytes = snapshot.encode().expect("编码应成功");
        let decoded = EvolutionSnapshot::decode(&bytes).expect("解码应成功");
        assert_eq!(snapshot, decoded);
    }

    #[test]
    fn encode_rejects_spec_count_over_budget() {
        let mut snapshot = sample_snapshot();
        snapshot.registry.specs = (0..=MAX_SPEC_VERSIONS as u32)
            .map(|version| PersistedSpec {
                name: "overflow".into(),
                version,
                spec: nexus_contracts::HarnessSpec {
                    meta: nexus_contracts::HarnessMeta {
                        name: "overflow".into(),
                        version,
                        immutable: false,
                        parent: if version == 0 {
                            None
                        } else {
                            Some(version - 1)
                        },
                        task_type: None,
                    },
                    contracts: vec![],
                    hops: vec![],
                    retry: nexus_contracts::RetryPolicy::default(),
                    auxiliary: None,
                },
                source: "spec-registry".into(),
            })
            .collect();
        assert!(matches!(
            snapshot.encode(),
            Err(GsoeStateError::BudgetExceeded { .. })
        ));
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(matches!(
            EvolutionSnapshot::decode(&[0xde, 0xad, 0xbe]),
            Err(GsoeStateError::Unavailable { .. })
        ));
    }

    #[test]
    fn shadow_candidate_mapping_roundtrip() {
        assert_eq!(
            shadow_candidate_to_string(crate::rtl_shadow::CandidateKind::RoutePreference),
            "route-preference"
        );
        assert_eq!(
            shadow_candidate_to_string(crate::rtl_shadow::CandidateKind::CompressThreshold),
            "compress-threshold"
        );
        assert_eq!(
            shadow_candidate_to_string(crate::rtl_shadow::CandidateKind::ApprovalAutonomy),
            "approval-autonomy"
        );
    }
}
