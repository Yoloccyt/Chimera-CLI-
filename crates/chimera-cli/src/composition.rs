//! 集中组合根 — AppContext 装配（C12 + C1，评审波次 1；M4 P1+P2 扩展）
//!
//! # 背景（F-A2-4 / F-A2-5，来源 `DEEP_RESEARCH_NEXUS_OMEGA_architecture_review.md`）
//!
//! 此前装配分散于各命令 handler（依赖图靠 grep 才能还原），MCA 网关
//! "构造即丢弃"（main.rs 构造后无下游持有），serve/acp 跑在
//! `AppServer::new` 默认的 `InMemoryBackend` 假核心上（协议面对外
//! 承诺与实际能力脱节）。本模块**目标成为唯一装配点**：
//!
//! ```text
//! config → build() → AppContext { bus, engine, server_config }
//!        → build_app_server() → AppServer（真实 QuestBackend，C3 旁路由 build 保证）
//! ```
//!
//! 装配收敛实况（M4 P1+P2 + M9 + wave-1，2026-10 批次）：chat/run/exec/quest/
//! parliament/agent/tui 等 FullContext 命令已迁离自建 `EventBus::new()`，经
//! dispatch 共享本模块装配的 AppContext（serve/acp 走 `build_app_server`；
//! tui 的带检查点引擎经 `assemble_quest_stack` 基于共享 bus 装配）。
//! 生产代码命令级自建总线装配点已清零；doctor 的 `check_event_bus` 消费
//! 组合根共享 bus 并统计订阅者数（健康探针，非命令装配，有意保留）。

use crate::config::{ChimeraConfig, ToolBudgetMode, ToolPolicyAction};
use crate::config_types::{RepoWikiConfig, WorkflowConfig};
use anyhow::{Context, Result};
use event_bus::{logging::BusLogger, EventBus};
use gqep_executor::tool_plane::ToolProvider as _;
use gsoe_evolution::{
    EvolutionFeedbackState, EvolutionOperatorRouter, FeedbackMetrics, SharedOperatorRouter,
    ThreeFactorSelector,
};
use nexus_app_server::{AppServer, AppServerConfig, QuestBackend};
use nexus_contracts::workflow_contract::{
    NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy, WorkflowKind, WorkflowNodeState,
    WorkflowPort, WorkflowRunState, WorkflowSnapshot, WorkflowSubmission,
};
use quest_engine::QuestEngine;
use repo_wiki::workflow::WikiWorkflowPort;
use repo_wiki::WikiStore;
use std::sync::{Arc, OnceLock};

// R2 解冻阶段③ 前置：进化编排器（T3.1,feature-gated）
#[cfg(feature = "r2_unfreeze")]
use decay_engine::formal::{
    CriticMonotonicityChecker, DecayConsistencyChecker, InvariantClosureChecker, LineageChecker,
    LineageGraph,
};
#[cfg(feature = "r2_unfreeze")]
use decay_engine::ShadowModeCircuitBreaker;
#[cfg(feature = "r2_unfreeze")]
use gsoe_evolution::formal_gate::FormalEvidenceCollector;
#[cfg(feature = "r2_unfreeze")]
use gsoe_evolution::types::EvolutionPolicy;
#[cfg(feature = "r2_unfreeze")]
use gsoe_evolution::workflow_adapter::GsoeWorkflowSinks;
#[cfg(feature = "r2_unfreeze")]
use gsoe_evolution::{GsoeConfig, GsoeEvolutionEngine};
#[cfg(feature = "r2_unfreeze")]
use nexus_contracts::formal_props::{
    EvidenceBinding, FormalEvidence, FormalPropertyId, VerificationResult,
};

/// 生产候选证据采集器：校验候选本身，并调用 L4 验证器处理当前真实观测快照。
///
/// 偏好、因果和学习轨迹尚无生产观测源，因此对应属性保持 `Skipped`；已有 L4
/// 验证器在空快照上同样返回 `Skipped`。Strict 门会 fail-closed，绝不合成
/// `Satisfied`。后续接入真实快照时扩展本实现，不改变编排器的 propose/collect/commit 协议。
#[cfg(feature = "r2_unfreeze")]
#[derive(Debug, Default, Clone, Copy)]
pub struct RuntimeFormalEvidenceCollector;

#[cfg(feature = "r2_unfreeze")]
impl RuntimeFormalEvidenceCollector {
    /// 创建无内部状态的生产采集器。
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[cfg(feature = "r2_unfreeze")]
impl FormalEvidenceCollector for RuntimeFormalEvidenceCollector {
    fn collect(
        &self,
        binding: &EvidenceBinding,
        candidate: &EvolutionPolicy,
    ) -> Result<FormalEvidence, gsoe_evolution::error::GsoeError> {
        // 策略字段公开可写，不能只依赖构造器；采集边界再次拒绝非有限/越界候选。
        EvolutionPolicy::new(
            candidate.mutation_rate,
            candidate.selection_pressure,
            candidate.elite_ratio,
            candidate.rollout_count,
        )?;
        let results = [
            (
                FormalPropertyId::LineageDag,
                LineageChecker::verify_dag_property(&LineageGraph::new()),
            ),
            (
                FormalPropertyId::CriticMonotonicity,
                CriticMonotonicityChecker::new().verify_monotonicity(&[], &[]),
            ),
            (
                FormalPropertyId::PreferenceConsistency,
                skipped("偏好观测管道尚未接入生产"),
            ),
            (
                FormalPropertyId::CausalConsistency,
                skipped("因果观测管道尚未接入生产"),
            ),
            (
                FormalPropertyId::LearningMonotonicity,
                skipped("学习轨迹观测管道尚未接入生产"),
            ),
            (
                FormalPropertyId::DecayConsistency,
                DecayConsistencyChecker::new().verify_decay_monotonic(&[]),
            ),
            (
                FormalPropertyId::InvariantClosure,
                InvariantClosureChecker::new().verify_satisfaction_propagation(&[], &[]),
            ),
        ];
        Ok(FormalEvidence::from_results(binding.clone(), results))
    }
}

#[cfg(feature = "r2_unfreeze")]
fn skipped(reason: &str) -> VerificationResult {
    VerificationResult::Skipped {
        reason: reason.to_string(),
    }
}

/// 进化编排器 — 封装 propose → collect → commit 主路径（R2 解冻阶段③ 前置）
///
/// WHY 独立结构体：将 GSOE 引擎、候选证据采集器、熔断器与事件总线封装为
/// 单一抽象，供 CLI/TUI 调用方通过 `step()` 执行完整进化循环（含 L4 门）。
#[cfg(feature = "r2_unfreeze")]
pub struct EvolutionOrchestrator {
    /// GSOE 进化引擎（L5 Knowledge）
    engine: GsoeEvolutionEngine,
    /// 候选形式化证据采集器（L10 组合根注入）
    collector: Arc<dyn FormalEvidenceCollector>,
    /// 影子模式熔断器（L4 Security, fail-closed 门）
    breaker: ShadowModeCircuitBreaker,
    /// 事件总线（用于发布 Critical 事件）
    event_bus: EventBus,
    /// 候选 spec 谱系注册表（r2_unfreeze 显式接线）。
    spec_registry: gsoe_evolution::SpecRegistry,
    /// CI 连续回归显著性检测器。
    significance: gsoe_evolution::SignificanceDetector,
    /// 历史最佳 checkpoint 保留器。
    checkpoint_preserver: gsoe_evolution::CheckpointPreserver,
    /// AEGIS 四阶段辅助进化流水线。
    aegis: gsoe_evolution::AegisPipeline,
    /// 自我改进四步流水线。
    self_improvement: gsoe_evolution::SelfImprovementPipeline,
    /// EPTS 周度任务合成与门禁。
    epts: gsoe_evolution::EptsPipeline,
    /// RTL Shadow 只读反馈收集器。
    rtl_shadow: gsoe_evolution::rtl_shadow::AsyncFeedbackCollector,
    /// 独立算子执行面;组合根注入的共享路由器(Task 7 / D-20)——
    /// 与 experience_loop 的卡片反馈消费同一实例,装配口径唯一。
    operator_router: gsoe_evolution::SharedOperatorRouter,
    /// D-07: GSOE 状态持久化 store。None = 内存态(行为与 Task 5 前一致);
    /// Some = r2_unfreeze 组合根注入(打开失败已 fail-closed 于 build())。
    state_store: Option<Arc<dyn gsoe_evolution::EvolutionStateStore>>,
    /// 当前已持久化修订号(CAS 基准;0 = 尚未持久化)。
    state_revision: u64,
    /// 持久化是否已 hydrate(惰性:首个变异/读操作前完成 load+drain+重放)。
    persistence_hydrated: bool,
    /// 自 hydrate 以来是否有未落盘的内存变更。
    persistence_dirty: bool,
    /// hydrate 失败的粘性错误(fail-closed:后续一切持久化操作原样拒绝,
    /// 不半恢复、不静默退回内存态)。
    persistence_error: Option<String>,
}

#[cfg(feature = "r2_unfreeze")]
impl EvolutionOrchestrator {
    /// 构造进化编排器，显式注入候选感知的证据采集器。
    pub fn new(
        engine: GsoeEvolutionEngine,
        breaker: ShadowModeCircuitBreaker,
        event_bus: EventBus,
        collector: Arc<dyn FormalEvidenceCollector>,
        // Task 7(D-20):共享算子路由器由组合根注入——不再自建无 CardQuery 的
        // 第二实例,evolve 命令与 experience_loop 的反馈状态天然一致。
        operator_router: gsoe_evolution::SharedOperatorRouter,
    ) -> Self {
        Self {
            engine,
            collector,
            breaker,
            spec_registry: gsoe_evolution::SpecRegistry::with_event_bus(event_bus.clone()),
            significance: gsoe_evolution::SignificanceDetector::new(),
            checkpoint_preserver: gsoe_evolution::CheckpointPreserver::new(),
            aegis: gsoe_evolution::AegisPipeline::new(),
            self_improvement: gsoe_evolution::SelfImprovementPipeline::new(),
            epts: gsoe_evolution::EptsPipeline::new(),
            rtl_shadow: gsoe_evolution::rtl_shadow::AsyncFeedbackCollector::new(),
            operator_router,
            event_bus,
            state_store: None,
            state_revision: 0,
            persistence_hydrated: false,
            persistence_dirty: false,
            persistence_error: None,
        }
    }

    /// D-07: 注入 GSOE 状态持久化 store(r2_unfreeze 组合根专用)。
    ///
    /// 注入后首个变异/读操作前会惰性 hydrate(load 快照 + drain outbox 重放);
    /// 此后每次提交/注册走「save(快照+outbox 同事务)→ 发布 → mark」三段序。
    pub fn with_state_store(mut self, store: Arc<dyn gsoe_evolution::EvolutionStateStore>) -> Self {
        self.state_store = Some(store);
        self
    }

    /// 当前已持久化修订号(None = 未注入 store 或尚未 hydrate)。
    ///
    /// 读前会惰性 hydrate(保证跨进程读取看到的是库内真实 revision)。
    pub async fn state_revision(
        &mut self,
    ) -> Result<Option<u64>, gsoe_evolution::error::GsoeError> {
        self.ensure_persistence_hydrated().await?;
        Ok(self.state_store.as_ref().map(|_| self.state_revision))
    }

    /// 当前世代（x-23 Task 10 安全门不越权断言的可观测面）。
    ///
    /// 严格门拒绝提交后世代不得推进——DAG 编排路径下该断言证明
    /// 编排未绕过 `commit_for_persistence` 的门（拒绝 = 零状态变更）。
    pub fn generation(&self) -> u64 {
        self.engine.generation()
    }

    /// 强制落盘当前内存态(组合根 flush 专用;无变更时为零开销 no-op)。
    pub async fn flush_persistence(&mut self) -> Result<(), gsoe_evolution::error::GsoeError> {
        self.ensure_persistence_hydrated().await?;
        if !self.persistence_dirty {
            return Ok(());
        }
        self.persist_now(Vec::new()).await
    }

