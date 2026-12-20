//! RuntimeAuditor — 运行时自我评估审计器(polish-v2.7 P1-1)
//!
//! 对应架构层:L9 Quest(efficiency-monitor 子模块)
//! 对应 ADR:ADR-049 决策 1(runtime-auditor 落点 efficiency-monitor)
//! 对应设计源:`chimera_ultimate_polish_v2.7.md` §14.2(Qoder Better Harness)
//!
//! # v3.4.0 §15.1 溯源(Phase 10 D-3 审计确认)
//!
//! 规范 §15.1 字面要求独立 crate `runtime-auditor`(五维度证据纪律);
//! 本模块为其内嵌实现,且为五维**超集**——额外含第 0 维
//! contract_compliance(Milestone B-4 平台接地规格满足率)。
//! 五维映射:task_comprehension/controllable_execution/change_verification/
//! reliable_delivery/experience_accumulation;消费端为 L10
//! chimera-tui SelfAssessmentPanel(HarnessReportGenerated 事件驱动)。
//!
//! # 核心职责
//!
//! 1. **证据纪律**(Qoder 核心洞察"静态发现 ≠ 已执行验证"):
//!    静态登记的能力必须有运行时事件证据才计为"已验证",否则产出
//!    `UnusedCapability` Finding 提示配置与实际行为脱节
//! 2. **五维度评估**:任务理解 / 可控执行 / 变更验证 / 可靠交付 / 经验沉淀,
//!    全部基于 NexusEvent 计数器的可实测启发式(无主观打分)
//! 3. **事件发布**:审计发现 → `AuditFindingRaised`,五维报告 → `HarnessReportGenerated`
//!
//! # 设计约束
//!
//! - **只读观察者**:仅消费事件计数,零执行路径侵入(ADR-049"零回归风险"档)
//! - **同步 API + publish_blocking**:遵循 §4.4 红线 8(sync 方法用 publish_blocking,
//!   避免 `#[test]` 无 runtime 时 tokio::spawn panic)
//! - **DashMap 计数**:热路径(record_event)无锁分片,不跨 await 持锁(§4.4 红线 1)
//!
//! # 数据流
//!
//! ```text
//! NexusEvent 流 ──record_event──▶ 计数器(type_name → count)
//! 能力调用点  ──record_capability_use──▶ 能力证据(capability → use count)
//! 静态配置    ──register_capability──▶ 待验证清单
//!                    │
//!                    ▼
//!        audit_capability / generate_report
//!                    │
//!                    ▼
//!   AuditFindingRaised / HarnessReportGenerated(EventBus)
//! ```

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use dashmap::DashMap;
use decb_governor::DecbGovernor;
use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent, QuestStatus};
use tracing::warn;

// ============================================================
// 审计发现类型
// ============================================================

/// 审计发现严重度
///
/// WHY 独立枚举而非复用 `AlertSeverity`:审计发现是观察性分级
/// (info 也是有效发现——"能力已验证"),与告警的响应等级语义不同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingSeverity {
    /// 信息级:正向发现(如能力已验证)
    Info,
    /// 低:轻微偏差,无需立即处理
    Low,
    /// 中:配置与运行时行为脱节(如未使用的能力)
    Medium,
    /// 高:证据缺口可能掩盖故障
    High,
}

impl FindingSeverity {
    /// 事件标签(与 `AuditFindingRaised.finding_severity` 字段约定一致)
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// 审计发现类别
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindingCategory {
    /// 已配置但从未在运行时使用的能力(证据纪律违反)
    UnusedCapability,
    /// 已验证的能力(有运行时事件证据)
    VerifiedCapability,
    /// 证据缺口:审计对象未登记,无法评估
    EvidenceGap,
}

impl FindingCategory {
    /// 事件标签(与 `AuditFindingRaised.category` 字段约定一致)
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UnusedCapability => "unused_capability",
            Self::VerifiedCapability => "verified_capability",
            Self::EvidenceGap => "evidence_gap",
        }
    }
}

/// 证据种类 — Qoder 证据纪律的核心区分
///
/// 只有 `RuntimeEvents` 才计为"已验证"正证据;`StaticOnly` 表示
/// 仅有静态配置声明,运行时从未观察到实际使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceKind {
    /// 仅静态配置,无运行时证据
    StaticOnly,
    /// 有运行时事件证据(携带观察到的使用次数)
    RuntimeEvents(u64),
}

impl EvidenceKind {
    /// 事件标签(与 `AuditFindingRaised.evidence_kind` 字段约定一致)
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::StaticOnly => "static_only",
            Self::RuntimeEvents(_) => "runtime_events",
        }
    }
}

/// 单条审计发现
#[derive(Debug, Clone)]
pub struct Finding {
    /// 严重度
    pub severity: FindingSeverity,
    /// 类别
    pub category: FindingCategory,
    /// 人类可读描述
    pub message: String,
    /// 证据种类
    pub evidence: EvidenceKind,
    /// 修复建议(无需动作时为描述性文本)
    pub fix_hint: String,
}

/// RuntimeAuditor 只读快照。
///
/// 计数为各 DashMap 分片的弱一致视图,不发布事件、不改变审计状态。
/// `event_counts` 保留按 `type_name` 的原始计数(含三态 `QuestCompleted` 与
/// `ExecutionCompleted`),不等同于五维度评分的分子口径——可靠交付/经验沉淀
/// 仅认成功终态 `QuestCompleted{Completed}`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditorSnapshot {
    /// 事件类型到累计次数的有序映射。
    pub event_counts: BTreeMap<&'static str, u64>,
    /// 能力到累计使用次数的有序映射。
    pub capability_uses: BTreeMap<String, u64>,
    /// 已登记能力数量。
    pub registered_capabilities: usize,
}

