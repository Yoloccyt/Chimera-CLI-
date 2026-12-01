//! GSOE guarded commit 契约测试 — 门禁拒绝与调用方取消时的 all-or-nothing 语义
//!
//! 目标语义（L5 重构计划 Task 5 的失败边界）：
//! 1. mock `FormalEvidenceCollector` 返回 Skipped / Violated 证据时，Strict 门
//!    必须拒绝提交，策略、世代、待处理信号三者保持不变，且只发布拒绝侧
//!    审计事件（FormalVerificationFailed），绝不发布 GsoePolicyUpdated；
//! 2. 调用方在提交过程中取消（commit future 被 abort / drop）时，不得产生
//!    「状态已变更但事件未发布」的半提交：要么完整提交（状态 + 事件），
//!    要么完全不发生。
//!
//! # 接缝与已知限制（诚实声明）
//! - mock collector 经 gsoe-evolution 公开 trait `FormalEvidenceCollector` 实现，
//!   按组合根 `EvolutionOrchestrator::step()` 的同序协议驱动
//!   propose → collect → commit（engine.rs evolve_once / composition.rs step）。
//!   orchestrator 本体位于 chimera-cli 且被 `#[cfg(feature = "r2_unfreeze")]`
//!   门控，本测试不跨 crate 引用（依赖铁律：测试代码亦不引入新依赖边）。
//! - 「状态变更后、事件发布前」的字面取消窗口当前**不可达**：
//!   `EventBus::publish` 为 `#[allow(clippy::unused_async)]` 纯同步投递，
//!   `commit_evolution` 内状态变更到返回之间不存在真实挂起点，一次 poll
//!   即完成。故取消语义以「取消早于启动 / 完整提交」两臂固化 all-or-nothing
//!   结构锁。注意：三个臂没有一个执行「poll 越过首个 await 后取消」——
//!   若未来 publish 引入真实 await（如跨进程投递）使取消窗口复活，本测试
//!   **不会**自动转为红灯报警；届时须补「poll 越过首个 await 后取消」臂
//!   （repo-wiki 写取消契约测试的 `Waker::noop` 手动 poll 技术可直接迁移）。

#![allow(clippy::expect_used, clippy::unwrap_used)]

use decay_engine::ShadowModeCircuitBreaker;
use event_bus::{EventBus, NexusEvent};
use gsoe_evolution::formal_gate::FormalEvidenceCollector;
use gsoe_evolution::types::EvolutionPolicy;
use gsoe_evolution::{GsoeConfig, GsoeError, GsoeEvolutionEngine};
use nexus_contracts::spec::formal_props::{
    EvidenceBinding, FormalEvidence, FormalPropertyId, SignalCounts, VerificationResult,
};

/// mock 证据裁决：Skipped = 七属性全未验证；Violated = DecayConsistency 违规；
/// Satisfied = 七属性全通过（all-or-nothing「全」臂的完整提交参照）。
#[derive(Clone, Copy)]
enum Verdict {
    Skipped,
    Violated,
    Satisfied,
}

struct MockCollector {
    verdict: Verdict,
}

impl MockCollector {
    const fn skipped() -> Self {
        Self {
            verdict: Verdict::Skipped,
        }
    }
    const fn violated() -> Self {
        Self {
            verdict: Verdict::Violated,
        }
    }
    const fn satisfied() -> Self {
        Self {
            verdict: Verdict::Satisfied,
        }
    }
}

impl FormalEvidenceCollector for MockCollector {
    fn collect(
        &self,
        binding: &EvidenceBinding,
        _candidate: &EvolutionPolicy,
    ) -> Result<FormalEvidence, GsoeError> {
        let results = FormalPropertyId::ALL.into_iter().map(|property| {
            let result = match self.verdict {
                Verdict::Satisfied => VerificationResult::Satisfied { samples_tested: 8 },
                Verdict::Skipped => VerificationResult::Skipped {
                    reason: "mock collector: 观测管道未接入".to_string(),
                },
                Verdict::Violated if property == FormalPropertyId::DecayConsistency => {
                    VerificationResult::Violated {
                        counterexample: "mock collector: 衰减单调性违规".to_string(),
                        samples_tested: 4,
                    }
                }
                Verdict::Violated => VerificationResult::Satisfied { samples_tested: 8 },
            };
            (property, result)
        });
        Ok(FormalEvidence::from_results(binding.clone(), results))
    }
}

/// 复现组合根 `EvolutionOrchestrator::step()` 的 propose → collect → commit
/// 同序协议：gsoe 侧能注入 mock collector 的公开接缝就是这一调用序列本身。
async fn guarded_step(
    engine: &mut GsoeEvolutionEngine,
    collector: &MockCollector,
    breaker: &mut ShadowModeCircuitBreaker,
    bus: Option<&EventBus>,
) -> Result<gsoe_evolution::types::EvolutionResult, GsoeError> {
    let proposal = engine.propose()?;
    let evidence = collector.collect(proposal.binding(), proposal.new_policy())?;
    engine.commit(proposal, evidence, breaker, bus).await
}