    /// 惰性 hydrate:load 快照 → 恢复组件 → drain outbox 重放未发布事件。
    ///
    /// 幂等(仅首次执行);失败为**粘性**错误——记 `persistence_error`,
    /// 后续一切持久化操作原样拒绝(fail-closed,不半恢复)。
    async fn ensure_persistence_hydrated(
        &mut self,
    ) -> Result<(), gsoe_evolution::error::GsoeError> {
        if let Some(error) = &self.persistence_error {
            return Err(gsoe_evolution::error::GsoeError::ConfigError {
                reason: format!("GSOE 持久化已不可用(fail-closed): {error}"),
            });
        }
        if self.persistence_hydrated {
            return Ok(());
        }
        self.persistence_hydrated = true; // attempt-once:失败也定格,靠粘性错误拦截后续
        let Some(store) = self.state_store.clone() else {
            return Ok(());
        };
        let hydrate_result: Result<(), String> = async {
            let snapshot = store.load().await.map_err(|error| error.to_string())?;
            if let Some(snapshot) = snapshot {
                let gsoe_evolution::EvolutionSnapshot {
                    policy,
                    generation,
                    signal_counts,
                    registry,
                    best_checkpoints,
                    significance,
                    revision,
                    ..
                } = snapshot;
                self.engine
                    .restore_core_state(policy, generation, signal_counts)
                    .map_err(|error| error.to_string())?;
                self.spec_registry
                    .restore(registry)
                    .map_err(|error| error.to_string())?;
                significance.apply_to(&mut self.significance);
                Self::restore_checkpoints(&best_checkpoints, &mut self.checkpoint_preserver)?;
                self.state_revision = revision;
            }
            // 至少一次重放:save 后、mark 前崩溃的未发布事件在此补发。
            // 重复发布(发布后、mark 前崩溃)由事件消费方幂等承担。
            let pending = store
                .drain_outbox()
                .await
                .map_err(|error| error.to_string())?;
            let mut max_seq = 0u64;
            for outbox in &pending {
                if let Err(error) = self.event_bus.publish_blocking(outbox.event.clone()) {
                    tracing::warn!(error = %error, seq = outbox.seq, "outbox 重放发布失败");
                }
                max_seq = max_seq.max(outbox.seq);
            }
            if max_seq > 0 {
                store
                    .mark_outbox_published(max_seq)
                    .await
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = hydrate_result {
            self.persistence_error = Some(error.clone());
            return Err(gsoe_evolution::error::GsoeError::ConfigError {
                reason: format!("GSOE 持久化 hydrate 失败(fail-closed): {error}"),
            });
        }
        Ok(())
    }

    /// 从快照恢复历史最佳 checkpoint(Ω₉-Preserve 跨重启延续)。
    ///
    /// 经 `CheckpointPreserver::evaluate` 公开 API 重放:持久化值只含有限分数
    /// (写入侧 D-14 已拒 NaN/∞),逐项重放逐项裁决,精确还原 best 表。
    fn restore_checkpoints(
        checkpoints: &[gsoe_evolution::PersistedCheckpoint],
        preserver: &mut gsoe_evolution::CheckpointPreserver,
    ) -> Result<(), String> {
        for persisted in checkpoints {
            preserver
                .evaluate(&gsoe_evolution::Checkpoint::new(
                    persisted.task_type.clone(),
                    persisted.score,
                    persisted.metadata.clone(),
                ))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// 组装完整快照(全组件状态的一次性只读汇聚)。
    fn assemble_snapshot(&self) -> gsoe_evolution::EvolutionSnapshot {
        gsoe_evolution::EvolutionSnapshot {
            schema_version: gsoe_evolution::state::migration::SCHEMA_VERSION,
            revision: self.state_revision.saturating_add(1),
            policy: self.engine.current_policy().clone(),
            generation: self.engine.generation(),
            signal_counts: self.engine.signal_counts(),
            registry: self.spec_registry.capture(),
            best_checkpoints: self
                .checkpoint_preserver
                .best_checkpoints()
                .values()
                .map(|checkpoint| gsoe_evolution::PersistedCheckpoint {
                    task_type: checkpoint.task_type.clone(),
                    score: checkpoint.score,
                    metadata: checkpoint.metadata.clone(),
                })
                .collect(),
            significance: gsoe_evolution::SignificanceState::capture(&self.significance),
            rtl_shadow: self
                .rtl_shadow
                .shadow_report()
                .iter()
                .map(gsoe_evolution::PersistedShadowRow::from_shadow_row)
                .collect(),
        }
    }

    /// 持久化三段序核心(D-07):save(快照+events 同事务)→ 发布 → mark。
    ///
    /// - 无 store:no-op(内存态行为不变);
    /// - save 失败(BudgetExceeded/RevisionConflict/Unavailable):错误上抛,
    ///   事件**不发布**——「状态未存、事件先发」的反向半提交按构造不存在;
    /// - 发布失败:warn 不阻断,outbox 未置标行由下次启动重放兜底。
    async fn persist_now(
        &mut self,
        events: Vec<nexus_events::NexusEvent>,
    ) -> Result<(), gsoe_evolution::error::GsoeError> {
        self.ensure_persistence_hydrated().await?;
        let Some(store) = self.state_store.clone() else {
            // 无 store(非 r2_unfreeze 装配):与 engine.commit() 内联路径等价,
            // 直接发布事件,行为与 Task 5 前完全一致。
            self.engine.publish_commit_events(&events);
            return Ok(());
        };
        let snapshot = self.assemble_snapshot();
        let receipt = store
            .save(&snapshot, self.state_revision, events.clone())
            .await
            .map_err(|error| gsoe_evolution::error::GsoeError::ConfigError {
                reason: format!("GSOE 状态落盘失败: {error}"),
            })?;
        self.state_revision = receipt.revision;
        self.persistence_dirty = false;
        if !events.is_empty() {
            self.engine.publish_commit_events(&events);
            // I-2:mark 上界 = 本批 outbox 最大 seq(与 revision 无等值关系);
            // save 已随同事务写入本批行,receipt.outbox_up_to_seq 精确覆盖。
            store
                .mark_outbox_published(receipt.outbox_up_to_seq)
                .await
                .map_err(|error| gsoe_evolution::error::GsoeError::ConfigError {
                    reason: format!("GSOE outbox 置标失败: {error}"),
                })?;
        }
        Ok(())
    }

    /// 单次进化迭代：候选生成、证据采集、breaker 观测与严格门禁、受控提交。
    ///
    /// 当前生产采集器对缺少真实观测的属性返回 `Skipped`，因此严格门禁拒绝是
    /// 预期的 fail-closed 行为；拒绝不会修改策略、世代或待处理信号。
    ///
    /// D-07(注入 store 时):提交走持久化三段序——`commit_for_persistence`
    /// 只变更内存并返回待发布事件;`persist_now` 完成
    /// save(快照+outbox 同事务)→ publish_blocking → mark。事件绝不先于
    /// 状态落盘发布(「状态已存、事件未发」的崩溃窗口由 outbox 重放兜底)。
    pub async fn step(&mut self) -> Result<(), gsoe_evolution::error::GsoeError> {
        self.ensure_persistence_hydrated().await?;
        let proposal = self.engine.propose()?;
        let evidence = self
            .collector
            .collect(proposal.binding(), proposal.new_policy())?;
        let receipt = self
            .engine
            .commit_for_persistence(proposal, evidence, &mut self.breaker, Some(&self.event_bus))
            .await?;
        // M-3:提交成功后先置 dirty 再落盘——若 persist_now 失败(save 拒绝),
        // flush_persistence 仍会重试落盘,消除「save 失败后 flush no-op
        // 静默丢失本世代」的通道。
        self.persistence_dirty = true;
        self.persist_now(receipt.events).await?;
        Ok(())
    }

    /// 适配外部 Harness 描述并登记到候选谱系。
    ///
    /// D-07: 变更标记 persistence_dirty(由 flush_persistence/step 落盘)。
    pub fn register_descriptor(
        &mut self,
        descriptor: gsoe_evolution::ExternalHarnessDescriptor,
    ) -> Result<u32> {
        let spec = gsoe_evolution::MetaAgentAdapter::adapt(&descriptor)?;
        let version = self.spec_registry.register(spec)?;
        self.persistence_dirty = true;
        Ok(version)
    }

    /// 登记已验证的候选 spec,供 AEGIS 等阶段写回谱系。
    pub fn register_spec(&mut self, spec: nexus_contracts::HarnessSpec) -> Result<u32> {
        let version = self.spec_registry.register(spec)?;
        self.persistence_dirty = true;
        Ok(version)
    }

    /// 登记 AEGIS 接受的候选并设为 A/B 候选(**不自动 promote**,D-19)。
    ///
    /// # 流程
    /// 1. 基线 spec 未登记时先登记(确立 active);已登记(`VersionConflict`)
    ///    视为 active 已确立,继续后续步骤——CLI 侧基线可能经
    ///    `register_descriptor` 先行登记过;
    /// 2. 候选 spec 登记(谱系 append-only);
    /// 3. `set_candidate` 绑定 Critic 携带的物化 CI 证据(A/B 测试入口)。
    ///
    /// # 返回
    /// 候选版本号。active 版本保持不变,promote 须经独立治理步骤。
    pub fn register_aegis_candidate(
        &mut self,
        base: &nexus_contracts::HarnessSpec,
        candidate: gsoe_evolution::AcceptedCandidate,
    ) -> Result<u32> {
        match self.spec_registry.register(base.clone()) {
            Ok(_) | Err(gsoe_evolution::SpecRegistryError::VersionConflict { .. }) => {}
            Err(error) => return Err(error.into()),
        }
        let name = candidate.spec.meta.name.clone();
        let version = self.spec_registry.register(candidate.spec)?;
        self.spec_registry
            .set_candidate(&name, version, candidate.evidence)?;
        self.persistence_dirty = true;
        Ok(version)
    }

    /// 记录一次 CI 回归,返回是否达到通道 B 否决证据阈值。
    pub fn record_ci_regression(&mut self) -> bool {
        self.significance.record_regression();
        self.persistence_dirty = true;
        self.significance.is_veto_justified()
    }

    /// 记录一次 CI 通过,重置连续回归 streak。
    pub fn record_ci_pass(&mut self) {
        self.significance.record_pass();
        self.persistence_dirty = true;
    }

    /// 评估并保留历史最佳 checkpoint。
    ///
    /// D-14:非有限(NaN/∞)分数由 CheckpointPreserver 显式拒绝
    /// (`GsoeError::ConfigError`),不得静默保留旧最佳。
    pub fn preserve_checkpoint(
        &mut self,
        checkpoint: gsoe_evolution::Checkpoint,
    ) -> Result<gsoe_evolution::PreserveDecision, gsoe_evolution::error::GsoeError> {
        let decision = self.checkpoint_preserver.evaluate(&checkpoint)?;
        self.persistence_dirty = true;
        Ok(decision)
    }

    /// 运行 EPTS 周度合成;不修改生产策略。
    pub fn run_epts(
        &self,
        trajectories: &[(&str, &str, &str)],
        per_template: usize,
    ) -> (
        Vec<gsoe_evolution::SynthesizedTask>,
        gsoe_evolution::EptsStatus,
    ) {
        self.epts.run_week(trajectories, per_template)
    }

    /// 记录一条 RTL Shadow 反馈,仅更新影子统计。
    pub fn record_rtl_feedback(
        &mut self,
        signature: gsoe_evolution::rtl_shadow::ContextSignature,
        kind: gsoe_evolution::rtl_shadow::CandidateKind,
        signal: gsoe_evolution::rtl_shadow::FeedbackSignal,
    ) {
        self.rtl_shadow.record(signature, kind, signal);
        self.persistence_dirty = true;
    }

    /// 返回 RTL Shadow 只读报告。
    pub fn rtl_shadow_rows(&self) -> Vec<gsoe_evolution::rtl_shadow::ShadowRow> {
        self.rtl_shadow.shadow_report()
    }

    /// 执行独立算子;未注入历史查询时 Debug/Crossover 明确失败。
    ///
    /// 锁纪律(Task 7):std 互斥锁内只完成选择/克隆/统计(`prepare_execute`),
    /// 释放锁后在锁外 await 算子执行——禁止持锁跨 await(§4.4-1)。
    pub async fn run_operator(
        &self,
        context: gsoe_evolution::OperatorContext,
    ) -> Result<gsoe_evolution::OperatorResult, gsoe_evolution::OperatorError> {
        let prepared = self
            .operator_router
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .prepare_execute(&context.task_type, &context)?;
        prepared.execute().await
    }

    /// 共享算子路由器只读访问(D-20 装配一致性对拍与下游接线用)。
    pub fn operator_router(&self) -> &gsoe_evolution::SharedOperatorRouter {
        &self.operator_router
    }

    /// 运行 AEGIS 四阶段辅助进化。
    pub async fn run_aegis(
        &mut self,
        trajectories: &[gsoe_evolution::TrajectoryOutcome],
        base_spec: nexus_contracts::HarnessSpec,
        ci_gate: &dyn gsoe_evolution::CiGate,
        workspace_root: &std::path::Path,
    ) -> Result<gsoe_evolution::CriticVerdict> {
        Ok(self
            .aegis
            .run_once(trajectories, &base_spec, ci_gate, workspace_root)
            .await?)
    }

    /// 运行自我改进四步流水线。
    pub async fn run_self_improvement(
        &mut self,
        requirements: &gsoe_evolution::ImprovementRequirements,
        ci_gate: &dyn gsoe_evolution::CiGate,
        workspace_root: &std::path::Path,
    ) -> gsoe_evolution::ImprovementResult {
        self.self_improvement
            .run(requirements, ci_gate, workspace_root)
            .await
    }
}

/// 进化反馈四计数 sink（Task 7 / D-08）：BusLogger 注册句柄，周期镜像。
///
/// 注册名不带 `_total` 后缀（prometheus-client 编码自动追加）；渲染名：
/// `chimera_evolution_feedback_lagged_total` 等四个计数器。镜像只递增差值，
/// 保证计数器单调且与 `EvolutionFeedbackState::metrics()` 单一事实源对拍。
#[derive(Clone)]
pub struct FeedbackMetricSinks {
    lagged: event_bus::logging::RegisteredCounter,
    dropped: event_bus::logging::RegisteredCounter,
    poisoned: event_bus::logging::RegisteredCounter,
    evicted: event_bus::logging::RegisteredCounter,
}

impl FeedbackMetricSinks {
    /// 装配期一次性注册四计数器（必须先于 `BusLogger` 被 Arc 收编进总线）。
    pub fn register(logger: &mut BusLogger) -> Self {
        Self {
            lagged: logger.register_counter(
                "chimera_evolution_feedback_lagged",
                "Evolution feedback broadcast lag (SlowConsumerDropped) events",
            ),
            dropped: logger.register_counter(
                "chimera_evolution_feedback_dropped",
                "Evolution feedback event stream terminations",
            ),
            poisoned: logger.register_counter(
                "chimera_evolution_feedback_poisoned",
                "Evolution feedback mutex poison recoveries",
            ),
            evicted: logger.register_counter(
                "chimera_evolution_feedback_evicted",
                "Evolution feedback bounded-container evicted entries",
            ),
        }
    }

    /// 把 `current` 相对 `last` 的增量镜像进 Prometheus 计数器并刷新基准。
    pub fn mirror(&self, current: FeedbackMetrics, last: &mut FeedbackMetrics) {
        if current.lagged_events > last.lagged_events {
            self.lagged
                .inc_by(current.lagged_events - last.lagged_events);
        }
        if current.dropped_events > last.dropped_events {
            self.dropped
                .inc_by(current.dropped_events - last.dropped_events);
        }
        if current.poisoned_locks > last.poisoned_locks {
            self.poisoned
                .inc_by(current.poisoned_locks - last.poisoned_locks);
        }
        if current.evicted_entries > last.evicted_entries {
            self.evicted
                .inc_by(current.evicted_entries - last.evicted_entries);
        }
        *last = current;
    }
}

/// 进化反馈接线束（Task 7 / D-08 / D-09 / D-20）：全进程唯一实例。
///
/// 组合根一次创建：有界 [`EvolutionFeedbackState`] 与挂载共享存储三因子选择器的
/// [`EvolutionOperatorRouter`] 同源出生；`experience_loop`（订阅器 + 卡片反馈）
/// 与 `EvolutionOrchestrator`（evolve 命令）注入同一 `router`，从机制上消除
/// "同名不同装配"的第二实例。指标 sink 接入 BusLogger 现有 metrics 面。
#[derive(Clone)]
pub struct EvolutionFeedbackPlane {
    /// 全进程唯一进化算子路由器（策略/选择器/共享反馈状态）。
    pub router: SharedOperatorRouter,
    /// router 选择路径与变体/父本订阅器共享的有界反馈状态。
    pub state: Arc<std::sync::Mutex<EvolutionFeedbackState>>,
    /// lag/drop/poison/evict 四计数 BusLogger 句柄（周期镜像）。
    pub metric_sinks: FeedbackMetricSinks,
}

impl EvolutionFeedbackPlane {
    /// 生产装配：共享状态 → 共享存储选择器 → ThreeFactor 路由器。
    ///
    /// 策略与超参沿用 `experience_loop` 既有生产配方（ThreeFactor, 1.414/0.1/1.0）；
    /// 记忆合成器与卡片查询由 `spawn_experience_loop` 在 L2/L3 就绪后注入。
    pub fn assemble(metric_sinks: FeedbackMetricSinks) -> Self {
        let state = Arc::new(std::sync::Mutex::new(EvolutionFeedbackState::new()));
        let router: SharedOperatorRouter = Arc::new(std::sync::Mutex::new(
            EvolutionOperatorRouter::new(nexus_contracts::OperatorSelectionStrategy::ThreeFactor)
                .with_three_factor_selector(
                    ThreeFactorSelector::new(1.414, 0.1, 1.0).with_shared_state(Arc::clone(&state)),
                ),
        ));
        Self {
            router,
            state,
            metric_sinks,
        }
    }

    /// 测试装配：独立 plane（不挂进程总线 logger，计数器自注册自消费）。
    #[must_use]
    pub fn for_test() -> Self {
        Self::assemble(FeedbackMetricSinks::register(&mut BusLogger::new(
            "evolution-feedback-test",
        )))
    }
}

/// 工作流平面 —— L5 `WorkflowPort` 的惰性装配载体（x-23 Task 10，组合根唯一构造点）
///
/// WHY 惰性（`OnceLock`）：eager 打开会让 `chimera completions` 等无关命令也
/// 创建 wiki DB 文件 + 审计写线程（对非消费者是行为税）。惰性使仅
/// `wiki`/`evolve` 类真实消费者付打开成本，而构造点仍唯一归组合根（C12 纪律），
/// 命令侧零自建。
///
/// # 装配内容（x-23 Task 10 歧义裁决）
/// - 默认构建 = wiki 三 handler（WikiIngest/WikiSearch/SkillLoad，经
///   [`repo_wiki::workflow::handler::WikiWorkflowHandlers`]）;
/// - `r2_unfreeze` 追加 gsoe 三 handler（SpecValidate/CiEvaluate/FitnessEvaluate）
///   —— 在 evolve 命令侧并入提交表（gsoe handler 定义本身在该 feature 门后）。
pub struct WorkflowPlane {
    /// wiki DB 路径（审计诊断面 + 首次打开目标;`~` 已在组合根展开）
    db_path: std::path::PathBuf,
    /// 组合根共享事件总线（生产 WikiStore 装配面 ⇒ 写线程真实投递 `WikiUpdated`）
    ///
    /// WHY 必填而非可选:总线缺失即生产零投递（auditor 经验沉淀率分子恒 0），
    /// 缺线必须是构造期编译错误而不是运行期静默（ADR-357 DEC-L5-17）。
    /// WHY 可克隆共享:`EventBus::clone` 共享同一 broadcast 通道与计数，
    /// 故命令面与本平面注入的是同一总线实例（禁止新建第二个 bus）。
    bus: EventBus,
    /// L10 `repo_wiki` 段（P1 配置面收敛：本平面与命令面**必须**用同一份配置开库，
    /// 否则同一 DB 会被两套 `vector_dim`/`read_pool_size` 打开 ⇒ 维度错配）
    repo_wiki_cfg: RepoWikiConfig,
    /// L10 `workflow` 段（映射到 L5 `WorkflowPortConfig`）
    workflow_cfg: WorkflowConfig,
    /// gsoe 评估正文回流通道（`r2_unfreeze` 专用）
    ///
    /// # WHY 归平面而非每次提交新建
    /// 分块执行体在端口打开时**一次性注册**（`register_chunked_cpu_handler` 拒绝同
    /// kind 重复注册），而分块路径与整体路径必须写**同一个** sinks —— 否则提交方
    /// `run_evaluation_dag` 读到的适应度报告会在分块开启时静默变空。故 sinks 由平面
    /// 持有并经 [`Self::gsoe_sinks`] 同源分发给提交方与分块执行体。
    #[cfg(feature = "r2_unfreeze")]
    gsoe_sinks: Arc<GsoeWorkflowSinks>,
    // WHY `Arc<OnceLock<…>>` 而非裸 `OnceLock`：指标落盘任务（`experience_loop`
    // 的 5s 周期任务）是 `'static` 的 `tokio::spawn`，无法借用本平面；把 cell 放进
    // `Arc` 后 [`Self::l5_registry_source`] 可零成本克隆出一个**只读**句柄交给后台
    // 任务，任务在每次 tick 时现取 registry（平面可能晚于 dump 任务打开）。语义不变：
    // `OnceLock` 仍保证单次初始化，`get()` 的返回值仍是同一 `Arc<WikiWorkflowPlane>`。
    cell: Arc<OnceLock<Arc<WikiWorkflowPlane>>>,
}

/// L5 指标 registry 的**只读**后台句柄（W-V8 P5 / ADR-372）。
///
/// # WHY 需要独立句柄
/// 指标落盘任务（`experience_loop::dump_metrics_once`）是 `'static` 的
/// `tokio::spawn` 任务，拿不到 `&WorkflowPlane`；本句柄只持有一个
/// `Arc<OnceLock<…>>`，**不打开**惰性平面、不触盘、不注册任何执行体。
///
/// # 为什么不是快照
/// 平面是惰性打开的（`get()` 可能晚于 dump 任务启动）。快照会让「dump 早于
/// 首次 DAG 消费」的场景永远拿不到 L5 指标；句柄每次 tick 现取，平面一旦
/// 打开，下一个 tick 即自动带上 L5 段。
#[derive(Clone)]
pub struct L5RegistrySource {
    cell: Arc<OnceLock<Arc<WikiWorkflowPlane>>>,
}

impl L5RegistrySource {
    /// 当前已装配的 L5 生产 registry；平面未打开（`get()` 未调用）时为 `None`。
    #[must_use]
    pub fn registry(&self) -> Option<&prometheus_client::registry::Registry> {
        self.cell.get().map(|plane| &plane.l5_registry)
    }
}

/// `WorkflowPlane` 的装配输入 —— 事件总线 + 由 L10 配置映射出的两套 L5 配置。
///
/// # WHY 聚合成一个值
/// `WorkflowPlane::new` 的唯一生产构造点在 `build_with_sharding`，而该函数已是
/// fnlen 棘轮的 GROWTH 红项（230→260）。再加第 3、4 个位置参数会让它继续变长；
/// 把「总线 + 两段配置」聚成一个值，构造点保持两参，行数零增长。
pub struct WorkflowPlaneEnv {
    /// 组合根共享事件总线
    bus: EventBus,
    /// L10 `repo_wiki` 段
    repo_wiki_cfg: RepoWikiConfig,
    /// L10 `workflow` 段
    workflow_cfg: WorkflowConfig,
}

impl WorkflowPlaneEnv {
    /// 由 L10 配置 + 组合根总线构造装配输入（配置克隆，零 IO）。
    #[must_use]
    pub fn from_config(config: &ChimeraConfig, bus: EventBus) -> Self {
        Self {
            bus,
            repo_wiki_cfg: config.repo_wiki.clone(),
            workflow_cfg: config.workflow.clone(),
        }
    }
}

/// L5 能力端口聚合 —— L10 组合根只依赖本结构，不依赖 `WikiStore` 具体类型。
///
/// # WHY 四面端口必须同源出生
/// 检索面 / 写面 / 生命周期面 / 读面必须指向**同一个** `WikiStore` 实例：写面提交后前移的
/// 索引 epoch 只有被同一实例的生命周期面读到才一致；若四面各持一个实例，「写后立即
/// 检索」会读到旧索引。构造时只建**一个** `Arc<WikiStore>`，四面均由 `Arc::clone`
/// 得到同一份对象，不存在第二个实例。
///
/// # WHY 命名不沿用 L0 的检索/嵌入聚合类型
/// L0 那份聚合器属 GATED 面（`tests/knowledge_ports_gated.rs` 机械守卫「出现生产
/// 消费者即红」），语义与本结构不同；换名可同时避开该守卫与读者误读。
pub struct L5Ports {
    /// L0 检索端口（混合检索 / 按序批量回取 / 计数）。
    pub search: Arc<dyn nexus_contracts::knowledge::KnowledgeSearchPort>,
    /// L5 写面端口（条目 UPSERT / 归档 / 锚点 / Quest 原子沉淀）。
    pub write: Arc<dyn repo_wiki::ports::WikiWritePort>,
    /// L5 生命周期 / 运维端口（索引重建 / 指标刷新 / 事件总线注入 / 配置观测）。
    pub lifecycle: Arc<dyn repo_wiki::ports::WikiLifecyclePort>,
    /// L5 读面端口（列举 / 精确读取 / 分页 / 锚点审计 / 能力查询；W-V8 P2 / ADR-369）。
    pub read: Arc<dyn repo_wiki::ports::WikiReadPort>,
}

impl L5Ports {
    /// 由**一个** `WikiStore` 句柄派生四面端口（单实例四视图，零二次打开）。
    #[must_use]
    pub fn from_store(store: WikiStore) -> Self {
        let shared: Arc<WikiStore> = Arc::new(store);
        // WHY 用 turbofish 钉住 `Arc::<WikiStore>::clone`：裸 `Arc::clone(&shared)` 的
        // 泛型参数会被期望类型反向推导成 `dyn Trait`，参数随即与 `&Arc<WikiStore>` 对不上；
        // 钉住后返回值是 `Arc<WikiStore>`，再由带注解的 `let` 完成 unsize coercion。
        let search: Arc<dyn nexus_contracts::knowledge::KnowledgeSearchPort> =
            Arc::<WikiStore>::clone(&shared);
        let write: Arc<dyn repo_wiki::ports::WikiWritePort> = Arc::<WikiStore>::clone(&shared);
        let lifecycle: Arc<dyn repo_wiki::ports::WikiLifecyclePort> =
            Arc::<WikiStore>::clone(&shared);
        let read: Arc<dyn repo_wiki::ports::WikiReadPort> = Arc::<WikiStore>::clone(&shared);
        Self {
            search,
            write,
            lifecycle,
            read,
        }
    }
}

/// 工作流平面实体 —— 首次 `get()` 后常驻（store 与 port 共享同一 DB）
pub struct WikiWorkflowPlane {
    /// 【L10 只依赖此】L5 能力端口聚合
    pub ports: Arc<L5Ports>,
    /// 共享 wiki 存储（DAG handler 与命令直连读复用同一写线程/读池）
    ///
    /// 兼容层：L5 内部实现（`WikiWorkflowHandlers`）仍以具体类型为签名，尚未迁移的
    /// 调用点继续读本字段；迁移完成后由 4.4 依赖倒置整体移除。
    #[deprecated(note = "use ports")]
    pub store: WikiStore,
    /// L5 工作流端口（具体类型保留 `flush_audit` 停机语义——
    /// 进程退出前必须排空审计写线程，否则审计行随进程消亡）
    pub port: Arc<WikiWorkflowPort>,
    /// L5 指标**生产** registry（[`wire_l5_metrics`] 的注册目标）。
    ///
    /// WHY 独立实例而非 `BusLogger` 的那份：`BusLogger` 在组合根经
    /// `EventBus::set_logger` 被 `Arc` 收编（此后只可不可变借用），而本平面是
    /// **惰性**打开的（`OnceLock`）——store/port 出生时总线侧已无 `&mut Registry`
    /// 通道。故本平面显式构造一份生产 registry 并常驻于此。
    ///
    /// **消费面（W-V8 P5 / ADR-372）**：`experience_loop` 的既有
    /// `CHIMERA_METRICS_DUMP_PATH` 落盘路径追加编码本 registry
    /// （[`WorkflowPlane::l5_registry_source`] 提供 `'static` 只读句柄）。
    /// 仍无 HTTP 抓取端点（ADR-259 已否决 `/metrics` 端口暴露），该缺口不变。
    pub l5_registry: prometheus_client::registry::Registry,
    /// L5 指标句柄（与 `store` / `port` 共享同一组 `Arc`，非状态复制）。
    pub l5_metrics: repo_wiki::metrics::registry::L5MetricsHandle,
}

/// 把 L5 指标注册进组合根的 Prometheus `Registry`（生产路径，fail-closed）。
///
/// # WHY 独立函数
/// ① `build_with_sharding` 已是 fnlen 棘轮 GROWTH 红项，接线逻辑不得内联进去；
/// ② 注册失败必须**显式上抛**（重复注册 / 编码失败），抽成函数后 `get()` 只需一处 `?`，
///    杜绝「注册失败就跳过 ⇒ 指标面静默缺失」。
///
/// # 错误
/// 目标 registry 已含同名指标，或注册前编码 registry 失败 ⇒ `Err`。
pub fn wire_l5_metrics(
    registry: &mut prometheus_client::registry::Registry,
    store: &WikiStore,
    port: &WikiWorkflowPort,
) -> Result<repo_wiki::metrics::registry::L5MetricsHandle> {
    repo_wiki::metrics::registry::register_l5_metrics(
        registry,
        store.metrics_arc(),
        Arc::clone(port.telemetry()),
        port.audit_dropped(),
    )
    .map_err(|error| anyhow::anyhow!("L5 指标注册失败(fail-closed): {error}"))
}

/// 装配 `WikiWorkflowPlane`：同一 `WikiStore` 实例同时供给端口聚合与兼容句柄。
///
/// # WHY 抽成独立函数
/// ① `build_with_sharding` 已是 fnlen 棘轮红项（230→260），新增装配逻辑不得内联进去；
/// ② 把「deprecated 兼容字段」的填充点隔离到单一函数，`#[allow(deprecated)]` 的作用域
/// 随之收敛到这一处，不会顺带掩盖其它 deprecated 用法。
///
/// # WHY `store.clone()` 不算「第二个实例」
/// `WikiStore::clone` 只克隆句柄：写通道 / 读池 / HNSW 槽 / 事件总线插槽全部是内部
/// `Arc` 的 `Arc::clone`，**不开新连接、不新建写线程**，故 `ports` 与 `store` 指向同一
/// 底层实例。
#[allow(deprecated)] // WHY: 兼容层字段在本装配点同源填充（4.4 依赖倒置后才移除）
fn assemble_wiki_workflow_plane(
    store: WikiStore,
    port: WikiWorkflowPort,
    l5_registry: prometheus_client::registry::Registry,
    l5_metrics: repo_wiki::metrics::registry::L5MetricsHandle,
) -> WikiWorkflowPlane {
    WikiWorkflowPlane {
        ports: Arc::new(L5Ports::from_store(store.clone())),
        store,
        port: Arc::new(port),
        l5_registry,
        l5_metrics,
    }
}

/// 终态轮询上限 = 运行 deadline + 收尾宽限（内核 deadline 裁决后的落盘余量）
const WORKFLOW_FINALIZE_GRACE: std::time::Duration = std::time::Duration::from_secs(30);
/// 终态轮询间隔（短睡眠;快照读取为锁内短临界区，无事件流接口前的最简观测）
const WORKFLOW_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(10);

impl WorkflowPlane {
    /// 构造惰性平面（不触盘;打开推迟到首个 DAG 消费者）
    ///
    /// `env`：组合根共享事件总线 + L10 两段配置 —— 注入生产 WikiStore，使写线程
    /// 提交后真实投递 `WikiUpdated`（ADR-357 DEC-L5-17），并让存储面/端口资源界
    /// 真正由配置驱动（P1 配置面收敛）。
    #[must_use]
    pub fn new(db_path: std::path::PathBuf, env: WorkflowPlaneEnv) -> Self {
        Self {
            db_path,
            bus: env.bus,
            repo_wiki_cfg: env.repo_wiki_cfg,
            workflow_cfg: env.workflow_cfg,
            // WHY 在构造点建（零 IO）：`GsoeWorkflowSinks` 是纯内存容器；惰性打开的
            // 语义不变（`get()` 未调用前不触盘、不注册任何执行体）。
            #[cfg(feature = "r2_unfreeze")]
            gsoe_sinks: Arc::new(GsoeWorkflowSinks::default()),
            cell: Arc::new(OnceLock::new()),
        }
    }

    /// L5 生产 registry 的**只读**出口（`None` = 平面尚未打开）。
    ///
    /// WHY 返回 `Option` 而非触发 `get()`：指标落盘 / 抓取面**不得**为观测而
    /// 打开 wiki 库（那会给非消费者命令付「建库 + 审计写线程」的行为税，与
    /// 惰性平面「零打开税」的立意直接冲突）。未初始化时调用方必须**显式降级**。
    #[must_use]
    pub fn l5_registry(&self) -> Option<&prometheus_client::registry::Registry> {
        self.cell.get().map(|plane| &plane.l5_registry)
    }

    /// 克隆一个可移入 `'static` 后台任务的只读 L5 registry 句柄（零 IO）。
    #[must_use]
    pub fn l5_registry_source(&self) -> L5RegistrySource {
        L5RegistrySource {
            cell: Arc::clone(&self.cell),
        }
    }

    /// gsoe 评估正文回流通道（与本平面注册的分块执行体**同源**）
    ///
    /// 提交方（`commands::evolve::run_evaluation_dag`）必须用本句柄构造 handler
    /// 注册表，否则分块开启时整体路径与分块路径会写进两个不同的 sinks。
    #[cfg(feature = "r2_unfreeze")]
    #[must_use]
    pub fn gsoe_sinks(&self) -> Arc<GsoeWorkflowSinks> {
        Arc::clone(&self.gsoe_sinks)
    }

    /// wiki DB 路径（审计诊断输出用）
    #[must_use]
    pub fn db_path(&self) -> &std::path::Path {
        &self.db_path
    }

    /// 终态轮询上限（配置运行 deadline + 收尾宽限）
    ///
    /// WHY 从常量改为配置派生：P1 起 `run_timeout` 来自 `workflow.run_timeout_ms`
    /// （L10 默认段钉的是重构前生产硬编码的 900s，非 L5 库默认 300s），
    /// 等待上限必须跟着走，否则配置调大 deadline 时会被一个写死的等待上限提前砍掉。
    /// 默认 `900s + 30s = 930s`，与重构前的 `WORKFLOW_WAIT_TIMEOUT` 逐字一致。
    #[must_use]
    pub fn wait_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.workflow_cfg.run_timeout_ms) + WORKFLOW_FINALIZE_GRACE
    }

    /// 取（或首开）工作流平面：WikiStore + WikiWorkflowPort 同 DB 出生
    ///
    /// 打开失败显式上抛（不静默降级为直连接口——DAG 失败必须可观测,
    /// x-23 歧义裁决 #3）；重复调用返回同一 `Arc`。
    pub async fn get(&self) -> Result<Arc<WikiWorkflowPlane>> {
        if let Some(plane) = self.cell.get() {
            return Ok(Arc::clone(plane));
        }
        let db_path = self.db_path.clone();
        // WHY 带 bus 打开:写线程提交后路径据此投递 `WikiUpdated`
        // (ADR-357 DEC-L5-17)。DAG handler 持的是本 store 的 clone,
        // 而 clone 共享同一 bus 插槽 ⇒ handler 侧写入同样真实投递。
        // WHY 带 cfg 打开:与命令面（wiki/grep）走同一配置化入口，杜绝两套维度/读池。
        let store = crate::db_open::open_wiki_store_with_bus_and_config(
            db_path.clone(),
            self.bus.clone(),
            &self.repo_wiki_cfg,
        )
        .await?;
        let config = crate::config_mapping::workflow_config_to_port_config(&self.workflow_cfg)?;
        let port = WikiWorkflowPort::open(&db_path, config)
            .map_err(|e| anyhow::anyhow!("WikiWorkflowPort 打开失败(fail-closed): {e}"))?;
        // W-V8 P3（ADR-370）：注册 `FitnessEvaluate` 分块 CPU 执行体。
        // WHY 注册失败必须显式上抛：静默跳过会让「配了 cpu_chunk_size > 0 却没生效」
        // 在观测面上不可见（driver 侧对未注册 kind 本就 fail-closed 拒绝，此处只是
        // 把装配错误提前到打开点）。默认 `cpu_chunk_size = 0` ⇒ driver 不进分派面，
        // 注册本身零行为变更。
        #[cfg(feature = "r2_unfreeze")]
        port.register_chunked_cpu_handler(Arc::new(
            crate::workflow_chunked::FitnessEvaluateChunked::new(Arc::clone(&self.gsoe_sinks)),
        ))
        .map_err(|e| anyhow::anyhow!("分块 CPU 执行体注册失败(fail-closed): {e}"))?;
        // D-17（W-V7 / ADR-367）：L5 指标注册进生产 registry —— 这是 store 与 port
        // 都已构造、且 registry 可变借用可得的唯一时刻。注册失败显式上抛（fail-closed），
        // 绝不静默跳过：指标面静默缺失比装配失败更难诊断。
        let mut l5_registry = prometheus_client::registry::Registry::default();
        let l5_metrics = wire_l5_metrics(&mut l5_registry, &store, &port)?;
        Ok(Arc::clone(self.cell.get_or_init(|| {
            Arc::new(assemble_wiki_workflow_plane(
                store,
                port,
                l5_registry,
                l5_metrics,
            ))
        })))
    }
}

/// 节点声明需求 —— `workflow_node_spec` 的命名参数载体
/// （clippy 七参上限:预算/重试/优先级聚合成单结构,调用点可读性反升）
#[derive(Debug, Clone)]
pub struct WorkflowNodeReq {
    /// 节点 ID（图内唯一）
    pub id: String,
    /// 业务种类（handlers 键控依据）
    pub kind: WorkflowKind,
    /// 前驱依赖
    pub dependencies: Vec<NodeId>,
    /// 资源亲和（内核选路）
    pub resource: ResourceClass,
    /// 节点级绝对执行上限
    pub max_duration: std::time::Duration,
    /// 最大尝试次数（≥1;Transient/DeadlineExceeded 才退避重试）
    pub max_attempts: u32,
    /// 调度优先级
    pub priority: nexus_contracts::TaskPriority,
}

/// 构造节点规格（输入 digest 由提交方对输入正文计算，审计只留 digest）
#[must_use]
pub fn workflow_node_spec(req: &WorkflowNodeReq, input: &[u8]) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(req.id.clone()),
        kind: req.kind,
        dependencies: req.dependencies.clone(),
        priority: req.priority,
        resource: req.resource,
        budget: ResourceBudget {
            max_items: 1,
            max_bytes: input.len().max(1),
            max_duration: req.max_duration,
        },
        retry: RetryPolicy {
            max_attempts: req.max_attempts.max(1),
            initial_backoff: std::time::Duration::from_millis(50),
            max_backoff: std::time::Duration::from_secs(1),
        },
        input_digest: repo_wiki::workflow::handler::sha256_hex(input),
    }
}

/// 提交 DAG 并等待终局（含审计 flush）——非 `Succeeded` 产出可观测诊断
///
/// # 失败可观测（x-23 歧义裁决 #3：不吞错）
/// 运行非 Succeeded（含 Partial——部分技能加载失败不得静默降级）时，
/// 错误面携带 `dag_id` / `run_id` / 终态 / 逐失败节点（状态+错误摘要） /
/// 审计落点（`workflow_runs` + `workflow_node_audit` @ wiki DB）。
/// 提交方 CLI 命令原样上抛，退出码非零。
///
/// # 审计 flush
/// 端口审计走专用写线程（`try_send` 有界队列）;one-shot 命令进程退出
/// 即丢未刷盘行。此处终态后显式 flush，保证 run/node 审计行可查询。
pub async fn run_workflow_to_completion(
    plane: &WorkflowPlane,
    submission: WorkflowSubmission,
) -> Result<WorkflowSnapshot> {
    let resolved = plane.get().await?;
    let dag_id = submission.spec.id.to_string();
    let audit_at = format!(
        "workflow_runs/workflow_node_audit @ {}",
        plane.db_path.display()
    );
    let port: Arc<dyn WorkflowPort> = resolved.port.clone();
    let run_id = port.submit(submission).await.map_err(|e| {
        crate::error::ChimeraCliError::EngineError(format!("工作流提交失败(dag={dag_id}): {e}"))
    })?;
    let wait_timeout = plane.wait_timeout();
    let deadline = std::time::Instant::now() + wait_timeout;
    let snapshot = loop {
        let snap = port.snapshot(run_id.clone()).await.map_err(|e| {
            crate::error::ChimeraCliError::EngineError(format!(
                "工作流快照读取失败(run_id={run_id}): {e}"
            ))
        })?;
        if !matches!(snap.state, WorkflowRunState::Running) {
            break snap;
        }
        if std::time::Instant::now() > deadline {
            let _ = port.cancel(run_id.clone()).await;
            return Err(crate::error::ChimeraCliError::EngineError(format!(
                "工作流等待终态超时(dag={dag_id}, run_id={run_id}, 上限 {wait_timeout:?}; 审计: {audit_at})"
            ))
            .into());
        }
        tokio::time::sleep(WORKFLOW_POLL_INTERVAL).await;
    };
    // 审计 flush：终局 run 行 + 全部 node 行在此刻落盘（进程退出前的确定性回执）
    // WHY 显式上抛：flush 失败 = 审计可能未落盘，one-shot 命令必须在退出前可诊断
    // （旧实现 `let _ =` 静默吞掉队列满/写线程退出两类失败）。
    resolved.port.flush_audit().await.map_err(|error| {
        crate::error::ChimeraCliError::EngineError(format!(
            "审计 flush 失败(dag={dag_id}, 审计位置: {audit_at}): {error}"
        ))
    })?;
    if matches!(snapshot.state, WorkflowRunState::Succeeded) {
        return Ok(snapshot);
    }
    let failed_nodes: Vec<String> = snapshot
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.state,
                WorkflowNodeState::Failed
                    | WorkflowNodeState::Cancelled
                    | WorkflowNodeState::Skipped
            )
        })
        .map(|node| {
            format!(
                "{}[{:?}]{}",
                node.node_id.as_str(),
                node.state,
                node.error
                    .as_ref()
                    .map(|error| format!(": {error}"))
                    .unwrap_or_default()
            )
        })
        .collect();
    Err(crate::error::ChimeraCliError::EngineError(format!(
        "工作流运行失败: dag={dag_id} run_id={} state={:?} 失败节点=[{}]; 审计位置: {audit_at}",
        snapshot.run_id,
        snapshot.state,
        failed_nodes.join(", "),
    ))
    .into())
}