/// 五维度 Harness 报告(Qoder Better Harness 评估体系)
///
/// 所有维度取值 [0.0, 1.0]。分母为零(无观测数据)时该维度取中性值 0.5:
/// 无证据既不给满分也不给零分,呼应证据纪律。
#[derive(Debug, Clone)]
pub struct HarnessReport {
    /// 契约遵守(第 0 维, Milestone B-4):平台接地规格的满足率。
    /// 未注入规格时为中性 0.5;注入后 = 覆盖要求数 / 总要求数。
    pub contract_compliance: f32,
    /// 任务理解:意图 → 任务的转化率(QuestCreated / UserIntentEncoded)
    pub task_comprehension: f32,
    /// 可控执行:1 − 失控事件率(超时/孤儿调用/沙箱违规 vs `ExecutionCompleted` 终态数)
    ///
    /// 注:`ExecutionCompleted` 含 Failed 终态(成功/失败均发),此处度量的是
    /// 终态总量而非成功交付;成功交付口径见 `reliable_delivery`。
    pub controllable_execution: f32,
    /// 变更验证:验证通过率(PredictionVerified / OperationProduced)
    pub change_verification: f32,
    /// 可靠交付:成功完成率(`QuestCompleted{status=Completed}` / QuestCreated)
    pub reliable_delivery: f32,
    /// 经验沉淀:知识/检查点沉淀率((WikiUpdated + CheckpointSaved) / 成功完成 Quest 数)
    ///
    /// 分母仅计 `QuestCompleted{status=Completed}`;Failed/Cancelled 终态不稀释沉淀率。
    pub experience_accumulation: f32,
    /// 预算纪律(第 6 维,M13):DECB 剩余预算率(1 − 预算利用率)。
    /// 未注入 DECB 治理器时为中性 0.5;注入后每次报告经
    /// `DecbGovernor::get_stats()` 真实采样(M13 重路由生产消费路径)。
    pub budget_discipline: f32,
    /// 本次报告的审计发现集合
    pub findings: Vec<Finding>,
}

// ============================================================
// RuntimeAuditor
// ============================================================

/// 分母为零时的中性评分 — 无观测数据既不给满分也不给零分
const NEUTRAL_SCORE: f32 = 0.5;

/// 贝叶斯平均配置
///
/// 用于五维度评分计算,解决小样本场景下简单比率评分波动过大问题。
/// 公式:`bayesian = (C·m + numerator) / (C + denominator)`,其中:
/// - `C` = `prior_confidence`:先验置信度(虚拟观测次数)
/// - `m` = `prior_mean`:先验均值(默认 0.5,与 NEUTRAL_SCORE 一致)
///
/// # 效果
/// - 分母 = 0 时返回中性值 0.5(与 `ratio_or_neutral` 一致)
/// - 分母 << C 时评分被拉向先验均值,避免小样本极端值
/// - 分母 >> C 时评分收敛于实际比率(numerator/denominator)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BayesianConfig {
    /// 先验置信度(虚拟观测次数),默认 10.0
    pub prior_confidence: f32,
    /// 先验均值(默认 0.5,中性)
    pub prior_mean: f32,
}

impl Default for BayesianConfig {
    fn default() -> Self {
        Self {
            prior_confidence: 10.0,
            prior_mean: 0.5,
        }
    }
}

/// 贝叶斯平均评分
///
/// 将 `ratio_or_neutral` 的简单比率替换为贝叶斯平均,解决小样本评分波动。
/// 分母为零时返回中性值 0.5,结果 clamp 到 [0.0, 1.0]。
fn bayesian_average(numerator: f32, denominator: f32, config: &BayesianConfig) -> f32 {
    if denominator == 0.0 {
        return NEUTRAL_SCORE;
    }
    let score = (config.prior_confidence * config.prior_mean + numerator)
        / (config.prior_confidence + denominator);
    score.clamp(0.0, 1.0)
}

/// 平台接地状态 — 注入的规格与观测集合（第 0 维审计输入）
struct GroundingState {
    /// 平台接地规格
    spec: nexus_contracts::platform_grounding::PlatformGroundingSpec,
    /// 观测到的已满足约束描述
    observed: Vec<String>,
}

/// 运行时自我评估审计器
///
/// # 线程安全
/// 全部字段为 DashMap(无锁分片)或 clone 廉价的 EventBus,
/// `RuntimeAuditor` 满足 `Send + Sync`,可 `Arc` 共享跨任务使用。
pub struct RuntimeAuditor {
    /// 事件类型计数(type_name → 观察次数)— record_event 热路径
    event_counts: DashMap<&'static str, u64>,
    /// 成功终态 Quest 计数(`QuestCompleted{status=Completed}`)
    ///
    /// WHY 独立于 `event_counts`:原始计数保留三态 QuestCompleted 与
    /// ExecutionCompleted(含失败终态);可靠交付/经验沉淀的分子只认成功终态,
    /// 避免 Failed/Cancelled 虚高或把 ExecutionCompleted 误当成功交付。
    completed_quests_ok: AtomicU64,
    /// 能力运行时使用证据(capability → 使用次数)
    capability_uses: DashMap<String, u64>,
    /// 静态登记的待验证能力清单
    registered_capabilities: DashMap<String, ()>,
    /// 贝叶斯平均配置(用于五维度评分,可定制先验)
    bayesian_config: BayesianConfig,
    /// 可选事件总线(绑定后 Finding/Report 自动发布)
    event_bus: Option<EventBus>,
    /// 平台接地状态（第 0 维审计输入，Milestone B-4）
    grounding: std::sync::Mutex<Option<GroundingState>>,
    /// 可选 DECB 治理器句柄(第 6 维预算纪律输入,M13 重路由)
    ///
    /// WHY Arc:DecbGovernor 非 Clone(Mutex 字段),生产装配由组合根持有
    /// 共享实例(chimera-cli experience_loop 构造),审计器经 Arc 消费其
    /// `get_stats()` 快照。未注入(None)时 budget_discipline 取中性 0.5,
    /// 与既有五维证据纪律口径一致(零行为变化)。
    decb: Option<std::sync::Arc<DecbGovernor>>,
}

