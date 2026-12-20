//! CRATE-CONTRACT BEGIN
//! LAYER:    L5
//! ROLE:     在线进化引擎 — GRPO 风格的引导式自组织在线进化
//! BACKEND:  sqlite
//! PRODUCERS: 5 EvolutionTriggered,FormalVerificationFailed,GsoePolicyUpdated,ShadowBreakerTripped,SpecRegistered
//! CONSUMERS: 1 chimera-cli
//! MATURITY: TRUE
//!
//! # 模块面状态(W2 波次登记)
//! - **r2_unfreeze 归属(2026-12-03 契约头对拍澄清)**:`r2_unfreeze` 是
//!   **chimera-cli(L10 组合根)feature**,不是本 crate 的装配入口 ——
//!   `crates/chimera-cli/Cargo.toml` 的
//!   `r2_unfreeze = ["dep:decay-engine", "dep:omega-learner", "gsoe-evolution/r2_unfreeze"]`
//!   经 feature 链传递激活本 crate 的**同名编译门**
//!   (`crates/gsoe-evolution/Cargo.toml` 的 `r2_unfreeze = []`,零依赖声明,
//!   仅作 `#[cfg(feature = "r2_unfreeze")]` 编译门)。下述 `r2_unfreeze`
//!   标注一律指"chimera-cli feature 开启后"的生产消费面。
//! - LIVE(默认构建;经 chimera-cli `experience_loop` 生产消费):
//!   three_factor_selector / operators::card_feedback / operators::variant_subscriber /
//!   operators::parent_context / operators::router(选择、反馈与独立 execute) /
//!   four_operators / CardQuery(L10 CmtCardQuery 注入)
//!   (A6 复核:`EvolutionFeedbackPlane::assemble` 在无 feature 门的 composition.rs
//!   中构造 `EvolutionOperatorRouter` + `ThreeFactorSelector`;
//!   `SharedOperatorRouter` 由 experience_loop 与 r2_unfreeze 的
//!   `EvolutionOrchestrator` 共用;four_operators 被 operators::router 内部调用。)
//! - LIVE(r2_unfreeze,经 chimera evolve 生产消费): engine / policy / formal_gate /
//!   **口径：此处的 `r2_unfreeze` 指 chimera-cli 的「消费/装配门控」，不是本 crate
//!   的「编译面门控」**。这些模块随 gsoe-evolution 恒编译；关闭 feature 只移除
//!   CLI 子命令与组合根装配，并不减少本 crate 的编译符号（D-19 订正）。
//!   ci_gate / aegis / spec_loader / spec_registry / significance / rtl_shadow /
//!   epts / self_improvement / meta_adapter / checkpoint_preserver
//!   (消费入口 `chimera-cli` 的 `Commands::Evolve` 分派臂与
//!   `commands/mod.rs` 的 `pub mod evolve` 均带 `#[cfg(feature = "r2_unfreeze")]`,
//!   默认构建下 `chimera evolve` 子命令不存在;`engine` 的生产构造点
//!   `composition.rs` 的 `GsoeEvolutionEngine::with_event_bus` 同在该门内。
//!   2026-12-03 Grep 复核:`EvolutionOrchestrator`(`#[cfg(feature = "r2_unfreeze")]`)
//!   字段/构造与方法直接持有 `SpecRegistry` / `SignificanceDetector` /
//!   `CheckpointPreserver` / `rtl_shadow::AsyncFeedbackCollector`,
//!   `register_descriptor` 调 `MetaAgentAdapter::adapt`,故这些模块均为该门
//!   LIVE 内部/装配依赖,不得因"上游直接导入 0"改标 GATED;`spec_loader` 另被
//!   `spec_registry` / `ci_gate` / `workflow_adapter` 内部使用,`formal_gate`
//!   被 `engine.rs` 的 `FormalEvidenceCollector` 与 `FormalVerifierGate` 使用。
//!   `four_operators` 被 `operators::router` 内部调用,`three_factor_selector`
//!   被 `operators::router` 与 `parent_context` 使用,同属 LIVE。)
//! - LIVE(r2_unfreeze,D-07,Task 6): state — 进化状态持久化(EvolutionStateStore
//!   端口 + SqliteEvolutionStateStore 实现,独立 ~/.chimera/gsoe/state.db;
//!   本模块恒编译,但生产 store 仅在 chimera-cli `r2_unfreeze` 组合根装配 ——
//!   `composition.rs` 的 `SqliteEvolutionStateStore::open` eager 打开、
//!   失败 fail-closed,`store` 经 `with_state_store` 注入;
//!   BACKEND 口径(2026-12-12 W-V8 P1 订正):契约头机器字段由
//!   `scripts/crate_contract.py::derive_backend` 从磁盘派生,判定链优先级为
//!   sqlite > fs > memory > none —— 本 crate 声明 `rusqlite` 即判 `sqlite`,
//!   故 `BACKEND: sqlite`。早先「自 fs 更正为 sqlite+fs」的记述把「spec 面读
//!   TOML 文件」也计进了机器字段,与派生口径不符,已撤回;fs 事实仍如实保留在
//!   本段叙述里(`src/spec_loader.rs` 读 HarnessSpec TOML),核心状态走 sqlite
//!   (`src/state/store.rs` 的 `SqliteEvolutionStateStore`,独立
//!   `~/.chimera/gsoe/state.db`))
//! - LIVE(r2_unfreeze,x-23 Task 10): workflow_adapter —
//!   进化评估 handler(SpecValidate/CiEvaluate/FitnessEvaluate),
//!   经 chimera evolve 评估编排 DAG 生产消费(feature 门,默认构建零符号)
//!   (W-V8 P3 / ADR-370 起另导出三个 **additive `pub` 入口** —— `check_entry` /
//!   `parse_fitness_rollouts` / `summarize_fitness_reports` —— 供 L10 `chimera-cli`
//!   的 `FitnessEvaluateChunked` 分块执行体复用**同一**取消/解析/汇总口径;
//!   分块执行体**本体不在本 crate**:`ChunkedCpuTask` 属 L5 `repo-wiki`,本 crate
//!   **不新增**该依赖 ⇒ 零新增依赖)
//! - GATED(零生产消费者,ADR-359 D-2/D-3): `policy::model`(策略模型注入缝——
//!   注入缝已就绪但引擎三处路径均走 None,生产不可达) / `fitness_parallel`
//!   (影子并行适应度评估——`score_batch`/`select_elite` 零外部消费者;其样本级
//!   评分与生产口径 `policy/fitness.rs` 的 (reward+1)/2 **无换算关系**,不可
//!   跨模块比较)
//! - COMPAT(L4 owner,仅 re-export): formal / unfreeze_scope / unfreeze_governor
//! - 模块面形态(W-V7 P6 SubTask 6.2,ADR-363,零语义变更):`ci_gate` 由单文件
//!   `src/ci_gate.rs` 拆为**模块入口 + 6 个私有子模块**
//!   (`src/ci_gate/{cargo,gate,inv9,materialize,mock,supervise}.rs`);
//!   入口 `src/ci_gate.rs` 仍存在且保留原模块 doc(含 R2 冻结声明,ADR-042),
//!   `gsoe_evolution::ci_gate::*` 全部既有公开路径与签名逐字不变;
//!   子模块一律以**私有 `mod`** 声明,不新增任何公开模块路径。
//!   `spec_registry` / `spec_loader` / `engine` 本波次**不拆**(Q-10 裁决)。
//! - RETIRED(W2 已物理删除):SPEC_DAG 全局快照机器(spec_dag_snapshot/
//!   reset_spec_dag/SpecNode/SpecEdge/SpecDagSnapshot,TUI 已事件流派生)
//!
//! CRATE-CONTRACT END
//! 在线进化引擎 — GRPO 风格的引导式自组织在线进化
//!
//! 对应架构层:L5 Knowledge
//! 对应创新点:GSOE(Guided Self-Organizing Evolution)
//!
//! 设计来源:DeepSeek V4 GRPO + ADR-025
//!
//! # 核心机制
//! GRPO 风格的在线强化学习,基于议会共识与红队审计信号驱动策略参数的
//! 变异与选择。信号经 `handle_consensus_reached()` / `handle_red_team_audit()`
//! 手动注入(W2-G2 裁决修订:lib.rs 原文档宣称"订阅 ConsensusReached/
//! RedTeamAudit 事件"属设计愿景,实际生产接线在 `r2_unfreeze` feature 门后
//! (chimera-cli composition.rs,默认构建关闭)——事件订阅接线随该 feature
//! 解冻时落地。该「文档修正为如实声明」的裁决源是 **ADR-335 决策 1**
//! (L5 半实现面接线裁决);2026-12-12 W-V8 P1 订正:原文此处引用的编号指向
//! L4 安全层重构(seccore 三死面删除 / Sandbox 接线 / formal_gate 实装),
//! 该 ADR 文件内零 gsoe 订阅内容,属权威源错指,已改指 ADR-335。
//!
//! # 文档-代码偏差记录(《最新版》§10 对齐,P1-3 深度优化)
//! - **AEGIS 落点偏差**:文档 §10.3.1/§20 规划独立 `aegis-engine` crate,
//!   实际落地为本 crate 的 `aegis` 子模块(AEGIS-lite 降级设计,
//!   ADR-050 + ADR-049 决策 1 否决新建 crate)。
//! - **变体隔离落点偏差**:文档 §10.3.2 规划 L5 `variant-pool` crate,
//!   实际落地 L8 parliament(与文档 §13 L8 变体审议一致),L5 侧经
//!   L0 VariantId 共享类型协作。
//! - **A6 formal/ 与治理落点**:三个图验证器及解冻范围/governor 已归 L4
//!   `decay-engine` 唯一实现；本 crate 的旧模块路径仅 re-export，纯 DTO 归 L0。
//! - **P1-3 增量**(2026-08 登记,2026-11 W2-G5 摘除):全局谱系 DAG 快照
//!   机器(SPEC_DAG/spec_dag_snapshot)曾接入 SpecRegistry 真实谱系;
//!   因生产消费为零(TUI 已事件流派生)整体退役,谱系事实经
//!   `SpecRegistry::lineage()` 实例级获取。`checkpoint_preserver`
//!   (文档 §10.2 问题 3,RSIBench 保留历史最佳)与 `self_improvement`
//!   (文档 §10.2 问题 5,PenguinHarness 四步降级实现)均已落地(GATED)。
//!
//! # 快速示例
//! ```no_run
//! use gsoe_evolution::formal_gate::FormalEvidenceCollector;
//! use gsoe_evolution::{GsoeEvolutionEngine, GsoeConfig};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! // 唯一公共进化入口:evolve_once_guarded(propose → collect → 门禁+熔断器 → 同步提交)
//! let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default())?;
//! // 组合根注入的形式化证据采集器(生产见 chimera-cli composition.rs)
//! # let collector: &dyn FormalEvidenceCollector = todo!();
//! let mut breaker = decay_engine::ShadowModeCircuitBreaker::new();
//! let result = engine
//!     .evolve_once_guarded(collector, &mut breaker, None)
//!     .await?;
//! println!("世代 {} 改进 {:.4}", result.generation, result.improvement);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

