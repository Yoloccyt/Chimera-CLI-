//! W8 Agent 所有权端到端契约：状态查询、取消保留、终态清理、monitor 关闭与显式 runner。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use chimera_mas::agent::lifecycle::LifecycleState;
use chimera_mas::delegation::{AgentRunner, DelegationExecutor};
use chimera_mas::orchestrator::RootOrchestrator;
use chimera_mas::{AgentTask, MasError, QualityLevel, TaskComplexity};
use event_bus::EventBus;
use futures::future::BoxFuture;
use nexus_contracts::{Task, TaskStatus};

fn task(task_id: &str) -> AgentTask {
    AgentTask::new(
        Task {
            task_id: task_id.into(),
            description: "runtime e2e".into(),
            status: TaskStatus::Pending,
            dependencies: vec![],
        },
        TaskComplexity::Simple,
        100,
        Duration::from_secs(5),
        QualityLevel::Standard,
    )
}

struct RecordingRunner;

impl AgentRunner for RecordingRunner {
    fn run(&self, task: AgentTask) -> BoxFuture<'static, Result<String, String>> {
        Box::pin(async move { Ok(format!("runner-done-{}", task.inner.task_id)) })
    }
}

#[tokio::test]
async fn spawn_start_complete_and_drain_terminal() {
    let orchestrator = RootOrchestrator::new(EventBus::new());
    let handles = orchestrator
        .delegate(task("t-state"))
        .await
        .expect("delegate 应成功");
    let agent_id = handles[0].agent_id.clone();
    assert_eq!(orchestrator.agent_count(), 1);
    assert_eq!(
        orchestrator.agent_snapshots(),
        vec![(agent_id.clone(), LifecycleState::Idle)]
    );

    orchestrator.start_agent(&agent_id).unwrap();
    assert_eq!(
        orchestrator.agent_state(&agent_id),
        Some(LifecycleState::Running)
    );
    orchestrator.complete_agent(&agent_id).unwrap();
    assert_eq!(
        orchestrator.agent_state(&agent_id),
        Some(LifecycleState::Completed)
    );
    assert_eq!(orchestrator.drain_terminal_agents(), 1);
    assert_eq!(orchestrator.agent_count(), 0);
}

#[tokio::test]
async fn cancel_is_queryable_before_terminal_cleanup() {
    let orchestrator = RootOrchestrator::new(EventBus::new());
    let handles = orchestrator
        .delegate(task("t-cancel"))
        .await
        .expect("delegate 应成功");
    let agent_id = handles[0].agent_id.clone();

    orchestrator.cancel_agent(&agent_id).unwrap();
    assert_eq!(
        orchestrator.agent_state(&agent_id),
        Some(LifecycleState::Terminated)
    );
    assert_eq!(orchestrator.agent_count(), 1, "取消后保留以便查询");
    assert_eq!(orchestrator.drain_terminal_agents(), 1);
    assert_eq!(orchestrator.agent_count(), 0);
}

#[tokio::test]
async fn monitor_shutdown_is_observable() {
    let orchestrator = RootOrchestrator::new(EventBus::new());
    let handle = orchestrator.monitor().await.expect("monitor 应启动");
    orchestrator.shutdown_monitor();
    let joined = tokio::time::timeout(Duration::from_secs(1), handle).await;
    assert!(joined.is_ok(), "monitor 应响应取消并退出");
}

#[tokio::test]
async fn explicit_runner_port_drives_delegation() {
    let bus = EventBus::new();
    let executor = DelegationExecutor::with_required_runner(
        bus,
        Duration::from_secs(5),
        Arc::new(RecordingRunner),
    );
    let results = executor
        .execute_delegation("parent", vec![task("t-runner")])
        .await
        .expect("显式 runner 应执行成功");
    assert_eq!(results.len(), 1);
    assert!(results[0].success);
    assert!(results[0].summary.contains("runner-done-t-runner"));
}

#[tokio::test]
async fn missing_runner_returns_runner_not_configured() {
    let executor = DelegationExecutor::unconfigured(EventBus::new(), Duration::from_secs(5));
    let error = executor
        .execute_delegation("parent", vec![task("t-missing-runner")])
        .await
        .expect_err("未注入 runner 不得默认成功");
    assert!(matches!(error, MasError::RunnerNotConfigured));
}