/// 集中装配产物 — 依赖注入的一揽子载体（C12）
///
/// `bus` 为 `EventBus`（Clone = Arc 引用计数，廉价共享）；`engine` 为 owned，
/// 由 [`build_app_server`] 移入 `QuestBackend`（真实状态源归协议宿主持有）。
/// `gea` / `gqep` 为 M12（ADR-185 D1/D3）接线句柄：Arc 共享实例，
/// 分别注入 mas orchestrator（委托前门控激活）与 doctor（探针并行 gather）。
/// R2 解冻阶段③ 前置：`evolution_orchestrator` 封装进化引擎 + 熔断器 + 后悔率采集。
pub struct AppContext {
    /// 事件总线（全部组件共享的通信通道）
    pub bus: EventBus,
    /// L9 编排引擎（真实状态源，QuestCreated 等事件经 bus 广播）
    pub engine: QuestEngine,
    /// 协议宿主配置（由 ChimeraConfig 派生；字段级映射待协议配置面扩展）
    pub server_config: AppServerConfig,
    /// GEA 门控激活器（M12 / ADR-185 D1；E01-E08 编制已注册，共享给 mas）
    pub gea: Arc<gea_activator::GeaActivator>,
    /// MAS 根协调器：同一进程内的 Agent 所有权与生命周期状态源，供 agent 命令读写。
    pub orchestrator: Arc<chimera_mas::RootOrchestrator>,
    /// GQEP 聚集执行器（M12 / ADR-185 D3；doctor 探针并行 gather 复用）
    pub gqep: Arc<gqep_executor::GqepExecutor>,
    /// 多代理调度控制面（P1 候选③ / ADR-211 Accepted 2026-10-12；
    /// `agent spawn` 前 claim 准入——claim/lease/quota，单任务即有真实语义）。
    /// `with_rate_limit` 护栏随批装配（ephemeral 进程内生效；跨进程留待常驻宿主）。
    pub sched: Arc<mas_sched::SimplePeerScheduler>,
    /// 推测上下文缓存（M13 / ADR-161 路径①；SccCache Clone=Arc 共享,
    /// doctor scc_cache 探针经此真实消费 stats()）
    pub scc: scc_cache::SccCache,
    /// 工具运行时 — 强制沙箱四环派发链（policy → sandbox → route → transport）
    ///
    /// WHY 在组合根而非各命令：四环链的沙箱层是**全局安全前置**，
    /// 在命令层装配必然遗漏某条路径 —— 这正是 ADR-238 落地后仍存在的
    /// 「四环链只被单元测试覆盖、生产路径无调用点」缺口（ADR-240 P-01）。
    ///
    /// 传输环 delegate 在此**唯一装配**为 [`crate::exec_plan::BuiltinToolExecutor`]
    /// （ADR-244 D1）。此前 `exec` 路径局部再装配一份，导致同进程内两种传输语义
    /// （同名工具两种归因）；收敛后 `exec` 复用本字段，策略规则与默认动作单源。
    pub tool_runtime: Arc<gqep_executor::tool_runtime::SandBoxedDispatchChain>,
    /// 与四环链传输环共享的 ToolPlane；计划面复用其预算仲裁实例。
    pub tool_plane: Arc<gqep_executor::tool_plane::ToolRuntime>,
    /// SubAgent Quest 执行引擎（ADR-257 D1/D2：与 [`Self::engine`] 浅共享同一
    /// Quest 注册表；tokio 异步锁允许跨 await 持有——join_next 收 `&mut`
    /// （JoinSet 所有权语义），同一实例 spawn/join 串行化代价已登记 ADR-257）。
    /// D3：第一波仅装配 + 句柄暴露，驱动入口由命令面后续波次挂接。
    pub subagent_engine: Arc<tokio::sync::Mutex<nexus_app_server::SubAgentQuestEngine>>,
    /// hook.* 双轨注册表（ADR-258：P3 注册面闭合——14 个 hook.* 生命周期事件
    /// 经 HookEventBridge::register_all 幂等注册;轨二不占 154 变体数。
    /// r2_island_repayment feature 门控——nexus-hook 为 GATED 轨道 optional 依赖,
    /// 默认构建零符号/零边,可达性棘轮 38 不变。触发实例经 trigger_from_audit
    /// + register 挂载,消费方 get/serialize 拉取）。
    #[cfg(feature = "r2_island_repayment")]
    pub hook_registry: std::sync::Arc<event_bus::DynamicEventRegistry>,
    /// WI-D1：跨厂商辩论激活输入。`None`=未启用（默认，主干恒绿）；
    /// `Some(names)`=组合根从 `config.model_router` 解析出的去重 provider 通道名，
    /// 供 `chimera parliament` 命令经 `CrossVendorDebate::from_provider_names` 注入。
    pub cross_vendor_providers: Option<Vec<String>>,
    /// W2-A（P-1）：SandboxViolation 打标计数面 —— L9 订阅载体
    /// （`SecurityViolationSink`）的共享观测表，供下游（TUI 等）读取。
    pub security_flags: Arc<quest_engine::SecurityViolationFlags>,
    /// Task 7（D-08/D-09/D-20）：进化反馈接线束 —— 全进程唯一的算子路由器 +
    /// 有界反馈状态 + 四计数指标 sink。experience_loop 与 EvolutionOrchestrator
    /// 注入同一实例，杜绝同名不同装配的第二路由器。
    pub evolution_feedback_plane: EvolutionFeedbackPlane,
    /// x-23 Task 10：L5 工作流平面（惰性 `WorkflowPort` 装配）。
    /// `chimera wiki --ingest/--skills/<query>` 与 `chimera evolve`（r2_unfreeze）
    /// 经其提交真实 DAG；非消费者命令零打开税。
    pub workflow: WorkflowPlane,
    /// R2 解冻阶段③ 前置：进化编排器（封装 propose→collect→commit 主路径）
    #[cfg(feature = "r2_unfreeze")]
    pub evolution_orchestrator: Option<EvolutionOrchestrator>,
    /// 非 r2_unfreeze 构建下的字段占位(保持元组尺寸一致,无运行时足迹)
    ///
    /// WHY `fn() -> ()` 而非 `*const u8`：裸指针使 AppContext 变成 `!Send + !Sync`，
    /// 任何未来 `tokio::spawn(dispatch)` 都会编译失败。函数指针是 Send+Sync 的零尺寸占位。
    #[cfg(not(feature = "r2_unfreeze"))]
    pub _evolution_orchestrator_placeholder: std::marker::PhantomData<fn() -> ()>,
    /// L8 策略封顶共享守卫：`enable_strategy_cap=true` 时由组合根创建并订阅，
    /// 供 `chimera parliament` 经 `with_strategy_cap` 注入（默认 None 零行为变化）。
    pub strategy_cap: Option<Arc<parliament::StrategyCapGuard>>,
    /// 组合根后台任务句柄（策略封顶订阅器等；与既有 handles 同生命周期语义）。
    pub background_tasks: Vec<tokio::task::JoinHandle<()>>,
    /// 进程内唯一的 L9 无头运行时（首次 `ensure_quest_runtime` 调用时由组合根启动并缓存）。
    ///
    /// WHY 收归 AppContext（R3-W1）：run / TUI / app-server 三入口此前各自
    /// `QuestRuntime::start_with_ports` 启动一份运行时；入口虽互斥，但运行时所有权分散在
    /// 命令层。由组合根持有后入口只取用同一实例，进程内不再存在第二份生命周期桥/Ambient
    /// 订阅（G-176 守卫命令层不得直启）。
    quest_runtime: OnceLock<Arc<quest_engine::QuestRuntime>>,
    /// 首次启动运行时所用配置（二次请求不一致时仅 warn；不随二次请求变化）。
    quest_runtime_config: OnceLock<quest_engine::QuestRuntimeConfig>,
}

