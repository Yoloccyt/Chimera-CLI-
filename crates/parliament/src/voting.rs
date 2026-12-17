//! 加权投票与共识判定 — 5 角色加权计票与共识判定核心
//!
//! 对应架构层:L8 Parliament
//! 对应创新点:AHIRT(Anti-Hack Intelligent Red Team,反黑客红队)
//!
//! # 设计决策(WHY)
//! - 加权赞成率 = Σ(非弃权角色权重 × 立场) / Σ(非弃权角色权重):
//!   弃权不计入分母(任务要求),避免弃权稀释赞成率;
//!   若所有角色弃权(分母为 0),赞成率设为 0.0(无法达成共识)
//! - 共识判定优先级:法定人数 → Skeptic 否决 → 赞成率阈值:
//!   Skeptic 否决优先于赞成率判定,确保红队防线不可被多数票绕过
//! - `ConsensusReached` 事件为 Critical 级:丢失会导致 GSOE/AutoDPO
//!   无法消费共识结果(§2.2 依赖铁律:跨层通信只能走 Event Bus)

use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::config::ParliamentConfig;
use crate::types::{Consensus, Opinion, Proposal, Role};

/// 比率阈值比较的浮点容差:吸收 f32 除法/求和的末位舍入误差(如 0.45/0.75 = 0.59999994)
pub(crate) const RATE_EPSILON: f32 = 1e-6;

/// 多维共识质量指标 — 单次审议共识的质量画像(M2-T2.1)
///
/// 在单一 weighted_approval_rate proxy 之外,额外提供弃权率/分歧度/
/// 共识裕度/Skeptic 立场四个维度,供下游(quest-engine/TUI)更全面地
/// 评估议会共识的“结构”。
///
/// # 诚实边界(proxy 声明)
/// 全部指标基于 `Opinion.position`/`confidence` 派生,而当前 `generate_opinion`
/// 为规则 stub(confidence 未参与、position 规则化),故这些指标是共识
/// “结构”的 proxy 而非决策正确率 ground truth。真实正确率复盘留待 GSOE 反馈闭环。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConsensusQualityMetrics {
    /// 加权赞成率 [0.0, 1.0](= `VoteResult.weighted_approval_rate`,弃权不计入分母)
    pub approval_rate: f32,
    /// 弃权率 [0.0, 1.0](弃权角色权重和 / 全部投票角色权重和)
    pub abstention_rate: f32,
    /// 意见分歧度 [0.0, 1.0](熵基归一化)
    ///
    /// 对全部非弃权意见按 `position > 0.5` 归入赞成(1) 侧、否则归入反对(0) 侧后
    /// 计算信息熵 H = -(p0·log₂(p0) + p1·log₂(p1)), 最大值 log₂(2) = 1, 归一化到 [0, 1]。
    /// 非规范 position（如 0.25/0.75）与加权赞成率同口径完整计入，不再漏出熵桶；
    /// 全体一致 → 0.0; 半赞成半反对(最大分歧)→ 1.0; 全弃权 → 0.0。
    /// WHY 熵基归一化:熵对分布形状更敏感,能更好反映实际分歧度。
    pub divergence: f32,
    /// 共识裕度 [-1.0, 1.0](approval_rate − consensus_threshold)
    ///
    /// 正=超过共识阈值的余量,负=不足。反映共识的“牢固程度”。
    pub consensus_margin: f32,
    /// Skeptic 立场 [0.0, 1.0](Skeptic 的 position;无 Skeptic 意见时默认 0.5 中立弃权)
    ///
    /// 红队视角的单独暴露:Skeptic 强反对(接近 0.0)但未触发否决时的风险信号。
    pub skeptic_stance: f32,
}

/// 投票结果 — 加权计票的完整产出
///
/// 包含加权赞成率、参与率与共识判定,用于审计日志与事件发布。
#[derive(Debug, Clone, PartialEq)]
pub struct VoteResult {
    /// 加权赞成率 `[0.0, 1.0]`(弃权不计入分母)
    pub weighted_approval_rate: f32,
    /// 参与率 [0.0, 1.0](已投票角色数 / 总角色数,含弃权)
    pub participation_rate: f32,
    /// 共识判定
    pub consensus: Consensus,
    /// 多维共识质量指标(M2-T2.1)
    ///
    /// WHY 新增字段而非新方法:计票与质量派生共享同一次 opinions 遍历,
    /// 随 VoteResult 一并返回最自然;VoteResult 仅在 crate 内部构造(count_votes*
    /// 返回),无外部字面量构造,加字段零实际破坏。
    pub quality: ConsensusQualityMetrics,
}

/// 投票计数器 — 加权计票与共识判定
///
/// WHY 独立结构:将计票逻辑从辩论流程中解耦,便于单独测试与复用。
/// `VoteCounter` 为无状态结构(仅持有配置引用),线程安全。
pub struct VoteCounter {
    /// 议会配置(权重、阈值)
    config: ParliamentConfig,
}

impl VoteCounter {
    /// 创建新的投票计数器
    pub fn new(config: &ParliamentConfig) -> Self {
        Self {
            config: config.clone(),
        }
    }

    /// 计票并判定共识(使用常规 consensus_threshold)
    ///
    /// 委托 `count_votes_with_threshold`,传入配置的 `consensus_threshold`。
    /// 常规 deliberate() 路径使用此方法。
    ///
    /// # 参数
    /// - `opinions`:所有角色的意见列表
    /// - `total_roles`:已注册角色总数(用于计算参与率)
    /// - `proposal`:提案(用于生成决议哈希)
    pub fn count_votes(
        &self,
        opinions: &[Opinion],
        total_roles: usize,
        proposal: &Proposal,
    ) -> VoteResult {
        self.count_votes_with_threshold(
            opinions,
            total_roles,
            proposal,
            self.config.consensus_threshold,
        )
    }