impl RuntimeAuditor {
    /// 创建独立审计器(不绑定 EventBus,发现仅返回不发布)
    pub fn new() -> Self {
        Self {
            event_counts: DashMap::new(),
            completed_quests_ok: AtomicU64::new(0),
            capability_uses: DashMap::new(),
            registered_capabilities: DashMap::new(),
            bayesian_config: BayesianConfig::default(),
            event_bus: None,
            grounding: std::sync::Mutex::new(None),
            decb: None,
        }
    }

    /// 创建独立审计器并指定贝叶斯平均配置
    pub fn with_bayesian_config(config: BayesianConfig) -> Self {
        Self {
            bayesian_config: config,
            ..Self::new()
        }
    }

    /// 创建绑定 EventBus 的审计器(Finding/Report 自动发布)
    pub fn with_event_bus(bus: EventBus) -> Self {
        Self {
            event_bus: Some(bus),
            ..Self::new()
        }
    }

    /// 注入平台接地规格（第 0 维审计输入，Milestone B-4）
    ///
    /// `observed` 为运行时观测到的"已满足约束"描述集合（与 enforce 同款语义）。
    pub fn with_grounding(
        self,
        spec: nexus_contracts::platform_grounding::PlatformGroundingSpec,
        observed: Vec<String>,
    ) -> Self {
        *self.grounding.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(GroundingState { spec, observed });
        self
    }

    /// 注入 DECB 治理器句柄（第 6 维预算纪律审计输入，M13 重路由）
    ///
    /// 生产装配点：chimera-cli `experience_loop` 组合根构造共享 `DecbGovernor`
    /// 并经此方法注入（ADR-179 读侧真实：审计报告周期生成时 `generate_report`
    /// 真消费 `get_stats()` 预算快照）。**但写侧为 0 调用**（C-78/M58）：
    /// 无任何生产点调 `record_consumption`，利用率恒 0 ⇒ 零消耗时本维度
    /// 按证据纪律取中性 0.5，而非把「无观测」当「满分」。
    pub fn with_decb_governor(self, governor: std::sync::Arc<DecbGovernor>) -> Self {
        Self {
            decb: Some(governor),
            ..self
        }
    }

    /// DECB 治理器句柄访问器（M13；None = 未注入，第 6 维恒为中性值）
    pub fn decb_governor(&self) -> Option<&std::sync::Arc<DecbGovernor>> {
        self.decb.as_ref()
    }

    /// 同步记录一个事件 — 按 type_name 累积原始计数,并单独累计成功终态 Quest
    ///
    /// `event_counts` 保持原始语义(所有终态与 ExecutionCompleted 均计数);
    /// `completed_quests_ok` 仅对 `QuestCompleted{status=Completed}` 递增,供
    /// `generate_report` 的可靠交付/经验沉淀维度使用。
    ///
    /// # 性能
    /// DashMap 分片计数 + 单原子自增 ~20ns 级,适合在事件订阅循环中逐条调用。
    pub fn record_event(&self, event: &NexusEvent) {
        if let NexusEvent::QuestCompleted {
            status: QuestStatus::Completed,
            ..
        } = event
        {
            self.completed_quests_ok.fetch_add(1, Ordering::Relaxed);
        }
        *self.event_counts.entry(event.type_name()).or_insert(0) += 1;
    }

    /// 登记静态配置的能力(待运行时验证)
    ///
    /// 通常在启动阶段从配置文件遍历登记,之后由 `audit_capability`
    /// 检查是否有运行时使用证据。
    pub fn register_capability(&self, name: impl Into<String>) {
        self.registered_capabilities.insert(name.into(), ());
    }

    /// 记录一次能力的运行时使用(证据埋点)
    ///
    /// 调用方在能力实际执行点埋点。WHY 显式埋点而非从事件字段推断:
    /// NexusEvent 各变体的能力字段命名不统一,推断易产生误报,
    /// 显式埋点保证证据的确定性(证据纪律要求零猜测)。
    pub fn record_capability_use(&self, name: impl Into<String>) {
        *self.capability_uses.entry(name.into()).or_insert(0) += 1;
    }

    /// 返回只读计数快照,不发布 Finding/Report 事件。
    pub fn snapshot(&self) -> AuditorSnapshot {
        AuditorSnapshot {
            event_counts: self
                .event_counts
                .iter()
                .map(|entry| (*entry.key(), *entry.value()))
                .collect(),
            capability_uses: self
                .capability_uses
                .iter()
                .map(|entry| (entry.key().clone(), *entry.value()))
                .collect(),
            registered_capabilities: self.registered_capabilities.len(),
        }
    }