// 编译期断言：AppContext 必须可跨任务共享（防止未来 spawn 才暴露 !Send/!Sync）。
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<AppContext>();
};

impl AppContext {
    /// 启动或复用进程内唯一的 L9 无头运行时（幂等）。
    ///
    /// # 参数
    /// - `engine`：运行时观察的引擎视图。TUI 普通模式传带检查点能力的派生视图
    ///   （`with_checkpoint_capability` 与原 `ctx.engine` 浅共享状态，保留 Ambient 检查点能力）；
    ///   其余入口传 `ctx.engine` 的浅克隆视图（`Arc::new(ctx.engine.clone())`）。
    /// - `config` / `ports`：仅在**首次**调用生效（三入口进程内互斥，正常路径只会有一次首调）；
    ///   后续调用返回同一 `Arc`，配置不一致时 `warn!` 不二次启动。
    ///
    /// # 运行时要求
    /// 必须在 tokio runtime 上下文中调用（内部 `tokio::spawn` 生命周期桥/Ambient 任务）。
    ///
    /// # 所有权
    /// 返回的 `Arc<QuestRuntime>` 与 `AppContext` 共享强引用；全部 drop 时
    /// `QuestRuntime::drop` 触发 `shutdown()`。需要等待退出时用 `shutdown_and_wait`。
    #[must_use]
    pub fn ensure_quest_runtime(
        &self,
        engine: Arc<quest_engine::QuestEngine>,
        config: quest_engine::QuestRuntimeConfig,
        ports: quest_engine::QuestRuntimePorts,
    ) -> Arc<quest_engine::QuestRuntime> {
        if let Some(existing) = self.quest_runtime.get() {
            if let Some(&started) = self.quest_runtime_config.get() {
                if started != config {
                    tracing::warn!(
                        ?config,
                        ?started,
                        "QuestRuntime 已启动；忽略不一致的配置请求（首次调用配置生效）"
                    );
                }
            }
            return Arc::clone(existing);
        }
        let runtime = self.quest_runtime.get_or_init(|| {
            let _ = self.quest_runtime_config.set(config);
            Arc::new(quest_engine::QuestRuntime::start_with_ports(
                self.bus.clone(),
                engine,
                config,
                ports,
            ))
        });
        Arc::clone(runtime)
    }

    /// 已启动的 L9 无头运行时句柄（未调用过 `ensure_quest_runtime` 时为 `None`；诊断/测试用）。
    #[must_use]
    pub fn quest_runtime(&self) -> Option<Arc<quest_engine::QuestRuntime>> {
        self.quest_runtime.get().map(Arc::clone)
    }
}

/// 工具运行时策略 — 组合根从声明式配置源派生的 execpolicy 规则集与默认动作
///
/// # 规则源（F-01 / ADR-246）
///
/// 此前本函数硬编码 `(Vec::new(), Allow)`，策略环在生产路径形同虚设；ADR-246
/// 落地 `ChimeraConfig.tool_policy` 声明式段（nexus-core 纯类型，本函数负责
/// L1 类型 → L4 `seccore::execpolicy` 的映射——依赖方向 L10→L1→L4 合法）。
/// 装配期一次读取，**无热加载**：运行期切换策略属安全能力开关（ADR-242 §3.5）。
///
/// # WHY 默认动作缺省是 Allow 而非零信任 Deny
///
/// `seccore::execpolicy::ExecPolicy::new()` 的零信任默认是 `Deny`（未声明即拒绝），
/// 适用于「声明式白名单」语义。但 CLI 的工具执行路径在 ADR-240 接线前**本来
/// 就没有策略层**，把默认动作改成 `Deny` 会**削减现有功能**：所有工具调用从
/// 「可执行」变成「一律拒绝」。因此缺省姿态是 `Allow`（配置缺省同值）；需要
/// 零信任白名单的部署方在配置里显式声明 `default_action: deny`——**Deny 只有
/// 用户显式声明才生效**（ADR-240 D2 先例）。
///
/// **沙箱层独立于本函数真实生效**：注入形态、提权、沙箱逃逸、数据泄露、篡改
/// 六类拦截模式对 `tool_name + args_json` 完整生效（ADR-238 D4 安全论证）。
///
/// # 非法规则的处置（边界诚实）
///
/// - `action` 非法值：serde 边界硬失败（`load()` 退 1，错误可定位到非法值）；
/// - `pattern` 无有效 program（空/全空白）：跳过该条并 `tracing::warn!`
///   （fail-soft per-rule——一条笔误不拖垮整份策略，也不静默吞掉其余规则）。
///
/// # 回滚
/// 传输环已在组合根唯一装配为 `Some(BuiltinToolExecutor)`（ADR-244 D1），
/// 四环 policy→sandbox→route→transport 真实生效；回退本函数到 `(vec![], Allow)`
/// 即回到 ADR-246 前语义，不涉及任何安全层降级。
#[must_use]
pub fn tool_runtime_policy(
    config: &ChimeraConfig,
) -> (
    Vec<seccore::execpolicy::ExecPolicyRule>,
    seccore::execpolicy::PolicyAction,
) {
    let section = &config.tool_policy;
    let default_action = match section.default_action {
        ToolPolicyAction::Allow => seccore::execpolicy::PolicyAction::Allow,
        ToolPolicyAction::Ask => seccore::execpolicy::PolicyAction::Ask,
        ToolPolicyAction::Deny => seccore::execpolicy::PolicyAction::Deny,
    };
    let mut rules = Vec::with_capacity(section.rules.len());
    for def in &section.rules {
        let Some((program, args_glob)) = def.pattern_parts() else {
            tracing::warn!(
                pattern = %def.pattern,
                "tool_policy 规则 pattern 无有效 program 名，该条忽略（其余规则不受影响）"
            );
            continue;
        };
        let action = match def.action {
            ToolPolicyAction::Allow => seccore::execpolicy::PolicyAction::Allow,
            ToolPolicyAction::Ask => seccore::execpolicy::PolicyAction::Ask,
            ToolPolicyAction::Deny => seccore::execpolicy::PolicyAction::Deny,
        };
        // 每条配置规则连续展开等价名，保持全局首次命中语义；拆成全局两轮会改变优先级。
        for equivalent_program in crate::tool_plane::unified_adapter::policy_program_names(program)
        {
            rules.push(seccore::execpolicy::ExecPolicyRule {
                pattern: seccore::execpolicy::RulePattern::new(equivalent_program, args_glob),
                action,
            });
        }
    }
    (rules, default_action)
}

/// 从声明式配置构造唯一的共享执行策略实例。
#[must_use]
pub fn tool_exec_policy(config: &ChimeraConfig) -> Arc<seccore::execpolicy::ExecPolicy> {
    let (rules, default_action) = tool_runtime_policy(config);
    let mut policy = seccore::execpolicy::ExecPolicy::with_default_action(default_action);
    for rule in rules {
        policy = policy.add_rule(rule);
    }
    Arc::new(policy)
}

/// 构建 L8 策略封顶共享守卫与订阅任务（W2 A-09）
///
/// 仅 `config.enable_strategy_cap=true` 时创建并挂载；默认 off 返回 `(None, vec![])`，
/// 行为与引入前一致。
fn build_strategy_cap_guard(
    config: &ChimeraConfig,
    bus: &EventBus,
) -> (
    Option<Arc<parliament::StrategyCapGuard>>,
    Vec<tokio::task::JoinHandle<()>>,
) {
    if config.enable_strategy_cap {
        let guard = Arc::new(parliament::StrategyCapGuard::default());
        let handle = parliament::spawn_strategy_cap_subscriber(Arc::clone(&guard), bus.clone());
        (Some(guard), vec![handle])
    } else {
        (None, Vec::new())
    }
}

/// 装配 AppContext（唯一组合根入口，C12）
///
/// # 参数
/// - `config`：四源合并后的 CLI 配置。当前用于装配观测（版本号日志）；
///   `model_router`/`quest` section 到 `AppServerConfig` 的字段级映射
///   待协议配置面扩展（`AppServerConfig` 现仅 2 字段，见 c1 报告设计决策）。
///
/// # 标准装配步骤（M4-P2）
/// 1. 构造 EventBus + QuestEngine（bus/engine 共享同一 Arc 内核）；
/// 2. 注册 Critical 旁路订阅者（C3 契约全局生效——不再仅 serve/acp 协议宿主，
///    全部经组合根的命令进程内 Critical 事件均有真实消费者兜底）。
/// 3. 装配工具运行时四环链（ADR-240）：policy → sandbox → route → transport。
///
/// # 错误
/// 当前构造链不可失败（EventBus/QuestEngine 均无失败构造）；
/// 保留 `Result` 语义以便未来装配引入不可恢复预检时调用方 warn 降级
/// （对齐 main.rs init_mca_gateway 的优雅降级惯例）。
///
/// # 运行时要求
/// 内部经 [`spawn_critical_subscriber`] 调 `tokio::spawn`，**必须在 tokio runtime
/// 上下文调用**（无 runtime 时 `tokio::spawn` panic）。当前全部调用方
/// （dispatch async 主链、serve/acp 的 `async fn`、各命令 wrapper、
/// `#[tokio::test]`）满足此前置；同步上下文（如 proptest 闭包）须先建
/// runtime 再 `block_on` 驱动（见 tests/composition_root_e2e.rs 范式）。
pub fn build(config: &ChimeraConfig) -> Result<AppContext> {
    // 库调用方默认保 Auto：保持与既有 `EventBus::new()`+leaf opt-in 完全一致的语义
    // （9 crate 10 处 try_enable_sharding 调用点零行为变更）。CLI 路径经
    // `commands/mod.rs` 按 `spec::plan` 选定的策略调 `build_with_sharding`。
    build_with_sharding(config, crate::spec::ShardingPolicy::Auto)
}

