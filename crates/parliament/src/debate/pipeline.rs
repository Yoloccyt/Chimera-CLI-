//! 审议管线单内核 — FastPath / Simplified / Full / Override 共同执行的唯一内核
//!
//! 对应架构层:L8 Parliament
//!
//! # 为什么需要单内核
//! 原先四条路径各自实现「DebateStarted → 收集意见 → VoteCast → 计票 → DPO →
//! ConsensusReached」，容易漂移（override 曾缺少趋势/仪表盘收尾）。本模块把
//! 路径差异收敛到 [`DeliberationPath`]，其余步骤逐字一致。
//!
//! # 不变量
//! - 意见顺序：`collect_opinions_filtered` 槽位定序（Role::all() 规范序）
//! - 事件顺序：DebateStarted → VoteCast* → ConsensusReached →（调用方 finalize）
//! - FastPath 不生成意见、不发布 VoteCast、`metrics = None`

use nexus_contracts::Quest;
use tracing::{error, info, warn};

use super::DebateVoteMetrics;
use super::Parliament;
use crate::cross_vendor::CrossVendorAssignment;
use crate::error::ParliamentError;
use crate::reasoning::{DeliberationTrace, ReasoningEvent};
use crate::types::{Consensus, Role};
use crate::veto::VetoReason;
use crate::voting::compute_decision_hash;

/// 审议路径 — 仅描述路径差异，不重复公共流程
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeliberationPath {
    FastPath,
    Simplified,
    Full,
    Override,
}

impl DeliberationPath {
    /// `DebateCompleted.strategy` / DebateStarted 日志使用的标签（与历史值逐字一致）
    pub(super) fn label(self) -> &'static str {
        match self {
            // 与 `ActivationStrategy::short_name()` 逐字一致（事件契约）
            Self::FastPath => "fast-path",
            Self::Simplified => "simplified",
            Self::Full => "full",
            Self::Override => "full-override",
        }
    }

    /// FastPath 无意见；Simplified 3 关键角色；Full/Override 全角色
    fn is_fastpath(self) -> bool {
        matches!(self, Self::FastPath)
    }

    fn is_simplified(self) -> bool {
        matches!(self, Self::Simplified)
    }

    fn is_override(self) -> bool {
        matches!(self, Self::Override)
    }
}

/// 一次审议的输入计划
pub(super) struct DeliberationPlan<'a> {
    /// 关联 Quest
    pub quest: &'a Quest,
    /// 待审议提案
    pub proposal: &'a crate::types::Proposal,
    /// 路径
    pub path: DeliberationPath,
    /// 计票阈值（仅 Override 路径使用；normal 走 VoteCounter 配置阈值）
    pub threshold: f32,
    /// 跨厂商角色分配（仅 normal 路径可能 Some）
    pub cross_vendor: Option<&'a CrossVendorAssignment>,
}

/// 内核产物（metrics 为 None 仅 FastPath）
pub(super) struct DeliberationProduct {
    pub consensus: Consensus,
    pub metrics: Option<DebateVoteMetrics>,
}