    /// 审计单个能力:静态配置是否真正生效
    ///
    /// # 判定规则(证据纪律)
    /// - 未登记 → `EvidenceGap`(High):审计对象不在配置清单,无法评估
    /// - 已登记且使用数 = 0 → `UnusedCapability`(Medium):配置了但从未使用
    /// - 已登记且使用数 > 0 → `VerifiedCapability`(Info):运行时证据确认生效
    pub fn audit_capability(&self, capability: &str) -> Finding {
        let finding = if !self.registered_capabilities.contains_key(capability) {
            Finding {
                severity: FindingSeverity::High,
                category: FindingCategory::EvidenceGap,
                message: format!("能力 '{capability}' 未登记,无法评估其配置有效性"),
                evidence: EvidenceKind::StaticOnly,
                fix_hint: format!("先调用 register_capability(\"{capability}\") 登记"),
            }
        } else {
            let uses = self
                .capability_uses
                .get(capability)
                .map(|c| *c.value())
                .unwrap_or(0);
            if uses == 0 {
                Finding {
                    severity: FindingSeverity::Medium,
                    category: FindingCategory::UnusedCapability,
                    message: format!("能力 '{capability}' 已配置但运行时从未使用"),
                    evidence: EvidenceKind::StaticOnly,
                    fix_hint: format!("移除 '{capability}' 配置,或排查其调用链路为何未触达"),
                }
            } else {
                Finding {
                    severity: FindingSeverity::Info,
                    category: FindingCategory::VerifiedCapability,
                    message: format!("能力 '{capability}' 已验证:运行时使用 {uses} 次"),
                    evidence: EvidenceKind::RuntimeEvents(uses),
                    fix_hint: "无需动作".to_string(),
                }
            }
        };
        self.publish_finding(&finding);
        finding
    }

    /// 审计全部已登记能力
    pub fn audit_all_capabilities(&self) -> Vec<Finding> {
        // 先取快照再逐个审计,避免遍历时持有 DashMap 分片引用跨发布调用
        let names: Vec<String> = self
            .registered_capabilities
            .iter()
            .map(|e| e.key().clone())
            .collect();
        names.iter().map(|n| self.audit_capability(n)).collect()
    }

    /// 生成五维度 Harness 报告并发布 `HarnessReportGenerated`
    ///
    /// 五维度全部为事件计数启发式(可实测、可复现),findings 为全量能力审计结果。
    pub fn generate_report(&self) -> HarnessReport {
        // 口径：这是**本进程内观察计数**——只统计经本进程 EventBus 投递并被订阅回调
        // 观察到的事件，不聚合其他进程的同名事件，也不代表跨进程总量。
        // 跨进程缺口的可复现证据与三条待裁决路径（severity 升级 / 通用落盘 sink /
        // metrics 端点）见 ADR-359 DEC-L5-28 与 `auditor_cross_process_gap.rs`。
        let count = |name: &str| -> f32 {
            self.event_counts
                .get(name)
                .map(|c| *c.value() as f32)
                .unwrap_or(0.0)
        };
        let cfg = &self.bayesian_config;

        // 任务理解:意图 → 任务的转化率(贝叶斯平均)
        let intents = count("UserIntentEncoded");
        let quests = count("QuestCreated");
        let task_comprehension = bayesian_average(quests, intents, cfg);

        // 可控执行:1 − 失控事件率(超时 + 孤儿调用 + 沙箱违规)
        let completed = count("ExecutionCompleted");
        let uncontrolled =
            count("OperationTimedOut") + count("OrphanCallDetected") + count("SandboxViolation");
        let controllable_execution = if completed == 0.0 {
            NEUTRAL_SCORE
        } else {
            (1.0 - uncontrolled / completed).clamp(0.0, 1.0)
        };

        // 变更验证:验证通过率(贝叶斯平均)
        let change_verification =
            bayesian_average(count("PredictionVerified"), count("OperationProduced"), cfg);

        // 可靠交付:成功完成率(贝叶斯平均)。分子只认 QuestCompleted{Completed},
        // Failed/Cancelled 仍进 event_counts 原始计数但不计交付成功。
        let delivered_ok = self.completed_quests_ok.load(Ordering::Relaxed) as f32;
        let reliable_delivery = bayesian_average(delivered_ok, quests, cfg);

        // 经验沉淀:知识/检查点沉淀率(贝叶斯平均);分母同样只认成功完成 Quest。
        let experience_accumulation = bayesian_average(
            count("WikiUpdated") + count("CheckpointSaved"),
            delivered_ok,
            cfg,
        );

        let findings = self.audit_all_capabilities();

        // 第 0 维:契约遵守（平台接地满足率）
        let contract_compliance = {
            let grounding = self.grounding.lock().unwrap_or_else(|e| e.into_inner());
            match grounding.as_ref() {
                None => NEUTRAL_SCORE,
                Some(g) => {
                    use nexus_contracts::platform_grounding::GroundingCheckOutcome;
                    match g.spec.check(&g.observed) {
                        GroundingCheckOutcome::Grounded => 1.0,
                        GroundingCheckOutcome::Violated { missing } => {
                            let total = g.spec.requirements.len().max(1) as f32;
                            let covered = (total - missing.len() as f32).clamp(0.0, total);
                            (covered / total).clamp(0.0, 1.0)
                        }
                    }
                }
            }
        };

        let report = HarnessReport {
            contract_compliance,
            task_comprehension,
            controllable_execution,
            change_verification,
            reliable_delivery,
            experience_accumulation,
            // 第 6 维:预算纪律(DECB 剩余预算率,M13)。注入 DECB 时经
            // get_stats() 真实采样;未注入取中性值(零行为变化)
            budget_discipline: self.budget_discipline(),
            findings,
        };
        self.publish_report(&report);
        report
    }

