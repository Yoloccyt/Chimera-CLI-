//! 进化引擎核心 — GsoeEvolutionEngine
//!
//! 对应架构层:L5 Knowledge
//! 对应创新点:GSOE(Guided Self-Organizing Evolution)
//!
//! # 核心流程
//! 1. 采样:基于当前策略生成一组 rollout
//! 2. 评估:计算 GRPO 组内相对优势 + 规则适应度
//! 3. 选择:按适应度排序,选取 top elite_ratio 作为精英
//! 4. 变异:基于精英参数生成新策略
//! 5. 发布:通过 EventBus 广播 GsoePolicyUpdated 事件
//!
//! # 事件订阅
//! - `ConsensusReached`:议会共识作为进化奖励,提升下次采样的 reward 基线
//! - `RedTeamAudit`:红队审计作为对抗信号,提升下次变异的 mutation_rate
//!
//! # R2 冻结声明(ADR-042)
//!
//! **冻结状态**:R2(GSOE×AutoDPO 约束 RL)路径在 FormalVerifier 落地前无条件冻结。
//!
//! - **冻结依据**:[ADR-042](docs/architecture/ADR-042-r2-freeze-before-formal-verifier.md)(2026-07-25 批准)
//! - **冻结范围**:本 crate 禁止实现 R2 约束 RL 训练路径(包括但不限于 `evolve_with_constrained_rl()` 方法、`ConstrainedRLPolicy` 类型、`train_r2_path()` 函数等)
//! - **解冻条件**:FormalVerifier 落地 + 新 ADR 评审通过 + 影子模式 2 周验证(ADR-042 决策 3)
//! - **违反处置**:自动回滚 + `NexusEvent::R2FreezeViolation` Critical 告警 + 事故复盘(ADR-042 决策 4)
//! - **关联 ADR**:[ADR-032 决策 4](docs/architecture/ADR-032-dual-channel-evaluator.md)(验证器层级跃迁路径)
//!
//! 本文件的 `evolve_once_guarded()` 是 L3 进化主路径(基于执行反馈),不在冻结范围。
//! R2 路径(GSOE×AutoDPO 约束 RL)在 FormalVerifier 落地前完全不存在于运行时。
//!
//! # 唯一安全提交(D-05/D-06)
//!
//! 公共进化入口唯一:`evolve_once_guarded`(propose → collect → 门禁 + 熔断器
//! → 同步提交)。不存在绕过 formal gate / breaker 的公共路径;提交阶段同步化,
//! 状态提交与事件发布间零 await(见 `engine/commit.rs`)。

use crate::config::GsoeConfig;
use crate::error::GsoeError;
use crate::formal_gate::FormalEvidenceCollector;
use crate::policy::fitness::evaluate_population;
use crate::policy::grpo::{compute_advantage, sample_rollouts};
use crate::policy::mutation::{apply_mutation, mutate};
use crate::types::{EvolutionPolicy, EvolutionResult, FitnessReport, GrpoRollout};
use nexus_contracts::spec::formal_props::{
    CandidateDigest, EvidenceBinding, FormalEvidence, ProposalId, SignalCounts,
};
// Task 3.10: EventMetadata 已下沉至 L0 nexus-contracts(ADR-033 扩展)
use event_bus::EventBus;
use nexus_contracts::EventMetadata;
use nexus_events::NexusEvent;
use sha2::Digest;
use tracing::debug;

// D-06/D-07:提交阶段(apply_commit 内存变更 + publish_commit_events 事件发布)
mod commit;

pub use commit::CommitReceipt;

/// GSOE 进化引擎 — GRPO 风格的在线强化学习驱动器
///
/// 维护当前进化策略、世代计数器与可选的 EventBus 连接。
/// 每次调用 `evolve_once_guarded` 执行一轮完整的
/// "采样-评估-选择-变异-门禁-提交"循环。
pub struct GsoeEvolutionEngine {
    /// 当前进化策略
    current_policy: EvolutionPolicy,
    /// 引擎配置
    config: GsoeConfig,
    /// 当前世代数(从 0 开始,每次成功提交后 +1)
    generation: u64,
    /// 可选的 EventBus 连接(用于发布 GsoePolicyUpdated 事件)
    event_bus: Option<EventBus>,
    /// 待处理的议会共识信号数(作为进化奖励加成)
    pending_consensus_count: u32,
    /// 待处理的红队审计信号数(提升 mutation_rate)
    pending_red_team_count: u32,
    /// 唯一待提交提议；新提议替换旧提议并立即使旧 token 失效。
    pending_proposal: Option<EvolutionProposal>,
    /// 进程内提议序号，确保相同策略内容也拥有不同 proposal token。
    proposal_sequence: u64,
}

struct EvolutionCandidate {
    new_policy: EvolutionPolicy,
    improvement: f32,
}