/// polish-v2.7 Phase 2: AEGIS-lite 四阶段进化流水线(Digester→Planner→Evolver→Critic)
///
/// 对应 ADR: ADR-050(AEGIS-lite 降级设计)+ ADR-049 决策 1(落点裁决)
/// R2 冻结声明(ADR-042):规则/统计驱动,无 RL 参数更新
pub mod aegis;
/// P1-3(计划 Task 4): CheckpointPreserver 保留历史最佳 checkpoint(RSIBench,文档 §10.3.3)
///
/// 纯逻辑模块(无 IO/无事件/无全局状态),按 task_type 隔离历史最佳,
/// 停止策略 attempts > 10 且有最佳时建议停止(RSIBench 78.26% 发现)。
pub mod checkpoint_preserver;
/// P5.2.1: RHI-CG 通道 B CI 执行门(CiGate trait + CargoCiGate + MockCiGate)
///
/// 对应 ADR: ADR-044 决策 5(CI 执行门接口设计)
pub mod ci_gate;
pub mod config;
pub mod engine;
/// P3-T13b: EPTS 快照沙箱评测流水线（v4.0 WI-31:Extractor→Generator→Judge）
pub mod epts;
pub mod error;
/// P2-T13: 变体适应度批量评估并行化（v4.0 注入表 W13-14,Shadow 限定）
///
/// ComputeBridge rayon 并行（GsoeEvaluate 阈值已登记）;串行回退 env 开关;
/// R2 约束:仅加速评估计算,不改变策略写入路径（转正须议会审批 ADR-142）。
///
/// GATED：`score_batch` / `select_elite` 零生产消费者（ADR-359 D-3）。
pub mod fitness_parallel;
/// 形式化验证兼容别名 — A6 起由 L4 `decay-engine::formal` 唯一实现。
///
/// 保留旧路径但不再承载验证算法；图/裁决 DTO 的唯一定义归 L0。
pub use decay_engine::formal;
/// R2 解冻阶段③ 前置 2 — 形式化验证器 CI 门禁化(ADR-052 待办 2)
///
/// 聚合 7 个验证器的 VerificationResult 为 CiGateResult,复用既有 CI 门禁基础设施。
/// 消费候选绑定证据；验证器执行由组合根 collector 负责。
pub mod formal_gate;
/// Phase 5 §10.1: 四套原子算子（OpenMLE Draft/Improve/Debug/Crossover，ADR-049 内嵌）
pub mod four_operators;
/// polish-v2.7 closure Stage B-8: Meta-Agent 适配器(外部 Harness 描述规范化,ADR-049 降级档)
///
/// 规则式规范化:外部描述 → HarnessSpec TOML → SpecLoader 全量校验(强制门自动注入)。
/// R2 冻结声明(ADR-042):纯文本规范化,无学习/训练路径。
pub mod meta_adapter;
/// A9：进化算子路由、卡片反馈与父本/变体事件消费归位 L5。
pub mod operators;
pub mod policy;
/// P2-T10: RTL 运行时策略复盘 Shadow（v4.0 WI-30,R2 限定）
///
/// 零 Python/零梯度/零权重更新;Shadow 只读(转正须议会审批 ADR-142);
/// 可验证奖励纯 Rust;反馈仅写影子表 + 周度报告供议会审阅。
pub mod rtl_shadow;
/// P1-3(计划 Task 6): 自我改进流水线(PenguinHarness 四步,文档 §10.3.4)
///
/// 降级实现(ADR-042 合规):四步语义保留但规则/统计驱动,
/// Optimizer 复用 AEGIS-lite 四阶段编排。
pub mod self_improvement;
/// P5.2.2: RHI-CG 通道 B 显著性检测(单尾二项检验 + SignificanceDetector)
///
/// 对应 ADR: ADR-044 决策 6(显著性检测算法选型)+ ADR-045 决策 8(否决证据检查独立化)
pub mod significance;
/// P4-W15.1.2: HarnessSpec 加载器（TOML 反序列化 + 字段校验 + 不可进化面检查）
pub mod spec_loader;
/// P4-W15.2.1: HarnessSpec 版本化注册表（谱系追踪 + A/B 测试 + 一键回滚 + 不可进化面守护）
pub mod spec_registry;
/// D-07(计划 Task 6): GSOE 核心状态持久化 — 快照 schema / v1 迁移 /
/// outbox 至少一次队列 / EvolutionStateStore 端口 + SQLite 实现。
/// 接线在 L10 组合根(r2_unfreeze feature 门后)。
pub mod state;
/// Phase 5 §10.2: 三因子父本选择器（UCB + Softmax + 冷却，OpenMLE，ADR-049 内嵌）
pub mod three_factor_selector;
pub mod types;
/// x-23 Task 10: L5 进化评估 handler（SpecValidate/CiEvaluate/FitnessEvaluate）
/// —— 仅 `r2_unfreeze` 编译与装配（默认构建零符号、零进化评估路径）；
/// 编排纪律：handlers 只做评估，提交门仍在 guarded 入口内裁决。
#[cfg(feature = "r2_unfreeze")]
pub mod workflow_adapter;
/// R2 统一决策闸门兼容别名 — 实现归 L4 `decay-engine::r2_governance`。
///
/// 组合范围与调用方验证许可；旧路径仅 re-export 同一版本。
pub use decay_engine::r2_governance::unfreeze_governor;
/// R2 解冻范围兼容别名 — 实现归 L4 `decay-engine::r2_governance`。
///
/// fail-closed 白名单语义不变；纯目标/裁决 DTO 归 L0。
pub use decay_engine::r2_governance::unfreeze_scope;

