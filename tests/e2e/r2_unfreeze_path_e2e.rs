//! R2 解冻路径完整 E2E 验收
//!
//! 覆盖场景：
//! 1. 正常路径：7 属性全 Satisfied → 进化许可
//! 2. 违规路径：任一属性 Violated → 进化否决 + Critical 事件发布
//! 3. 证据不足路径：全 Skipped → 门禁失败（fail-closed）
//!
//! 验证点：
//! - EventBus 订阅者收到正确事件（Normal vs Critical）
//! - engine.generation 仅在许可时递增
//! - 旧策略始终保留（单调性不变量）

use event_bus::EventBus;
use gsoe_evolution::{EvolutionProposal, GsoeConfig, GsoeEvolutionEngine};
use nexus_contracts::spec::formal_props::{FormalEvidence, FormalPropertyId, VerificationResult};

/// 构建进化编排器测试夹具(简化版,不含后悔率采集)
///
/// WHY 无参:引擎/熔断器构造不消费总线(总线在 evolve 调用点注入),
/// 避免误导性的"装配需要 bus"假设。
fn build_orchestrator() -> (GsoeEvolutionEngine, decay_engine::ShadowModeCircuitBreaker) {
    (
        GsoeEvolutionEngine::try_new(GsoeConfig::default()).expect("默认配置应构造成功"),
        decay_engine::ShadowModeCircuitBreaker::new(),
    )
}

#[derive(Clone, Copy)]
enum Outcome {
    Satisfied,
    Violated,
    Skipped,
}

fn evidence(proposal: &EvolutionProposal, outcome: Outcome) -> FormalEvidence {
    FormalEvidence::from_results(
        proposal.binding().clone(),
        FormalPropertyId::ALL.into_iter().map(|property| {
            let result = match outcome {
                Outcome::Satisfied => VerificationResult::Satisfied {
                    samples_tested: 100,
                },
                Outcome::Skipped => VerificationResult::Skipped {
                    reason: "no data".into(),
                },
                Outcome::Violated if property == FormalPropertyId::DecayConsistency => {
                    VerificationResult::Violated {
                        counterexample: "检测到有向环".into(),
                        samples_tested: 10,
                    }
                }
                Outcome::Violated => VerificationResult::Satisfied {
                    samples_tested: 100,
                },
            };
            (property, result)
        }),
    )
}

#[tokio::test]
async fn e2e_r2_unfreeze_normal_path() {
    // 场景 1: 全 Skipped 证据不足以放行候选。
    let bus = EventBus::new();
    let (mut engine, mut breaker) = build_orchestrator();
    let proposal = engine.propose().expect("proposal");
    let result = engine
        .commit(
            proposal.clone(),
            evidence(&proposal, Outcome::Skipped),
            &mut breaker,
            Some(&bus),
        )
        .await;

    assert!(result.is_err(), "全 Skipped 应门禁失败（fail-closed）");
}

#[tokio::test]
async fn e2e_r2_unfreeze_violation_path() {
    // 场景 2: 违规路径 - decay-consistency 被违反
    let bus = EventBus::new();
    let (mut engine, mut breaker) = build_orchestrator();

    let proposal = engine.propose().expect("proposal");
    let result = engine
        .commit(
            proposal.clone(),
            evidence(&proposal, Outcome::Violated),
            &mut breaker,
            Some(&bus),
        )
        .await;

    assert!(result.is_err(), "违规应门禁失败");
}

#[tokio::test]
async fn e2e_r2_unfreeze_all_satisfied_path() {
    // 场景 3: 全 Satisfied 路径
    let bus = EventBus::new();
    let (mut engine, mut breaker) = build_orchestrator();

    let proposal = engine.propose().expect("proposal");
    let result = engine
        .commit(
            proposal.clone(),
            evidence(&proposal, Outcome::Satisfied),
            &mut breaker,
            Some(&bus),
        )
        .await;

    assert!(result.is_ok(), "全 Satisfied 应通过门禁");
    assert_eq!(engine.generation(), 1, "generation 应递增");
}

#[tokio::test]
async fn e2e_r2_unfreeze_rejection_preserves_state_inv042() {
    // INV-042 单调性不变量(W0-F1,ADR-L5-1):门禁否决后,
    // generation/current_policy 与进化前逐字段一致,且事件流不发布
    // GsoePolicyUpdated。修复前 evolve_once 先提交状态、门禁否决只 return
    // Err,引擎状态被污染;现改为"先提议、裁决通过才提交",否决路径
    // 零状态污染,无回滚义务。
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone());
    let mut breaker = decay_engine::ShadowModeCircuitBreaker::new();

    let policy_before = engine.current_policy().clone();
    let generation_before = engine.generation();

    let proposal = engine.propose().expect("proposal");
    let outcome = engine
        .commit(
            proposal.clone(),
            evidence(&proposal, Outcome::Violated),
            &mut breaker,
            Some(&bus),
        )
        .await;
    assert!(
        outcome.is_err(),
        "存在 Violated 属性应门禁失败(fail-closed)"
    );

    assert_eq!(
        engine.generation(),
        generation_before,
        "INV-042:否决后 generation 不得递增"
    );
    assert_eq!(
        engine.current_policy(),
        &policy_before,
        "INV-042:否决后 current_policy 逐字段保留"
    );

    // 否决路径允许发布 Critical 审计事件 FormalVerificationFailed(经参数 bus,
    // fail-closed 留痕);但提交路径的 GsoePolicyUpdated/EvolutionTriggered
    // 绝不发布。订阅先于引擎构造,逐个校验事件流内容。
    match rx.try_recv() {
        Ok(Some(event_bus::NexusEvent::FormalVerificationFailed {
            property,
            generation,
            ..
        })) => {
            assert_eq!(property, "formal_property_violated");
            assert_eq!(generation, generation_before, "事件世代号应为否决前世代");
        }
        other => panic!("否决路径应仅发布 FormalVerificationFailed,实际收到: {other:?}"),
    }
    match rx.try_recv() {
        Ok(None) => {}
        other => panic!("否决路径不应发布第二个事件,实际收到: {other:?}"),
    }
}
