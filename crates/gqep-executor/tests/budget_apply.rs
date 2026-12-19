//! A9 Apply 共享预算：三面共用同一总池，饱和显式 Overloaded，且不无限排队。

#![allow(clippy::unwrap_used, clippy::expect_used)]
#![forbid(unsafe_code)]

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use event_bus::EventBus;
use gqep_executor::config::GqepConfig;
use gqep_executor::gatherer::GqepExecutor;
use gqep_executor::tool_plane::{
    BoundedToolScheduler, BudgetArbiter, BudgetLayer, BudgetMode, SchedulerLimits, ToolDescriptor,
    ToolError, ToolInvocation, ToolOrigin, ToolPriority, ToolRuntimeConfig, ToolScheduler,
};
use gqep_executor::toolplan_runner::{
    PlanGuards, PlanRunError, PlanRunOptions, PlanRunner, ToolExecutor,
};
use gqep_executor::{GqepError, GqepFuture};
use nexus_contracts::tool_plan::{PlanError, SideEffectDecl, ToolNode, ToolOp, ToolPlan};
use tokio_util::sync::CancellationToken;

fn apply_arbiter(total: usize) -> Arc<BudgetArbiter> {
    Arc::new(BudgetArbiter::new_with_mode(
        NonZeroUsize::new(total).unwrap(),
        BudgetMode::Apply,
    ))
}

fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        name: "probe.t".into(),
        provider: "probe".into(),
        description: "budget probe".into(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 5_000,
        max_concurrency: 8,

        max_rps: 0,
        max_burst: 0,
        tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
        // 预算夹具不访问资源；空声明使共享预算成为唯一并发约束。
        access: nexus_contracts::spec::tool_access::AccessSet::default(),
        input_schema: None,
    }
}

fn invocation() -> ToolInvocation {
    ToolInvocation {
        call_id: "apply".into(),
        tool: "probe.t".into(),
        args_json: "{}".into(),
        timeout_ms: None,
        priority: ToolPriority::Normal,
        origin: ToolOrigin::Cli,
        quest_id: None,
        task_id: None,
        approved: true,
    }
}

#[tokio::test]
async fn apply_saturation_is_overloaded_on_tool_plane_and_plan_runner() {
    let arbiter = apply_arbiter(1);
    let held = arbiter.try_acquire(BudgetLayer::Gather).unwrap();
    let scheduler =
        Arc::new(BoundedToolScheduler::new(8, 8, 64, 8).with_arbiter(Some(Arc::clone(&arbiter))));
    let desc = descriptor();
    let inv = invocation();
    let cancel = CancellationToken::new();
    assert!(matches!(
        scheduler.acquire(&inv, &desc, &cancel).await,
        Err(ToolError::Overloaded { .. })
    ));

    struct Never;
    #[async_trait]
    impl ToolExecutor for Never {
        async fn execute(&self, _tool: &str, _args: &str) -> Result<String, String> {
            panic!("saturated plan must not invoke its executor");
        }
    }
    let plan = ToolPlan {
        id: "saturated".into(),
        nodes: vec![ToolNode {
            id: "n0".into(),
            op: ToolOp::ToolCall,
            tool_name: Some("probe.t".into()),
            args_json: Some("{}".into()),
            field: None,
            predicate: None,
            side_effect: Some(SideEffectDecl::ReadOnly),
        }],
        edges: Vec::new(),
    };
    let runner = PlanRunner::new(Box::new(Never), PlanGuards::default())
        .with_arbiter(Some(Arc::clone(&arbiter)));
    assert!(matches!(
        runner.run_with(&plan, &PlanRunOptions::default()).await,
        Err(PlanRunError::Overloaded { .. })
    ));
    assert_eq!(arbiter.snapshot().issued, 1);
    drop(held);
}