/// 可审计、可序列化的进化候选 token；字段私有以防止绕过绑定校验。
#[derive(Debug, Clone, PartialEq)]
pub struct EvolutionProposal {
    binding: EvidenceBinding,
    new_policy: EvolutionPolicy,
    improvement: f32,
}

impl EvolutionProposal {
    /// 读取候选与引擎状态的证据绑定。
    #[must_use]
    pub const fn binding(&self) -> &EvidenceBinding {
        &self.binding
    }

    /// 读取候选策略。
    #[must_use]
    pub const fn new_policy(&self) -> &EvolutionPolicy {
        &self.new_policy
    }

    /// 读取候选改进幅度。
    #[must_use]
    pub const fn improvement(&self) -> f32 {
        self.improvement
    }
}

impl GsoeEvolutionEngine {
    /// 构造进化引擎(无 EventBus 连接),非法配置显式失败
    ///
    /// D-14:配置校验失败返回 `ConfigError`/`InvalidPolicy`,不再静默回退
    /// `EvolutionPolicy::default()`——"构造成功但拿着默认策略"会把配置错误
    /// 伪装成正常进化。
    pub fn try_new(config: GsoeConfig) -> Result<Self, GsoeError> {
        config.validate()?;
        let policy = config.to_initial_policy()?;
        Ok(Self {
            current_policy: policy,
            config,
            generation: 0,
            event_bus: None,
            pending_consensus_count: 0,
            pending_red_team_count: 0,
            pending_proposal: None,
            proposal_sequence: 0,
        })
    }

    /// 构造进化引擎(带 EventBus 连接)
    ///
    /// # Panics
    /// 配置校验失败时 panic(fail-closed)。本便捷构造器保持 `-> Self` 签名
    /// (既有装配/测试调用面),因此无法传播 `Result`;非法配置属程序员错误,
    /// 必须 fail-loud 暴露,而不是静默回退——需要错误传播语义的调用方改用
    /// [`try_new`](Self::try_new)。不用 `.expect()` 以规避 expect_used lint。
    pub fn with_event_bus(config: GsoeConfig, bus: EventBus) -> Self {
        match Self::try_new(config) {
            Ok(mut engine) => {
                engine.event_bus = Some(bus);
                engine
            }
            Err(error) => panic!("GsoeConfig 校验失败,拒绝构造进化引擎(fail-closed): {error}"),
        }
    }

    /// 获取当前进化策略引用
    pub fn current_policy(&self) -> &EvolutionPolicy {
        &self.current_policy
    }

    /// 获取当前世代数
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 获取当前信号快照。
    #[must_use]
    pub const fn signal_counts(&self) -> SignalCounts {
        SignalCounts {
            consensus: self.pending_consensus_count,
            red_team: self.pending_red_team_count,
        }
    }

    /// 从持久化快照恢复引擎核心状态(D-07,组合根 hydrate 专用)。
    ///
    /// 恢复 `policy` / `generation` / `signal_counts`;**刻意不重放**
    /// `pending_proposal`(不持久化,防陈旧 token 重放)与
    /// `proposal_sequence`(token 仅进程内唯一,重启归零)。
    ///
    /// # 防御损坏库(WHY)
    /// 策略字段重新走 `EvolutionPolicy::new` 完整校验:状态库虽为本地可信
    /// 数据,但载荷损坏(磁盘位翻转/手工篡改)不应获得污染运行时的通道——
    /// 与 Task 5 `try_new` 的显式校验同一哲学(D-14)。
    pub fn restore_core_state(
        &mut self,
        policy: EvolutionPolicy,
        generation: u64,
        signal_counts: SignalCounts,
    ) -> Result<(), GsoeError> {
        EvolutionPolicy::new(
            policy.mutation_rate,
            policy.selection_pressure,
            policy.elite_ratio,
            policy.rollout_count,
        )?;
        self.current_policy = policy;
        self.generation = generation;
        self.pending_consensus_count = signal_counts.consensus;
        self.pending_red_team_count = signal_counts.red_team;
        self.pending_proposal = None;
        self.proposal_sequence = 0;
        debug!(generation, "已从持久化快照恢复引擎核心状态");
        Ok(())
    }

    /// 生成并保存唯一 pending proposal，不修改策略、世代或信号。
    pub fn propose(&mut self) -> Result<EvolutionProposal, GsoeError> {
        let EvolutionCandidate {
            new_policy,
            improvement,
        } = self.propose_evolution()?;
        let bytes = toml::to_string(&new_policy).map_err(|error| GsoeError::InvalidPolicy {
            reason: format!("候选策略无法规范化序列化: {error}"),
        })?;
        let digest = CandidateDigest::new(sha2::Sha256::digest(bytes.as_bytes()).into());
        self.proposal_sequence = self.proposal_sequence.saturating_add(1);
        let proposal = EvolutionProposal {
            binding: EvidenceBinding::new(
                ProposalId::new(format!(
                    "gsoe-{}-{}",
                    self.generation, self.proposal_sequence
                )),
                digest,
                self.generation,
                self.signal_counts(),
            ),
            new_policy,
            improvement,
        };
        self.pending_proposal = Some(proposal.clone());
        Ok(proposal)
    }

