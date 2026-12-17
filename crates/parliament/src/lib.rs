//! CRATE-CONTRACT BEGIN
//! LAYER:    L8
//! ROLE:     对抗性议会 — 5 角色对抗性审议与决策治理
//! BACKEND:  memory
//! PRODUCERS: 15 AhirtProbeCompleted,CapabilityFrozen,CertifyIssued,ConsensusReached,CrossVendorNegotiation…
//! CONSUMERS: 2 chimera-cli,chimera-mas
//! MATURITY: NOT-IMPL-CN|PLACEHOLDER-CN
//! CRATE-CONTRACT END
//! 对抗性议会 — 5 角色对抗性审议与决策治理
//!
//! 对应架构层:L8 Parliament
//! 对应创新点:AHIRT(Anti-Hack Intelligent Red Team,反黑客红队)
//!
//! # 核心职责
//! - 维护 5 角色注册表(Architect/Skeptic/Optimizer/Librarian/Bard)
//! - 提案 → 辩论 → 投票 → 共识 全流程
//! - 加权投票:Skeptic 拥有否决权(红队防线)
//! - 否决覆盖:`VetoOverrideTicket` 提供受控的人工覆盖路径(P1-3)
//! - 共识判定:法定人数 + 赞成率双阈值
//! - 发布 `ConsensusReached`/`VoteCast`/`DebateStarted`/`SkepticVeto`/`CapabilityFrozen`/`RedTeamAudit`/`AhirtProbeCompleted` 事件通知订阅者
//!
//! # 5 角色职责
//! - **Architect(架构师)**:关注系统架构合理性、依赖方向、模块边界
//! - **Skeptic(怀疑者)**:红队视角,挑战提案风险,拥有否决权
//! - **Optimizer(优化者)**:关注性能、资源占用、执行效率
//! - **Librarian(图书馆员)**:关注知识检索、历史先例、文档完整性
//! - **Bard(吟游诗人)**:关注创意发散、用户体验、替代方案
//!
//! # 快速示例
//! ```
//! use parliament::{Parliament, ParliamentConfig, Proposal};
//! use event_bus::EventBus;
//! use nexus_contracts::{Quest, Task, TaskStatus, ThinkingMode};
//!
//! # async fn run() {
//! let bus = EventBus::new();
//! let config = ParliamentConfig::default();
//! let parliament = Parliament::new(config, bus);
//!
//! let quest = Quest {
//!     quest_id: "q-1".into(),
//!     title: "示例任务".into(),
//!     tasks: vec![Task {
//!         task_id: "t-1".into(),
//!         description: "首步".into(),
//!         status: TaskStatus::Pending,
//!         dependencies: vec![],
//!     }],
//!     thinking_mode: ThinkingMode::Standard,
//!     checkpoint_id: None,
//!     priority: 128,
//! };
//! let proposal = Proposal::new("p-1", "q-1", "执行计划", 0.3);
//! let consensus = parliament.deliberate(&quest, &proposal).await.unwrap();
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

/// AdversarialReview 协议状态机 — 异构对抗审查 + 非参与者约束(v2.3 §(b.4)(1))
pub mod adversarial_review;
pub mod ahirt;
/// MCA N7 厂商集中度免疫探针 — 供应商锁定的系统级免疫(ADR-067 决策 2)
///
/// 单厂商流量占比 EWMA > 70% 告警;独立模块(不并入 ImmuneSystem 固定三探针数组)。
pub mod concentration_probe;
pub mod config;
/// MCA P2-1:跨厂商辩论 — Skeptic 与 Producer 异厂商通道(ADR-067)
///
/// 基于 `AffinityRouter` 在辩论前确定每个角色的厂商分配，
/// 确保 Skeptic 与 Producer 使用不同厂商通道，修复同源相关失败(病理 D3)。
pub mod cross_vendor;
pub mod debate;
pub mod error;
/// FormalVerifier L4 骨架 — Parliament 形式化验证模块
///
/// 共识安全性的形式化验证：Security 一票否决不可覆盖 + 2/3 多数阈值正确性。
/// 类型复用 `nexus_contracts::formal_props`（L0 契约层）。
pub mod formal;
/// ImmuneSystem facade — 适应性免疫接口层（v5.0 §8.1 D7 / ADR-046）
///
/// 三探针（MemoryParadox/ReasoningTrap/EvolutionHack）+ 级联风险评估 + 膜厚控制。
/// 通过 event-bus 订阅 chimera-mas StabilityGuard 事件维护镜像状态，
/// 避免向 L9 向上依赖（§2.2 依赖铁律）。
pub mod immune_system;
/// P4-W14.3 S5 接缝 — Parliament 激活策略学习器持有器
///
/// 承载 `omega-learner` 异步下发的 `ParliamentPolicy`,为 `Parliament::deliberate_with_policy`
/// 提供策略感知能力。所有方法线程安全(`RwLock` 保护),C4 合规三层 fallback。
pub mod learner_holder;
/// Parliament 实例级观测快照（无锁原子计数，弱一致）
pub mod observability;
/// MCA P7 跨厂商去相关 — Parliament 角色的 provider 绑定侧表(ADR-067)
///
/// Producer/Verifier/Skeptic 三方厂商绑定 + 去相关校验(同源相关失败修复),
/// 侧表方案不动 RoleProfile 与 5 角色默认配置(R8 构造点雪崩规避)。
pub mod provider_affinity;
pub mod reasoning;
pub mod roles;
/// 策略封顶守卫 — ratio 反馈驱动的审议深度降级封顶(推理悖论红线风控)
///
/// 消费 `CoordinationRatioReported` 事件,滞后带状态机维护审议策略上界
/// (Full→Simplified→FastPath);与 LinUCB S5 接缝互补(封顶为 min 上界,
/// 不替代学习);Skeptic 否决检查在任何封顶档位照常执行。
pub mod strategy_cap;
pub mod types;
/// polish-v2.7 P3-3:变体隔离池与规则式任务路由(ADR-051 决策 1/2/4)
pub mod variant_pool;
/// polish-v2.7 P3-4:变体三角色审议(Security 一票否决 + 2/3 多数,ADR-051 决策 3)
pub mod variant_review;
pub mod veto;
pub mod voting;