    /// 第 6 维预算纪律评分 — DECB 剩余预算率(1 − 利用率)
    ///
    /// WHY 1 − utilization_rate:预算纪律的观测定义是"预算头寸健康度"——
    /// 利用率越低剩余头寸越充裕,纪律分越高;耗尽趋近 0.0。取 DECB
    /// `get_stats()` 只读快照(三次轻量锁读取,微秒级),不跨 await 持锁
    /// (§4.4 红线 1 合规)。未注入 DECB 时返回中性 0.5(证据纪律:
    /// 无观测既不给满分也不给零分,与五维同口径)。
    ///
    /// WHY 零消耗也取中性值(C-78/M58):利用率 0 有**两种**成因——「真的没花
    /// 预算」与「根本没人记账」。DECB 写侧现行入口为
    /// `decb_governor::DecbGovernor::record_consumption(&BudgetConsumption)`
    /// （`BudgetConsumption::from_session_micro` 负责微元换算；`spawn_cost_subscriber`
    /// 是消费 `StreamSessionCompleted` 的订阅适配器——当前分支无生产调用点，仅测试/基准
    /// 驱动；旧 `DecbCostCallback` 已按 ADR-399 D1 删除）。
    /// 无成本事件时 `total_consumption` 仍为 0；此时返回 1.0 等于把「无观测」记成「满分」,
    /// 与五维的证据纪律相反。
    /// 无观测一律给 NEUTRAL_SCORE;写侧接通后仅在确实无成本事件时命中本分支。
    ///
    /// ADR-276 D5：`total_consumption` 仅在无 `StreamSessionCompleted` 成本事件时为 0。
    /// NEUTRAL 在此的含义是「没有证据」，不得被读成「预算纪律合格」。
    fn budget_discipline(&self) -> f32 {
        match self.decb.as_ref() {
            None => NEUTRAL_SCORE,
            Some(governor) => {
                let stats = governor.get_stats();
                if stats.total_consumption <= 0.0 {
                    return NEUTRAL_SCORE;
                }
                (1.0 - stats.utilization_rate).clamp(0.0, 1.0)
            }
        }
    }

    /// 发布单条 Finding(未绑定 EventBus 时静默跳过)
    ///
    /// WHY publish_blocking:本方法为 sync,遵循 §4.4 红线 8
    /// (sync 方法用 publish_blocking,async 方法才用 publish().await)。
    fn publish_finding(&self, finding: &Finding) {
        if let Some(bus) = &self.event_bus {
            let event = NexusEvent::AuditFindingRaised {
                metadata: EventMetadata::new("efficiency-monitor"),
                finding_severity: finding.severity.as_str().to_string(),
                category: finding.category.as_str().to_string(),
                message: finding.message.clone(),
                evidence_kind: finding.evidence.as_str().to_string(),
                fix_hint: finding.fix_hint.clone(),
            };
            // 发布失败仅告警不上抛:审计是观察者,不应因总线故障中断审计流程
            if let Err(e) = bus.publish_blocking(event) {
                warn!(error = %e, "AuditFindingRaised 发布失败");
            }
        }
    }

    /// 发布五维报告(未绑定 EventBus 时静默跳过)
    ///
    /// 双事件发布:HarnessReportGenerated(完整五维,供 TUI 面板) +
    /// AssessmentUpdated(§16.4 L10→L9 摘要,供任务策略调整,Phase 10 Wave 4)。
    fn publish_report(&self, report: &HarnessReport) {
        if let Some(bus) = &self.event_bus {
            let event = NexusEvent::HarnessReportGenerated {
                metadata: EventMetadata::new("efficiency-monitor"),
                task_comprehension: report.task_comprehension,
                controllable_execution: report.controllable_execution,
                change_verification: report.change_verification,
                reliable_delivery: report.reliable_delivery,
                experience_accumulation: report.experience_accumulation,
                findings_count: report.findings.len() as u32,
            };
            if let Err(e) = bus.publish_blocking(event) {
                warn!(error = %e, "HarnessReportGenerated 发布失败");
            }
            // §16.4 AssessmentUpdated(L10→L9):五维加权总分摘要。
            // 权重对齐规范 §15.1:理解 0.20/执行 0.20/验证 0.25/交付 0.20/沉淀 0.15。
            let overall = report.task_comprehension * 0.20
                + report.controllable_execution * 0.20
                + report.change_verification * 0.25
                + report.reliable_delivery * 0.20
                + report.experience_accumulation * 0.15;
            let summary = NexusEvent::AssessmentUpdated {
                metadata: EventMetadata::new("efficiency-monitor"),
                overall_score: overall,
                dimensions: vec![
                    ("task_comprehension".to_string(), report.task_comprehension),
                    (
                        "controllable_execution".to_string(),
                        report.controllable_execution,
                    ),
                    (
                        "change_verification".to_string(),
                        report.change_verification,
                    ),
                    ("reliable_delivery".to_string(), report.reliable_delivery),
                    (
                        "experience_accumulation".to_string(),
                        report.experience_accumulation,
                    ),
                ],
            };
            if let Err(e) = bus.publish_blocking(summary) {
                warn!(error = %e, "AssessmentUpdated 发布失败");
            }
        }
    }
}

impl Default for RuntimeAuditor {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================
// 测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;
    use nexus_events::{EventMetadata, QuestStatus};

    fn quest_created(id: &str) -> NexusEvent {
        NexusEvent::QuestCreated {
            metadata: EventMetadata::new("test"),
            quest_id: id.into(),
            title: "test quest".into(),
            task_count: 1,
        }
    }

    fn quest_completed(id: &str) -> NexusEvent {
        quest_completed_with(id, QuestStatus::Completed)
    }

    fn quest_completed_with(id: &str, status: QuestStatus) -> NexusEvent {
        NexusEvent::QuestCompleted {
            metadata: EventMetadata::new("test"),
            quest_id: id.into(),
            status,
        }
    }