    /// 校验 token 与证据绑定后，先观察 breaker 再执行 gate，许可才提交。
    ///
    /// 成功路径:同步 apply_commit(内存变更,见 engine/commit.rs)→
    /// `publish_commit_events`(状态提交与事件发布间零 await,D-06);
    /// 拒绝路径在**任何状态变更之前**发布 Critical 审计事件,取消只会丢失留痕、
    /// 不会留下半提交状态。
    pub async fn commit(
        &mut self,
        proposal: EvolutionProposal,
        evidence: FormalEvidence,
        breaker: &mut decay_engine::ShadowModeCircuitBreaker,
        event_bus: Option<&EventBus>,
    ) -> Result<EvolutionResult, GsoeError> {
        let receipt = self
            .commit_for_persistence(proposal, evidence, breaker, event_bus)
            .await?;
        // D-06:apply_commit 与发布之间无 await,半提交窗口按构造消除。
        self.publish_commit_events(&receipt.events);
        Ok(receipt.result)
    }

    /// 持久化提交路径(D-07) — 内存变更 + 返回待发布事件,**不发布**。
    ///
    /// 供组合根(注入 `EvolutionStateStore` 时)执行严格三段序:
    /// `save(快照+events 同事务)` → [`Self::publish_commit_events`] →
    /// `mark_outbox_published`。事件先入 outbox 再发布,「状态已存、事件未发」
    /// 的崩溃窗口由至少一次重放兜底。
    ///
    /// 无 store 的调用方应改用 [`Self::commit`](内联发布,保持 D-06 零 await)。
    pub async fn commit_for_persistence(
        &mut self,
        proposal: EvolutionProposal,
        evidence: FormalEvidence,
        breaker: &mut decay_engine::ShadowModeCircuitBreaker,
        event_bus: Option<&EventBus>,
    ) -> Result<CommitReceipt, GsoeError> {
        self.validate_proposal(&proposal, &evidence)?;
        let observed: Vec<_> = evidence.iter().map(|(_, result)| result.clone()).collect();
        let breaker_verdict = breaker.observe(&observed);
        let gate = crate::formal_gate::FormalVerifierGate::default();
        let gate_verdict = gate.evaluate(&evidence);
        if !gate_verdict.passed {
            self.publish_formal_failures(&gate_verdict.failures, event_bus)
                .await;
            return Err(GsoeError::FormalVerificationRejected {
                failures: gate_verdict.failures,
            });
        }
        if let decay_engine::RlGateVerdict::Denied { reason } = breaker_verdict {
            self.publish_breaker_trip(&reason, event_bus).await;
            return Err(GsoeError::ShadowModeCircuitBroken { cause: reason });
        }
        let receipt = self.apply_commit(proposal);
        self.pending_proposal = None;
        Ok(receipt)
    }

    fn validate_proposal(
        &self,
        proposal: &EvolutionProposal,
        evidence: &FormalEvidence,
    ) -> Result<(), GsoeError> {
        let pending = self
            .pending_proposal
            .as_ref()
            .ok_or(GsoeError::StaleProposal {
                reason: "没有 pending proposal".into(),
            })?;
        let bytes =
            toml::to_string(&proposal.new_policy).map_err(|error| GsoeError::InvalidPolicy {
                reason: format!("候选策略无法规范化序列化: {error}"),
            })?;
        let digest = CandidateDigest::new(sha2::Sha256::digest(bytes.as_bytes()).into());
        if pending.binding.proposal_id != proposal.binding.proposal_id
            || pending.binding.candidate_digest != proposal.binding.candidate_digest
            || digest != proposal.binding.candidate_digest
            || evidence.binding() != &proposal.binding
            || proposal.binding.base_generation != self.generation
            || proposal.binding.signal_counts != self.signal_counts()
        {
            return Err(GsoeError::StaleProposal {
                reason: "proposal ID、候选摘要、generation、信号或证据绑定不匹配".into(),
            });
        }
        Ok(())
    }

    async fn publish_formal_failures(
        &self,
        failures: &[crate::ci_gate::CiFailure],
        event_bus: Option<&EventBus>,
    ) {
        let Some(bus) = event_bus else { return };
        for failure in failures {
            if let Err(error) = bus
                .publish_critical(NexusEvent::FormalVerificationFailed {
                    metadata: EventMetadata::new("gsoe-evolution"),
                    property: failure.kind.to_string(),
                    counterexample: failure.message.clone(),
                    generation: self.generation,
                })
                .await
            {
                tracing::warn!("FormalVerificationFailed Critical 投递失败: {error}");
            }
        }
    }