/// 装配 AppContext，并按宿主类型注入事件分片策略（性能重构 D1）。
///
/// 与 [`build`] 的唯一差异：`ShardingPolicy::Off` 时在 `EventBus::new()` 之后、
/// 任何 leaf 组件（`GqepExecutor::new` / `SccCache::new`）构造之前调用
/// `bus.without_sharding()`，屏蔽后续 `try_enable_sharding` 的 64 worker spawn。
/// `Critical` mpsc 旁路、单流 broadcast、漏发率语义均不变（仅关并行扇出）。
pub fn build_with_sharding(
    config: &ChimeraConfig,
    sharding: crate::spec::ShardingPolicy,
) -> Result<AppContext> {
    let (bus, tool_batch_sink, feedback_sinks) = build_event_bus(sharding);
    let engine = quest_engine_from_env(&bus);
    // ADR-257 D1 案 β：QuestEngine 浅 Clone 共享给 SubAgentQuestEngine——
    // 同一引擎状态的两个视图（Quest 注册表/事件总线共享，非独立副本）。
    // D2：AppContext 持 Arc<tokio::sync::Mutex<…>>（join_next 收 &mut，
    // JoinSet 所有权语义 ⇒ 同一实例 spawn/join 串行化，代价已登记 ADR-257）。
    // D3：第一波仅装配 + 句柄暴露——「Quest 分解自动委托」机制不存在
    // （deepdive §7.2 实证），驱动入口由命令面后续波次挂接，不虚构委托。
    let subagent_engine = Arc::new(tokio::sync::Mutex::new(
        nexus_app_server::SubAgentQuestEngine::new(engine.clone()).with_event_bus(bus.clone()),
    ));
    // M12(ADR-185 D1/D3):gea + gqep 组合根装配——与 bus 同生命周期,
    // Arc 共享实例注入 mas orchestrator / doctor(非"构造即丢弃":
    // agent 命令经 with_gea 消费 gea,doctor 经 gather_collected 消费 gqep)。
    // gea 构造可失败(config 校验),失败即装配失败——mas_gea_config 为
    // crate 内常量恒合法,此处 ? 仅保留未来配置面扩展的诚实错误路径。
    // ADR-275（W9）：分段计时（零行为变化）。
    //
    // 下面四段（gea / gqep / sched / scc）彼此无数据依赖，只共享 `bus.clone()`——
    // 是装配期并行的天然候选。但「可并行」不等于「值得并行」：并行要付线程
    // spawn 的固定成本（≈293µs/线程，见 coordinator.rs 先例）。先用数据裁决，
    // 再决定是否引入 `join!`/`thread::scope`；结论见 ADR-275 D2（否决并行）。
    let phase_t = std::time::Instant::now();
    let gea =
        gea_activator::GeaActivator::new(chimera_mas::gea_bridge::mas_gea_config(), bus.clone())
            .context("组合根装配 GeaActivator 失败(config 校验)")?;
    // E01-E08 静态编制 → gea 动态画像(幂等,启动期一次性)
    chimera_mas::gea_bridge::register_mas_experts(&gea);
    let gea_ms = phase_t.elapsed().as_secs_f64() * 1000.0;

    // P1 候选③（ADR-211 Accepted 2026-10-12）:mas-sched claim 准入调度器。
    // WHY with_rate_limit: broker 护栏（防轮询风暴）随批携带；ephemeral 进程内
    // 单次 claim 不触发阈值，跨进程防护留待常驻宿主（serve/tui）复用同一实例。
    // 运行期开关为 env 三态 CHIMERA_SCHED_CLAIM（off 默认），非 feature。
    let phase_t = std::time::Instant::now();
    let sched = mas_sched::SimplePeerScheduler::with_rate_limit(60, 60_000);
    let sched_ms = phase_t.elapsed().as_secs_f64() * 1000.0;

    let phase_t = std::time::Instant::now();
    // M13(ADR-161 路径①):scc-cache 组合根装配——默认配置(容量 256,零 IO 轻构造),
    // 与 bus 同生命周期;doctor scc_cache 探针每次运行经 ctx.scc 真实消费
    // stats()(非"构造即丢弃");CacheHit/Miss 事件仅由真实缓存访问触发,
    // 装配本身零事件流量(零行为变化)。
    let scc = scc_cache::SccCache::new(scc_cache::SccConfig::default(), bus.clone());
    let scc_ms = phase_t.elapsed().as_secs_f64() * 1000.0;

    // SharedToolPlane 预装配：四环链装配点在此提前触发共享单例（OnceLock 首调
    // 决定缓存），LLM 面 `ensure_tool_plane_from_config` 后续取同一实例——MCP 会话池、
    // 调度器、注册表全进程唯一。
    let shared_plane = ensure_tool_plane_from_config(config)
        .map_err(|e| anyhow::anyhow!("共享工具执行面装配失败（四环链前置）: {e:#}"))?;
    let ToolRuntimeAssembly {
        gqep,
        tool_runtime,
        gqep_ms,
        tool_runtime_ms,
    } = assemble_tool_runtime_chain(config, &bus, shared_plane, tool_batch_sink)?;
    tracing::debug!(
        gea_ms,
        gqep_ms,
        sched_ms,
        scc_ms,
        tool_runtime_ms,
        "composition phase timings"
    );
    // ADR-258（P3/U-03）：hook.* 双轨注册面闭合——DynamicEventRegistry 生产
    // 构造点落组合根（深审增补项 D1：EventBus 不持有该 registry，挂 L1 需动
    // 结构已否决）；register_all 幂等注册 14 个 hook.* 生命周期事件（轨二,
    // 不占 154 变体数）。r2_island_repayment feature 门控（nexus-hook 为
    // GATED 轨道 optional 依赖——默认构建零符号/零边，可达性棘轮 38 不变）。
    // 同步构造 + 同步注册，无 spawn ⇒ subscribe-before-spawn 纪律天然成立。
    #[cfg(feature = "r2_island_repayment")]
    let hook_registry = {
        let registry = std::sync::Arc::new(event_bus::DynamicEventRegistry::new());
        nexus_hook::event_bridge::HookEventBridge::register_all(&registry);
        registry
    };
    // M4-P2: C3 Critical 旁路注册上提为 build() 标准装配步骤（subscribe 在
    // engine 构造后、AppContext 移出前同步完成，§4.4 反模式 3 纪律）。
    spawn_critical_subscriber(&bus);

    // W2-A（P-1）：SandboxViolation L9 订阅载体装配 —— quest-engine 打标
    // 计数面入 AppContext 供下游观测（TUI 等）；订阅任务句柄同
    // spawn_critical_subscriber 先例不保留（纯消费型订阅者，无状态需回收）。
    let security_flags = Arc::new(quest_engine::SecurityViolationFlags::default());
    quest_engine::SecurityViolationSink::spawn_task(&bus, Arc::clone(&security_flags));

    // Task 7(D-20):进化反馈接线束在组合根单点装配 —— router/feedback state/metric
    // sinks 同源出生;下游(evolve 编排器、TUI experience_loop)只克隆不重建。
    let evolution_feedback_plane = EvolutionFeedbackPlane::assemble(feedback_sinks);

    // R2 解冻阶段③ 前置：进化编排器装配（T3.1,feature-gated）
    #[cfg(feature = "r2_unfreeze")]
    let evolution_orchestrator = build_evolution_orchestrator(&bus, &evolution_feedback_plane)?;
    #[cfg(not(feature = "r2_unfreeze"))]
    let _evolution_orchestrator: Option<()> = None;
    tracing::debug!(
        version = %config.nexus.version,
        "AppContext assembled at composition root (C12, critical bypass wired, gea+gqep+scc wired)"
    );
    // 性能重构 P2-3：细分启动段——把「本命令实际是否分片」显式化，使 one-shot Off
    // 与长驻 Auto 的差异可归因（`assemble_ms` 只覆盖整段，不足以证明分片税已去掉）。
    // 必须在 `bus` 移入 AppContext 之前读 `sharding_enabled()`。
    tracing::info!(
        sharding_policy = ?sharding,
        sharding_enabled = bus.sharding_enabled(),
        "startup phase: shard"
    );
    let cross_vendor_providers = resolve_cross_vendor_providers(config);
    // WHY 传组合根这唯一 bus 实例（clone 共享同一 broadcast 通道）：wiki 写线程
    // 据此真实投递 `WikiUpdated`，auditor 的经验沉淀率分子才有真值
    // （ADR-357 DEC-L5-17）。禁止在此新建第二个 bus。
    let workflow_bus = bus.clone();
    let (strategy_cap, background_tasks) = build_strategy_cap_guard(config, &bus);
    let gea = Arc::new(gea);
    let orchestrator =
        Arc::new(chimera_mas::RootOrchestrator::new(bus.clone()).with_gea(Arc::clone(&gea)));
    Ok(AppContext {
        bus,
        engine,
        server_config: AppServerConfig::default(),
        gea,
        orchestrator,
        gqep: Arc::new(gqep),
        sched: Arc::new(sched),
        scc,
        subagent_engine,
        #[cfg(feature = "r2_island_repayment")]
        hook_registry,
        tool_runtime: Arc::new(tool_runtime),
        tool_plane: Arc::clone(shared_plane.runtime()),
        cross_vendor_providers,
        security_flags,
        evolution_feedback_plane,
        workflow: build_workflow_plane(config, workflow_bus)?,
        #[cfg(feature = "r2_unfreeze")]
        evolution_orchestrator,
        #[cfg(not(feature = "r2_unfreeze"))]
        _evolution_orchestrator_placeholder: std::marker::PhantomData,
        strategy_cap,
        background_tasks,
        quest_runtime: OnceLock::new(),
        quest_runtime_config: OnceLock::new(),
    })
}

/// 构造组合根共享 `EventBus`：分片开关 → BusLogger + 计数器注册 → Critical WAL 可选接线。
///
/// 返回 `(bus, tool_batch_sink, feedback_sinks)`；sink 句柄需由调用方注入对应装配点。
fn build_event_bus(
    sharding: crate::spec::ShardingPolicy,
) -> (
    EventBus,
    Arc<crate::metrics_sink::TelemetryBatchSink>,
    FeedbackMetricSinks,
) {
    let mut bus = EventBus::new();
    // D1：one-shot 命令在此关闭分片 opt-in，必须早于任何触发 try_enable_sharding
    // 的组件构造（gqep/scc）；显式 enable_sharding(n) 不受此开关影响（逃生门/测试）。
    if sharding == crate::spec::ShardingPolicy::Off {
        bus = bus.without_sharding();
    }
    // O-1 (ADR-191 D1): 挂载 L1 BusLogger，激活全套 Prometheus 计数器。
    // 此前 `EventBus::new()` 置 logger=None（bus.rs）⇒ logging.rs 指标生产死码。
    // BusLogger 自带 per-instance Registry（非全局默认），多次构造不冲突；
    // set_logger 为同步内联赋值，不影响后续 clone/&bus。指标导出(/metrics 或文件
    // dump)为 D1 后续增量，本步先接线使计数器真实累加。
    //
    // W3(ADR-248 C-A): 装配时序为「构造 → 注册批量归因计数器 → set_logger」——
    // 注册写的是 logger 内部 Registry，必须先于 Arc 收编（bus.rs:1113-1116 收值）；
    // sink 句柄在下方 SandBoxedDispatchChain 装配处经 with_batch_sink 注入。
    let mut bus_logger = BusLogger::new("chimera-cli");
    let tool_batch_sink = Arc::new(crate::metrics_sink::TelemetryBatchSink::register(
        &mut bus_logger,
    ));
    // Task 7(D-08):进化反馈 lag/drop/poison/evict 四计数注册进同一 Registry——
    // 必须先于 set_logger 的 Arc 收编;镜像 reporter 在 experience_loop 装配。
    let feedback_sinks = FeedbackMetricSinks::register(&mut bus_logger);
    bus.set_logger(bus_logger);
    // E-1 (ADR-191 D4): 可选 Critical WAL 持久化。默认关=保留 LogCriticalSink;
    // 设 CHIMERA_CRITICAL_WAL_PATH 则把“无 mpsc 订阅者”的 Critical 事件 JSONL 落盘,
    // 崩溃后 FileWalCriticalSink::replay 可审计(at-least-once)。走 env 而非新增
    // ChimeraConfig 段:避免动多段 Figment 与 config_sample 门(正式 config 化留后续;
    // ADR-246 的 tool_policy 段是首个走正式 config 化路径的安全邻域段)。
    if let Ok(wal_path) = std::env::var("CHIMERA_CRITICAL_WAL_PATH") {
        match event_bus::FileWalCriticalSink::open(&wal_path) {
            Ok(sink) => {
                bus = bus.with_critical_fallback(Arc::new(sink));
            }
            Err(e) => tracing::warn!(
                path = %wal_path, error = %e,
                "Critical WAL 打开失败,回退 LogCriticalSink"
            ),
        }
    }
    (bus, tool_batch_sink, feedback_sinks)
}

/// 由 env 三态开关（`CHIMERA_QUEST_DEPENDENCY_MODE`）决定依赖推断模式的 `QuestEngine`。
fn quest_engine_from_env(bus: &EventBus) -> QuestEngine {
    // WP-E（R7）：依赖推断模式经 env 三态开关接入（CHIMERA_QUEST_DEPENDENCY_MODE），
    // 默认未设 = Linear = 历史行为（分解器线性链 + run --execute 单批派发，逐字节等价）。
    // WHY 走 env 而非 ChimeraConfig：后者受 G-69 十五字段对拍门锁定，实验性开关
    // 不值得为此扩 config schema——与 CHIMERA_SCHED_CLAIM（composition.rs:332）同惯例。
    let mut quest_config = quest_engine::QuestConfig::default();
    if let Ok(mode) = std::env::var("CHIMERA_QUEST_DEPENDENCY_MODE") {
        if mode.trim().eq_ignore_ascii_case("heuristic-dag") {
            quest_config.dependency_mode = quest_engine::decompose::DependencyMode::HeuristicDag;
            tracing::info!("Quest 依赖推断已切换 HeuristicDag（波次并行执行）");
        }
    }
    QuestEngine::with_config(bus.clone(), quest_config)
}

/// 工具运行时四环链装配产物（含分段计时读数，主函数统一记 `composition phase timings`）。
struct ToolRuntimeAssembly {
    /// GQEP 聚集执行器（与共享 ToolPlane 共用同一仲裁实例）
    gqep: gqep_executor::GqepExecutor,
    /// 强制沙箱四环链（policy → sandbox → route → transport）+ 批量归因出口
    tool_runtime: gqep_executor::tool_runtime::SandBoxedDispatchChain,
    /// GQEP 构造耗时（ms）
    gqep_ms: f64,
    /// 四环链装配累计耗时（ms；与拆分前 `phase_t` 口径一致，含 gqep 段）
    tool_runtime_ms: f64,
}

/// 装配工具运行时四环链（ADR-240 W2-T1 + ADR-244 D1）+ GQEP 执行器。
///
/// WHY 在组合根：沙箱层是全局安全前置，命令层装配必然漏路径。
/// WHY 只在此装配：传输环 delegate 若在命令层再装配一份，同进程会出现两种
/// 传输语义（同名工具两种归因），且策略规则双源无编译期一致性保证。
///
/// W2（L2 方案 §7 W2-b）：transport delegate 从 CompositeToolExecutor
/// (Builtin + Mcp-2PC 模拟) 切换为 UnifiedExecutorAdapter → 共享 tool_plane——
/// 计划面 MCP 自此走 StdioTransport JSON-RPC 真执行，根除 2PC InProcessClient
/// 语义伪造（方案病灶 P2；行为变化 = url 型假成功 → 显式失败 fail-loud，
/// 批路径写类/未知 MCP 无放行位 → AskRequired fail-closed，见 ADR-32X）。
fn assemble_tool_runtime_chain(
    config: &ChimeraConfig,
    bus: &EventBus,
    shared_plane: &SharedToolPlane,
    tool_batch_sink: Arc<crate::metrics_sink::TelemetryBatchSink>,
) -> Result<ToolRuntimeAssembly> {
    // GQEP 在共享 ToolPlane 装配后构造，以获取同一个仲裁实例（见下方四环链）。
    let phase_t = std::time::Instant::now();
    let gqep = gqep_executor::GqepExecutor::new(gqep_executor::GqepConfig::default(), bus.clone())
        .with_arbiter(shared_plane.runtime().shared_arbiter().cloned());
    let gqep_ms = phase_t.elapsed().as_secs_f64() * 1000.0;
    let tool_delegate: Arc<dyn gqep_executor::ToolExecutor> = Arc::new(
        crate::tool_plane::UnifiedExecutorAdapter::from_shared_plane(
            shared_plane.runtime().clone(),
            config,
        ),
    );
    let tool_runtime = gqep_executor::tool_runtime::SandBoxedDispatchChain::with_policy(
        Some(tool_delegate),
        Arc::clone(shared_plane.runtime().exec_policy()),
    )
    .map_err(|e| anyhow::anyhow!("工具运行时四环链装配失败: {e}"))?
    // W3(ADR-248):批量归因出口——execute_batch 的 BatchAttribution 经
    // TelemetryBatchSink 递增 BusLogger 计数器（None=改造前行为，L1 等价）。
    .with_batch_sink(tool_batch_sink);
    let tool_runtime_ms = phase_t.elapsed().as_secs_f64() * 1000.0;
    Ok(ToolRuntimeAssembly {
        gqep,
        tool_runtime,
        gqep_ms,
        tool_runtime_ms,
    })
}

/// WI-D1：跨厂商辩论激活输入（opt-in，默认 None）。
///
/// 启用条件：config.model_router.cross_vendor_debate == true 且去重后 provider >= 2；
/// 否则保持 None（Parliament 走默认，行为与本字段引入前一致）。
/// 仅在此存名字列表（provider id 字符串），把 ProviderId 亲和映射留在 parliament(L8)。
fn resolve_cross_vendor_providers(config: &ChimeraConfig) -> Option<Vec<String>> {
    if !config.model_router.cross_vendor_debate {
        return None;
    }
    let mut names: Vec<String> = Vec::new();
    for p in &config.model_router.providers {
        if !names.iter().any(|n| n == &p.id) {
            names.push(p.id.clone());
        }
    }
    if names.len() >= 2 {
        Some(names)
    } else {
        tracing::warn!(
            distinct = names.len(),
            "cross_vendor_debate 已启用但去重 provider 不足 2，本次不激活"
        );
        None
    }
}