/// 自适应策略选择器 — 基于 ratio + 共识质量 + 系统负载的动态策略选择
///
/// 与 `StrategyCapGuard` 互补:Selector 是"建议"，CapGuard 是"强制上界"。
/// 最终策略 = min(selector 建议, cap 封顶)。
pub mod adaptive_strategy;

/// ADR-064:质量趋势分析器 — 滑动窗口跟踪共识质量趋势
///
/// 跟踪最近 N 次审议的 ConsensusQualityMetrics 滑动窗口，
/// 检测分歧度异常、弃权趋势，计算综合健康评分(0-100)。
pub mod quality_trend;

/// 悖论风险实时监控仪表盘 — 三信号融合(ratio/否决异常率/共识健康分)
///
/// 单信号超标→Yellow 预警降档，两信号超标→Red 熔断。
pub mod paradox_dashboard;

/// 行为契约强制层审议入口（Milestone B-3c，九层防御 L0 补齐）
///
/// 消费 `FormalViolation` 事件：契约违反 → 否决候选/记录审计。
pub mod formal_violation;

/// 关键路径动态识别（Milestone B-6，推理悖论红线度量互补）
///
/// 六风险因子规则综合，判定任务链是否为关键路径（优先治理对象）。
pub mod critical_path;

/// MAPPO 多智能体 PPO（Milestone C-6，设计 §12.1）：规则式 Actor/Critic 占位实现
///
/// 三 actor（Skeptic/Security/Execution）联合决策 + 共享 Critic 在线统计，
/// Agent-wise 优势归一化（Dr.MAS 修复）；R2 冻结下不触神经网络训练面。
pub mod mappo;

/// SHARP Shapley 信用分配（Milestone C-6，设计 §12.1）：精确 Shapley + 三元分解奖励
///
/// 效率公理/对称性数学保证 + 指数爆炸保护 + global/shapley/process 三通道奖励。
pub mod sharp;

/// Phase 8 §13.1: 三因子裁决器 + 停止策略（小米 + OpenMLE 融合，ADR-049 内嵌）
///
/// 三角色审议投票（Skeptic/Security/Execution 三态）+ RSIBench 停止裁决；
/// 语义边界：variant_review 双态快速审查零改动，本模块三态完整裁决并存。
pub mod adjudicator;

/// Phase 8 §13.2: 冲突仲裁（TencentDB 两阶段：候选召回 → 判断，规范指定落点）
///
/// ModelJudge trait 注入点（铁律1 零 Python，规则默认实现，v4.0 接线预留）。
pub mod conflict_arbitration;