    async fn publish_breaker_trip(&self, reason: &str, event_bus: Option<&EventBus>) {
        let Some(bus) = event_bus else { return };
        if let Err(error) = bus
            .publish_critical(NexusEvent::ShadowBreakerTripped {
                metadata: EventMetadata::new("gsoe-evolution"),
                reason: reason.to_string(),
            })
            .await
        {
            tracing::warn!("ShadowBreakerTripped Critical 投递失败: {error}");
        }
    }

    /// 处理议会共识信号 — 作为进化奖励加成
    ///
    /// 收到 ConsensusReached 事件时调用,记录信号数量,
    /// 下次进化时将 consensus_count * 0.1 加到 reward 基线。
    pub fn handle_consensus_reached(&mut self) {
        self.pending_consensus_count = self.pending_consensus_count.saturating_add(1);
        debug!(
            consensus_count = self.pending_consensus_count,
            "收到议会共识信号,作为进化奖励加成"
        );
    }

    /// 处理红队审计信号 — 作为对抗进化触发器
    ///
    /// 收到 RedTeamAudit 事件时调用,记录信号数量,
    /// 下次进化时临时提升 mutation_rate(对抗进化)。
    pub fn handle_red_team_audit(&mut self) {
        self.pending_red_team_count = self.pending_red_team_count.saturating_add(1);
        debug!(
            red_team_count = self.pending_red_team_count,
            "收到红队审计信号,触发对抗进化(提升 mutation_rate)"
        );
    }

    /// 纯计算阶段(步骤 0-5):采样 → 优势 → 适应度 → 精英 → 变异 → 改进幅度
    ///
    /// 零状态变更:不递增 generation、不替换 current_policy、
    /// 不清除待处理信号、不发布事件。信号清除语义见 apply_commit。
    fn propose_evolution(&self) -> Result<EvolutionCandidate, GsoeError> {
        // ADR-042 决策 4 运行时检测:断言 R2 路径未激活
        // WHY cfg(debug_assertions) + if cfg!:在 debug build 中 panic 阻止 R2 路径激活
        // (奖励黑客风险立即生效),release build 中整段代码编译期消除无开销。
        // 配合 CI 静态扫描 + 审计检测构成三重防护。
        // `r2_path` feature 默认关闭(Cargo.toml 声明),任何启用行为会立即触发 panic。
        // 注:不用 debug_assert!(!cfg!(...))是因为 cfg! 返回编译期常量,
        // 会触发 clippy::assertions_on_constants 警告;改用 if + panic! 保留语义。
        #[cfg(debug_assertions)]
        if cfg!(feature = "r2_path") {
            panic!(
                "R2 冻结违反(ADR-042):r2_path feature 已启用,但 R2 路径在 FormalVerifier 落地前无条件冻结"
            );
        }

        // 检查世代上限(架构红线:避免无限进化消耗资源)
        if self.generation >= self.config.max_generation {
            return Err(GsoeError::MaxGenerationReached {
                max_generation: self.config.max_generation,
            });
        }

        // 步骤 0:采样(注:EvolutionTriggered 发布移至步骤 7b,保持既有
        // test_evolve_once_publishes_event 的"首事件=GsoePolicyUpdated"契约)
        let mut rollouts = self.sample_with_signals();

        // 步骤 2:计算优势 + 评估适应度
        compute_advantage(&mut rollouts);
        let fitness_reports = evaluate_population(&rollouts);

        // 步骤 3:选择精英
        let elite_reports = Self::select_elite(&fitness_reports, self.current_policy.elite_ratio);

        // 步骤 4:基于精英生成新策略
        let new_policy = self.generate_new_policy(&elite_reports)?;

        // D-14 propose 边界:候选策略二次显式校验。策略字段公开可写,变异/
        // 注入路径不能只依赖构造器;与组合根 RuntimeFormalEvidenceCollector
        // 的采集边界同语义,NaN/越界候选在成为 proposal 之前即被拒绝。
        EvolutionPolicy::new(
            new_policy.mutation_rate,
            new_policy.selection_pressure,
            new_policy.elite_ratio,
            new_policy.rollout_count,
        )?;

        // 步骤 5:计算改进幅度 —— 「新平均适应度 - 旧平均适应度」
        //
        // WHY 重新采样(ADR-359 D-4):旧实现用「同代 elite 均值 - 同代种群均值」,
        // 而 elite 是同代种群的 top-k 子集 ⇒ 其均值恒 ≥ 种群均值 ⇒ improvement
        // 恒 ≥ 0,**永远无法表达退化** ⇒ 「进化是否在变好」不可度量。
        // 此处对新旧策略各做一次同 seed 采样(纯计算,无 IO;Lcg 种子固定 ⇒ 配对
        // 比较),差值只反映策略参数差异,可正可负。
        let old_avg_fitness =
            Self::measure_policy_fitness(&self.current_policy, self.current_policy.rollout_count);
        let new_avg_fitness = Self::measure_policy_fitness(&new_policy, new_policy.rollout_count);
        let improvement = new_avg_fitness - old_avg_fitness;

        Ok(EvolutionCandidate {
            new_policy,
            improvement,
        })
    }