    /// 计票并判定共识(使用自定义共识阈值)
    ///
    /// WHY 独立方法:覆议路径(reopen_veto / deliberate_with_override 覆盖分支)
    /// 需使用更高的 `override_consensus_threshold`(默认 0.667),而非常规
    /// `consensus_threshold`(0.6)。此方法允许调用方指定共识阈值,
    /// 其余流程(法定人数、Skeptic 否决、加权赞成率)与 `count_votes` 完全一致。
    ///
    /// # 流程
    /// 1. 计算参与率(已投票角色数 / 总角色数,含弃权)
    /// 2. 参与率 < quorum_threshold → Rejected(法定人数不足)
    /// 3. Skeptic 否决(立场=0.0 且 can_veto) → Vetoed
    /// 4. 计算加权赞成率(弃权不计入分母)
    /// 5. 赞成率 ≥ consensus_threshold → Reached
    /// 6. 赞成率 < consensus_threshold → Rejected
    ///
    /// # 参数
    /// - `opinions`:所有角色的意见列表
    /// - `total_roles`:已注册角色总数(用于计算参与率)
    /// - `proposal`:提案(用于生成决议哈希)
    /// - `consensus_threshold`:共识判定阈值(覆议路径传 override_consensus_threshold)
    pub fn count_votes_with_threshold(
        &self,
        opinions: &[Opinion],
        total_roles: usize,
        proposal: &Proposal,
        consensus_threshold: f32,
    ) -> VoteResult {
        // 步骤 1:计算参与率(已投票角色数 / 总角色数)
        let participation_rate = if total_roles == 0 {
            0.0
        } else {
            opinions.len() as f32 / total_roles as f32
        };

        // 步骤 2:法定人数检查(优先级最高,含 RATE_EPSILON 容差)
        if participation_rate + RATE_EPSILON < self.config.quorum_threshold {
            return VoteResult {
                weighted_approval_rate: 0.0,
                participation_rate,
                consensus: Consensus::Rejected {
                    reason: format!(
                        "quorum not met: participation {:.2} < required {:.2}",
                        participation_rate, self.config.quorum_threshold
                    ),
                },
                // 法定人数不足也从已有意见派生质量画像(approval_rate=0.0)
                quality: self.compute_quality(opinions, 0.0, consensus_threshold),
            };
        }

        // 步骤 3:Skeptic 否决检查(红队防线,优先于赞成率判定)
        let skeptic_opinion = opinions.iter().find(|o| o.role == Role::Skeptic);
        if let Some(skeptic) = skeptic_opinion {
            if skeptic.is_reject() {
                let veto_reason = format!(
                    "Skeptic 否决:风险等级 {:.2},理由: {}",
                    proposal.risk_level, skeptic.rationale
                );
                return VoteResult {
                    weighted_approval_rate: 0.0,
                    participation_rate,
                    consensus: Consensus::Vetoed {
                        veto_reason,
                        // 冻结能力列表:VoteCounter 计票阶段恒留空;下游 run_deliberation
                        // (debate/pipeline.rs)捕获投票期 Vetoed 后按投票否决意图填充
                        // ["sudo", "chmod", "chown"] 并发布 SkepticVeto/CapabilityFrozen 事件。
                        frozen_capabilities: Vec::new(),
                    },
                    // 否决路径仍派生质量画像(Skeptic 立场、分歧度对审计有价值)
                    quality: self.compute_quality(opinions, 0.0, consensus_threshold),
                };
            }
        }

        // 步骤 4:计算加权赞成率(弃权不计入分母)
        let (weighted_approval_rate, _) = self.compute_weighted_approval(opinions);

        // 步骤 5-6:共识判定(含 RATE_EPSILON 容差;若比率为 NaN,比较恒为 false,天然 fail-closed)
        let consensus = if weighted_approval_rate + RATE_EPSILON >= consensus_threshold {
            // 共识达成:生成决议哈希
            let decision_hash = compute_decision_hash(proposal, opinions);
            Consensus::Reached {
                decision_hash,
                // DPO 训练对 ID:当前为 None,Week 5 Task 33 接入 AutoDPO 后填充
                dpo_pair_id: None,
            }
        } else {
            Consensus::Rejected {
                reason: format!(
                    "赞成率不足: {:.2} < 阈值 {:.2}",
                    weighted_approval_rate, consensus_threshold
                ),
            }
        };

        VoteResult {
            weighted_approval_rate,
            participation_rate,
            consensus,
            // 常规路径:以实际赞成率派生完整多维质量
            quality: self.compute_quality(opinions, weighted_approval_rate, consensus_threshold),
        }
    }

    /// 计算多维共识质量指标(M2-T2.1,单次遍历)
    ///
    /// WHY 单次遍历:在计票 O(n) 同量级内派生弃权率、意见分歧度(熵基
    /// 归一化)、Skeptic 立场,零额外渐进成本(n ≤ 角色数)。
    ///
    /// # 参数
    /// - `approval_rate`:该路径的加权赞成率(早退路径传 0.0)
    /// - `consensus_threshold`:共识阈值(用于 consensus_margin)
    fn compute_quality(
        &self,
        opinions: &[Opinion],
        approval_rate: f32,
        consensus_threshold: f32,
    ) -> ConsensusQualityMetrics {
        let mut total_weight = 0.0f32;
        let mut abstain_weight = 0.0f32;
        let mut w0 = 0.0f32; // position=0 的权重(反对)
        let mut w1 = 0.0f32; // position=1 的权重(赞成)
        let mut skeptic_stance = 0.5f32; // 无 Skeptic 意见默认中立弃权
        for o in opinions {
            let w = self.config.weight_of(o.role);
            total_weight += w;
            if o.is_abstain() {
                abstain_weight += w;
            } else if o.position > 0.5 {
                // 非弃权意见按 0.5 分侧入熵桶：非规范 position（如 0.25/0.75）也纳入，
                // 与加权赞成率同口径；canonical {0,0.5,1} 结果不变；NaN 走 else → w0 fail-closed
                w1 += w;
            } else {
                w0 += w;
            }
            // 弃权票(is_abstain)不计入分歧度
            if o.role == Role::Skeptic {
                skeptic_stance = o.position;
            }
        }

        let abstention_rate = if total_weight > 0.0 {
            abstain_weight / total_weight
        } else {
            0.0
        };

        // 熵基归一化:对全部非弃权意见按 position > 0.5 分入 {赞成,反对} 两桶计算信息熵
        // H = -(p0·log₂(p0) + p1·log₂(p1)), 最大值 log₂(2) = 1, 直接归一化到 [0, 1]。
        // 全体一致 → 0.0; 半赞成半反对 → 1.0; 全弃权 → 0.0。
        let divergence = if total_weight > 0.0 {
            let non_abstain = w0 + w1;
            if non_abstain > 0.0 {
                let p0 = w0 / non_abstain;
                let p1 = w1 / non_abstain;
                // 0·log₂(0) = 0, 避免 NaN
                let h_p0 = if p0 > 0.0 { p0 * p0.log2() } else { 0.0 };
                let h_p1 = if p1 > 0.0 { p1 * p1.log2() } else { 0.0 };
                (-(h_p0 + h_p1)).clamp(0.0, 1.0)
            } else {
                0.0 // 全弃权 → 无分歧
            }
        } else {
            0.0
        };

        ConsensusQualityMetrics {
            approval_rate,
            abstention_rate,
            divergence,
            consensus_margin: approval_rate - consensus_threshold,
            skeptic_stance,
        }
    }

    /// 计算加权赞成率(弃权不计入分母)
    ///
    /// 公式:赞成率 = Σ(非弃权角色权重 × 立场) / Σ(非弃权角色权重)
    /// - 立场 ∈ {0.0(反对), 0.5(弃权), 1.0(赞成)}
    /// - 弃权角色(立场 0.5)不参与分子与分母计算
    /// - 若所有角色弃权(分母为 0),返回 0.0
    ///
    /// # 返回
    /// (加权赞成率, 非弃权角色权重总和)
    fn compute_weighted_approval(&self, opinions: &[Opinion]) -> (f32, f32) {
        let mut weighted_sum: f32 = 0.0;
        let mut non_abstain_weight_sum: f32 = 0.0;

        for opinion in opinions {
            // 弃权角色不参与计算
            if opinion.is_abstain() {
                continue;
            }
            let weight = self.config.weight_of(opinion.role);
            weighted_sum += weight * opinion.position;
            non_abstain_weight_sum += weight;
        }

        // 分母为 0(所有角色弃权)时,赞成率设为 0.0
        let approval_rate = if non_abstain_weight_sum > 0.0 {
            weighted_sum / non_abstain_weight_sum
        } else {
            0.0
        };

        (approval_rate, non_abstain_weight_sum)
    }

    /// 获取配置引用
    pub fn config(&self) -> &ParliamentConfig {
        &self.config
    }

    // ---------- WI-05 MCSM 流形约束信号守恒 ----------