// === 关键类型重导出,简化外部导入 ===
// polish-v2.7 Phase 2: AEGIS-lite 公开 API 重导出
pub use aegis::{
    AcceptedCandidate, AdaptationDirection, AdaptationPlan, AdaptationPlanner, AegisCritic,
    AegisCriticConfig, AegisPipeline, CriticVerdict, DigestedTrajectories, FailurePattern,
    RejectedCandidate, SpecCandidate, SpecEvolver, TrajectoryDigester, TrajectoryOutcome,
};
// P1-3(计划 Task 4): CheckpointPreserver 公开 API 重导出
pub use checkpoint_preserver::{
    Checkpoint, CheckpointPreserver, PreserveDecision, StopDecision, MAX_ATTEMPTS_BEFORE_STOP,
};
// P5.2.1: CiGate 公开 API 重导出
pub use ci_gate::{
    check_inv9_delegation_acyclic, CandidateBinding, CargoCiGate, CiFailure, CiFailureKind, CiGate,
    CiGateError, CiGateResult, DelegationEdge, MockCiGate, SpecDigest, WorkspaceRevision,
};
// R2 解冻阶段③ 前置 2:FormalVerifierGate 公开 API 重导出
pub use config::GsoeConfig;
// D-14 数值边界:采样数硬上限随配置面一同公开(配置/策略双边界共用)
pub use config::MAX_ROLLOUT_COUNT;
pub use engine::{CommitReceipt, EvolutionProposal, GsoeEvolutionEngine};
pub use error::GsoeError;
pub use formal_gate::{
    FormalEvidenceCollector, FormalGatePolicy, FormalGateSummary, FormalProperty,
    FormalVerifierGate, DEFAULT_MIN_SATISFIED,
};
// R2 解冻阶段③ 前置 4:UnfreezeScope 公开 API 重导出
pub use unfreeze_scope::{RlUpdateTarget, ScopeVerdict, UnfreezeScope};
// P1-3(计划 Task 6): 自我改进流水线公开 API 重导出
pub use self_improvement::{
    AgentCreator, AgentEvaluator, Benchmark, BenchmarkDesigner, BenchmarkScenario,
    ImprovementRequirements, ImprovementResult, RuleBasedEvaluator, RuleBenchmarkDesigner,
    SelfImprovementPipeline, TemplateCreator,
};
// R2 解冻统一决策闸门:UnfreezeGovernor 公开 API 重导出
pub use unfreeze_governor::{DenialDimension, UnfreezeDecision, UnfreezeGovernor};
// polish-v2.7 closure Stage B-8: Meta-Agent 适配器公开 API 重导出
pub use meta_adapter::{
    ExternalHarnessDescriptor, ExternalStep, MetaAdapterError, MetaAgentAdapter,
};
pub use operators::{
    lock_feedback_state, spawn_card_feedback_loop, spawn_variant_event_subscriber, ApprovedVariant,
    EvolutionFeedbackState, EvolutionOperatorRouter, FeedbackMetrics, MemorySynthesizer,
    OperatorAggregate, OperatorSelectionRecord, ParentContextProvider, ParentSelection,
    ParentSelectionRecord, PreparedExecution, SharedOperatorRouter, HISTORY_CAP,
};
// Task 7(D-09):三类反馈容器容量上限随类型公开,测试与装配对拍同口径。
pub use operators::{APPROVED_CAP, PARENT_HISTORY_CAP, VISIT_MAP_CAP};
pub use policy::fitness::{evaluate_fitness, evaluate_population};
pub use policy::grpo::{compute_advantage, sample_rollouts};
pub use policy::mutation::{apply_mutation, mutate};
// P5.2.2: SignificanceDetector 公开 API 重导出
pub use significance::{
    check_veto_evidence, SignificanceDetector, NULL_HYPOTHESIS_P, SIGNIFICANCE_THRESHOLD,
    VETO_STREAK_THRESHOLD,
};
// P4-W15.1.2: SpecLoader 公开 API 重导出
pub use spec_loader::{SpecLoader, SpecLoaderError};
// P4-W15.2.1: SpecRegistry 公开 API 重导出
pub use spec_registry::{SpecRegistry, SpecRegistryError};
// D-07(计划 Task 6): 状态持久化公开 API 重导出
pub use state::{
    default_state_db_path, EvolutionSnapshot, EvolutionStateStore, GsoeStateError, OutboxEvent,
    PersistedCheckpoint, PersistedShadowRow, PersistedSpec, RegistrySnapshot, SaveReceipt,
    SignificanceState, SqliteEvolutionStateStore, MAX_SNAPSHOT_BYTES, MAX_SPEC_VERSIONS,
    STATE_DB_PATH_ENV,
};
// Phase 5 §10.1: 四套原子算子公开 API 重导出
pub use four_operators::{
    AtomicOperatorTrait, CardQuery, CardQueryError, CrossoverOperator, DebugOperator,
    DraftOperator, ImproveOperator, OperatorContext, OperatorError, OperatorResult, ResourceCost,
};
// Phase 5 §10.2: 三因子父本选择器公开 API 重导出
pub use three_factor_selector::ThreeFactorSelector;
pub use types::{
    EvolutionPolicy, EvolutionResult, FitnessReport, GrpoRollout, MutationCandidate, MutationType,
};