#[tokio::test]
async fn skipped_evidence_is_rejected_without_state_drift() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone());
    engine.handle_consensus_reached();
    engine.handle_red_team_audit();
    let policy = engine.current_policy().clone();
    let signals: SignalCounts = engine.signal_counts();
    let mut breaker = ShadowModeCircuitBreaker::new();

    let result = guarded_step(
        &mut engine,
        &MockCollector::skipped(),
        &mut breaker,
        Some(&bus),
    )
    .await;

    assert!(
        matches!(result, Err(GsoeError::FormalVerificationRejected { .. })),
        "Skipped 证据在 Strict 门下必须拒绝提交"
    );
    assert_eq!(engine.generation(), 0, "拒绝提交不得推进世代");
    assert_eq!(engine.current_policy(), &policy, "拒绝提交不得变更策略");
    assert_eq!(
        engine.signal_counts(),
        signals,
        "拒绝提交不得消费待处理信号（信号只在成功提交时清除）"
    );
    // 拒绝侧必须留痕审计事件，且不得出现任何提交侧事件。
    let mut events = Vec::new();
    while let Ok(Some(event)) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events
            .iter()
            .any(|event| matches!(event, NexusEvent::FormalVerificationFailed { .. })),
        "拒绝提交必须发布 FormalVerificationFailed 留痕: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, NexusEvent::GsoePolicyUpdated { .. })),
        "拒绝提交不得发布 GsoePolicyUpdated: {events:?}"
    );
}

#[tokio::test]
async fn violated_evidence_is_rejected_without_state_drift() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone());
    engine.handle_red_team_audit();
    let policy = engine.current_policy().clone();
    let signals: SignalCounts = engine.signal_counts();
    let mut breaker = ShadowModeCircuitBreaker::new();

    let result = guarded_step(
        &mut engine,
        &MockCollector::violated(),
        &mut breaker,
        Some(&bus),
    )
    .await;

    assert!(
        matches!(result, Err(GsoeError::FormalVerificationRejected { .. })),
        "Violated 证据必须拒绝提交"
    );
    assert_eq!(engine.generation(), 0, "拒绝提交不得推进世代");
    assert_eq!(engine.current_policy(), &policy, "拒绝提交不得变更策略");
    assert_eq!(
        engine.signal_counts(),
        signals,
        "拒绝提交不得消费待处理信号"
    );
    let mut events = Vec::new();
    while let Ok(Some(event)) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events
            .iter()
            .any(|event| matches!(event, NexusEvent::FormalVerificationFailed { .. })),
        "拒绝提交必须发布 FormalVerificationFailed 留痕: {events:?}"
    );
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, NexusEvent::GsoePolicyUpdated { .. })),
        "拒绝提交不得发布 GsoePolicyUpdated: {events:?}"
    );
}

#[tokio::test]
async fn cancelled_commit_future_is_all_or_nothing() {
    // 臂 1：future 创建后从未 poll（调用方在引擎运行任何语句之前取消）。
    {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone());
        let mut breaker = ShadowModeCircuitBreaker::new();
        let collector = MockCollector::satisfied();
        let proposal = engine.propose().expect("生成提议失败");
        let evidence = collector
            .collect(proposal.binding(), proposal.new_policy())
            .expect("采集证据失败");
        let commit_fut = engine.commit(proposal, evidence, &mut breaker, Some(&bus));
        drop(commit_fut);
        assert_eq!(engine.generation(), 0, "取消的提交不得推进世代");
        // 臂 1 的 subscribe 在引擎构造之前，广播接收者覆盖全部可能发布时点；
        // 取消臂预期零事件，单发探测足够（任一事件即违契约，直接 panic）。
        if let Ok(Some(event)) = rx.try_recv() {
            panic!("取消的提交不得发布任何事件: {event:?}");
        }
    }

    // 臂 2：spawn 后、任务被 poll 之前 abort（任务从未运行，不得有可观察副作用）。
    {
        let bus = EventBus::new();
        // subscribe 必须先于 spawn：tokio broadcast 新接收者看不到订阅前的消息，
        // 放在 abort 之后订阅会让「取消不得发布事件」检查恒不可达（评审 Important-2）。
        let mut rx = bus.subscribe();
        let task = tokio::spawn({
            let bus = bus.clone();
            async move {
                let mut engine =
                    GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone());
                let mut breaker = ShadowModeCircuitBreaker::new();
                let collector = MockCollector::satisfied();
                let proposal = engine.propose().expect("生成提议失败");
                let evidence = collector
                    .collect(proposal.binding(), proposal.new_policy())
                    .expect("采集证据失败");
                engine
                    .commit(proposal, evidence, &mut breaker, Some(&bus))
                    .await
                    .expect("提交失败");
            }
        });
        task.abort();
        assert!(
            task.await
                .expect_err("abort 后任务必须以取消错误完成")
                .is_cancelled(),
            "abort 必须呈现为 cancelled JoinError"
        );
        // 引擎已随任务销毁；可观察面只剩总线：取消不得发布任何事件
        // （subscribe 已先于 spawn 建立，覆盖任务全部可能发布时点）。
        if let Ok(Some(event)) = rx.try_recv() {
            panic!("取消的提交不得发布任何事件: {event:?}");
        }
    }

    // 臂 3（「全」臂参照）：完整提交时状态与事件必须同时成立——
    // GsoePolicyUpdated 先于 EvolutionTriggered（engine.rs 既有顺序契约）。
    {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone());
        let mut breaker = ShadowModeCircuitBreaker::new();

        let result = guarded_step(
            &mut engine,
            &MockCollector::satisfied(),
            &mut breaker,
            Some(&bus),
        )
        .await
        .expect("完整提交应成功");
        assert_eq!(result.generation, 1, "完整提交必须推进世代");
        assert_eq!(engine.generation(), 1);
        match rx.try_recv() {
            Ok(Some(NexusEvent::GsoePolicyUpdated { .. })) => {}
            other => panic!("完整提交的第一条事件必须是 GsoePolicyUpdated: {other:?}"),
        }
        match rx.try_recv() {
            Ok(Some(NexusEvent::EvolutionTriggered { .. })) => {}
            other => panic!("完整提交的第二条事件必须是 EvolutionTriggered: {other:?}"),
        }
    }
}
