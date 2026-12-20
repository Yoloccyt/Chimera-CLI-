#![cfg(feature = "r2_unfreeze")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::Path;

use chimera_cli::composition::{
    EvolutionFeedbackPlane, EvolutionOrchestrator, RuntimeFormalEvidenceCollector,
};
use chimera_cli::{Cli, Commands};
use clap::Parser;
use decay_engine::ShadowModeCircuitBreaker;
use event_bus::EventBus;
use gsoe_evolution::rtl_shadow::{CandidateKind, ContextSignature, FeedbackSignal};
use gsoe_evolution::{
    Checkpoint, ExternalHarnessDescriptor, ExternalStep, GsoeConfig, GsoeEvolutionEngine,
    ImprovementRequirements, MockCiGate, PreserveDecision,
};

fn descriptor() -> ExternalHarnessDescriptor {
    ExternalHarnessDescriptor {
        source: "test-harness".into(),
        name: "gated-surface-test".into(),
        version: 1,
        steps: vec![ExternalStep {
            name: "execute".into(),
            actors: vec!["worker".into()],
            guard: None,
        }],
        invariants: Vec::new(),
    }
}

#[tokio::test]
async fn orchestrator_wires_all_gated_stages_and_keeps_strict_gate_closed() {
    let bus = EventBus::new();
    let mut orchestrator = EvolutionOrchestrator::new(
        GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone()),
        ShadowModeCircuitBreaker::with_event_bus(bus.clone()),
        bus,
        std::sync::Arc::new(RuntimeFormalEvidenceCollector::new()),
        // Task 7(D-20):注入共享路由器(测试隔离实例),不再自建无 CardQuery 的第二实例。
        EvolutionFeedbackPlane::for_test().router,
    );

    assert_eq!(orchestrator.register_descriptor(descriptor()).unwrap(), 1);
    for _ in 0..4 {
        assert!(!orchestrator.record_ci_regression());
    }
    assert!(orchestrator.record_ci_regression());

    assert_eq!(
        orchestrator
            .preserve_checkpoint(Checkpoint::new("evolve", 0.8, "candidate-1"))
            .expect("有限分数 checkpoint 应评估成功"),
        PreserveDecision::KeepAsBest
    );

    let (_, epts_status) = orchestrator.run_epts(&[], 1);
    assert!(epts_status.is_paused());
    orchestrator.record_rtl_feedback(
        ContextSignature::new("code-review", "execute"),
        CandidateKind::RoutePreference,
        FeedbackSignal::TestPassed,
    );
    assert_eq!(orchestrator.rtl_shadow_rows().len(), 1);
    let operator = orchestrator
        .run_operator(gsoe_evolution::OperatorContext {
            task_id: "task-1".into(),
            task_type: "code_gen".into(),
            parent_card: None,
            error_signature: None,
            requirements: "draft a function".into(),
            code: None,
            card_query: None,
        })
        .await
        .unwrap();
    assert_eq!(operator.operator, nexus_contracts::AtomicOperator::Draft);

    let spec = gsoe_evolution::MetaAgentAdapter::adapt(&descriptor()).unwrap();
    let verdict = orchestrator
        .run_aegis(
            &[],
            spec,
            &MockCiGate::with_passing_result(),
            Path::new("."),
        )
        .await
        .unwrap();
    assert!(verdict.accepted.is_none());

    let tmp = tempfile::tempdir().unwrap();
    let improvement = orchestrator
        .run_self_improvement(
            &ImprovementRequirements::new("rust", 0.0, 0),
            &MockCiGate::with_passing_result(),
            tmp.path(),
        )
        .await;
    assert_eq!(improvement.iterations, 0);

    assert!(
        orchestrator.step().await.is_err(),
        "真实观测不足时 strict formal gate 必须 fail-closed"
    );
}

#[tokio::test]
async fn evolve_command_executes_real_request() {
    let tmp = tempfile::tempdir().unwrap();
    let request_path = tmp.path().join("evolve.json");
    let request = serde_json::json!({
        "descriptor": descriptor(),
        "ci_results": [false, false, false, false, false],
        "checkpoint": {"task_type": "evolve", "score": 0.8, "metadata": "candidate-1"},
        "epts": {"trajectories": [], "per_template": 1},
        "rtl_feedback": [{
            "task_type": "code-review",
            "phase": "execute",
            "candidate": "route-preference",
            "signal": "test-passed"
        }],
        "operator": {
            "task_id": "task-1",
            "task_type": "code_gen",
            "requirements": "draft a function",
            "code": null
        }
    });
    std::fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_chimera"))
        .args([
            "evolve",
            "--request",
            request_path.to_str().unwrap(),
            "--json",
        ])
        // WHY: GSOE 状态库默认落在 ~/.chimera/gsoe/state.db（跨运行共享）；
        // 不隔离时第二次起 spec 注册必报 VersionConflict（2026-12-01 遗留的
        // gated-surface-test v1 即为此因）。用 CHIMERA_GSOE_STATE_DB 封闭到 tempdir。
        .env(
            gsoe_evolution::STATE_DB_PATH_ENV,
            tmp.path().join("gsoe-state.db"),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "evolve 应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("registered_version"));
    assert!(stdout.contains("KeepAsBest"));
    assert!(stdout.contains("epts_paused"));
    assert!(stdout.contains("rtl_rows"));
    assert!(stdout.contains("operator_result"));
}

#[test]
fn evolve_command_accepts_request_file() {
    let cli = Cli::try_parse_from(["chimera", "evolve", "--request", "request.json"])
        .expect("evolve 命令应可解析");
    assert!(matches!(
        cli.command,
        Some(Commands::Evolve { request }) if request.as_path() == Path::new("request.json")
    ));
}

#[tokio::test]
async fn orchestrator_uses_injected_shared_router_without_second_instance() {
    // Task 7 / D-20 装配一致性:编排器持有组合根注入的共享路由器实例——
    // evolve 命令路径与 experience_loop 的卡片反馈/订阅反馈由此天然一致,
    // 杜绝"同名不同装配"的两个 EvolutionOperatorRouter。
    let plane = EvolutionFeedbackPlane::for_test();
    let router = plane.router.clone();
    let bus = EventBus::new();
    let orchestrator = EvolutionOrchestrator::new(
        GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone()),
        ShadowModeCircuitBreaker::with_event_bus(bus.clone()),
        bus,
        std::sync::Arc::new(RuntimeFormalEvidenceCollector::new()),
        router,
    );
    assert!(
        std::sync::Arc::ptr_eq(&plane.router, orchestrator.operator_router()),
        "D-20: 编排器必须持有注入的共享路由器,不得自建第二实例"
    );

    // run_operator 两段式锁内选择 + 锁外执行;空历史上 ThreeFactor 首选择 Draft,
    // 与旧裸 router 的 execute 成功路径语义一致。
    let result = orchestrator
        .run_operator(gsoe_evolution::OperatorContext {
            task_id: "task-1".into(),
            task_type: "code_gen".into(),
            parent_card: None,
            error_signature: None,
            requirements: "draft a function".into(),
            code: None,
            card_query: None,
        })
        .await
        .expect("run_operator 应成功");
    assert_eq!(result.operator, nexus_contracts::AtomicOperator::Draft);
    assert_eq!(
        result.execution_status,
        nexus_contracts::ExecutionStatus::Success
    );
}