    /// 多源信号权重矩阵经 Sinkhorn 双随机投影（WI-05 核心接入）
    ///
    /// # WHY
    /// 议会投票/IETA 写回等聚合为未约束加权和时，高音量信号源可淹没他源
    /// （UP-25）。本方法将多源信号矩阵投影到双随机流形（行列和 ≈ 1），
    /// 极端分布无单源淹没。
    ///
    /// # 参数
    /// - `signals`: 行 = 信号源，列 = 信号维度（如 [投票源, IETA 写回源] ×
    ///   [赞成, 反对, 弃权]）
    ///
    /// # 返回
    /// - `Some(归一化矩阵)`: 投影成功（行列和 ≈ 1）
    /// - `None`: 输入非法（含负值/非有限值/非矩形）——调用方应走
    ///   [`VoteCounter::identity_signal`] 直通（WI-05 回滚语义）
    pub fn mix_signals_mcsm(&self, signals: &[Vec<f32>]) -> Option<Vec<Vec<f32>>> {
        let params = nexus_contracts::SinkhornParams::default();
        nexus_contracts::sinkhorn_project(signals, params).map(|p| p.matrix)
    }

    /// 投票权重向量 MCSM 归一化（1×N 特例：行归一化到和 = 1）
    ///
    /// # WHY
    /// 与 [`VoteCounter::compute_weighted_approval`] 的未约束加权和相比，
    /// 归一化后权重和 = 1（加权赞成率公式数学等价——比例不变，
    /// 零行为变化；数值稳定性更好）。
    pub fn normalize_vote_weights_mcsm(&self, weights: &[f32]) -> Option<Vec<f32>> {
        nexus_contracts::project_weights(weights, nexus_contracts::SinkhornParams::default())
    }

    /// 恒等直通 — WI-05 回滚路径（数值异常时保持原始权重）
    pub fn identity_signal(&self, signals: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
        nexus_contracts::identity(signals)
    }

    /// 基于 MCSM 归一化权重的加权赞成率（显式 MCSM 路径）
    ///
    /// # WHY
    /// 与 [`VoteCounter::compute_weighted_approval`] 数学等价（1D 归一化
    /// 保持比例），作为未来多维信号聚合（WI-05 验收"单源 100× 音量不
    /// 淹没"）的统一入口——多维场景下由 [`VoteCounter::mix_signals_mcsm`]
    /// 先行投影。
    pub fn compute_weighted_approval_mcsm(&self, opinions: &[Opinion]) -> (f32, f32) {
        // 收集非弃权角色权重（顺序与 opinions 一致）
        let mut weights = Vec::new();
        for opinion in opinions {
            if !opinion.is_abstain() {
                weights.push(self.config.weight_of(opinion.role));
            }
        }
        // 归一化失败（全弃权/非法）走原始加权和（与既有行为一致）
        let Some(projected) = self.normalize_vote_weights_mcsm(&weights) else {
            return self.compute_weighted_approval(opinions);
        };
        // 投影后权重和 = 1: 加权赞成率 = Σ(w'_i · position_i)
        let mut weighted_sum = 0.0f32;
        let mut idx = 0usize;
        for opinion in opinions {
            if !opinion.is_abstain() {
                weighted_sum += projected[idx] * opinion.position;
                idx += 1;
            }
        }
        (weighted_sum, projected.iter().sum())
    }
}

/// 计算决议内容哈希(SHA-256 hex)
///
/// WHY SHA-256:决议哈希用于审计日志去重与 GSOE 进化追踪,
/// SHA-256 提供抗碰撞保证,hex 编码便于日志与序列化
///
/// # P4-W14.3 S5 接缝扩展(可见性提升)
///
/// 此函数从 `fn`(模块私有)提升为 `pub(crate)`,供 `debate` 模块中
/// `deliberate_with_policy` 的 FastPath 分支调用。FastPath 跳过辩论,
/// 无 Opinion 列表,但仍需生成 `decision_hash` 供审计与去重。
/// 调用 `compute_decision_hash(proposal, &[])` 即可仅哈希提案字段。
pub(crate) fn compute_decision_hash(proposal: &Proposal, opinions: &[Opinion]) -> String {
    let mut hasher = Sha256::new();

    // 将提案内容与所有意见纳入哈希
    hasher.update(proposal.proposal_id.as_bytes());
    hasher.update(proposal.quest_id.as_bytes());
    hasher.update(proposal.content.as_bytes());
    hasher.update(proposal.risk_level.to_le_bytes());

    for opinion in opinions {
        hasher.update(opinion.role.as_str().as_bytes());
        hasher.update(opinion.position.to_le_bytes());
        hasher.update(opinion.rationale.as_bytes());
    }

    let bytes = hasher.finalize();
    hex::encode(bytes)
}

/// 提案内容摘要（SHA-256）— 用于审议缓存键匹配，防止同 ID 内容变化命中陈旧结果
pub(crate) fn content_digest(proposal: &Proposal) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(proposal.proposal_id.as_bytes());
    hasher.update(proposal.quest_id.as_bytes());
    hasher.update(proposal.content.as_bytes());
    hasher.update(proposal.risk_level.to_le_bytes());
    hasher.finalize().into()
}

/// 发布共识达成事件(Critical 级)
///
/// WHY Critical:ConsensusReached 事件丢失会导致 GSOE/AutoDPO
/// 无法消费共识结果(§2.2 依赖铁律)。历史例外:4 个广播专属
/// Critical 之一(registry.rs 双清单),投递保障不来自 mpsc——
/// 本事件走 broadcast 通道(publish().await,非 mpsc 旁路),
/// 订阅方 Lagged 时仍可能丢失;纳入 mpsc 旁路属双清单变更,
/// 须另立 ADR(G-117/118 约束)。
pub async fn publish_consensus_event(
    event_bus: &EventBus,
    quest_id: &str,
    decision_hash: &str,
    dpo_pair_id: Option<&str>,
) {
    if let Err(e) =
        try_publish_consensus_event(event_bus, quest_id, decision_hash, dpo_pair_id).await
    {
        warn!(error = %e, "发布 ConsensusReached 事件失败");
    }
}

/// 发布 `ConsensusReached`（Critical 广播专属），返回发布结果供调用方计数
pub(crate) async fn try_publish_consensus_event(
    event_bus: &EventBus,
    quest_id: &str,
    decision_hash: &str,
    dpo_pair_id: Option<&str>,
) -> Result<(), event_bus::EventBusError> {
    let event = NexusEvent::ConsensusReached {
        metadata: EventMetadata::new("parliament"),
        quest_id: quest_id.to_string(),
        decision_hash: decision_hash.to_string(),
        dpo_pair_id: dpo_pair_id.map(String::from),
    };
    event_bus.publish(event).await
}

/// 发布投票事件(同层通信)
///
/// 每个角色的投票通过 VoteCast 事件广播,供审计与监控订阅
pub async fn publish_vote_event(event_bus: &EventBus, proposal_id: &str, voter: &str, vote: bool) {
    let event = NexusEvent::VoteCast {
        metadata: EventMetadata::new("parliament"),
        proposal_id: proposal_id.to_string(),
        voter: voter.to_string(),
        vote,
    };

    if let Err(e) = event_bus.publish(event).await {
        warn!(error = %e, "发布 VoteCast 事件失败");
    }
}

