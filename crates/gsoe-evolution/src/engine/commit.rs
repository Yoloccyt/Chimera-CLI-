//! 进化提交阶段 — 状态提交 + 事件发布(同步、零 await)
//!
//! 对应架构层:L5 Knowledge
//!
//! # D-06 半提交窗口消除(Task 5)
//!
//! `commit_evolution` 自 engine.rs 迁入本模块并**同步化**:状态提交、信号清除与
//! `publish_blocking` 事件发布之间不存在任何 `.await` 挂起点。调用方取消
//! (commit future 被 abort / drop)只能发生在提交函数返回之前(尚无副作用)
//! 或之后(提交与事件已完整落地),「状态已变更但事件未发布」的半提交窗口
//! 按构造消除,与 `guarded_commit_contract.rs` 的 all-or-nothing 契约同构。
//!
//! 事件发布采用 `publish_blocking`(AGENTS.md §4.4 反模式 8:sync 方法同步
//! 发布,不经 `#[test]` 无 runtime 会 panic 的 `tokio::spawn` 路径);发布失败
//! 仅 warn 不阻断进化流程(与既有发布模式一致)。

use super::{EvolutionProposal, GsoeEvolutionEngine};
use crate::types::{EvolutionPolicy, EvolutionResult};
use nexus_contracts::EventMetadata;
use nexus_events::NexusEvent;
use tracing::debug;

impl GsoeEvolutionEngine {
    /// 提交阶段(步骤 6-7b):状态变更 + 事件发布
    ///
    /// 只有调用方确认候选可提交(门禁 + 熔断器双双许可)后才执行。此处消费
    /// 待处理信号:信号在 propose 的采样阶段已被使用,提交即消费;若候选在
    /// 门禁处被否决,信号不被清除、留给下一轮进化(未被成功消费的信号不应
    /// 丢失——W0-F1 修复附带的语义收紧)。
    ///
    /// # 同步性保证(D-06)
    /// 本函数不挂起:从第一条状态变更到事件发布完毕没有任何取消点。
    pub(crate) fn commit_evolution(&mut self, candidate: EvolutionProposal) -> EvolutionResult {
        let new_policy = candidate.new_policy;
        let improvement = candidate.improvement;

        // 步骤 6:更新状态
        self.generation = self.generation.saturating_add(1);
        let old_policy = self.current_policy.clone();
        self.current_policy = new_policy.clone();

        // 清除待处理信号(已在本轮进化中消费)
        self.pending_consensus_count = 0;
        self.pending_red_team_count = 0;

        // 步骤 7:发布事件(publish_blocking,零 await)
        self.publish_evolution_event_blocking(&new_policy, improvement);

        // 步骤 7b:发布进化触发事件(WS-4B 幽灵事件生产者)。
        // WHY 置于 GsoePolicyUpdated 之后:evolution 演化顺序语义上"策略更新"是主事件,
        // 触发通知为补充观测面,且保持既有 test_evolve_once_publishes_event 首事件契约。
        self.publish_evolution_triggered_blocking();

        debug!(
            generation = self.generation,
            improvement,
            old_mr = old_policy.mutation_rate,
            new_mr = new_policy.mutation_rate,
            "进化完成"
        );

        EvolutionResult {
            new_policy,
            improvement,
            generation: self.generation,
        }
    }

    /// 发布 GsoePolicyUpdated 事件(若已连接 EventBus,sync 版)
    fn publish_evolution_event_blocking(&self, new_policy: &EvolutionPolicy, improvement: f32) {
        if let Some(bus) = &self.event_bus {
            let event = NexusEvent::GsoePolicyUpdated {
                metadata: EventMetadata::new("gsoe-evolution"),
                generation: self.generation,
                improvement,
                new_mutation_rate: new_policy.mutation_rate,
                new_selection_pressure: new_policy.selection_pressure,
            };
            // WHY:publish 失败不应阻断进化流程,仅记录日志
            if let Err(e) = bus.publish_blocking(event) {
                tracing::warn!(error = %e, "发布 GsoePolicyUpdated 事件失败");
            }
        }
    }

    /// 发布 EvolutionTriggered 事件 — 进化触发通知(WS-4B 幽灵事件生产者,sync 版)
    ///
    /// `generation` 为下一进化步的世代号(当前已完代 + 1),`fitness` 置 0.0 占位
    /// (该通知在策略更新完成后续发,不携带采样前适应度)。Normal 级观测事件,
    /// 发布失败仅 warn 不阻断进化流程(与既有发布模式一致)。
    fn publish_evolution_triggered_blocking(&self) {
        if let Some(bus) = &self.event_bus {
            let event = NexusEvent::EvolutionTriggered {
                metadata: EventMetadata::new("gsoe-evolution"),
                generation: self.generation.saturating_add(1),
                fitness: 0.0,
            };
            if let Err(e) = bus.publish_blocking(event) {
                tracing::warn!(error = %e, "发布 EvolutionTriggered 事件失败");
            }
        }
    }
}