    fn execution_completed(id: &str) -> NexusEvent {
        NexusEvent::ExecutionCompleted {
            metadata: EventMetadata::new("test"),
            quest_id: id.into(),
            result_hash: "hash".into(),
        }
    }

    // --- 证据纪律:audit_capability 三分支 ---

    #[test]
    fn test_audit_unregistered_capability_is_evidence_gap() {
        let auditor = RuntimeAuditor::new();
        let finding = auditor.audit_capability("ghost-cap");
        assert_eq!(finding.category, FindingCategory::EvidenceGap);
        assert_eq!(finding.severity, FindingSeverity::High);
        assert_eq!(finding.evidence, EvidenceKind::StaticOnly);
    }

    #[test]
    fn test_audit_registered_but_unused_capability() {
        let auditor = RuntimeAuditor::new();
        auditor.register_capability("configured-cap");
        let finding = auditor.audit_capability("configured-cap");
        assert_eq!(finding.category, FindingCategory::UnusedCapability);
        assert_eq!(finding.severity, FindingSeverity::Medium);
        // 证据纪律核心断言:静态配置 ≠ 已验证
        assert_eq!(finding.evidence, EvidenceKind::StaticOnly);
        assert!(finding.message.contains("configured-cap"));
    }

    #[test]
    fn test_audit_verified_capability_has_runtime_evidence() {
        let auditor = RuntimeAuditor::new();
        auditor.register_capability("used-cap");
        auditor.record_capability_use("used-cap");
        auditor.record_capability_use("used-cap");
        let finding = auditor.audit_capability("used-cap");
        assert_eq!(finding.category, FindingCategory::VerifiedCapability);
        assert_eq!(finding.severity, FindingSeverity::Info);
        assert_eq!(finding.evidence, EvidenceKind::RuntimeEvents(2));
    }

    #[test]
    fn test_audit_all_capabilities_covers_registered_set() {
        let auditor = RuntimeAuditor::new();
        auditor.register_capability("cap-a");
        auditor.register_capability("cap-b");
        auditor.record_capability_use("cap-a");
        let findings = auditor.audit_all_capabilities();
        assert_eq!(findings.len(), 2);
        let verified = findings
            .iter()
            .filter(|f| f.category == FindingCategory::VerifiedCapability)
            .count();
        let unused = findings
            .iter()
            .filter(|f| f.category == FindingCategory::UnusedCapability)
            .count();
        assert_eq!((verified, unused), (1, 1));
    }

    // --- 五维度评分 ---

    #[test]
    fn test_report_neutral_when_no_events() {
        let auditor = RuntimeAuditor::new();
        let report = auditor.generate_report();
        // 无观测数据 → 全维度中性 0.5(不给满分不给零分)
        assert_eq!(report.task_comprehension, NEUTRAL_SCORE);
        assert_eq!(report.controllable_execution, NEUTRAL_SCORE);
        assert_eq!(report.change_verification, NEUTRAL_SCORE);
        assert_eq!(report.reliable_delivery, NEUTRAL_SCORE);
        assert_eq!(report.experience_accumulation, NEUTRAL_SCORE);
        assert!(report.findings.is_empty());
    }

    #[test]
    fn test_report_reliable_delivery_bayesian() {
        let auditor = RuntimeAuditor::new();
        // 4 个 Quest 创建,1 个完成 → 贝叶斯平均 = (10*0.5 + 1) / (10 + 4) = 6/14
        for i in 0..4 {
            auditor.record_event(&quest_created(&format!("q{i}")));
        }
        auditor.record_event(&quest_completed("q0"));
        let report = auditor.generate_report();
        let expected = (10.0 * 0.5 + 1.0) / (10.0 + 4.0);
        assert!((report.reliable_delivery - expected).abs() < f32::EPSILON);
    }

    #[test]
    fn test_report_failed_and_cancelled_quests_not_counted_as_delivered() {
        let auditor = RuntimeAuditor::new();
        for i in 0..3 {
            auditor.record_event(&quest_created(&format!("q{i}")));
        }
        auditor.record_event(&quest_completed_with("q0", QuestStatus::Completed));
        auditor.record_event(&quest_completed_with("q1", QuestStatus::Failed));
        auditor.record_event(&quest_completed_with("q2", QuestStatus::Cancelled));
        let report = auditor.generate_report();
        // 仅 1 个成功终态计入交付分子: (10*0.5 + 1) / (10 + 3) = 6/13
        let expected = (10.0 * 0.5 + 1.0) / (10.0 + 3.0);
        assert!((report.reliable_delivery - expected).abs() < 1e-6);
        // 原始 type_name 计数保留三态总数,供快照/诊断消费
        assert_eq!(
            auditor.snapshot().event_counts.get("QuestCompleted"),
            Some(&3)
        );
    }

    #[test]
    fn test_report_failed_quest_alone_does_not_raise_experience_denominator() {
        let auditor = RuntimeAuditor::new();
        auditor.record_event(&quest_created("q0"));
        auditor.record_event(&quest_completed_with("q0", QuestStatus::Failed));
        auditor.record_event(&NexusEvent::CheckpointSaved {
            metadata: EventMetadata::new("test"),
            quest_id: "q0".into(),
            checkpoint_id: "c0".into(),
            memory_snapshot_hash: "h".into(),
        });
        let report = auditor.generate_report();
        // 成功终态分母为 0 → 中性先验 0.5(不得因 Failed 终态被抬高到 6/11)
        assert_eq!(report.experience_accumulation, NEUTRAL_SCORE);
    }