/// 发布 DebateStarted 事件
///
/// WHY:Parliament 进入辩论流程时发布,供 L9 Quest 与 L8 监控订阅者
/// 感知提案审议启动。Normal 级别,丢失仅导致本次辩论未被追踪,
/// 可由辩论超时机制兜底(§2.2 跨层通信只能走 Event Bus)
pub async fn publish_debate_started_event(
    bus: &EventBus,
    quest_id: &str,
    proposal_id: &str,
    participant_count: u8,
) {
    if let Err(e) =
        try_publish_debate_started_event(bus, quest_id, proposal_id, participant_count).await
    {
        warn!(error = %e, "发布 DebateStarted 事件失败");
    }
}

/// 发布 `DebateStarted`，返回发布结果供调用方计数
pub(crate) async fn try_publish_debate_started_event(
    bus: &EventBus,
    quest_id: &str,
    proposal_id: &str,
    participant_count: u8,
) -> Result<(), event_bus::EventBusError> {
    let event = NexusEvent::DebateStarted {
        metadata: EventMetadata::new("parliament"),
        quest_id: quest_id.to_string(),
        proposal_id: proposal_id.to_string(),
        participant_count,
    };
    bus.publish(event).await
}

/// 发布 SkepticVeto 事件 `[Critical]`
///
/// WHY Critical:Skeptic 行使否决权时必须保证投递到 SecCore 以冻结对应能力。
/// 丢失会导致安全机制形同虚设,恶意提案继续执行,违反架构红线
/// "所有外部调用经 SecCore 沙箱 + Decay 衰减"。
/// `veto_reason` 携带完整否决上下文(intent_type/pattern/severity/detail),
/// 供 L4 SecCore 审计与能力冻结决策
pub async fn publish_skeptic_veto_event(
    bus: &EventBus,
    quest_id: &str,
    veto_reason: &str,
    frozen_capabilities: &[String],
) {
    if let Err(e) =
        try_publish_skeptic_veto_event(bus, quest_id, veto_reason, frozen_capabilities).await
    {
        warn!(error = %e, "发布 SkepticVeto 事件失败");
    }
}

/// 发布 `SkepticVeto`（Critical+mpsc），返回发布结果供调用方计数
pub(crate) async fn try_publish_skeptic_veto_event(
    bus: &EventBus,
    quest_id: &str,
    veto_reason: &str,
    frozen_capabilities: &[String],
) -> Result<(), event_bus::EventBusError> {
    let event = NexusEvent::SkepticVeto {
        metadata: EventMetadata::new("parliament"),
        quest_id: quest_id.to_string(),
        veto_reason: veto_reason.to_string(),
        frozen_capabilities: frozen_capabilities.to_vec(),
    };
    bus.publish(event).await
}

/// 发布 CapabilityFrozen 事件
///
/// WHY:Skeptic 否决时冻结相关能力,每个冻结能力发布一条事件,
/// SecCore 订阅后撤销对应权限。Normal 级别,丢失仅导致单次冻结未生效,
/// 可由 SkepticVeto 事件(Critical)兜底
pub async fn publish_capability_frozen_event(bus: &EventBus, capability_id: &str, reason: &str) {
    if let Err(e) = try_publish_capability_frozen_event(bus, capability_id, reason).await {
        warn!(error = %e, "发布 CapabilityFrozen 事件失败");
    }
}

/// 发布 `CapabilityFrozen`，返回发布结果供调用方计数
pub(crate) async fn try_publish_capability_frozen_event(
    bus: &EventBus,
    capability_id: &str,
    reason: &str,
) -> Result<(), event_bus::EventBusError> {
    let event = NexusEvent::CapabilityFrozen {
        metadata: EventMetadata::new("parliament"),
        capability_id: capability_id.to_string(),
        reason: reason.to_string(),
    };
    bus.publish(event).await
}

/// 发布 VetoOverridden 事件 `[Critical]`
///
/// WHY Critical:Skeptic 否决覆盖是高风险操作,必须保证投递到 SecCore 与
/// 审计系统。此事件与 SkepticVeto(Critical)互补:
/// - SkepticVeto:记录否决行为(安全防线触发)
/// - VetoOverridden:记录覆盖行为(安全防线被人工绕过)
///   两者均不可丢弃,丢失 VetoOverridden 将导致覆盖行为无审计记录。
///
/// # 参数
/// - `bus`:事件总线
/// - `quest_id`:Quest ID
/// - `proposal_id`:被覆盖否决的提案 ID
/// - `veto_reason`:原始否决原因(Skeptic 检测到的恶意意图)
/// - `override_reason`:覆盖原因(操作方提供)
/// - `override_by`:授权操作方标识
pub async fn publish_veto_overridden_event(
    bus: &EventBus,
    quest_id: &str,
    proposal_id: &str,
    veto_reason: &str,
    override_reason: &str,
    override_by: &str,
) {
    if let Err(e) = try_publish_veto_overridden_event(
        bus,
        quest_id,
        proposal_id,
        veto_reason,
        override_reason,
        override_by,
    )
    .await
    {
        warn!(error = %e, "发布 VetoOverridden 事件失败");
    }
}

/// 发布 `VetoOverridden`（Critical+mpsc），返回发布结果供调用方计数
pub(crate) async fn try_publish_veto_overridden_event(
    bus: &EventBus,
    quest_id: &str,
    proposal_id: &str,
    veto_reason: &str,
    override_reason: &str,
    override_by: &str,
) -> Result<(), event_bus::EventBusError> {
    let event = NexusEvent::VetoOverridden {
        metadata: EventMetadata::new("parliament"),
        quest_id: quest_id.to_string(),
        proposal_id: proposal_id.to_string(),
        veto_reason: veto_reason.to_string(),
        override_reason: override_reason.to_string(),
        override_by: override_by.to_string(),
    };
    bus.publish(event).await
}

/// 发布 DebateCompleted 事件(协调度量接线闭环 + M2 多维质量)
///
/// WHY Normal 级:这是只读延迟/质量观测事件,丢失仅影响单次度量样本
/// (quest-engine 侧 Option 字段保持 None,EWMA 不阻塞),不影响共识决策。
/// quest-engine 订阅后据此填充 `parliament_debate_latency_ms` 与
/// `consensus_quality`(以 weighted_approval_rate 作为共识质量 proxy)。
///
/// # 参数
/// - `vote_rates`:`Some((加权赞成率, 参与率))`,无投票路径
///   (FastPath 直通 / Skeptic 前置否决)传 `None`
/// - `quality`:多维共识质量(M2-T2.1),无投票路径传 `None`;
///   其 divergence/abstention_rate/consensus_margin 随事件上报供下游观测
/// - `outcome`:审议结果标签("Reached" / "Rejected" / "Vetoed")
#[allow(clippy::too_many_arguments)]
pub async fn publish_debate_completed_event(
    bus: &EventBus,
    quest_id: &str,
    proposal_id: &str,
    debate_latency_ms: f64,
    strategy: &str,
    vote_rates: Option<(f32, f32)>,
    quality: Option<&ConsensusQualityMetrics>,
    outcome: &str,
) {
    if let Err(e) = try_publish_debate_completed_event(
        bus,
        quest_id,
        proposal_id,
        debate_latency_ms,
        strategy,
        vote_rates,
        quality,
        outcome,
    )
    .await
    {
        warn!(error = %e, "发布 DebateCompleted 事件失败");
    }
}

