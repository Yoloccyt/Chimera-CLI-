//! MAS 委托不变量契约：预留/释放、INV-7 准入、INV-9 环拒绝、失败补偿。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use chimera_mas::{
    AgentTask, AgentType, DelegationLedger, MasError, QualityLevel, RootOrchestrator,
    TaskComplexity,
};
use event_bus::EventBus;
use nexus_contracts::{Task, TaskStatus};

fn agent_task(id: &str, complexity: TaskComplexity) -> AgentTask {
    AgentTask::new(
        Task {
            task_id: id.into(),
            description: format!("task-{id}"),
            status: TaskStatus::Pending,
            dependencies: vec![],
        },
        complexity,
        1000,
        Duration::from_secs(60),
        QualityLevel::Standard,
    )
}

#[tokio::test]
async fn delegate_reserves_and_release_is_idempotent() {
    let orchestrator = RootOrchestrator::new(EventBus::new());
    let handles = orchestrator
        .delegate(agent_task("reserve-1", TaskComplexity::Simple))
        .await
        .unwrap();
    assert_eq!(handles.len(), 1);
    assert_eq!(orchestrator.delegation_ledger().active_count(), 1);
    let obs = orchestrator.observability();
    assert_eq!(obs.delegate_requests, 1);
    assert_eq!(obs.delegate_successes, 1);

    assert!(orchestrator.release_agent(&handles[0].agent_id));
    assert_eq!(orchestrator.delegation_ledger().active_count(), 0);
    assert!(!orchestrator.release_agent(&handles[0].agent_id));

    // 释放后同一 task id 可以重新委托（工厂注册也已清理）
    let again = orchestrator
        .delegate(agent_task("reserve-1", TaskComplexity::Simple))
        .await
        .unwrap();
    assert_eq!(again.len(), 1);
}

#[tokio::test]
async fn inv7_over_budget_is_denied_without_side_effects() {
    let ledger = Arc::new(DelegationLedger::with_max_memory_mb(0));
    let orchestrator =
        RootOrchestrator::new(EventBus::new()).with_delegation_ledger(Arc::clone(&ledger));

    let err = orchestrator
        .delegate(agent_task("over-budget", TaskComplexity::Simple))
        .await
        .unwrap_err();
    assert!(matches!(err, MasError::AdmissionGateDenied { .. }));
    assert_eq!(ledger.active_count(), 0);
    let obs = orchestrator.observability();
    assert_eq!(obs.admission_denials, 1);
    assert_eq!(obs.delegate_failures, 1);
}

#[tokio::test]
async fn inv9_cycle_is_denied() {
    let ledger = Arc::new(DelegationLedger::new());
    // 预置边：candidate(`cycle-1-sub-0`) -> parent(`cycle-1`)
    ledger
        .register(
            "cycle-1",
            Some("cycle-1-sub-0"),
            chimera_mas::ContextTier::L0,
            4,
        )
        .unwrap();
    let orchestrator =
        RootOrchestrator::new(EventBus::new()).with_delegation_ledger(Arc::clone(&ledger));

    let task = agent_task("cycle-1", TaskComplexity::Simple).with_parent("cycle-1");
    let err = orchestrator.delegate(task).await.unwrap_err();
    assert!(matches!(err, MasError::DelegationCycleDetected { .. }));
    assert_eq!(ledger.active_count(), 1, "拒绝不得新增预留");
    assert_eq!(orchestrator.observability().cycle_denials, 1);
}

#[tokio::test]
async fn partial_failure_compensates_created_agents() {
    let orchestrator = RootOrchestrator::new(EventBus::new());
    // 预先占用第二个子 agent id，使 Medium(2) 创建在第二个失败
    orchestrator
        .factory()
        .create_agent(AgentType::RootOrchestrator, "partial-1-sub-1")
        .unwrap();

    let err = orchestrator
        .delegate(agent_task("partial-1", TaskComplexity::Medium))
        .await
        .unwrap_err();
    assert!(matches!(err, MasError::AgentAlreadyExists { .. }));
    assert_eq!(
        orchestrator.delegation_ledger().active_count(),
        0,
        "部分失败必须释放全部预留"
    );
    // 第一个已创建 agent 必须被注销并可重建
    orchestrator
        .factory()
        .create_agent(AgentType::RootOrchestrator, "partial-1-sub-0")
        .unwrap();
    assert_eq!(orchestrator.observability().delegate_failures, 1);
}