    #[test]
    fn test_report_execution_completed_is_not_delivery_success() {
        let auditor = RuntimeAuditor::new();
        auditor.record_event(&quest_created("q0"));
        auditor.record_event(&quest_created("q1"));
        for _ in 0..5 {
            auditor.record_event(&execution_completed("q0"));
        }
        let report = auditor.generate_report();
        // ExecutionCompleted 仍驱动可控执行(分母=5,无失控→1.0)
        assert_eq!(report.controllable_execution, 1.0);
        // 但不得冒充成功交付: 0 成功 / 2 创建 → (10*0.5 + 0)/(10 + 2) = 5/12
        let expected_reliable = (10.0 * 0.5) / (10.0 + 2.0);
        assert!((report.reliable_delivery - expected_reliable).abs() < 1e-6);
    }

    #[test]
    fn test_report_success_only_formulas_for_reliable_and_experience() {
        let auditor = RuntimeAuditor::new();
        auditor.record_event(&quest_created("q0"));
        auditor.record_event(&quest_created("q1"));
        auditor.record_event(&quest_completed_with("q0", QuestStatus::Completed));
        auditor.record_event(&quest_completed_with("q1", QuestStatus::Failed));
        auditor.record_event(&NexusEvent::CheckpointSaved {
            metadata: EventMetadata::new("test"),
            quest_id: "q0".into(),
            checkpoint_id: "c0".into(),
            memory_snapshot_hash: "h".into(),
        });
        let report = auditor.generate_report();
        // 可靠交付: 1 成功 / 2 创建 → (5 + 1) / (10 + 2) = 0.5
        let expected_reliable = (10.0 * 0.5 + 1.0) / (10.0 + 2.0);
        assert!((report.reliable_delivery - expected_reliable).abs() < 1e-6);
        // 经验沉淀: 1 检查点 / 1 成功（Failed 不稀释）→ (5 + 1) / (10 + 1) = 6/11
        let expected_experience = (10.0 * 0.5 + 1.0) / (10.0 + 1.0);
        assert!((report.experience_accumulation - expected_experience).abs() < 1e-6);
    }

    #[test]
    fn test_report_dimension_bayesian_clamped_at_one() {
        let auditor = RuntimeAuditor::new();
        auditor.record_event(&quest_created("q0"));
        // 1 个 Quest 完成 + 10 次 CheckpointSaved → 贝叶斯平均 clamp 到 1.0
        auditor.record_event(&quest_completed("q0"));
        for i in 0..10 {
            auditor.record_event(&NexusEvent::CheckpointSaved {
                metadata: EventMetadata::new("test"),
                quest_id: "q0".into(),
                checkpoint_id: format!("c{i}"),
                memory_snapshot_hash: "h".into(),
            });
        }
        let report = auditor.generate_report();
        assert_eq!(report.experience_accumulation, 1.0);
    }

    // --- 贝叶斯平均 ---

    #[test]
    fn test_bayesian_average_zero_denominator_returns_neutral() {
        // 分母为零 → 返回中性值 0.5
        let cfg = BayesianConfig::default();
        let score = bayesian_average(0.0, 0.0, &cfg);
        assert_eq!(score, NEUTRAL_SCORE);
    }

    #[test]
    fn test_bayesian_average_pulls_toward_prior_with_small_sample() {
        // 小样本(1/1)被拉向先验均值:bayesian(1,1) = (5+1)/(10+1) = 6/11 ≈ 0.545
        let cfg = BayesianConfig::default();
        let score = bayesian_average(1.0, 1.0, &cfg);
        let expected = (10.0 * 0.5 + 1.0) / (10.0 + 1.0);
        assert!((score - expected).abs() < f32::EPSILON);
        // 验证:0/1 的简单比率为 0,但贝叶斯平均应 > 0(被先验拉高)
        let zero_score = bayesian_average(0.0, 1.0, &cfg);
        assert!(zero_score > 0.0);
        assert!(zero_score < NEUTRAL_SCORE);
    }

    #[test]
    fn test_bayesian_average_converges_to_ratio_with_large_sample() {
        // 大样本下评分收敛于实际比率(80/100=0.8)
        let cfg = BayesianConfig::default();
        let score = bayesian_average(80.0, 100.0, &cfg);
        let expected = (10.0 * 0.5 + 80.0) / (10.0 + 100.0);
        assert!((score - expected).abs() < f32::EPSILON);
        // 接近实际比率 0.8
        assert!((score - 0.8).abs() < 0.05);
    }

    #[test]
    fn test_bayesian_average_clamped_to_one() {
        // 分子 >> 分母时 clamp 到 1.0
        let cfg = BayesianConfig::default();
        let score = bayesian_average(100.0, 1.0, &cfg);
        assert_eq!(score, 1.0);
    }

    #[test]
    fn test_bayesian_config_custom_prior() {
        // 高置信度先验(C=1000,m=0.5)使小样本评分几乎等于先验均值
        let cfg = BayesianConfig {
            prior_confidence: 1000.0,
            prior_mean: 0.5,
        };
        let score = bayesian_average(1.0, 1.0, &cfg);
        let expected = (1000.0 * 0.5 + 1.0) / (1000.0 + 1.0);
        assert!((score - expected).abs() < f32::EPSILON);
        // 高置信度下评分接近 0.5
        assert!((score - 0.5).abs() < 0.01);
    }