    /// 执行单轮进化 — **唯一公共进化入口**(D-05)
    ///
    /// 完整流程:propose(纯计算)→ collector.collect(证据采集)→ commit
    /// (绑定校验 → breaker 观测 → Strict 门禁裁决 → 同步提交 + 事件)。
    /// 不存在绕过 formal gate / breaker 的公共路径。
    pub async fn evolve_once_guarded(
        &mut self,
        collector: &dyn FormalEvidenceCollector,
        breaker: &mut decay_engine::ShadowModeCircuitBreaker,
        event_bus: Option<&EventBus>,
    ) -> Result<EvolutionResult, GsoeError> {
        let proposal = self.propose()?;
        let evidence = collector.collect(proposal.binding(), proposal.new_policy())?;
        self.commit(proposal, evidence, breaker, event_bus).await
    }

    /// 带信号加成的采样
    ///
    /// - consensus 信号:每个加 0.1 到 reward 基线(进化奖励)
    /// - red_team 信号:临时提升 mutation_rate(对抗进化)
    fn sample_with_signals(&self) -> Vec<GrpoRollout> {
        // 对抗进化:red_team 信号提升 mutation_rate
        let effective_rate = if self.pending_red_team_count > 0 {
            // 每个红队信号提升 50% mutation_rate,上限 1.0
            let boost = 1.0 + 0.5 * self.pending_red_team_count as f32;
            (self.current_policy.mutation_rate * boost).min(1.0)
        } else {
            self.current_policy.mutation_rate
        };

        let mut adjusted_policy = self.current_policy.clone();
        adjusted_policy.mutation_rate = effective_rate;

        // D-5:运行时权威源是**策略字段** `rollout_count`,不是 config 的默认值——
        // 策略字段随策略演进并被 `restore_core_state` 持久化/恢复,config 只是初始种子。
        let mut rollouts = sample_rollouts(&adjusted_policy, self.current_policy.rollout_count);

        // consensus 信号:加到 reward 基线(进化奖励)
        if self.pending_consensus_count > 0 {
            let consensus_bonus = 0.1 * self.pending_consensus_count as f32;
            for rollout in rollouts.iter_mut() {
                rollout.reward += consensus_bonus;
            }
        }

        rollouts
    }

    /// 基于精英适应度报告生成新策略
    ///
    /// 策略:对当前策略应用变异,变异幅度受精英平均置信度调制
    fn generate_new_policy(
        &self,
        elite_reports: &[FitnessReport],
    ) -> Result<EvolutionPolicy, GsoeError> {
        let mut new_policy = self.current_policy.clone();

        // 精英平均置信度作为变异率调制因子
        let elite_confidence = Self::average_confidence(elite_reports);
        let mutation_rate = self.current_policy.mutation_rate * elite_confidence;

        // 生成并应用变异候选
        let candidate = mutate(&self.current_policy, mutation_rate)?;
        apply_mutation(&mut new_policy, &candidate);

        // 确保 rollout_count 不变(变异不应改变采样规模)
        new_policy.rollout_count = self.current_policy.rollout_count;

        Ok(new_policy)
    }

    /// 计算适应度报告列表的平均 fitness_score
    fn average_fitness(reports: &[FitnessReport]) -> f32 {
        if reports.is_empty() {
            return 0.0;
        }
        reports.iter().map(|r| r.fitness_score).sum::<f32>() / reports.len() as f32
    }
    /// 以给定策略采样一批轨迹并返回其平均适应度(纯计算,无 IO)
    ///
    /// WHY 存在:改进幅度必须是**跨策略**比较(新旧策略各测一次);同代 elite
    /// 均值与种群均值的比较恒非负,无法表达退化(ADR-359 D-4)。采样使用固定的
    /// Lcg 种子 ⇒ 新旧两次采样配对,差值只反映策略参数差异。
    fn measure_policy_fitness(policy: &EvolutionPolicy, rollout_count: u32) -> f32 {
        let rollouts = sample_rollouts(policy, rollout_count);
        let reports = evaluate_population(&rollouts);
        Self::average_fitness(&reports)
    }

    /// 计算适应度报告列表的平均 confidence
    fn average_confidence(reports: &[FitnessReport]) -> f32 {
        if reports.is_empty() {
            return 0.5; // 默认中等置信度
        }
        reports.iter().map(|r| r.confidence).sum::<f32>() / reports.len() as f32
    }