/// R2 解冻阶段③ 前置：进化编排器装配（T3.1,feature-gated）。
#[cfg(feature = "r2_unfreeze")]
fn build_evolution_orchestrator(
    bus: &EventBus,
    feedback_plane: &EvolutionFeedbackPlane,
) -> Result<Option<EvolutionOrchestrator>> {
    // D-07(计划 Task 6): GSOE 状态持久化 — eager 打开独立 SQLite 状态库,
    // 失败 fail-closed(错误上抛,绝不静默退回内存态,裁决 3)。
    // 默认 ~/.chimera/gsoe/state.db;CHIMERA_GSOE_STATE_DB 可覆盖(测试封闭)。
    let state_store = gsoe_evolution::SqliteEvolutionStateStore::open(
        &gsoe_evolution::default_state_db_path(),
    )
    .map_err(|error| anyhow::anyhow!("GSOE 状态存储打开失败(fail-closed,拒绝装配): {error}"))?;
    Ok(Some(
        EvolutionOrchestrator::new(
            // WHY 显式 `GsoeConfig::default()` 而非 `GsoeEvolutionEngine::default()`:
            // 引擎未实现 Default(仅 new(GsoeConfig)),此前写法使 r2_unfreeze 分支从未编译通过。
            GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone()),
            ShadowModeCircuitBreaker::with_event_bus(bus.clone()),
            bus.clone(),
            Arc::new(RuntimeFormalEvidenceCollector::new()),
            // Task 7(D-20):注入组合根共享路由器,不再自建无 CardQuery 的第二实例。
            feedback_plane.router.clone(),
        )
        .with_state_store(Arc::new(state_store)),
    ))
}

/// 装配 L5 工作流平面（惰性打开 DB；共享组合根唯一 bus 实例，避免第二条事件流）。
fn build_workflow_plane(config: &ChimeraConfig, bus: EventBus) -> Result<WorkflowPlane> {
    Ok(WorkflowPlane::new(
        crate::commands::wiki::expand_db_path(&config.repo_wiki.db_path)?,
        WorkflowPlaneEnv::from_config(config, bus),
    ))
}

/// 取工具执行面（Phase 3 / ADR-229）— 仅供 `chimera tool` 与 LLM/Quest 入口使用。
///
/// ADR-234 S4 起它是一条**取用**而非一次装配：进程内只装配一次，后续返回同一实例
/// （见 [`ensure_tool_plane_from_config`]）。
///
/// WHY 不塞进 [`AppContext`]：one-shot 命令不应为工具执行面付装配税。
/// WHY 不收 `EventBus` 参数：执行面的可观测承诺是 `ToolMetrics` 快照 + tracing
/// 结构化日志（ADR-229 D5，事件面零新增变体），它一条事件也不发。上一版留着
/// `_bus: EventBus` 这个"当前仅保留句柄"的参数，结果三处 `chimera tool` 调用点
/// 各自 `EventBus::new()` 造出三条无人订阅的隐形总线，既触发
/// `check_composition_root.py` 的 R2 旁路告警，又会让读代码的人以为"传了总线就会有事件"。
/// 需要发事件的层（LLM 循环的 `BudgetExceeded`）自己持有总线。
pub fn build_tool_runtime(
    config: &ChimeraConfig,
) -> Result<Arc<gqep_executor::tool_plane::ToolRuntime>> {
    Ok(Arc::clone(ensure_tool_plane_from_config(config)?.runtime()))
}

/// 进程内共享的工具执行面（ADR-234 S4）。
///
/// WHY 连描述符全集一起缓存：`ToolRegistry::descriptors()` 是"整表 clone + sort_by"
/// 的冷路径列举（它自己的文档就这么自述），而 `llm_answer_with` 原先每次应答调一次
/// —— TUI 每轮 chat 都在为一张不会变的表重复印票。缓存后调用方拿到的是**借用**，
/// 不再是新分配的 Vec。
///
/// WHY 这份快照不会与真注册集漂移：`ToolRuntime::new` 收走 `Arc<ToolRegistry>` 之后，
/// 对外只暴露 `&Arc<ToolRegistry>`，而 `ToolRegistry::register` 需要 `&mut self`
/// ⇒ 装配之后不存在晚注册通道，工具集合按构造即冻结。
pub struct SharedToolPlane {
    runtime: Arc<gqep_executor::tool_plane::ToolRuntime>,
    descriptors: Vec<gqep_executor::tool_plane::ToolDescriptor>,
    /// MCP 会话保活：客户端任务跑在它自己的 runtime 上（ADR-235 S6）。
    /// 无 `enabled` server 时是空装配、不建 runtime；**字段存在即会话存活**。
    _mcp: crate::tool_plane::McpPlane,
    /// Hooks 审计队列保活；退出前由统一命令边界显式 shutdown/drain。
    #[cfg(feature = "hooks")]
    hook_chain: Option<Arc<crate::tool_plane::hooked_provider::HookChain>>,
}

impl SharedToolPlane {
    /// 返回进程内共享的工具运行时。
    pub fn runtime(&self) -> &Arc<gqep_executor::tool_plane::ToolRuntime> {
        &self.runtime
    }

    /// 返回装配时冻结的工具描述符快照。
    pub fn descriptors(&self) -> &[gqep_executor::tool_plane::ToolDescriptor] {
        &self.descriptors
    }

    /// Stop PostToolUse admission and drain every accepted audit before exit.
    ///
    /// Repeated calls are safe. Without the `hooks` feature this is a zero-cost no-op.
    pub async fn shutdown(&self) {
        #[cfg(feature = "hooks")]
        if let Some(chain) = &self.hook_chain {
            chain.shutdown().await;
        }
    }
}

/// Drain the process-wide tool plane, if it was assembled.
pub async fn shutdown_shared_tool_plane() {
    if let Some(plane) = SHARED_TOOL_PLANE.get() {
        plane.shutdown().await;
    }
}

/// 唯一实例槽。`OnceLock` 而非 `Mutex<Option<..>>`：装配是一次性的，读多写零，
/// 且失败时**不写入**（见 [`ensure_tool_plane_from_config`]），所以不存在"缓存了错误"的形态。
static SHARED_TOOL_PLANE: OnceLock<SharedToolPlane> = OnceLock::new();

/// 取共享执行面；首次调用时装配，之后返回同一份。
///
/// WHY 只在成功时落缓存：装配失败（如 MCP provider 注册被拒）若被固化，进程余生
/// 都会拿着一个 `Err` —— 那是把一次性故障升级成永久故障。
/// WHY `get_or_init` 而不是先 `set` 再读：并发首调可能各装配一份，`get_or_init`
/// 让其中一个胜出、另一个随作用域释放 —— 多装配一次是良性浪费，而不是两个实例
/// 同时存活（那才会让限额与指标口径分裂）。
///
/// 语义变更（如实登记）：执行面限额读的是**首次装配时**的 `CHIMERA_TOOL_*`。
/// 全仓无任何进程内 `set_var("CHIMERA_TOOL…")` 调用点（现取 0 命中），而 `chimera`
/// 的进程生命周期就是命令生命周期，故实际行为不变。
pub fn ensure_tool_plane_from_config(config: &ChimeraConfig) -> Result<&'static SharedToolPlane> {
    if let Some(existing) = SHARED_TOOL_PLANE.get() {
        return Ok(existing);
    }
    let built = assemble_tool_plane(config).context("assemble tool execution plane")?;
    Ok(SHARED_TOOL_PLANE.get_or_init(|| built))
}

/// 从配置构造共享预算；Off/None/0 均不装配，旧配置缺省 Observe。
fn shared_budget_arbiter(
    config: &ChimeraConfig,
) -> Option<Arc<gqep_executor::tool_plane::BudgetArbiter>> {
    if config.tool_policy.arbiter_mode == ToolBudgetMode::Off {
        return None;
    }
    let total = std::num::NonZeroUsize::new(config.tool_policy.arbiter_total?)?;
    let mode = match config.tool_policy.arbiter_mode {
        ToolBudgetMode::Off => return None,
        ToolBudgetMode::Observe => gqep_executor::tool_plane::BudgetMode::Observe,
        ToolBudgetMode::Apply => gqep_executor::tool_plane::BudgetMode::Apply,
    };
    Some(Arc::new(
        gqep_executor::tool_plane::BudgetArbiter::new_with_mode(total, mode),
    ))
}

/// 真正的装配体（原 `build_tool_runtime` 的函数体，逐语句搬移，语义未改）。
fn assemble_tool_plane(config: &ChimeraConfig) -> Result<SharedToolPlane> {
    let plane = crate::tool_plane::ToolPlaneConfig::from_env();
    let mut registry = gqep_executor::tool_plane::ToolRegistry::new();
    // W-H（ADR-327）：hook 审计链（默认不启用 ⇒ 原样注册，零行为）。
    // `hooks` feature + config.hooks.enabled=true 才构建 HookChain；未启用或
    // 挂载文件缺失 ⇒ hook_chain=None，wrap 透传原 provider。
    #[cfg(feature = "hooks")]
    let hook_chain = crate::tool_plane::hooked_provider::HookChain::from_config(config);
    #[cfg(not(feature = "hooks"))]
    let hook_chain: Option<std::marker::PhantomData<u8>> = None;
    let wrap_hooks = |provider: Arc<dyn gqep_executor::tool_plane::ToolProvider>|
        -> Arc<dyn gqep_executor::tool_plane::ToolProvider> {
        #[cfg(feature = "hooks")]
        if let Some(chain) = &hook_chain {
            return chain.wrap_provider(provider);
        }
        let _ = &hook_chain;
        provider
    };
    registry.register(wrap_hooks(Arc::new(
        crate::tool_plane::EchoToolProvider::new(),
    )))?;
    registry.register(wrap_hooks(Arc::new(
        crate::tool_plane::ProcessToolProvider::new(
            // W1-A（P-4）：进程唯一 SandboxOwner 注入 —— 执行链与经验闭环
            // 拦截率报告器共享同一沙箱实例，SecurityInterceptionReported
            // 不再系统性低估。
            crate::tool_plane::shared_sandbox_owner(),
            plane.max_payload_bytes,
        ),
    )))?;
    // W1（L2 方案 §7 W1-c）：fs 只读工具补齐进 tool_plane——LLM 发布面自此与
    // 计划面共享同一 fs 工具集（实现同源 exec_plan，双面行为逐位一致）。
    // 行为变化登记：LLM tools 表 +2（fs.read/fs.list，均 ReadOnly）。
    registry.register(wrap_hooks(Arc::new(
        crate::tool_plane::FsToolsProvider::new(),
    )))?;
    // MCP provider 走"装配期发现快照"（ADR-235 S6）：只对 `enabled = true` 的
    // server 建连 + `initialize` + `tools/list`；单个 server 失败只跳过它自己，
    // 不阻塞启动（D6）。HTTP 传输不在本波范围 ⇒ 显式 warn 后跳过（D2）。
    // 默认配置里三条 `default_mcp_servers()` 全是 `enabled = false` ⇒ 空装配、
    // 不建 runtime（默认路径零成本，装配结果与旧行为一致）。
    let mcp_plane = crate::tool_plane::assemble_mcp(
        &config.mcp.servers,
        Arc::new(crate::tool_plane::FenceGate::default_secure()),
    );
    let mcp_provider = Arc::new(crate::tool_plane::McpToolProvider::new(Arc::clone(
        &mcp_plane.snapshot,
    )));
    if !mcp_provider.descriptors().is_empty() {
        registry.register(wrap_hooks(mcp_provider))?;
    }
    // ADR-333 D2：跨执行面预算仲裁面 opt-in（`[tool_policy] arbiter_total`）。
    // 总池 Some(t) 且 t>0 时装配 `BudgetArbiter`，经 `with_arbiter` 注入 scheduler；
    // None/0 = 不注入 = 现状零行为变化。装配期零流量约束同下方
    // `seed_provider_caps` 注释区：仲裁 consult 点在 acquire 内，注入必须在
    // **任何流量前** —— composition 是进程内唯一满足条件的调用点。
    // WHY 无重复注入风险：assemble_tool_plane 每次调用都新建 scheduler（无状态
    // builder），注入随构造一次性完成；静态单例槽 SHARED_TOOL_PLANE 只缓存首个
    // 成功装配的结果，后续调用拿到同一份，不存在二次叠加。
    let arbiter = shared_budget_arbiter(config);
    let limits = gqep_executor::tool_plane::SchedulerLimits {
        interactive_inflight: plane.max_inflight,
        background_inflight: plane.max_inflight,
        max_waiters: 256,
        max_provider_inflight: plane.max_inflight,
    };
    let scheduler = Arc::new(
        gqep_executor::tool_plane::BoundedToolScheduler::from_limits(limits).with_arbiter(arbiter),
    );
    let runtime_config = gqep_executor::tool_plane::ToolRuntimeConfig {
        default_timeout_ms: plane.default_timeout_ms,
        max_payload_bytes: plane.max_payload_bytes,
        max_batch: 1024,
        cleanup_timeout_ms: 30_000,
    };
    let runtime = Arc::new(gqep_executor::tool_plane::ToolRuntime::new(
        Arc::new(registry),
        tool_exec_policy(config),
        scheduler,
        runtime_config,
    ));
    // P-11 注册期确定性化：全部 provider 注册完成后、任何 acquire 流量之前
    // 预设 per-provider 额度（同 provider 多 descriptor 声明取 min）——消除
    // 「首个 acquire 调用者决定容量」的已知偏差。WHY 必须放装配点：seed 的
    // 前置条件就是「零流量」，composition 是进程内唯一满足该条件的调用点。
    runtime.seed_provider_caps();
    // 描述符在装配点取一次（排序后的全集），此后各轮应答只借用同一段内存。
    // WHY 这里不违反「Top-K 必须 select_nth_unstable」：Top-K 铁律针对的是
    // 「从 N 里取前 K」，本处是 N==K 的全量列举，`sort_by` 是为报告/模型的
    // 稳定顺序，不是被误用的选择。
    let descriptors = runtime.registry().descriptors();
    Ok(SharedToolPlane {
        runtime,
        descriptors,
        // 保活：这里一 drop，MCP 的 runtime 与会话全部结束。
        _mcp: mcp_plane,
        #[cfg(feature = "hooks")]
        hook_chain: hook_chain.map(Arc::new),
    })
}

/// 装配 Quest 引擎（Phase 5 / ADR-231 D1）—— 唯一 sanctioned 的 `QuestEngine` 构造点。
///
/// WHY 必须由组合根出引擎：`check_composition_root.py` R2 把 `QuestEngine::with_*`
/// 视为装配构造点，命令侧直接调用就是"一个进程里有几台引擎"不可数的那笔结构债
/// （v2.30 §3 实测 9 条总线里只有 1 条享有 Critical 投递保证，同一病理）。
/// `dag_mode` 是**参数**而不是第二装配点：`Linear` 与 `MultiRoot` 只差一个配置字段，
/// 装配语义一致；把它做成入参才能让 ADR-231 D3 的"多根并行需显式开"仍然只有一处定义。
#[must_use]
pub fn build_quest_engine(bus: EventBus, dag_mode: quest_engine::DagMode) -> Arc<QuestEngine> {
    Arc::new(QuestEngine::with_config(
        bus,
        quest_engine::QuestConfig {
            dag_mode,
            ..quest_engine::QuestConfig::default()
        },
    ))
}

/// 构造 LLM 客户端（Phase 7 / ADR-232）—— 三态，默认不可用
///
/// 1. `CHIMERA_LLM_PROVIDER=mock` ⇒ 离线回声客户端（CI 与无 key 试跑；永不出 ToolUse，
///    单轮即收敛，输出前缀 `mock-echo:` 明示其非真实模型）；
/// 2. `--features mca` ⇒ [`crate::llm::mca_client::McaLlmClient`]，从
///    `config.model_router.providers[0]` 装配（只装配，不发网络）；
/// 3. 其余 ⇒ `ConfigError` 带可执行提示。
///
/// WHY 不静默回落到 mock：把"没配 provider"伪装成"模型答得很好"会让用户以为
/// 闭环已通；宁可退出码 1 让用户显式选择 mock。
pub fn build_llm_client(config: &ChimeraConfig) -> Result<Arc<dyn crate::llm::client::LlmClient>> {
    if std::env::var("CHIMERA_LLM_PROVIDER")
        .map(|value| value.eq_ignore_ascii_case("mock"))
        .unwrap_or(false)
    {
        return Ok(Arc::new(crate::llm::mock::EchoLlmClient));
    }
    build_llm_client_from_config(config)
}

/// 非 mock 档：feature `mca` 时经 mca-gateway 装配，否则给可执行提示
///
/// WHY 拆成两个同名 cfg 函数而非在函数体里挂 `#[cfg]` 块：语句位上的属性块
/// 不参与条件编译（会被照常编译，非 `mca` 构建里直接编译失败）。
#[cfg(feature = "mca")]
fn build_llm_client_from_config(
    config: &ChimeraConfig,
) -> Result<Arc<dyn crate::llm::client::LlmClient>> {
    crate::llm::mca_client::McaLlmClient::from_config(config)
        .map(|client| Arc::new(client) as Arc<dyn crate::llm::client::LlmClient>)
        .map_err(|error| {
            crate::error::ChimeraCliError::ConfigError(format!("LLM provider 不可用: {error}"))
                .into()
        })
}

#[cfg(not(feature = "mca"))]
fn build_llm_client_from_config(
    _config: &ChimeraConfig,
) -> Result<Arc<dyn crate::llm::client::LlmClient>> {
    Err(crate::error::ChimeraCliError::ConfigError(
        "未启用 LLM provider：重新编译加 `--features mca`，\
或设 CHIMERA_LLM_PROVIDER=mock 走离线回声档"
            .to_string(),
    )
    .into())
}

