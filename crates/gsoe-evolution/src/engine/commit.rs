//! 进化提交阶段 — 状态提交 + 事件发布(同步、零 await)
//!
//! 对应架构层:L5 Knowledge
//!
//! # D-06 半提交窗口消除(Task 5)
//!
//! 提交逻辑(原 `commit_evolution`)迁入本模块并**同步化**:
//! `apply_commit`(内存变更)+ `publish_commit_events`(publish_blocking)
//! 之间不存在任何 `.await` 挂起点。调用方取消(commit future 被 abort / drop)
//! 只能发生在提交函数返回之前(尚无副作用)或之后(提交与事件已完整落地),
//! 「状态已变更但事件未发布」的半提交窗口按构造消除,与
//! `guarded_commit_contract.rs` 的 all-or-nothing 契约同构。
//!
//! 事件发布采用 `publish_blocking`(AGENTS.md §4.4 反模式 8:sync 方法同步
//! 发布,不经 `#[test]` 无 runtime 会 panic 的 `tokio::spawn` 路径);发布失败
//! 仅 warn 不阻断进化流程(与既有发布模式一致)。
//!
//! # D-07 outbox 顺序(Task 6)
//!
//! 持久化路径(组合根注入 `EvolutionStateStore`)要求**先落盘、后发布**:
//! 「save 后、mark 前崩溃」由 outbox 重放兜底(至少一次)。为此提交拆分为
//! [`GsoeEvolutionEngine::apply_commit`]
//! (纯内存变更 + 构造事件,**不发布**)与
//! [`GsoeEvolutionEngine::publish_commit_events`]
//! (按序 publish_blocking)两步:
//!
//! - 无 store:`commit` 内联 apply→publish,保持 D-06 零 await 契约;
//! - 有 store:`commit_for_persistence` 只返回 [`CommitReceipt`],
//!   由调用方执行 `save(state+events) → publish → mark` 三段序。

use super::{EvolutionProposal, GsoeEvolutionEngine};
use crate::types::{EvolutionPolicy, EvolutionResult};
use nexus_contracts::EventMetadata;
use nexus_events::NexusEvent;
use tracing::debug;

/// 提交回执 — 内存态已提交、事件**待发布**(D-07 持久化三段序)。
///
/// 由 [`GsoeEvolutionEngine::commit_for_persistence`] 返回:调用方须先
/// 将 `events` 随快照写入 outbox(同事务),再经
/// [`GsoeEvolutionEngine::publish_commit_events`] 发布,最后
/// `mark_outbox_published`。`events` 按既有契约排序:
/// `[GsoePolicyUpdated, EvolutionTriggered]`。
#[derive(Debug, Clone)]
pub struct CommitReceipt {
    /// 进化结果(新策略/改进幅度/世代)。
    pub result: EvolutionResult,
    /// 本次提交产生、待随 outbox 落盘后发布的事件序列。
    pub events: Vec<NexusEvent>,
}

impl GsoeEvolutionEngine {
    /// 内存变更阶段(步骤 6):generation/policy/signal 提交,**不发布事件**。
    ///
    /// 只有调用方确认候选可提交(门禁 + 熔断器双双许可)后才执行。此处消费
    /// 待处理信号:信号在 propose 的采样阶段已被使用,提交即消费;若候选在
    /// 门禁处被否决,信号不被清除、留给下一轮进化(未被成功消费的信号不应
    /// 丢失——W0-F1 修复附带的语义收紧)。
    ///
    /// # 返回
    /// [`CommitReceipt`]:`result` 已生效于内存,`events` 尚未发布。
    pub(crate) fn apply_commit(&mut self, candidate: EvolutionProposal) -> CommitReceipt {
        let new_policy = candidate.new_policy;
        let improvement = candidate.improvement;

        // 步骤 6:更新状态
        self.generation = self.generation.saturating_add(1);
        let old_policy = self.current_policy.clone();
        self.current_policy = new_policy.clone();

        // 清除待处理信号(已在本轮进化中消费)
        self.pending_consensus_count = 0;
        self.pending_red_team_count = 0;

        debug!(
            generation = self.generation,
            improvement,
            old_mr = old_policy.mutation_rate,
            new_mr = new_policy.mutation_rate,
            "进化完成(待发布)"
        );

        let events = self.build_commit_events(&new_policy, improvement);
        CommitReceipt {
            result: EvolutionResult {
                new_policy,
                improvement,
                generation: self.generation,
            },
            events,
        }
    }

    /// 按既有契约构造提交事件序列:
    /// `[GsoePolicyUpdated(主事件), EvolutionTriggered(触发通知)]`。
    ///
    /// WHY 保持双事件:既有 test_evolve_once_publishes_event 的
    /// "首事件=GsoePolicyUpdated" 契约与 WS-4B 的 EvolutionTriggered
    /// 幽灵事件生产者语义均不可破坏(Task 5 既定行为)。
    fn build_commit_events(
        &self,
        new_policy: &EvolutionPolicy,
        improvement: f32,
    ) -> Vec<NexusEvent> {
        let updated = NexusEvent::GsoePolicyUpdated {
            metadata: EventMetadata::new("gsoe-evolution"),
            generation: self.generation,
            improvement,
            new_mutation_rate: new_policy.mutation_rate,
            new_selection_pressure: new_policy.selection_pressure,
        };
        // EvolutionTriggered 的 generation 为下一进化步的世代号(当前已完代 + 1),
        // fitness 置 0.0 占位(该通知在策略更新完成后续发,不携带采样前适应度)。
        let triggered = NexusEvent::EvolutionTriggered {
            metadata: EventMetadata::new("gsoe-evolution"),
            generation: self.generation.saturating_add(1),
            fitness: 0.0,
        };
        vec![updated, triggered]
    }

    /// 发布提交事件序列(publish_blocking,零 await)。
    ///
    /// # 失败语义
    /// 单个事件发布失败仅 warn 不阻断(与既有发布模式一致);失败事件仍保留在
    /// outbox(未置标),由崩溃恢复路径至少一次重放——持久化路径下事件不丢。
    pub fn publish_commit_events(&self, events: &[NexusEvent]) {
        let Some(bus) = &self.event_bus else { return };
        for event in events {
            if let Err(error) = bus.publish_blocking(event.clone()) {
                tracing::warn!(error = %error, event = %event.type_name(), "发布提交事件失败");
            }
        }
    }
}