// === Task 3.5: L10 TUI 跨层协同 — 谱系 DAG 快照(W2-G5 已整体摘除)===
//
// 原全局机器(SPEC_DAG / spec_dag_snapshot / reset_spec_dag / SpecNode /
// SpecEdge / SpecDagSnapshot)生产消费为零(TUI DagVizPanel 自 PS-2 批次3
// 起改事件流派生,不再直调),注册/回滚热路径上的全局写锁 + 线性去重
// 仅为测试存在,随本波次整体摘除。谱系事实仍可通过
// `SpecRegistry::lineage()`(实例级)获取。

/// 预导入模块 — 提供最常用类型
pub mod prelude {
    // P5.2.1: CiGate 加入 prelude
    pub use crate::ci_gate::{
        CandidateBinding, CargoCiGate, CiGate, CiGateError, CiGateResult, DelegationEdge,
        MockCiGate, SpecDigest, WorkspaceRevision,
    };
    pub use crate::config::GsoeConfig;
    pub use crate::engine::{EvolutionProposal, GsoeEvolutionEngine};
    pub use crate::error::GsoeError;
    pub use crate::formal_gate::FormalEvidenceCollector;
    // P5.2.2: SignificanceDetector 加入 prelude
    pub use crate::significance::{
        check_veto_evidence, SignificanceDetector, SIGNIFICANCE_THRESHOLD, VETO_STREAK_THRESHOLD,
    };
    // P4-W15.1.2: SpecLoader 加入 prelude
    pub use crate::spec_loader::{SpecLoader, SpecLoaderError};
    // P4-W15.2.1: SpecRegistry 加入 prelude
    pub use crate::spec_registry::{SpecRegistry, SpecRegistryError};
    pub use crate::types::{
        EvolutionPolicy, EvolutionResult, FitnessReport, GrpoRollout, MutationCandidate,
        MutationType,
    };
}
// P3-T13b: EPTS 公开 API（WI-31）
pub use epts::{
    EptsPipeline, EptsStatus, JudgeVerdict, SynthesizedTask, TaskExtractor, TaskGenerator,
    TaskJudge, TaskTemplate, JUDGE_PASS_GATE, WEEKLY_TARGET,
};