    /// 按 fitness_score 降序排序,选取 top elite_ratio 作为精英
    fn select_elite(reports: &[FitnessReport], elite_ratio: f32) -> Vec<FitnessReport> {
        if reports.is_empty() {
            return Vec::new();
        }

        // 至少保留 1 个精英,最多保留全部
        let elite_count = ((reports.len() as f32) * elite_ratio).ceil() as usize;
        let elite_count = elite_count.max(1).min(reports.len());

        let mut sorted: Vec<FitnessReport> = reports.to_vec();
        // WHY: Top-K 必须用 select_nth_unstable (O(n)) 而非 sort_by + truncate (O(n log n))
        //      (§6.2 红线 + §4.4 工程约定)。原实现全排序 O(n log n) 后 take,
        //      改用 select_nth_unstable O(n) 划分,再对前 elite_count 做 K-log-K 排序,
        //      总复杂度 O(n + k log k)。
        // 降序:b.fitness_score vs a.fitness_score,让前 elite_count 是适应度最高的
        if elite_count < sorted.len() {
            sorted.select_nth_unstable_by(elite_count, |a, b| {
                b.fitness_score
                    .partial_cmp(&a.fitness_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        }
        sorted.truncate(elite_count);
        // 仅对前 elite_count 做 K-log-K 排序(降序,适应度高的在前),保证精英有序
        sorted.sort_by(|a, b| {
            b.fitness_score
                .partial_cmp(&a.fitness_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        sorted
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_contracts::spec::formal_props::{FormalPropertyId, VerificationResult};

    /// 测试夹具:全 Satisfied 证据采集器(模拟组合根 collector 的完整通过形态)。
    struct SatisfiedCollector;

    impl FormalEvidenceCollector for SatisfiedCollector {
        fn collect(
            &self,
            binding: &EvidenceBinding,
            _candidate: &EvolutionPolicy,
        ) -> Result<FormalEvidence, GsoeError> {
            Ok(FormalEvidence::from_results(
                binding.clone(),
                FormalPropertyId::ALL.into_iter().map(|property| {
                    (
                        property,
                        VerificationResult::Satisfied { samples_tested: 8 },
                    )
                }),
            ))
        }
    }

    /// 测试夹具:全 Skipped 证据采集器(门禁 fail-closed 拒绝形态)。
    struct SkippedCollector;

    impl FormalEvidenceCollector for SkippedCollector {
        fn collect(
            &self,
            binding: &EvidenceBinding,
            _candidate: &EvolutionPolicy,
        ) -> Result<FormalEvidence, GsoeError> {
            Ok(FormalEvidence::from_results(
                binding.clone(),
                FormalPropertyId::ALL.into_iter().map(|property| {
                    (
                        property,
                        VerificationResult::Skipped {
                            reason: "测试夹具:观测管道未接入".to_string(),
                        },
                    )
                }),
            ))
        }
    }

    /// 便捷驱动:以全通过证据跑一轮 guarded 进化。
    async fn evolve_guarded(
        engine: &mut GsoeEvolutionEngine,
    ) -> Result<EvolutionResult, GsoeError> {
        let mut breaker = decay_engine::ShadowModeCircuitBreaker::new();
        engine
            .evolve_once_guarded(&SatisfiedCollector, &mut breaker, None)
            .await
    }

    fn formal_evidence(proposal: &EvolutionProposal, violated: bool) -> FormalEvidence {
        FormalEvidence::from_results(
            proposal.binding().clone(),
            FormalPropertyId::ALL.into_iter().map(|property| {
                let result = if violated && property == FormalPropertyId::DecayConsistency {
                    VerificationResult::Violated {
                        counterexample: "检测到有向环".into(),
                        samples_tested: 10,
                    }
                } else {
                    VerificationResult::Satisfied {
                        samples_tested: 100,
                    }
                };
                (property, result)
            }),
        )
    }

    #[test]
    fn test_engine_try_new_initializes_correctly() {
        let engine =
            GsoeEvolutionEngine::try_new(GsoeConfig::default()).expect("合法配置应构造成功");
        assert_eq!(engine.generation(), 0);
        assert_eq!(engine.current_policy().mutation_rate, 0.1);
        assert_eq!(engine.current_policy().rollout_count, 8);
    }

    #[test]
    fn test_try_new_rejects_invalid_config_without_fallback() {
        // D-14:非法配置显式失败,不再静默回退 EvolutionPolicy::default()。
        let config = GsoeConfig {
            default_selection_pressure: f32::NAN,
            ..Default::default()
        };
        assert!(matches!(
            GsoeEvolutionEngine::try_new(config),
            Err(GsoeError::ConfigError { .. })
        ));

        let config = GsoeConfig {
            default_rollout_count: crate::config::MAX_ROLLOUT_COUNT + 1,
            ..Default::default()
        };
        assert!(GsoeEvolutionEngine::try_new(config).is_err());

        let config = GsoeConfig {
            default_mutation_rate: 2.0,
            ..Default::default()
        };
        assert!(GsoeEvolutionEngine::try_new(config).is_err());
    }

    #[test]
    fn test_engine_with_event_bus() {
        let bus = EventBus::new();
        let engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus);
        assert!(engine.event_bus.is_some());
    }

    #[test]
    fn test_handle_consensus_reached_increments() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        assert_eq!(engine.pending_consensus_count, 0);
        engine.handle_consensus_reached();
        engine.handle_consensus_reached();
        assert_eq!(engine.pending_consensus_count, 2);
    }

    #[test]
    fn test_handle_red_team_audit_increments() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        assert_eq!(engine.pending_red_team_count, 0);
        engine.handle_red_team_audit();
        assert_eq!(engine.pending_red_team_count, 1);
    }

    #[test]
    fn test_signal_counters_saturate() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        engine.pending_consensus_count = u32::MAX;
        engine.pending_red_team_count = u32::MAX;
        engine.handle_consensus_reached();
        engine.handle_red_team_audit();
        assert_eq!(engine.pending_consensus_count, u32::MAX);
        assert_eq!(engine.pending_red_team_count, u32::MAX);
    }

    #[tokio::test]
    async fn test_generation_counter_saturates() {
        let config = GsoeConfig {
            max_generation: u64::MAX,
            ..Default::default()
        };
        let mut engine = GsoeEvolutionEngine::try_new(config).unwrap();
        engine.generation = u64::MAX - 1;
        let result = evolve_guarded(&mut engine).await.unwrap();
        assert_eq!(result.generation, u64::MAX);
        assert_eq!(engine.generation(), u64::MAX);
    }

    #[test]
    fn test_select_elite_returns_top_n() {
        let reports: Vec<FitnessReport> = (0..10)
            .map(|i| FitnessReport {
                fitness_score: i as f32 * 0.1,
                confidence: 0.5,
                evidence: vec![],
            })
            .collect();
        let elite = GsoeEvolutionEngine::select_elite(&reports, 0.2);
        // 10 * 0.2 = 2,ceil = 2
        assert_eq!(elite.len(), 2);
        // 应是分数最高的两个(0.9 和 0.8)
        assert!((elite[0].fitness_score - 0.9).abs() < 1e-6);
        assert!((elite[1].fitness_score - 0.8).abs() < 1e-6);
    }

    #[test]
    fn test_select_elite_empty() {
        let elite = GsoeEvolutionEngine::select_elite(&[], 0.2);
        assert!(elite.is_empty());
    }

    #[test]
    fn test_select_elite_minimum_one() {
        let reports = vec![FitnessReport {
            fitness_score: 0.5,
            confidence: 0.5,
            evidence: vec![],
        }];
        let elite = GsoeEvolutionEngine::select_elite(&reports, 0.01);
        // 即使 elite_ratio 很小,至少保留 1 个
        assert_eq!(elite.len(), 1);
    }

    #[test]
    fn test_average_fitness_empty() {
        assert_eq!(GsoeEvolutionEngine::average_fitness(&[]), 0.0);
    }

    #[test]
    fn test_average_fitness_calculation() {
        let reports = vec![
            FitnessReport {
                fitness_score: 0.4,
                confidence: 0.5,
                evidence: vec![],
            },
            FitnessReport {
                fitness_score: 0.6,
                confidence: 0.5,
                evidence: vec![],
            },
        ];
        let avg = GsoeEvolutionEngine::average_fitness(&reports);
        assert!((avg - 0.5).abs() < 1e-6);
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_basic() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        let result = evolve_guarded(&mut engine).await.unwrap();
        assert_eq!(result.generation, 1);
        assert_eq!(engine.generation(), 1);
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_rejects_skipped_evidence() {
        // D-05:guarded 入口在 Skipped 证据下必须 fail-closed,且零状态污染。
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        engine.handle_consensus_reached();
        let policy = engine.current_policy().clone();
        let signals = engine.signal_counts();
        let mut breaker = decay_engine::ShadowModeCircuitBreaker::new();

        let result = engine
            .evolve_once_guarded(&SkippedCollector, &mut breaker, None)
            .await;

        assert!(matches!(
            result,
            Err(GsoeError::FormalVerificationRejected { .. })
        ));
        assert_eq!(engine.generation(), 0, "拒绝提交不得推进世代");
        assert_eq!(engine.current_policy(), &policy, "拒绝提交不得变更策略");
        assert_eq!(engine.signal_counts(), signals, "拒绝提交不得消费信号");
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_multiple_generations() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        for i in 1..=5 {
            let result = evolve_guarded(&mut engine).await.unwrap();
            assert_eq!(result.generation, i);
        }
        assert_eq!(engine.generation(), 5);
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_max_generation_reached() {
        let config = GsoeConfig {
            max_generation: 2,
            ..Default::default()
        };
        let mut engine = GsoeEvolutionEngine::try_new(config).unwrap();

        // 前两轮应成功
        evolve_guarded(&mut engine).await.unwrap();
        evolve_guarded(&mut engine).await.unwrap();

        // 第三轮应返回 MaxGenerationReached
        let result = evolve_guarded(&mut engine).await;
        assert!(matches!(
            result,
            Err(GsoeError::MaxGenerationReached { .. })
        ));
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_publishes_event() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus);

        evolve_guarded(&mut engine).await.unwrap();

        // 应收到 GsoePolicyUpdated 事件
        let event = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .await
            .expect("接收事件超时");
        match event {
            NexusEvent::GsoePolicyUpdated {
                generation,
                improvement,
                new_mutation_rate,
                new_selection_pressure,
                ..
            } => {
                assert_eq!(generation, 1);
                assert!(improvement.is_finite());
                assert!((0.0..=1.0).contains(&new_mutation_rate));
                assert!(new_selection_pressure >= 0.0);
            }
            other => panic!("期望 GsoePolicyUpdated 事件,收到 {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_no_event_bus_succeeds() {
        // 无 EventBus 时进化仍应正常工作
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        let result = evolve_guarded(&mut engine).await.unwrap();
        assert_eq!(result.generation, 1);
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_with_consensus_signal() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        engine.handle_consensus_reached();
        engine.handle_consensus_reached();

        let result = evolve_guarded(&mut engine).await.unwrap();
        assert_eq!(result.generation, 1);
        // 信号应在进化后被清除
        assert_eq!(engine.pending_consensus_count, 0);
    }

    #[tokio::test]
    async fn test_commit_rejects_violation_after_observing_breaker() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        let mut breaker = decay_engine::ShadowModeCircuitBreaker::new();
        let proposal = engine.propose().expect("proposal");

        let result = engine
            .commit(
                proposal.clone(),
                formal_evidence(&proposal, true),
                &mut breaker,
                None,
            )
            .await;

        assert!(matches!(
            result,
            Err(GsoeError::FormalVerificationRejected { .. })
        ));
        assert_eq!(breaker.state(), decay_engine::BreakerState::Tripped);
        assert_eq!(engine.generation(), 0);
    }

    #[tokio::test]
    async fn test_commit_passes_all_satisfied() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        let mut breaker = decay_engine::ShadowModeCircuitBreaker::new();
        let proposal = engine.propose().expect("proposal");

        let result = engine
            .commit(
                proposal.clone(),
                formal_evidence(&proposal, false),
                &mut breaker,
                None,
            )
            .await;

        assert!(result.is_ok(), "全 Satisfied 应通过门禁");
        assert_eq!(engine.generation(), 1);
        assert_eq!(
            breaker.observations(),
            1,
            "通过门禁的结果必须进入 breaker.observe"
        );
    }

    #[tokio::test]
    async fn test_commit_honors_pre_tripped_breaker() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        let mut breaker = decay_engine::ShadowModeCircuitBreaker::new();
        let tripped = breaker.observe(&[VerificationResult::Violated {
            counterexample: "预先跳闸".into(),
            samples_tested: 1,
        }]);
        assert!(!tripped.is_permitted());
        let proposal = engine.propose().expect("proposal");

        let result = engine
            .commit(
                proposal.clone(),
                formal_evidence(&proposal, false),
                &mut breaker,
                None,
            )
            .await;

        assert!(matches!(
            result,
            Err(GsoeError::ShadowModeCircuitBroken { .. })
        ));
        assert_eq!(engine.generation(), 0, "已跳闸熔断器必须阻止提交");
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_with_red_team_signal() {
        let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap();
        engine.handle_red_team_audit();

        let result = evolve_guarded(&mut engine).await.unwrap();
        assert_eq!(result.generation, 1);
        // 信号应在进化后被清除
        assert_eq!(engine.pending_red_team_count, 0);
    }

    #[tokio::test]
    async fn test_evolve_once_guarded_event_source_is_gsoe() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus);

        evolve_guarded(&mut engine).await.unwrap();

        let event = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(
            event.metadata().source,
            "gsoe-evolution",
            "事件 source 应为 gsoe-evolution"
        );
    }

    /// WS-4B:EvolutionTriggered 幽灵事件生产者验证 — 进化步骤执行后发布
    #[tokio::test]
    async fn test_evolve_once_guarded_publishes_evolution_triggered() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus);

        evolve_guarded(&mut engine).await.unwrap();

        // 首事件为既有主事件(GsoePolicyUpdated,契约保持),第二个事件为触发通知
        let first = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .await
            .expect("接收首事件超时");
        assert!(
            matches!(first, NexusEvent::GsoePolicyUpdated { .. }),
            "首事件应为 GsoePolicyUpdated(既有契约),收到 {first:?}"
        );
        let event = rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .await
            .expect("接收 EvolutionTriggered 超时");
        assert_eq!(
            event.metadata().source,
            "gsoe-evolution",
            "EvolutionTriggered 事件 source 应为 gsoe-evolution"
        );
        match event {
            NexusEvent::EvolutionTriggered {
                generation,
                fitness,
                ..
            } => {
                // 语义 = 下一进化步世代号(当前已完代 1 + 1 = 2)
                assert_eq!(generation, 2);
                assert!(fitness.is_finite());
            }
            other => panic!("期望 EvolutionTriggered 事件,收到 {other:?}"),
        }
    }
}