#[tokio::test]
async fn gather_apply_rejects_without_polling_source_and_never_exceeds_total() {
    let arbiter = apply_arbiter(1);
    let held = arbiter.try_acquire(BudgetLayer::ToolPlane).unwrap();
    let executor = GqepExecutor::new(GqepConfig::default(), EventBus::new())
        .with_arbiter(Some(Arc::clone(&arbiter)));
    let entered = Arc::new(AtomicUsize::new(0));
    let mut futures: Vec<GqepFuture<String>> = Vec::new();
    for _ in 0..8 {
        let entered = Arc::clone(&entered);
        futures.push(Box::pin(async move {
            entered.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5)).await;
            Ok("done".to_string())
        }));
    }
    let result = tokio::time::timeout(Duration::from_secs(1), executor.gather(futures))
        .await
        .expect("saturation must not queue indefinitely");
    assert_eq!(result.total, 8);
    assert_eq!(result.succeeded, 0);
    assert_eq!(result.failed, 8);
    assert_eq!(
        entered.load(Ordering::SeqCst),
        0,
        "rejected source must stay unpolled"
    );
    assert!(result
        .errors
        .iter()
        .all(|error| matches!(error, GqepError::Overloaded { .. })));
    assert_eq!(arbiter.snapshot().issued, 1);
    drop(held);

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut futures: Vec<GqepFuture<String>> = Vec::new();
    for _ in 0..8 {
        let active = Arc::clone(&active);
        let peak = Arc::clone(&peak);
        futures.push(Box::pin(async move {
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5)).await;
            active.fetch_sub(1, Ordering::SeqCst);
            Ok("done".to_string())
        }));
    }
    let result = executor.gather(futures).await;
    assert_eq!(result.total, 8);
    assert_eq!(result.succeeded + result.failed, 8);
    assert!(
        peak.load(Ordering::SeqCst) <= 1,
        "provider source peak exceeds shared total"
    );
    assert_eq!(arbiter.snapshot().issued, 0);
}

#[test]
fn scheduler_limits_are_the_single_runtime_lane_source() {
    let limits = SchedulerLimits {
        interactive_inflight: 3,
        background_inflight: 7,
        max_waiters: 11,
        max_provider_inflight: 5,
    };
    let scheduler = BoundedToolScheduler::from_limits(limits);
    let cfg = ToolRuntimeConfig::default();
    assert_eq!(scheduler.snapshot().interactive_in_flight, 0);
    assert_eq!(cfg.default_timeout_ms, 30_000);
}

struct ManagedExecutor {
    arbiter: Arc<BudgetArbiter>,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolExecutor for ManagedExecutor {
    async fn execute(&self, _tool: &str, _args: &str) -> Result<String, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let _underlying = self
            .arbiter
            .try_acquire(BudgetLayer::ToolPlane)
            .ok_or("underlying plane was double charged")?;
        Ok("{}".into())
    }

    fn manages_shared_budget(&self, arbiter: &Arc<BudgetArbiter>) -> bool {
        Arc::ptr_eq(&self.arbiter, arbiter)
    }
}

fn one_call_plan() -> ToolPlan {
    ToolPlan {
        id: "managed".into(),
        nodes: vec![ToolNode {
            id: "n0".into(),
            op: ToolOp::ToolCall,
            tool_name: Some("probe.t".into()),
            args_json: Some("{}".into()),
            field: None,
            predicate: None,
            side_effect: Some(SideEffectDecl::ReadOnly),
        }],
        edges: Vec::new(),
    }
}

#[tokio::test]
async fn plan_runner_does_not_double_charge_a_managed_tool_plane() {
    let arbiter = apply_arbiter(1);
    let calls = Arc::new(AtomicUsize::new(0));
    let runner = PlanRunner::new(
        Box::new(ManagedExecutor {
            arbiter: Arc::clone(&arbiter),
            calls: Arc::clone(&calls),
        }),
        PlanGuards::default(),
    )
    .with_arbiter(Some(Arc::clone(&arbiter)));
    let result = runner
        .run_with(&one_call_plan(), &PlanRunOptions::default())
        .await;
    assert!(
        result.is_ok(),
        "managed plane must retain its own permit: {result:?}"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(arbiter.snapshot().issued, 0);
}

#[tokio::test]
async fn apply_rejects_legacy_kernel_instead_of_bypassing_budget() {
    let arbiter = apply_arbiter(1);
    let calls = Arc::new(AtomicUsize::new(0));
    let runner = PlanRunner::new(
        Box::new(ManagedExecutor {
            arbiter: Arc::clone(&arbiter),
            calls: Arc::clone(&calls),
        }),
        PlanGuards::default(),
    )
    .with_arbiter(Some(arbiter));
    let previous = std::env::var_os("CHIMERA_PLAN_KERNEL");
    std::env::set_var("CHIMERA_PLAN_KERNEL", "legacy");
    let result = runner.run(&one_call_plan()).await;
    match previous {
        Some(value) => std::env::set_var("CHIMERA_PLAN_KERNEL", value),
        None => std::env::remove_var("CHIMERA_PLAN_KERNEL"),
    }
    assert!(matches!(result, Err(PlanError::IncompleteToolCall(_))));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