impl Parliament {
    /// 审议单内核：按路径执行 DebateStarted → Opinion → VoteCast → 计票 → DPO → ConsensusReached
    ///
    /// 注意：调用方负责 Skeptic 前置、缓存查询与收尾（DebateCompleted/趋势/缓存/仪表盘）。
    /// `trace` 在各阶段边界先校验状态转移再执行副作用，保持执行链与七态状态机单一真值。
    pub(super) async fn run_deliberation(
        &self,
        plan: DeliberationPlan<'_>,
        trace: &mut DeliberationTrace,
    ) -> Result<DeliberationProduct, ParliamentError> {
        const SIMPLIFIED_ROLES: [Role; 3] = [Role::Architect, Role::Skeptic, Role::Optimizer];

        let quest = plan.quest;
        let proposal = plan.proposal;
        let participant_count: u8 = if plan.path.is_fastpath() {
            0
        } else if plan.path.is_simplified() {
            SIMPLIFIED_ROLES.len() as u8
        } else {
            self.registry.count() as u8
        };

        trace.step(ReasoningEvent::DebateStarted)?;
        info!(
            quest_id = %quest.quest_id,
            proposal_id = %proposal.proposal_id,
            strategy = plan.path.label(),
            participant_count,
            "辩论开始 (DebateStarted)"
        );
        self.publish_debate_started_event(
            &self.event_bus,
            &quest.quest_id,
            &proposal.proposal_id,
            participant_count,
        )
        .await;

        // FastPath：无 Opinion、无 VoteCast、无 DPO
        if plan.path.is_fastpath() {
            let decision_hash = compute_decision_hash(proposal, &[]);
            let consensus = Consensus::Reached {
                decision_hash: decision_hash.clone(),
                dpo_pair_id: None,
            };
            trace.step(ReasoningEvent::FastPathResolved)?;
            self.publish_consensus_event(&self.event_bus, &proposal.quest_id, &decision_hash, None)
                .await;
            return Ok(DeliberationProduct {
                consensus,
                metrics: None,
            });
        }

        let opinions = if plan.path.is_simplified() {
            self.collect_opinions_filtered(quest, proposal, &SIMPLIFIED_ROLES, plan.cross_vendor)
                .await?
        } else {
            self.collect_opinions(quest, proposal, plan.cross_vendor)
                .await?
        };
        trace.step(ReasoningEvent::OpinionsCollected)?;

        self.publish_vote_events(proposal, &opinions).await;

        let total_roles = if plan.path.is_simplified() {
            SIMPLIFIED_ROLES.len()
        } else {
            self.registry.count()
        };
        let result = if plan.path.is_override() {
            self.vote_counter.count_votes_with_threshold(
                &opinions,
                total_roles,
                proposal,
                plan.threshold,
            )
        } else {
            self.vote_counter
                .count_votes(&opinions, total_roles, proposal)
        };
        let metrics = DebateVoteMetrics::from_result(&result);

        let mut consensus = result.consensus;
        match &mut consensus {
            Consensus::Vetoed {
                veto_reason,
                frozen_capabilities,
            } => {
                // Layer 1 投票期否决:与 Layer 0 前置否决一致,补齐返回共识与缓存的冻结集,
                // 并发布 Critical SkepticVeto 及 CapabilityFrozen 事件,保持返回值、缓存与事件载荷一致。
                trace.step(ReasoningEvent::VetoTriggered)?;
                self.observability.inc_veto();
                let vote_veto = VetoReason::skeptic_vote_reject();
                *frozen_capabilities = vote_veto.intent_type.frozen_capabilities();
                error!(
                    quest_id = %quest.quest_id,
                    proposal_id = %proposal.proposal_id,
                    intent_type = %vote_veto.intent_type,
                    severity = ?vote_veto.severity,
                    "Skeptic 投票否决 (SkepticVeto) — 投票阶段行使否决权"
                );
                self.publish_skeptic_veto_event(
                    &self.event_bus,
                    &quest.quest_id,
                    veto_reason,
                    frozen_capabilities,
                )
                .await;
                for cap in frozen_capabilities.iter() {
                    warn!(
                        capability_id = %cap,
                        quest_id = %quest.quest_id,
                        reason = %vote_veto.detail,
                        "能力冻结 (CapabilityFrozen)"
                    );
                    self.publish_capability_frozen_event(&self.event_bus, cap, &vote_veto.detail)
                        .await;
                }
            }
            Consensus::Reached { decision_hash, .. } => {
                trace.step(ReasoningEvent::ConsensusReached)?;
                let decision_hash = decision_hash.clone();
                let dpo_pair_id = self
                    .dpo_generator
                    .generate(&proposal.quest_id, &opinions, &consensus)
                    .map(|p| p.pair_id);
                consensus = Consensus::Reached {
                    decision_hash,
                    dpo_pair_id,
                };
                if let Consensus::Reached {
                    decision_hash,
                    dpo_pair_id,
                } = &consensus
                {
                    self.publish_consensus_event(
                        &self.event_bus,
                        &proposal.quest_id,
                        decision_hash,
                        dpo_pair_id.as_deref(),
                    )
                    .await;
                }
            }
            Consensus::Rejected { .. } => {
                trace.step(ReasoningEvent::ConsensusFailed)?;
            }
        }

        Ok(DeliberationProduct {
            consensus,
            metrics: Some(metrics),
        })
    }
}