    #[test]
    fn test_runtime_auditor_with_custom_bayesian_config() {
        // 使用极低置信度先验(C=0.1,m=0.5),评分几乎退化为简单比率
        let cfg = BayesianConfig {
            prior_confidence: 0.1,
            prior_mean: 0.5,
        };
        let auditor = RuntimeAuditor::with_bayesian_config(cfg);
        for i in 0..4 {
            auditor.record_event(&quest_created(&format!("q{i}")));
        }
        auditor.record_event(&quest_completed("q0"));
        let report = auditor.generate_report();
        // 低置信度下评分接近 0.25
        let expected = (0.1 * 0.5 + 1.0) / (0.1 + 4.0);
        assert!((report.reliable_delivery - expected).abs() < 1e-5);
    }

    // --- 事件发布 ---

    #[test]
    fn test_finding_published_to_event_bus() {
        let bus = EventBus::new();
        // §4.4 红线 3:先 subscribe 再触发发布,否则事件静默丢失
        let mut rx = bus.subscribe();
        let auditor = RuntimeAuditor::with_event_bus(bus);
        auditor.register_capability("cap-x");
        auditor.audit_capability("cap-x");

        let event = rx
            .try_recv()
            .expect("try_recv 不应报错")
            .expect("应收到 AuditFindingRaised");
        match event {
            NexusEvent::AuditFindingRaised {
                finding_severity,
                category,
                evidence_kind,
                ..
            } => {
                assert_eq!(finding_severity, "medium");
                assert_eq!(category, "unused_capability");
                assert_eq!(evidence_kind, "static_only");
            }
            other => panic!("期望 AuditFindingRaised,收到 {}", other.type_name()),
        }
    }

    #[test]
    fn test_report_published_to_event_bus() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let auditor = RuntimeAuditor::with_event_bus(bus);
        let _ = auditor.generate_report();

        let event = rx
            .try_recv()
            .expect("try_recv 不应报错")
            .expect("应收到 HarnessReportGenerated");
        match event {
            NexusEvent::HarnessReportGenerated {
                task_comprehension,
                findings_count,
                ..
            } => {
                assert_eq!(task_comprehension, NEUTRAL_SCORE);
                assert_eq!(findings_count, 0);
            }
            other => panic!("期望 HarnessReportGenerated,收到 {}", other.type_name()),
        }
    }

    // --- 标签约定(与 event-bus 字段文档一致) ---

    #[test]
    fn test_label_conventions() {
        assert_eq!(FindingSeverity::Info.as_str(), "info");
        assert_eq!(FindingSeverity::High.as_str(), "high");
        assert_eq!(
            FindingCategory::UnusedCapability.as_str(),
            "unused_capability"
        );
        assert_eq!(FindingCategory::EvidenceGap.as_str(), "evidence_gap");
        assert_eq!(EvidenceKind::StaticOnly.as_str(), "static_only");
        assert_eq!(EvidenceKind::RuntimeEvents(1).as_str(), "runtime_events");
    }

    // --- 第 6 维预算纪律(M13,decb-governor 重路由生产消费) ---

    #[test]
    fn test_budget_discipline_neutral_without_decb() {
        // 未注入 DECB 时,第 6 维应取中性 0.5(证据纪律:无观测不给满分也不给零分)
        let auditor = RuntimeAuditor::new();
        let report = auditor.generate_report();
        assert_eq!(report.budget_discipline, NEUTRAL_SCORE);
        assert!(auditor.decb_governor().is_none());
    }

    #[test]
    fn test_budget_discipline_neutral_when_no_consumption_observed() {
        // C-78/M58:注入 DECB 但**零消耗**有两种成因,不得一律记满分——
        // 未观测到任何预算消耗时与五维同口径取中性 0.5(证据纪律)。
        let governor = std::sync::Arc::new(DecbGovernor::new(Default::default()).unwrap());
        let auditor = RuntimeAuditor::new().with_decb_governor(governor);
        let report = auditor.generate_report();
        assert_eq!(report.budget_discipline, NEUTRAL_SCORE);
        assert!(auditor.decb_governor().is_some());
    }

    #[test]
    fn test_budget_discipline_reflects_utilization() {
        // 注入 DECB 并记录消耗:维度分 = 1 − 利用率(真实 get_stats 消费路径)
        let governor = DecbGovernor::new(Default::default()).unwrap();
        // 默认 total_budget_limit = 1_000_000,记录 250_000 → 利用率 0.25
        governor
            .record_consumption(&decb_governor::BudgetConsumption {
                total_cost: 250_000.0,
                ..decb_governor::BudgetConsumption::zero()
            })
            .unwrap();
        let auditor = RuntimeAuditor::new().with_decb_governor(std::sync::Arc::new(governor));
        let report = auditor.generate_report();
        assert!(
            (report.budget_discipline - 0.75).abs() < 1e-6,
            "预算纪律应 = 1 - 0.25 = 0.75,实际 {}",
            report.budget_discipline
        );
    }

    #[test]
    fn test_budget_discipline_with_event_bus_chaining() {
        // with_event_bus + with_decb_governor 链式装配应同时生效(M13 生产装配形态)。
        // C-78:先注入一次真实消耗再断言——零消耗已按证据纪律取中性值,
        // 拿它断言 1.0 等于把"没记账"当"满分"。
        let bus = EventBus::new();
        let governor = DecbGovernor::new(Default::default()).unwrap();
        // 默认 total_budget_limit = 1_000_000,记录 100_000 → 利用率 0.1
        governor
            .record_consumption(&decb_governor::BudgetConsumption {
                total_cost: 100_000.0,
                ..decb_governor::BudgetConsumption::zero()
            })
            .unwrap();
        let auditor =
            RuntimeAuditor::with_event_bus(bus).with_decb_governor(std::sync::Arc::new(governor));
        let report = auditor.generate_report();
        assert!((report.budget_discipline - 0.9).abs() < 1e-6);
    }
}