/// 会话持久化数据目录：`~/.chimera/sessions/`（C-63）
///
/// WHY 与 [`crate::experience_loop::experience_db_path`] 同族（同目录、同 home 展开）：
/// 两个 SQLite 面必须落在同一处，否则备份/清理脚本要记两套路径。
///
/// # Q-2：环境变量覆盖（C-63 附带发现）
/// `CHIMERA_SESSION_DIR` 优先，空值等同未设。WHY 需要它：组合根接上双写后，
/// **测试与生产会共用同一个目录**（跑 `composition_root_e2e` 就真写进了用户主目录）。
/// 有覆盖后，集成测试/CI 可指到 tempdir，不必给别人家的 `~/.chimera/sessions/`
/// 塞垃圾；本地也能用一行 env 做隔离复现。
///
/// 默认路径抽成纯函数 `session_dir_from`，使“有/无覆盖”两条分支都能被单测
/// 直接驱动——改 env 的测试在并行下是竞态源，不能靠它测。
pub fn session_store_dir() -> std::path::PathBuf {
    session_dir_from(std::env::var_os("CHIMERA_SESSION_DIR"))
}

/// 纯函数：给定覆盖值算出会话目录（`None` / 空串 ⇒ 走默认 `~/.chimera/sessions`）。
fn session_dir_from(override_dir: Option<std::ffi::OsString>) -> std::path::PathBuf {
    if let Some(dir) = override_dir.filter(|d| !d.is_empty()) {
        return std::path::PathBuf::from(dir);
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    std::path::PathBuf::from(home)
        .join(".chimera")
        .join("sessions")
}

/// 装配协议宿主 AppServer（真实核心后端，C1）
///
/// 与 `AppServer::new`（InMemoryBackend 桩）的目标差异：
/// 组合根默认 L9 运行时端口：L10 适配 L8 停止裁决与可选 L1 经验卡总线。
pub fn default_quest_runtime_ports(
    card_bus: Option<Arc<event_bus::ExperienceCardBus>>,
) -> quest_engine::QuestRuntimePorts {
    let mut ports = quest_engine::QuestRuntimePorts {
        stop_policy: Some(Arc::new(
            crate::l9_adapters::ParliamentStopPolicyAdapter::default(),
        )),
        ..Default::default()
    };
    if let Some(bus) = card_bus {
        ports.card_source = Some(Arc::new(crate::l9_adapters::ExperienceCardBusSource::new(
            bus,
        )));
    }
    ports
}

/// `QuestBackend::with_engine` 包装真实 L9 QuestEngine——`TurnSubmit`
/// 产出含真实 `quest_id` 的 `quest_state` Item。
///
/// Critical 旁路订阅由 [`build`] 标准装配保证（M4-P2 上提），本函数不再重
/// 复注册（避免双消费者）；engine/bus 移入 `QuestBackend` 后旁路订阅者仍存活
/// （EventBus Clone = Arc 共享内核，move 不丢订阅）。
///
/// # CBMR 会话双写（C-63 / ADR-224 D1 / ADR-225 D4）
/// 本函数是 **组合根**：在此构造 `CbmrWriter` 并交给
/// `AppServer::with_session_store`，使 `turn_submit` 落盘（段文件 + SQLite 索引）
/// 从 DORMANT 转为 PRODUCTION-WIRED。构造走 [`CbmrWriter::open`]（async）而不是
/// `new()`：打开/建库/PRAGMA/DDL 都是阻塞调用，必须进阻塞池（M51/C-62）。
///
/// # N-4 降级姿态（必须先定义才能接线的那个前置）
/// **存储不可用时服务照常启动**：`CbmrWriter::open` 失败只 `warn!` 并退回
/// [`AppServer::with_backend`]（双写关闭），不让会话持久化变成服务启动的
/// 单点失败。WHY：本 crate 的旧文档已自陈「现仅 Err 无降级」——若把 Err 向
/// 上传，磁盘不可写就会把整个协议宿主打死，而持久化的业务语义是
/// **best-effort 可观测**（replay 能力降级，但 turn 不失败）。
pub async fn build_app_server(ctx: AppContext) -> AppServer {
    let ports = default_quest_runtime_ports(None);
    // R3-W1：运行时所有权归 AppContext（幂等共享，进程内唯一）。
    // WHY 先 ensure 再 move：ensure 借用 &ctx 启动/取回 Arc；随后 engine/bus 移入后端，
    // 后端持有同一 Arc（不再经 with_engine_and_ports 自启第二份运行时）。
    let runtime = ctx.ensure_quest_runtime(
        Arc::new(ctx.engine.clone()),
        quest_engine::QuestRuntimeConfig::default(),
        ports,
    );
    let backend = Box::new(QuestBackend::with_engine_and_shared_runtime(
        ctx.engine, ctx.bus, runtime,
    ));
    let store_dir = session_store_dir();
    match session_store::CbmrWriter::open(session_store::StoreConfig::with_dir(&store_dir)).await {
        Ok(store) => AppServer::with_session_store(ctx.server_config, backend, store),
        Err(e) => {
            tracing::warn!(
                dir = %store_dir.display(),
                error = %e,
                "会话持久化不可用，已降级为不双写启动（N-4 best-effort）"
            );
            AppServer::with_backend(ctx.server_config, backend)
        }
    }
}

/// 轻量 QuestEngine 的唯一合法派生构造点（TUI 协议模式使用）。
///
/// WHY 放在组合根：`QuestEngine::new` 属于装配动作；命令层直接调用会被
/// `check_composition_root.py` 记为绕过。
pub fn build_engine(bus: &EventBus) -> Arc<QuestEngine> {
    Arc::new(QuestEngine::new(bus.clone()))
}

/// TUI 检查点引擎的唯一合法派生构造点（供组合根门禁归零）。
///
/// WHY 放在组合根：`QuestEngine::with_checkpoints` 属于装配动作；
/// 命令层直接调用会被 `check_composition_root.py` 记为绕过。
pub fn build_checkpoint_engine(
    bus: &EventBus,
    checkpoint_dir: std::path::PathBuf,
) -> Arc<QuestEngine> {
    Arc::new(QuestEngine::with_checkpoints(
        bus.clone(),
        quest_engine::QuestConfig::default(),
        checkpoint_dir,
    ))
}

/// MCP 网格的唯一合法派生构造点（当前唯一调用方：doctor 的 MCP 探针）。
///
/// 注：`chimera mcp` 命令不走本构造点（旧注释「mcp 命令与 doctor 探针共用」是错的）；
/// 此处使用 `MeshConfig::default()`，未来需要配置透传时在此扩展。
pub fn build_mesh() -> mcp_mesh::McpMesh {
    mcp_mesh::McpMesh::new(mcp_mesh::MeshConfig::default())
}

/// 注册 Critical 旁路订阅者并 spawn 后台日志消费者（C1 配套，C3 接线；M4-P2 由 build() 标准调用）
///
/// WHY 组合根显式注册旁路消费者（B-a 语义更新）：`EventBus` 自 2026-09-12 起
/// 内建保底 sink（`LogCriticalSink` 结构化 error!，见 event-bus `critical_sink`
/// 模块）——**无订阅者时事件不再无痕**，但保底仅是最低落点。本函数提供
/// 进程内真实消费者，使 `has_critical_subscribers()==true`（组合根自检目标态），
/// 并作为未来 TUI 面板/告警管道消费的挂载点。消费策略：逐条 error! 结构化
/// 日志（event_type 字段），供宿主侧运维检索。进程生命周期内 detached
/// （长驻宿主无 orphan 语义）。
/// WHY 先同步 subscribe 再 spawn：§4.4 反模式 3（subscribe-then-spawn 纪律）。
fn spawn_critical_subscriber(bus: &EventBus) {
    let mut rx = bus.subscribe_critical_events();
    tokio::spawn(async move {
        // recv() 返回 Option<NexusEvent>：None = 通道关闭（所有 Sender 已 drop）
        while let Some(ev) = rx.recv().await {
            tracing::error!(
                event_type = ev.type_name(),
                "Critical event received via mpsc bypass"
            );
        }
    });
}

/// MCA 组合根装配（`#[cfg(feature = "mca")]` 门控，C12 单一构造点）
///
/// main.rs 启动诊断与未来 AppContext 扩展共用本构造函数，
/// 消除"双份构造代码"漂移面。M4 装配态语义保持不变
/// （空注册表、不接线、spec_count==0 自检；句柄存续待 M1+ 挂载 transport）。
/// 构造失败由调用方 warn 降级（绝不 panic，优雅降级惯例）。
#[cfg(feature = "mca")]
pub fn build_mca_gateway() -> Result<mca_gateway::McaGateway> {
    use mca_gateway::{McaGateway, McaGatewayConfig};

    // assembly-only: 构造空注册表网关（容量提示走安全默认，对齐 McaGatewayConfig::default）
    let gateway = McaGateway::new(McaGatewayConfig::default());
    // 装配态自检：空注册表、未做任何主动接线，证明"仅装配"。
    // 用 debug_assert_eq! 而非 assert_eq!：本函数返回 Result 且调用方（main.rs
    // init_mca_gateway）以 `if let Err` 接失败做 warn 降级（绝不 panic 惯例）——
    // 但 `if let Err` 接不住 panic，故 release 下必须无 panic（debug_assert 被编译掉）；
    // debug/test 下仍触发，保住 ADR-177 "装配态自检"的牙齿（composition 测试即在此跑）。
    debug_assert_eq!(
        gateway.spec_count(),
        0,
        "M4 assembly must not register any spec"
    );
    Ok(gateway)
}

/// 探针接线骨架（R10 WP-T3，ADR-294 附录——observe 手动档）
///
/// WHY 独立于 `build_mca_gateway`:后者是 ADR-177「装配态自检」的
/// assembly-only 语义（debug_assert spec_count==0），探针栈允许装载
/// spec（observe 标定需要真实通道与 spec 档案）——两者语义不同构，
/// 单独装配函数互不污染。
///
/// # 观察档纪律（蓝图 §5.3）
/// `ProbeMode::Observe` 默认:探针标定只发布 `ContextCapabilityUpdated`
/// 观测事件,**不改写 resident 定容输入**;转 apply 需独立治理裁决
/// (RSI 三件套守门)。`calibrate` 的执行器闭包（真实 5 针检索打
/// 「最便宜 flash 通道+缓存命中」）由调用方在真实通道可用时注入——
/// 本骨架只保证结构就位/数据流可走/默认不烧 token。
///
/// # 减法（U-10 纪律）
/// 不接定时调度、不建 L2 订阅链（ContextCapabilityUpdated→with_governor
/// 为设计文档状态 context_capability.rs:24）——无消费场景验证不造。
#[cfg(feature = "mca")]
pub struct McaProbeStack {
    /// 网关（spec 装载后 spec_count>0;装载失败维持空表）
    pub gateway: mca_gateway::McaGateway,
    /// 有效窗口探针（observe 档;经 with_bus 挂事件发布）
    pub probe: mca_gateway::EffectiveWindowProbe,
    /// 通道健康注册表（EWMA 数据面,探针复用;DegradedPublisher 消费方）
    pub health: std::sync::Arc<mca_gateway::HealthRegistry>,
}

/// 构造探针栈（R10 WP-T3 骨架,ADR-294 附录）
///
/// # 参数
/// - `bus`:事件总线(探针标定结果经 `ContextCapabilityUpdated` 发布)
/// - `spec_dir`:spec 档案目录(None 或目录不存在 ⇒ 空注册表,行为与
///   assembly-only 一致——探针无标定对象,calibrate 返回 Disabled)
///
/// # 减法
/// 不接定时调度(observe 手动档);不接真实通道(执行器闭包由调用方注入);
/// 默认构建(无 mca feature)零符号零边(本函数与结构体均 cfg 门控)。
#[cfg(feature = "mca")]
pub fn build_mca_probe_stack(
    bus: EventBus,
    spec_dir: Option<&std::path::Path>,
) -> Result<McaProbeStack> {
    use mca_gateway::{
        EffectiveWindowProbe, HealthRegistry, McaGateway, McaGatewayConfig, ProbeMode,
    };

    let gateway = McaGateway::new(McaGatewayConfig::default());
    if let Some(dir) = spec_dir {
        if dir.is_dir() {
            match mca_gateway::load_spec_dir(dir) {
                Ok(specs) => {
                    for spec in specs {
                        gateway.register_spec(spec);
                    }
                }
                Err(e) => {
                    // 装载失败降级为空表(warn,绝不 panic——优雅降级惯例);
                    // 探针无标定对象时 calibrate 自然 Disabled,不阻断启动
                    tracing::warn!(dir = %dir.display(), error = %e, "MCA spec 目录装载失败,探针栈降级为空表");
                }
            }
        }
    }
    let health = std::sync::Arc::new(HealthRegistry::new());
    let probe = EffectiveWindowProbe::with_bus(ProbeMode::Observe, bus);
    Ok(McaProbeStack {
        gateway,
        probe,
        health,
    })
}

/// R10 WP-T3 骨架冒烟:mca feature 下探针栈构造——空目录=空表 + Observe 模式
/// + health 可用(observe 手动档,不烧 token)
#[cfg(all(test, feature = "mca"))]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod probe_stack_tests {
    use super::*;

    #[test]
    fn build_mca_probe_stack_smoke() {
        let bus = EventBus::new();
        // None 目录:gateway 空表(探针无标定对象,calibrate 自然 Disabled)
        let stack = build_mca_probe_stack(bus, None).expect("探针栈构造应成功");
        assert_eq!(stack.gateway.spec_count(), 0, "无目录=空注册表");
        assert_eq!(stack.probe.mode(), mca_gateway::ProbeMode::Observe);
        // health 数据面可用(degraded_channels 空)
        assert!(stack.health.degraded_channels().is_empty());
    }

    #[test]
    fn build_mca_probe_stack_missing_dir_degrades_gracefully() {
        let bus = EventBus::new();
        // 目录不存在:降级空表(warn),绝不 panic
        let stack =
            build_mca_probe_stack(bus, Some(std::path::Path::new("Z:/definitely/not/exist")))
                .expect("目录不存在应优雅降级而非失败");
        assert_eq!(stack.gateway.spec_count(), 0);
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default
)]
mod tests {
    use super::*;
    use nexus_contracts::app::{AppEvent, AppOp, Item, ThreadStartParams, UserInput};

    #[test]
    fn budget_mode_defaults_to_observe_and_off_is_not_assembled() {
        let mut cfg = ChimeraConfig::default();
        cfg.tool_policy.arbiter_total = Some(1);
        let arbiter = shared_budget_arbiter(&cfg).expect("legacy config should assemble Observe");
        assert_eq!(
            arbiter.mode(),
            gqep_executor::tool_plane::BudgetMode::Observe
        );
        cfg.tool_policy.arbiter_mode = ToolBudgetMode::Off;
        assert!(shared_budget_arbiter(&cfg).is_none());
        cfg.tool_policy.arbiter_mode = ToolBudgetMode::Apply;
        let arbiter = shared_budget_arbiter(&cfg).expect("Apply should assemble");
        assert_eq!(arbiter.mode(), gqep_executor::tool_plane::BudgetMode::Apply);
    }

    /// A11 RED：LLM 直达的共享 ToolRuntime 必须执行与四环链同源的 Deny 策略。
    #[tokio::test]
    async fn shared_tool_plane_direct_invoke_honors_configured_deny() {
        let cfg = ChimeraConfig {
            tool_policy: crate::config_types::ToolPolicyConfig {
                default_action: ToolPolicyAction::Allow,
                rules: vec![crate::config_types::ToolPolicyRuleDef {
                    pattern: "text.echo".to_string(),
                    action: ToolPolicyAction::Deny,
                }],
                ..crate::config_types::ToolPolicyConfig::default()
            },
            ..ChimeraConfig::default()
        };
        let plane = assemble_tool_plane(&cfg).expect("共享工具执行面应装配成功");
        let outcome = plane
            .runtime()
            .invoke(
                gqep_executor::tool_plane::ToolInvocation {
                    call_id: "a11-deny".to_string(),
                    tool: "echo.echo".to_string(),
                    args_json: r#"{"text":"must-not-run"}"#.to_string(),
                    timeout_ms: None,
                    priority: gqep_executor::tool_plane::ToolPriority::Normal,
                    origin: gqep_executor::tool_plane::ToolOrigin::Llm,
                    quest_id: None,
                    task_id: None,
                    approved: true,
                },
                &tokio_util::sync::CancellationToken::new(),
            )
            .await;

        assert_eq!(
            outcome.status,
            gqep_executor::tool_plane::ToolStatus::Denied,
            "配置 Deny 必须在直达 provider 之前短路，实际: {outcome:?}"
        );
        assert!(outcome.payload.is_none(), "被拒调用不得产生 provider 载荷");
    }

    #[cfg(feature = "hooks")]
    #[tokio::test]
    async fn shared_tool_plane_exposes_idempotent_audit_shutdown() {
        let plane = assemble_tool_plane(&ChimeraConfig::default()).expect("tool plane assembly");
        plane.shutdown().await;
        plane.shutdown().await;
    }

    fn make_ctx() -> AppContext {
        build(&ChimeraConfig::default()).expect("装配应成功")
    }

    /// A11：四环链与 ToolPlane 直达路径必须共享同一份策略 Arc。
    #[tokio::test]
    async fn composition_shares_exact_policy_arc_between_dispatch_paths() {
        let ctx = build(&ChimeraConfig::default()).expect("装配应成功");
        assert!(
            Arc::ptr_eq(ctx.tool_runtime.exec_policy(), ctx.tool_plane.exec_policy()),
            "四环链不得复制策略；两条路径必须观察同一份规则与默认动作"
        );
    }

    /// WI-D1 验收：默认（cross_vendor_debate off）→ cross_vendor_providers 为 None，
    /// 行为与字段引入前完全一致（主干恒绿）。
    /// #[tokio::test]：`build()` 内部 `spawn_critical_subscriber` 调 `tokio::spawn`，需运行时上下文。
    #[tokio::test]
    async fn composition_cross_vendor_opt_in_default_off() {
        let ctx = build(&ChimeraConfig::default()).expect("装配应成功");
        assert!(
            ctx.cross_vendor_providers.is_none(),
            "默认 off → 不应激活跨厂商"
        );
    }