// === 关键类型重导出,简化外部导入 ===
pub use ahirt::{
    AhirtRedTeam, AhirtStats, ProbePayload, ProbePayloadLibrary, ProbeResult, ProbeType,
    SecurityReport, TypeStats,
};
pub use concentration_probe::ProviderConcentrationProbe;
pub use config::{AhirtConfig, ParliamentConfig};
pub use debate::{DpoPair, DpoPairGenerator, Parliament};
pub use error::{ParliamentError, ParliamentErrorKind};
pub use observability::{ParliamentObservability, ParliamentObservabilitySnapshot};
pub use provider_affinity::{validate_cross_provider, ProviderAffinityRegistry, ProviderBinding};
// MCA P2-1:跨厂商辩论公开 API
pub use cross_vendor::{
    AffinityRouter, CrossVendorAssignment, CrossVendorConfig, CrossVendorDebate,
    CrossVendorFallback,
};
// ImmuneSystem facade（ADR-046）：关键类型重导出,简化外部导入
// R3-T4 消歧：免疫侧类型改名为 `ImmuneProbeType` / `ParadoxSeverity`，旧名
// `ProbeType` / `Severity` 仅作为 `immune_system::types` 内的 deprecated 类型别名保留；
// 根导出 `parliament::ProbeType` 仍为 `ahirt::ProbeType`，`parliament::Severity` 仍为
// `veto::Severity`（不新增根重导出）。
// WHY 从子模块路径 re-export：immune_system.rs 私有 `use` 已将同名符号引入作用域,
// 若在 immune_system.rs 内 `pub use` 会触发 E0252,故 lib.rs 直接从子模块路径导入。
pub use immune_system::evolution_hack::EvolutionHackProbe;
pub use immune_system::membrane::MembraneController;
pub use immune_system::memory_paradox::MemoryParadoxProbe;
pub use immune_system::reasoning_trap::ReasoningTrapProbe;
pub use immune_system::types::{ImmuneSystemError, ParadoxProbe, ParadoxReport, ParadoxRiskReport};
// 直接定义在 immune_system.rs 的符号（非子模块重导出）,可直接导入
pub use immune_system::{compute_cascade_risk, ImmuneSystem, StabilityMirror};
// P4-W14.3 S5 接缝:Parliament 激活策略学习器持有器
pub use learner_holder::ParliamentLearnerHolder;
pub use reasoning::{transition, ReasoningEvent, ReasoningState};
pub use roles::RoleRegistry;
// 推理悖论红线风控:策略封顶守卫公开 API
pub use strategy_cap::{
    spawn_strategy_cap_subscriber, CapChange, StrategyCapConfig, StrategyCapGuard,
};
// 自适应策略选择器公开 API
pub use adaptive_strategy::{AdaptiveStrategyConfig, AdaptiveStrategySelector, SystemLoadProbe};
// ADR-064:质量趋势分析器公开 API
pub use quality_trend::{QualityReport, QualityTrendAnalyzer};
// 悖论风险实时监控仪表盘公开 API
// R3-T4 消歧：仪表盘报告改名为 `ParadoxDashboardReport`（旧名 `ParadoxRiskReport` 仅作
// paradox_dashboard 模块内的 deprecated 类型别名保留）；根导出 `parliament::ParadoxRiskReport`
// 仍是 immune_system::types 的免疫风险报告，未改。外部经
// `parliament::paradox_dashboard::ParadoxDashboardReport` 全路径访问。
pub use paradox_dashboard::{
    AlertSeverity, ParadoxRiskAlert, ParadoxRiskDashboard, ParadoxSignalKind, ParadoxSignals,
    RiskLevel,
};
pub use types::{
    Consensus, DebateResult, DeliberationCache, Opinion, Proposal, ProposalKey, Role, RoleId,
    RoleProfile,
};
// polish-v2.7 P3:变体池与审议公开 API 重导出(ADR-051)
pub use variant_pool::{VariantAdmissionTicket, VariantPool};
pub use variant_review::{ReviewDecision, VariantReview};
pub use veto::{
    IntentRule, MaliciousIntentRuleBook, MaliciousIntentType, RuleAction, Severity, Skeptic,
    VetoOverrideTicket, VetoReason,
};
pub use voting::{ConsensusQualityMetrics, VoteCounter, VoteResult};
// Phase 8 §13.1: 三因子裁决器公开 API 重导出
pub use adjudicator::{
    AdjudicationResult, ParliamentDecision, SmokeResults, StopCheckpoint, StopContext, StopRuling,
    ThreeFactorAdjudicator, VariantPerformance, Vote,
};
// Phase 8 §13.2: 冲突仲裁公开 API 重导出
pub use conflict_arbitration::{
    ArbitrationResult, CandidateRetriever, ConflictArbitrator, ModelDecision, ModelJudge,
    RuleBasedJudge, RuleBasedRetriever,
};

/// 预导入模块 — 提供最常用类型
pub mod prelude {
    pub use crate::ahirt::{
        AhirtRedTeam, AhirtStats, ProbePayload, ProbePayloadLibrary, ProbeResult, ProbeType,
        SecurityReport, TypeStats,
    };
    pub use crate::config::{AhirtConfig, ParliamentConfig};
    pub use crate::debate::{DpoPair, DpoPairGenerator, Parliament};
    pub use crate::error::ParliamentError;
    pub use crate::reasoning::{transition, ReasoningEvent, ReasoningState};
    pub use crate::roles::RoleRegistry;
    pub use crate::types::{
        Consensus, DebateResult, DeliberationCache, Opinion, Proposal, ProposalKey, Role, RoleId,
        RoleProfile,
    };
    pub use crate::veto::{
        IntentRule, MaliciousIntentRuleBook, MaliciousIntentType, RuleAction, Severity, Skeptic,
        VetoOverrideTicket, VetoReason,
    };
    pub use crate::voting::{VoteCounter, VoteResult};
    // ADR-064:质量趋势分析器
    pub use crate::quality_trend::{QualityReport, QualityTrendAnalyzer};
    // Phase 8 §13: 三因子裁决与冲突仲裁核心类型
    pub use crate::adjudicator::{
        AdjudicationResult, ParliamentDecision, StopRuling, ThreeFactorAdjudicator,
    };
    pub use crate::conflict_arbitration::{ArbitrationResult, ConflictArbitrator};
}