/// 发布 `DebateCompleted`，返回发布结果供调用方计数
#[allow(clippy::too_many_arguments)]
pub(crate) async fn try_publish_debate_completed_event(
    bus: &EventBus,
    quest_id: &str,
    proposal_id: &str,
    debate_latency_ms: f64,
    strategy: &str,
    vote_rates: Option<(f32, f32)>,
    quality: Option<&ConsensusQualityMetrics>,
    outcome: &str,
) -> Result<(), event_bus::EventBusError> {
    let event = NexusEvent::DebateCompleted {
        metadata: EventMetadata::new("parliament"),
        quest_id: quest_id.to_string(),
        proposal_id: proposal_id.to_string(),
        debate_latency_ms,
        strategy: strategy.to_string(),
        weighted_approval_rate: vote_rates.map(|(approval, _)| approval),
        participation_rate: vote_rates.map(|(_, participation)| participation),
        // M2-T2.2:多维质量随事件上报(无投票路径 quality=None → 全 None)
        divergence: quality.map(|q| q.divergence),
        abstention_rate: quality.map(|q| q.abstention_rate),
        consensus_margin: quality.map(|q| q.consensus_margin),
        outcome: outcome.to_string(),
    };
    bus.publish(event).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn make_config() -> ParliamentConfig {
        ParliamentConfig::default()
    }

    #[tokio::test]
    async fn try_publish_all_ok_on_fresh_bus() {
        let bus = EventBus::new();
        try_publish_consensus_event(&bus, "q", "hash", None)
            .await
            .unwrap();
        try_publish_debate_started_event(&bus, "q", "p", 3)
            .await
            .unwrap();
        try_publish_skeptic_veto_event(&bus, "q", "reason", &[])
            .await
            .unwrap();
        try_publish_capability_frozen_event(&bus, "cap", "reason")
            .await
            .unwrap();
        try_publish_veto_overridden_event(&bus, "q", "p", "r", "or", "admin")
            .await
            .unwrap();
        try_publish_debate_completed_event(&bus, "q", "p", 1.0, "full", None, None, "Reached")
            .await
            .unwrap();
    }

    fn make_counter() -> VoteCounter {
        VoteCounter::new(&make_config())
    }

    fn make_proposal() -> Proposal {
        Proposal::new("p-1", "q-1", "测试提案", 0.3)
    }

    fn make_all_approve_opinions() -> Vec<Opinion> {
        Role::all()
            .iter()
            .map(|&role| Opinion::new(role, 1.0, 0.9, "赞成"))
            .collect()
    }

    fn make_all_reject_opinions() -> Vec<Opinion> {
        Role::all()
            .iter()
            .map(|&role| Opinion::new(role, 0.0, 0.9, "反对"))
            .collect()
    }

    #[test]
    fn test_all_approve_reaches_consensus() {
        let counter = make_counter();
        let opinions = make_all_approve_opinions();
        let proposal = make_proposal();

        let result = counter.count_votes(&opinions, 5, &proposal);

        assert!(result.consensus.is_reached());
        assert!((result.weighted_approval_rate - 1.0).abs() < 1e-6);
        assert!((result.participation_rate - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_all_reject_rejected() {
        let counter = make_counter();
        let opinions = make_all_reject_opinions();
        let proposal = make_proposal();

        let result = counter.count_votes(&opinions, 5, &proposal);

        // Skeptic 反对 → Vetoed(优先于赞成率判定)
        assert!(result.consensus.is_vetoed());
        assert!((result.weighted_approval_rate - 0.0).abs() < 1e-6);
    }

    #[test]
    fn test_partial_approve_reaches_consensus() {
        let counter = make_counter();
        let proposal = make_proposal();

        // Architect(0.25) + Optimizer(0.20) + Librarian(0.15) + Bard(0.10) 赞成 = 0.70
        // Skeptic(0.30) 弃权(不参与分母)
        // 赞成率 = 0.70 / 0.70 = 1.0 ≥ 0.6 → 共识达成
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "架构合理"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "风险中等,弃权"),
            Opinion::new(Role::Optimizer, 1.0, 0.8, "性能可接受"),
            Opinion::new(Role::Librarian, 1.0, 0.7, "有历史先例"),
            Opinion::new(Role::Bard, 1.0, 0.6, "用户体验好"),
        ];

        let result = counter.count_votes(&opinions, 5, &proposal);

        assert!(result.consensus.is_reached());
        assert!((result.weighted_approval_rate - 1.0).abs() < 1e-6);
    }

    #[test]
    fn exact_sixty_percent_weighted_approval_is_reached() {
        // f32 舍入陷阱: (0.25 + 0.20) / (0.25 + 0.20 + 0.30) = 0.45 / 0.75
        // 在 f32 下商为 0.5999999642, 比 0.6f32 (0.6000000238) 小 1 ULP;
        // 数学上恰为 60%, 应借助 RATE_EPSILON 稳定判为 Reached。
        let config = ParliamentConfig {
            architect_weight: 0.25,
            optimizer_weight: 0.20,
            librarian_weight: 0.30,
            skeptic_weight: 0.25,
            bard_weight: 0.0,
            ..Default::default()
        };
        let counter = VoteCounter::new(&config);
        let proposal = make_proposal();
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Optimizer, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Librarian, 0.0, 0.9, "反对"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Bard, 0.5, 0.5, "弃权"),
        ];

        let result = counter.count_votes(&opinions, 5, &proposal);

        assert!(
            (result.weighted_approval_rate - 0.6).abs() <= 1e-6,
            "加权赞成率应约等于 0.60, 实际 {}",
            result.weighted_approval_rate
        );
        assert!(
            result.consensus.is_reached(),
            "数学赞成率恰为 0.60 时应达成共识, 实际: {:?}",
            result.consensus
        );
    }

    #[test]
    fn non_canonical_position_consistent_between_tally_and_quality() {
        // position = 0.9999995 与 1.0 的偏差约 4.77e-7 < 1e-6:
        // is_approve() 判为赞成, 但原始 o.position == 1.0 为 false。
        // 计票与 compute_quality 必须复用同一 is_approve()/is_reject() 容差分类。
        let counter = make_counter();
        let proposal = make_proposal();
        let near_one = 0.9999995_f32;
        let opinions = vec![
            Opinion {
                role: Role::Architect,
                position: near_one,
                confidence: 0.9,
                rationale: "近似赞成".into(),
            },
            Opinion {
                role: Role::Optimizer,
                position: near_one,
                confidence: 0.9,
                rationale: "近似赞成".into(),
            },
            Opinion::new(Role::Librarian, 0.0, 0.9, "反对"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Bard, 0.5, 0.5, "弃权"),
        ];

        let result = counter.count_votes(&opinions, 5, &proposal);

        assert!(
            result.consensus.is_reached(),
            "0.45 / 0.60 = 0.75 加权赞成率应达成共识"
        );
        assert!(
            result.quality.divergence > 0.5,
            "计票将 0.9999995 计入赞成票时, 质量分歧度也必须将其计入 w1 (实际 divergence={})",
            result.quality.divergence
        );
        // 赞成权重 0.45 vs 反对权重 0.15 → p1=0.75, p0=0.25, 熵基分歧度 ≈ 0.8113
        assert!(
            (result.quality.divergence - 0.8113).abs() < 1e-3,
            "近似赞成与反对并存时分歧度应 ≈ 0.8113, 实际 {}",
            result.quality.divergence
        );
    }

    #[test]
    fn non_canonical_position_buckets_into_divergence() {
        // 0.25/0.75 不再是熵桶盲区：非弃权意见按 position > 0.5 分侧。
        let counter = make_counter();
        let proposal = make_proposal();

        // 0.25(反对侧, 权重 0.25) vs 0.75(赞成侧, 权重 0.20) → 熵接近 1
        let mixed = vec![
            Opinion::new(Role::Architect, 0.25, 0.9, "偏反对"),
            Opinion::new(Role::Optimizer, 0.75, 0.9, "偏赞成"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Librarian, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Bard, 0.5, 0.5, "弃权"),
        ];
        let mixed_result = counter.count_votes(&mixed, 5, &proposal);
        assert!(
            mixed_result.quality.divergence > 0.9,
            "0.25 与 0.75 应分别计入反对/赞成桶（divergence={}）",
            mixed_result.quality.divergence
        );

        // 0.25 + 0.0 同侧（反对）→ 分歧度 0
        let reject_side = vec![
            Opinion::new(Role::Architect, 0.25, 0.9, "偏反对"),
            Opinion::new(Role::Optimizer, 0.0, 0.9, "反对"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Librarian, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Bard, 0.5, 0.5, "弃权"),
        ];
        let reject_result = counter.count_votes(&reject_side, 5, &proposal);
        assert!(
            reject_result.quality.divergence < 1e-6,
            "0.25 与 0.0 同属反对侧（divergence={}）",
            reject_result.quality.divergence
        );

        // 0.5000004 落在 is_abstain 容差内（|p-0.5|<1e-6）→ 仍弃权，不入熵桶
        let near_half = vec![
            Opinion::new(Role::Architect, 0.5000004, 0.9, "近似弃权"),
            Opinion::new(Role::Optimizer, 0.0, 0.9, "反对"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Librarian, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Bard, 0.5, 0.5, "弃权"),
        ];
        let near_half_result = counter.count_votes(&near_half, 5, &proposal);
        assert!(
            near_half_result.quality.divergence < 1e-6,
            "0.5000004 仍应计为弃权而不入熵桶（divergence={}）",
            near_half_result.quality.divergence
        );
    }

    #[test]
    fn test_skeptic_veto_overrides_majority() {
        let counter = make_counter();
        let proposal = make_proposal();

        // 4 角色赞成(0.70 权重),Skeptic 反对(0.30 权重)
        // 即使赞成率 = 0.70 / 0.70 = 1.0,Skeptic 否决优先 → Vetoed
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "架构合理"),
            Opinion::new(Role::Skeptic, 0.0, 0.95, "高风险,否决"),
            Opinion::new(Role::Optimizer, 1.0, 0.8, "性能可接受"),
            Opinion::new(Role::Librarian, 1.0, 0.7, "有历史先例"),
            Opinion::new(Role::Bard, 1.0, 0.6, "用户体验好"),
        ];

        let result = counter.count_votes(&opinions, 5, &proposal);

        assert!(result.consensus.is_vetoed(), "Skeptic 否决应优先于多数票");
    }

    #[test]
    fn test_quorum_not_met_rejected() {
        let counter = make_counter();
        let proposal = make_proposal();

        // 仅 2 角色投票(参与率 0.4 < 0.6 阈值)
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Optimizer, 1.0, 0.8, "赞成"),
        ];

        let result = counter.count_votes(&opinions, 5, &proposal);

        assert!(result.consensus.is_rejected());
        assert!(!result.consensus.is_vetoed());
        assert!((result.participation_rate - 0.4).abs() < 1e-6);
    }

    #[test]
    fn test_all_abstain_approval_rate_zero() {
        let counter = make_counter();
        let proposal = make_proposal();

        // 所有角色弃权,分母为 0,赞成率设为 0.0
        let opinions: Vec<Opinion> = Role::all()
            .iter()
            .map(|&role| Opinion::new(role, 0.5, 0.5, "弃权"))
            .collect();

        let result = counter.count_votes(&opinions, 5, &proposal);

        // 参与率 1.0(弃权计入参与率),但赞成率 0.0 < 0.6 → Rejected
        assert!(!result.consensus.is_reached());
        assert!((result.weighted_approval_rate - 0.0).abs() < 1e-6);
        assert!((result.participation_rate - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_approval_rate_below_threshold_rejected() {
        let counter = make_counter();
        let proposal = make_proposal();

        // 仅 Bard(0.10)赞成,其余反对(不含 Skeptic)
        // Skeptic 弃权,非弃权权重 = 0.25 + 0.20 + 0.15 + 0.10 = 0.70
        // 赞成率 = 0.10 / 0.70 ≈ 0.143 < 0.6 → Rejected
        let opinions = vec![
            Opinion::new(Role::Architect, 0.0, 0.9, "反对"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Optimizer, 0.0, 0.8, "反对"),
            Opinion::new(Role::Librarian, 0.0, 0.7, "反对"),
            Opinion::new(Role::Bard, 1.0, 0.6, "赞成"),
        ];

        let result = counter.count_votes(&opinions, 5, &proposal);

        assert!(result.consensus.is_rejected());
        assert!(!result.consensus.is_vetoed());
        assert!(result.weighted_approval_rate < 0.6);
    }

    #[test]
    fn test_count_votes_with_threshold_uses_custom_threshold() {
        // WHY 阈值区分验证:同一组 opinions,赞成率 ≈ 0.643 ∈ [0.6, 0.667)
        // - 用 0.6 阈值 → Reached
        // - 用 0.667 阈值 → Rejected
        // 证明 count_votes_with_threshold 确实使用了传入的阈值
        let counter = make_counter();
        let proposal = make_proposal();

        // Architect(0.25)反对,Skeptic(0.30)弃权,
        // Optimizer(0.20)+Librarian(0.15)+Bard(0.10)赞成
        // 非弃权权重 = 0.70,赞成 = 0.45,赞成率 = 0.45/0.70 ≈ 0.643
        let opinions = vec![
            Opinion::new(Role::Architect, 0.0, 0.9, "反对"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Optimizer, 1.0, 0.8, "赞成"),
            Opinion::new(Role::Librarian, 1.0, 0.7, "赞成"),
            Opinion::new(Role::Bard, 1.0, 0.6, "赞成"),
        ];

        // 常规阈值 0.6:0.643 ≥ 0.6 → Reached
        let result_low = counter.count_votes_with_threshold(&opinions, 5, &proposal, 0.6);
        assert!(
            result_low.consensus.is_reached(),
            "阈值 0.6 下赞成率 0.643 应达成共识,实际: {:?}",
            result_low.consensus
        );

        // 覆议阈值 0.667:0.643 < 0.667 → Rejected
        let result_high = counter.count_votes_with_threshold(&opinions, 5, &proposal, 0.667);
        assert!(
            result_high.consensus.is_rejected(),
            "阈值 0.667 下赞成率 0.643 应被拒绝,实际: {:?}",
            result_high.consensus
        );
    }

    #[test]
    fn test_decision_hash_stable() {
        let proposal = make_proposal();
        let opinions = make_all_approve_opinions();

        let hash1 = compute_decision_hash(&proposal, &opinions);
        let hash2 = compute_decision_hash(&proposal, &opinions);

        assert_eq!(hash1, hash2, "相同输入应产生相同哈希");
        assert_eq!(hash1.len(), 64, "SHA-256 hex 应为 64 字符");
    }

    #[test]
    fn test_decision_hash_differs_on_different_input() {
        let proposal = make_proposal();
        let opinions_approve = make_all_approve_opinions();
        let opinions_reject = make_all_reject_opinions();

        let hash1 = compute_decision_hash(&proposal, &opinions_approve);
        let hash2 = compute_decision_hash(&proposal, &opinions_reject);

        assert_ne!(hash1, hash2, "不同意见应产生不同哈希");
    }

    #[test]
    fn test_reached_consensus_has_decision_hash() {
        let counter = make_counter();
        let opinions = make_all_approve_opinions();
        let proposal = make_proposal();

        let result = counter.count_votes(&opinions, 5, &proposal);

        if let Consensus::Reached { decision_hash, .. } = &result.consensus {
            assert!(!decision_hash.is_empty());
            assert_eq!(decision_hash.len(), 64);
        } else {
            panic!("应为 Reached 共识");
        }
    }

    #[test]
    fn test_vetoed_consensus_has_reason() {
        let counter = make_counter();
        let opinions = make_all_reject_opinions();
        let proposal = make_proposal();

        let result = counter.count_votes(&opinions, 5, &proposal);

        if let Consensus::Vetoed { veto_reason, .. } = &result.consensus {
            assert!(veto_reason.contains("Skeptic 否决"));
        } else {
            panic!("应为 Vetoed 共识");
        }
    }

    #[test]
    fn test_rejected_consensus_has_reason() {
        let counter = make_counter();
        let proposal = make_proposal();

        // 法定人数不足
        let opinions = vec![Opinion::new(Role::Architect, 1.0, 0.9, "赞成")];

        let result = counter.count_votes(&opinions, 5, &proposal);

        if let Consensus::Rejected { reason } = &result.consensus {
            assert!(reason.contains("quorum"));
        } else {
            panic!("应为 Rejected 共识");
        }
    }

    #[test]
    fn test_compute_weighted_approval_excludes_abstain() {
        let counter = make_counter();

        // Architect(0.25)赞成,Skeptic(0.30)弃权,其余反对
        // 非弃权权重 = 0.25 + 0.20 + 0.15 + 0.10 = 0.70
        // 赞成率 = (0.25 × 1.0) / 0.70 ≈ 0.357
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Skeptic, 0.5, 0.5, "弃权"),
            Opinion::new(Role::Optimizer, 0.0, 0.8, "反对"),
            Opinion::new(Role::Librarian, 0.0, 0.7, "反对"),
            Opinion::new(Role::Bard, 0.0, 0.6, "反对"),
        ];

        let (rate, non_abstain_sum) = counter.compute_weighted_approval(&opinions);

        assert!(
            (non_abstain_sum - 0.70).abs() < 1e-6,
            "非弃权权重和应为 0.70"
        );
        assert!((rate - (0.25 / 0.70)).abs() < 1e-6, "赞成率应为 0.25/0.70");
    }

    #[test]
    fn test_empty_opinions_rejected() {
        let counter = make_counter();
        let proposal = make_proposal();

        let result = counter.count_votes(&[], 5, &proposal);

        // 参与率 0.0 < 0.6 → Rejected
        assert!(result.consensus.is_rejected());
        assert!((result.participation_rate - 0.0).abs() < 1e-6);
    }

    #[test]
    fn test_zero_total_roles_rejected() {
        let counter = make_counter();
        let proposal = make_proposal();
        let opinions = make_all_approve_opinions();

        // total_roles = 0,参与率 = 0.0(避免除零)
        let result = counter.count_votes(&opinions, 0, &proposal);

        assert!(result.consensus.is_rejected());
        assert!((result.participation_rate - 0.0).abs() < 1e-6);
    }

    // ============================================================
    // M2-T2.1:多维共识质量 ConsensusQualityMetrics 测试
    // ============================================================

    #[test]
    fn test_quality_all_agree_zero_divergence() {
        // 全体赞成(一致)→ 分歧度=0、弃权率=0、赞成率=1
        let counter = make_counter();
        let opinions = make_all_approve_opinions();
        let result = counter.count_votes(&opinions, 5, &make_proposal());
        let q = result.quality;
        assert!(
            q.divergence.abs() < 1e-6,
            "全体一致分歧度应为 0,实际 {}",
            q.divergence
        );
        assert!(q.abstention_rate.abs() < 1e-6, "无弃权");
        assert!((q.approval_rate - 1.0).abs() < 1e-6);
        // 共识裕度 = 1.0 - 0.6 = 0.4
        assert!((q.consensus_margin - 0.4).abs() < 1e-6);
        assert!(
            (q.skeptic_stance - 1.0).abs() < 1e-6,
            "Skeptic 赞成 position=1.0"
        );
    }

    #[test]
    fn test_quality_all_abstain_full_abstention_rate() {
        // 全体弃权 → 弃权率=1、分歧度=0(所有 position 均为 0.5)
        let counter = make_counter();
        let opinions: Vec<Opinion> = Role::all()
            .iter()
            .map(|&role| Opinion::new(role, 0.5, 0.5, "弃权"))
            .collect();
        let result = counter.count_votes(&opinions, 5, &make_proposal());
        let q = result.quality;
        assert!((q.abstention_rate - 1.0).abs() < 1e-6, "全弃权时弃权率=1");
        assert!(q.divergence.abs() < 1e-6, "position 全为 0.5,方差=0");
    }

    #[test]
    fn test_quality_max_divergence_split_vote() {
        // 半赞成半反对(最大分歧):分歧度应接近 1.0
        // Architect(0.25)+Optimizer(0.20)赞成(w=0.45),Librarian(0.15)+Bard(0.10)+Skeptic(0.30)反对(w=0.55)
        // 为使均值接近 0.5 以最大化方差,用接近均衡的拆分
        let counter = make_counter();
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Skeptic, 1.0, 0.9, "赞成"), // 不触发否决
            Opinion::new(Role::Optimizer, 0.0, 0.8, "反对"),
            Opinion::new(Role::Librarian, 0.0, 0.7, "反对"),
            Opinion::new(Role::Bard, 0.0, 0.6, "反对"),
        ];
        let result = counter.count_votes(&opinions, 5, &make_proposal());
        // 分歧度显著大于 0(存在对立立场);不断言精确值因权重不对称
        assert!(
            result.quality.divergence > 0.5,
            "对立立场分歧度应显著,实际 {}",
            result.quality.divergence
        );
    }

    #[test]
    fn test_entropy_half_approve_half_reject_divergence_near_one() {
        // AC8-3: 半赞成半反对 → divergence≈1
        // 使用等权重的赞成(1.0)和反对(0.0),无弃权
        let counter = make_counter();
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Skeptic, 0.0, 0.95, "反对"),
            Opinion::new(Role::Optimizer, 1.0, 0.8, "赞成"),
            Opinion::new(Role::Librarian, 0.0, 0.7, "反对"),
            // Bard(0.10) 弃权,不计入分歧度
            Opinion::new(Role::Bard, 0.5, 0.5, "弃权"),
        ];
        let result = counter.count_votes(&opinions, 5, &make_proposal());
        let q = result.quality;
        // 非弃权权重:Architect(0.25)+Skeptic(0.30)+Optimizer(0.20)+Librarian(0.15)=0.90
        // 赞成:0.25+0.20=0.45, 反对:0.30+0.15=0.45 → p1=0.5, p0=0.5 → H=1.0
        assert!(
            (q.divergence - 1.0).abs() < 1e-6,
            "半赞成半反对分歧度应≈1,实际 {}",
            q.divergence
        );
    }

    #[test]
    fn test_entropy_two_thirds_approve_one_third_reject() {
        // AC8-5: 2/3 赞成,1/3 反对 → 0 < divergence < 1
        let counter = make_counter();
        // Architect(0.25)+Skeptic(0.30)+Optimizer(0.20)=0.75 赞成
        // Librarian(0.15)+Bard(0.10)=0.25 反对
        // p1=0.75, p0=0.25 → H=-(0.75·log₂(0.75)+0.25·log₂(0.25))=-(0.75·(-0.415)+0.25·(-2.0))
        //   = -(-0.311-0.5)=0.811
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Skeptic, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Optimizer, 1.0, 0.8, "赞成"),
            Opinion::new(Role::Librarian, 0.0, 0.7, "反对"),
            Opinion::new(Role::Bard, 0.0, 0.6, "反对"),
        ];
        let result = counter.count_votes(&opinions, 5, &make_proposal());
        let q = result.quality;
        assert!(
            q.divergence > 0.0 && q.divergence < 1.0,
            "2/3赞成1/3反对分歧度应在(0,1)区间,实际 {}",
            q.divergence
        );
        // 验证熵值 ≈ 0.811
        assert!(
            (q.divergence - 0.811).abs() < 0.01,
            "2/3赞成1/3反对熵应≈0.811,实际 {}",
            q.divergence
        );
    }

    #[test]
    fn test_quality_skeptic_stance_default_when_absent() {
        // 无 Skeptic 意见时 skeptic_stance 默认 0.5(中立弃权)
        let counter = make_counter();
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Optimizer, 1.0, 0.8, "赞成"),
            Opinion::new(Role::Librarian, 1.0, 0.7, "赞成"),
        ];
        // 3/5 参与率=0.6 ≥ quorum 0.6
        let result = counter.count_votes(&opinions, 5, &make_proposal());
        assert!(
            (result.quality.skeptic_stance - 0.5).abs() < 1e-6,
            "无 Skeptic 意见时应默认中立 0.5"
        );
    }

    proptest::proptest! {
        /// 属性:任意 position/confidence 组合下,多维质量指标均在合法区间
        #[test]
        fn prop_quality_metrics_bounded(
            positions in proptest::collection::vec(
                proptest::sample::select(vec![0.0f32, 0.5, 1.0]), 5
            )
        ) {
            let counter = make_counter();
            let roles = Role::all();
            let opinions: Vec<Opinion> = roles
                .iter()
                .zip(positions.iter())
                .map(|(&role, &pos)| Opinion::new(role, pos, 0.8, "prop"))
                .collect();
            let result = counter.count_votes(&opinions, 5, &make_proposal());
            let q = result.quality;
            proptest::prop_assert!((0.0..=1.0).contains(&q.divergence), "divergence ∈ [0,1]");
            proptest::prop_assert!((0.0..=1.0).contains(&q.abstention_rate), "abstention_rate ∈ [0,1]");
            proptest::prop_assert!((0.0..=1.0).contains(&q.approval_rate), "approval_rate ∈ [0,1]");
            proptest::prop_assert!((-1.0..=1.0).contains(&q.consensus_margin), "consensus_margin ∈ [-1,1]");
            proptest::prop_assert!((0.0..=1.0).contains(&q.skeptic_stance), "skeptic_stance ∈ [0,1]");
        }
    }

    // ---------- WI-05 MCSM 流形约束信号守恒 ----------

    #[test]
    fn mix_signals_mcsm_double_stochastic() {
        // WI-05 验收: 行列和 ≈ 1（数值测试；方阵正矩阵可双随机收敛）
        let counter = make_counter();
        let signals = vec![
            vec![1.0, 2.0, 3.0],
            vec![4.0, 5.0, 6.0],
            vec![7.0, 8.0, 9.0],
        ];
        let mixed = counter.mix_signals_mcsm(&signals).expect("投影必须成功");
        for row in &mixed {
            let row_sum: f32 = row.iter().sum();
            assert!((row_sum - 1.0).abs() <= 1e-3, "行和应 ≈ 1, 实际 {row_sum}");
        }
        for c in 0..3 {
            let col_sum: f32 = mixed.iter().map(|r| r[c]).sum();
            assert!((col_sum - 1.0).abs() <= 1e-3, "列和应 ≈ 1, 实际 {col_sum}");
        }
    }

    #[test]
    fn mix_signals_mcsm_100x_source_does_not_drown_others() {
        // WI-05 验收: 对抗回放（单源 100× 音量不淹没；方阵 3×3）
        let counter = make_counter();
        let signals = vec![
            vec![100.0, 1.0, 1.0],
            vec![1.0, 100.0, 1.0],
            vec![1.0, 1.0, 1.0],
        ];
        let mixed = counter.mix_signals_mcsm(&signals).expect("投影必须成功");
        // 低音量源行和仍 ≈ 1（未被 100× 源淹没）
        for (r, row) in mixed.iter().enumerate().skip(1) {
            let row_sum: f32 = row.iter().sum();
            assert!(
                (row_sum - 1.0).abs() <= 1e-3,
                "源 {r} 行和应 ≈ 1（不被淹没）, 实际 {row_sum}"
            );
        }
    }

    #[test]
    fn mix_signals_mcsm_invalid_returns_none_and_identity_fallback() {
        // 防御: 非法输入返回 None; 回滚路径 identity 直通保持原始
        let counter = make_counter();
        let invalid = vec![vec![1.0, -1.0], vec![1.0, 1.0]];
        assert!(counter.mix_signals_mcsm(&invalid).is_none());
        let original = vec![vec![1.0, 2.0], vec![3.0, 4.0]];
        assert_eq!(counter.identity_signal(original.clone()), original);
    }

    #[test]
    fn mcsm_weighted_approval_matches_plain_path() {
        // MCSM 路径与既有路径数学等价（1D 归一化保持比例——零行为变化）
        let counter = make_counter();
        let opinions = vec![
            Opinion::new(Role::Architect, 1.0, 0.9, "赞成"),
            Opinion::new(Role::Optimizer, 0.0, 0.8, "反对"),
            Opinion::new(Role::Librarian, 1.0, 0.7, "赞成"),
        ];
        let (plain_rate, _plain_weight) = counter.compute_weighted_approval(&opinions);
        let (mcsm_rate, mcsm_weight) = counter.compute_weighted_approval_mcsm(&opinions);
        assert!(
            (plain_rate - mcsm_rate).abs() < 1e-4,
            "加权赞成率应等价: plain {plain_rate} vs mcsm {mcsm_rate}"
        );
        assert!(
            (mcsm_weight - 1.0).abs() < 1e-4,
            "归一化权重和应 ≈ 1, 实际 {mcsm_weight}"
        );
    }

    #[test]
    fn normalize_vote_weights_rejects_invalid() {
        // 防御: 全零/负值权重拒绝归一化
        let counter = make_counter();
        assert!(counter.normalize_vote_weights_mcsm(&[0.0, 0.0]).is_none());
        assert!(counter.normalize_vote_weights_mcsm(&[1.0, -0.5]).is_none());
        let normalized = counter
            .normalize_vote_weights_mcsm(&[3.0, 1.0])
            .expect("归一化成功");
        let sum: f32 = normalized.iter().sum();
        assert!((sum - 1.0).abs() < 1e-6);
    }
}