    /// A-09：默认 enable_strategy_cap=false → 不创建共享守卫/订阅任务（零行为变化）。
    #[tokio::test]
    async fn composition_strategy_cap_default_off_is_none() {
        let ctx = build(&ChimeraConfig::default()).expect("装配应成功");
        assert!(ctx.strategy_cap.is_none());
        assert!(ctx.background_tasks.is_empty());
    }

    /// A-09：enable_strategy_cap=true → 组合根创建共享守卫并收容订阅任务句柄。
    #[tokio::test]
    async fn composition_strategy_cap_enabled_creates_shared_guard() {
        let mut cfg = ChimeraConfig::default();
        cfg.enable_strategy_cap = true;
        let ctx = build(&cfg).expect("装配应成功");
        assert!(ctx.strategy_cap.is_some());
        assert_eq!(ctx.background_tasks.len(), 1);
    }

    /// R3-W1：AppContext 持有进程内唯一 QuestRuntime（幂等共享，不重复启动）。
    #[tokio::test]
    async fn composition_quest_runtime_is_shared_single_instance() {
        let ctx = build(&ChimeraConfig::default()).expect("装配应成功");
        assert!(ctx.quest_runtime().is_none(), "未取用时不得急切启动运行时");
        let first = ctx.ensure_quest_runtime(
            Arc::new(ctx.engine.clone()),
            quest_engine::QuestRuntimeConfig::default(),
            default_quest_runtime_ports(None),
        );
        let second = ctx.ensure_quest_runtime(
            Arc::new(ctx.engine.clone()),
            quest_engine::QuestRuntimeConfig {
                ambient: false,
                lifecycle_bridge: true,
            },
            quest_engine::QuestRuntimePorts::default(),
        );
        assert!(
            Arc::ptr_eq(&first, &second),
            "重复 ensure 必须返回同一运行时实例（首次配置生效，不二次启动）"
        );
        assert!(
            first.handle_count() >= 1,
            "默认运行时至少持有生命周期桥后台任务"
        );
        let owned = ctx
            .quest_runtime()
            .expect("ensure 后 AppContext 必须持有运行时");
        assert!(Arc::ptr_eq(&first, &owned));
        assert!(
            first
                .shutdown_and_wait(std::time::Duration::from_secs(1))
                .await,
            "shutdown_and_wait 应能在超时内等待后台任务退出"
        );
        assert_eq!(first.handle_count(), 0);
    }

    /// WI-D1 验收：启用且默认 5 provider（去重 >=2）→ Some(去重名列表)。
    #[tokio::test]
    async fn composition_cross_vendor_opt_in_on_produces_names() {
        let mut cfg = ChimeraConfig::default();
        cfg.model_router.cross_vendor_debate = true;
        let ctx = build(&cfg).expect("装配应成功");
        let names = ctx
            .cross_vendor_providers
            .expect("启用且有 >=2 provider 应 Some");
        assert!(
            names.len() >= 2,
            "应解析出去重后 >=2 provider，实际 {names:?}"
        );
    }

    /// 构造已装配的 AppServer，并返回 bus 探针（Clone 共享内核状态，
    /// 用于断言 Critical 旁路订阅者存在性——C1×C3 接线证据）。
    async fn make_running_server() -> (AppServer, EventBus) {
        let ctx = make_ctx();
        let probe = ctx.bus.clone();
        let server = build_app_server(ctx).await;
        (server, probe)
    }

    /// C1 验收：组合根装配的 AppServer 处理 TurnSubmit 产出真实引擎特征
    /// Item（`quest_state` + 真实 quest_id）——InMemory 桩无此 kind。
    #[tokio::test]
    async fn composition_server_routes_turns_to_real_engine() {
        let (server, _probe) = make_running_server().await;
        // 完整两步协议流：ThreadStart → TurnSubmit
        let events = server
            .handle_op(&AppOp::ThreadStart(ThreadStartParams::new(
                "goal-1", "run-1",
            )))
            .await
            .expect("ThreadStart 应成功");
        assert!(!events.is_empty(), "ThreadStart 应产生事件");
        let thread_id = match events.first().expect("应产生首个事件") {
            AppEvent::ThreadStarted { thread } => thread.thread_id.clone(),
            other => panic!("首个事件应为 ThreadStarted，实际 {other:?}"),
        };
        let events = server
            .handle_op(&AppOp::TurnSubmit {
                thread_id,
                input: UserInput {
                    text: "分析项目依赖".into(),
                    extras: None,
                },
            })
            .await
            .expect("TurnSubmit 应成功");
        // Item 以 ItemChanged 事件携带（协议面：事件流即产物流）
        let items: Vec<&Item> = events
            .iter()
            .filter_map(|ev| match ev {
                AppEvent::ItemChanged { item } => Some(item),
                _ => None,
            })
            .collect();
        let quest_item = items
            .iter()
            .find(|it| it.kind.as_ref() == "quest_state")
            .unwrap_or_else(|| {
                panic!(
                    "真实引擎应产出 quest_state Item（InMemory 桩无此 kind）；实际 kinds: {:?}",
                    items.iter().map(|it| &*it.kind).collect::<Vec<_>>()
                )
            });
        assert!(
            quest_item.payload.contains("quest_id"),
            "载荷应含真实 quest_id（引擎生成，非空）"
        );
    }

    /// C1×C3 验收：组合根装配后 Critical 旁路订阅者存在——
    /// mpsc 送达保障在协议宿主真实生效（has_critical_subscribers 为 true）。
    #[tokio::test]
    async fn composition_server_subscribes_critical_bypass() {
        let (server, probe) = make_running_server().await;
        let _ = server;
        assert!(
            probe.has_critical_subscribers(),
            "组合根应注册 Critical 旁路订阅者（C1×C3 接线）"
        );
    }

    /// M4-P2 验收：Critical 旁路注册上提为 build() 的标准装配步骤 ——
    /// C3 契约对**所有**经组合根的命令全局生效（不再仅 serve/acp 协议宿主）。
    /// 此测试先行失败（红）：build() 当前不注册旁路，仅 build_app_server 注册。
    #[tokio::test]
    async fn composition_build_registers_critical_bypass() {
        let ctx = make_ctx();
        assert!(
            ctx.bus.has_critical_subscribers(),
            "build() 应注册 Critical 旁路订阅者（M4-P2：C3 全局生效）"
        );
    }

    /// M12 / ADR-185 D1×D3 验收：组合根 gea/gqep 句柄真实装配非空转 ——
    /// gea 已注册 E01-E08 编制（8 专家），gqep 可服务 gather（共享 bus）。
    #[tokio::test]
    async fn composition_build_wires_gea_and_gqep() {
        let ctx = make_ctx();
        assert_eq!(
            ctx.gea.expert_count(),
            8,
            "组合根 gea 应已注册 E01-E08 静态编制（mas 桥接）"
        );
        assert!(
            ctx.gqep.config().gather_deadline_ms > 0,
            "gqep 双层超时配置应生效（全局 deadline 启用）"
        );
    }

    /// M13 / ADR-161 路径① 验收：组合根 scc 句柄真实装配非空转 ——
    /// SccCache 默认配置就绪（容量 256、空缓存、命中率 0），可服务
    /// doctor scc_cache 探针的 stats() 消费（共享 bus 生命周期）。
    #[tokio::test]
    async fn composition_build_wires_scc() {
        let ctx = make_ctx();
        assert!(ctx.scc.is_empty(), "装配初期缓存应为空");
        assert_eq!(ctx.scc.len(), 0);
        let stats = ctx.scc.stats();
        assert_eq!(stats.entry_count, 0);
        assert!((stats.hit_rate - 0.0).abs() < f32::EPSILON);
    }

    /// 性能重构 D1 验收：`ShardingPolicy::Off` 装配的 AppContext，其 bus 不应启用分片——
    /// `without_sharding()` 应在 gqep/scc 构造前屏蔽其 `try_enable_sharding`。
    #[tokio::test]
    async fn composition_build_with_sharding_off_keeps_single_stream() {
        let ctx = build_with_sharding(&ChimeraConfig::default(), crate::spec::ShardingPolicy::Off)
            .expect("Off 装配应成功");
        assert!(
            !ctx.bus.sharding_enabled(),
            "one-shot 策略下 gqep/scc 的 try_enable_sharding 应被 without_sharding 屏蔽"
        );
    }

    /// 性能重构 D1 验收：`ShardingPolicy::Auto`（= `build` 默认）应启用分片，
    /// 与既有 leaf opt-in 语义一致（长驻宿主保留扇出）。
    #[tokio::test]
    async fn composition_build_default_still_enables_sharding() {
        let ctx = build(&ChimeraConfig::default()).expect("默认(Auto) 装配应成功");
        assert!(
            ctx.bus.sharding_enabled(),
            "长驻宿主默认应启用分片（与既有 leaf opt-in 语义一致）"
        );
        // 优雅清理：避免 64 worker 残留到测试 runtime（guard 也会在 drop 时 abort）
        ctx.bus.shutdown_sharding().await;
    }

    /// C-63 附带发现 / Q-2：会话目录必须有 env 覆盖，否则测试与生产共用用户主目录。
    ///
    /// WHY 测纯函数而不是改 env：env 是进程级全局，并行测试里改它本身就制造竞态，
    /// 所以把“有/无覆盖”两条分支抽成 `session_dir_from` 直接驱动。
    #[test]
    fn session_dir_honours_env_override_and_falls_back_to_home() {
        use std::ffi::OsString;

        // 有覆盖（非空）⇒ 原样用
        let overridden = session_dir_from(Some(OsString::from("/tmp/chimera-sess-probe")));
        assert_eq!(overridden.to_string_lossy(), "/tmp/chimera-sess-probe");

        // 空串等同未设 ⇒ 回落到 ~/.chimera/sessions（不把空值当成根目录！）
        let empty = session_dir_from(Some(OsString::from("")));
        assert!(
            empty.ends_with("sessions"),
            "空覆盖值应回落默认目录，实际: {empty:?}"
        );
        assert!(
            empty.components().count() >= 2,
            "回落路径不应退化成单段相对路径，实际: {empty:?}"
        );

        // 未设 ⇒ 同样回落
        let none = session_dir_from(None);
        assert_eq!(none, empty, "未设与空串应得到同一个默认目录");
    }

    /// ADR-234 S4：共享执行面的描述符是装配点取好的**借用**，不是每次重列。
    ///
    /// 三条断言各管一件事，缺一即退化成空转：
    /// ① 非空 —— 空 `slice` 的 `as_ptr()` 是同一个对齐的 dangling 指针，
    ///    那时候"两次地址相等"比什么都能成立；
    /// ② 两次取用同址 —— 证明调用方拿到的不是各克隆一份的新 Vec；
    /// ③ 与注册表实况同名同序 —— 证明 ①② 缓存的是真内容而非一份空东西。
    #[test]
    fn shared_tool_plane_descriptors_are_a_snapshot_not_a_relist() {
        let cached = ensure_tool_plane_from_config(&ChimeraConfig::default())
            .expect("assemble shared tool plane")
            .descriptors();
        assert!(
            !cached.is_empty(),
            "空描述符会让下面的指针等值断言恒真（dangling 指针彼此相等）"
        );
        let again = ensure_tool_plane_from_config(&ChimeraConfig::default())
            .expect("second access")
            .descriptors();
        assert!(
            std::ptr::eq(cached.as_ptr(), again.as_ptr()),
            "两次取用必须返回同一段内存，而不是每次重新 clone + sort 一张新表"
        );
        let fresh = ensure_tool_plane_from_config(&ChimeraConfig::default())
            .expect("access")
            .runtime()
            .registry()
            .descriptors();
        assert_eq!(
            cached
                .iter()
                .map(|descriptor| descriptor.name.as_str())
                .collect::<Vec<_>>(),
            fresh
                .iter()
                .map(|descriptor| descriptor.name.as_str())
                .collect::<Vec<_>>(),
            "快照必须与注册表实况逐位相同（两侧都已按名排序）"
        );
    }
}

/// W2-B（P-9）：ShadowBreakerTripped 断链接线机证 —— r2_unfreeze feature 档。
///
/// build() 的熔断器构造与本模块测试逐字同源（`with_event_bus(bus.clone())`）：
/// 接线若退回无总线构造（`ShadowModeCircuitBreaker::new()`），
/// `trip → bus 收到事件` 即断链，本模块锁定之。
#[cfg(all(test, feature = "r2_unfreeze"))]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default
)]
mod r2_breaker_bus_tests {
    use super::*;
    use gsoe_evolution::error::GsoeError;
    use gsoe_evolution::formal_gate::FormalEvidenceCollector;
    use gsoe_evolution::types::EvolutionPolicy;
    use nexus_contracts::formal_props::{
        CandidateDigest, EvidenceBinding, FormalEvidence, FormalPropertyId, ProposalId,
        SignalCounts, VerificationResult,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn binding() -> EvidenceBinding {
        EvidenceBinding::new(
            ProposalId::new("composition-test"),
            CandidateDigest::new([7; 32]),
            0,
            SignalCounts::default(),
        )
    }

    struct SatisfiedCollector {
        calls: AtomicUsize,
    }

    impl FormalEvidenceCollector for SatisfiedCollector {
        fn collect(
            &self,
            binding: &EvidenceBinding,
            _candidate: &EvolutionPolicy,
        ) -> Result<FormalEvidence, GsoeError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(FormalEvidence::from_results(
                binding.clone(),
                FormalPropertyId::ALL.into_iter().map(|property| {
                    (
                        property,
                        VerificationResult::Satisfied { samples_tested: 1 },
                    )
                }),
            ))
        }
    }

    #[tokio::test]
    async fn orchestrator_proposes_collects_and_commits_bound_candidate() {
        let bus = EventBus::new();
        let mut events = bus.subscribe();
        let collector = Arc::new(SatisfiedCollector {
            calls: AtomicUsize::new(0),
        });
        let mut orchestrator = EvolutionOrchestrator::new(
            GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone()),
            ShadowModeCircuitBreaker::with_event_bus(bus.clone()),
            bus.clone(),
            Arc::clone(&collector) as Arc<dyn FormalEvidenceCollector>,
            EvolutionFeedbackPlane::for_test().router,
        );

        orchestrator.step().await.expect("完整绑定证据应允许提交");

        assert_eq!(collector.calls.load(Ordering::SeqCst), 1);
        assert_eq!(orchestrator.engine.generation(), 1);
        let mut saw_update = false;
        while let Ok(event) =
            tokio::time::timeout(std::time::Duration::from_millis(100), events.recv()).await
        {
            if matches!(
                event,
                Ok(nexus_events::NexusEvent::GsoePolicyUpdated { .. })
            ) {
                saw_update = true;
                break;
            }
        }
        assert!(saw_update, "成功提交必须发布策略更新事件");
    }

    #[tokio::test]
    async fn runtime_collector_fail_closed_rejection_preserves_engine_state() {
        let bus = EventBus::new();
        let collector = RuntimeFormalEvidenceCollector::new();
        let evidence = collector
            .collect(&binding(), &EvolutionPolicy::default())
            .expect("合法候选应产生完整但诚实的证据");
        assert_eq!(evidence.binding(), &binding());
        assert!(evidence.validate_strict().is_err());
        assert!(FormalPropertyId::ALL.into_iter().all(|property| evidence
            .get(property)
            .is_some_and(VerificationResult::is_skipped)));

        let mut orchestrator = EvolutionOrchestrator::new(
            GsoeEvolutionEngine::try_new(GsoeConfig::default()).unwrap(),
            ShadowModeCircuitBreaker::with_event_bus(bus),
            EventBus::new(),
            Arc::new(collector),
            EvolutionFeedbackPlane::for_test().router,
        );
        let before = orchestrator.engine.current_policy().clone();
        let signals = orchestrator.engine.signal_counts();
        let error = orchestrator.step().await.expect_err("无观测数据必须拒绝");
        assert!(matches!(
            error,
            GsoeError::FormalVerificationRejected { .. }
        ));
        assert_eq!(orchestrator.engine.generation(), 0);
        assert_eq!(orchestrator.engine.current_policy(), &before);
        assert_eq!(orchestrator.engine.signal_counts(), signals);
    }

    #[test]
    fn runtime_collector_rejects_non_finite_candidate() {
        let collector = RuntimeFormalEvidenceCollector::new();
        let mut candidate = EvolutionPolicy::default();
        candidate.selection_pressure = f32::NAN;
        let error = collector
            .collect(&binding(), &candidate)
            .expect_err("非有限候选不得进入验证");
        assert!(matches!(error, GsoeError::InvalidPolicy { .. }));
    }

    #[tokio::test]
    async fn shadow_breaker_emits_on_trip() {
        // 装配面锁定：feature 档 build() 应产出进化编排器（接线存在性）
        let ctx = build(&ChimeraConfig::default()).expect("feature 档装配应成功");
        assert!(
            ctx.evolution_orchestrator.is_some(),
            "r2_unfreeze 档应装配 EvolutionOrchestrator"
        );

        // 断链修复机证：与 build() 同源的带总线构造，trip 一次 →
        // bus 收到 ShadowBreakerTripped（Critical，双通道并集 broadcast 可达）
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let mut breaker = ShadowModeCircuitBreaker::with_event_bus(bus.clone());

        let verdict = breaker.observe(&[VerificationResult::Violated {
            counterexample: "属性 M1 反例（测试构造）".to_string(),
            samples_tested: 1,
        }]);
        assert!(
            matches!(verdict, decay_engine::RlGateVerdict::Denied { .. }),
            "违规观测应触发跳闸 Denied"
        );

        // 轮询等待 ShadowBreakerTripped 到达（broadcast 异步投递，最久 2s）
        let mut saw_tripped = false;
        for _ in 0..40 {
            match tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(nexus_events::NexusEvent::ShadowBreakerTripped { .. })) => {
                    saw_tripped = true;
                    break;
                }
                Ok(Ok(_)) => continue,
                _ => break,
            }
        }
        assert!(
            saw_tripped,
            "带总线构造的熔断器跳闸应发布 ShadowBreakerTripped（P-9 断链修复）"
        );
    }
}
