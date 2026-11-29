//! A12 runtime resource-aware admission contract.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gqep_executor::tool_plane::{
    BoundedToolScheduler, BudgetArbiter, BudgetMode, ToolDescriptor, ToolError, ToolInvocation,
    ToolOrigin, ToolPriority, ToolProvider, ToolRegistry, ToolRuntime, ToolRuntimeConfig,
};
use nexus_contracts::spec::tool_access::{AccessSet, ResourceRef};
use nexus_contracts::tool_plan::SideEffectDecl;
use seccore::execpolicy::{ExecPolicy, PolicyAction};
use tokio_util::sync::CancellationToken;

struct Probe {
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolProvider for Probe {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![
            ToolDescriptor {
                name: "probe.read".into(),
                provider: "probe".into(),
                description: "read".into(),
                side_effect: SideEffectDecl::ReadOnly,
                timeout_ms: 1000,
                max_concurrency: 8,
                max_rps: 0,
                max_burst: 0,
                tool_class: gqep_executor::tool_plane::ToolClass::Io,
                access: AccessSet::default().with_read(ResourceRef::path("repo/shared")),
                input_schema: None,
            },
            ToolDescriptor {
                name: "probe.write".into(),
                provider: "probe".into(),
                description: "write".into(),
                side_effect: SideEffectDecl::Write,
                timeout_ms: 1000,
                max_concurrency: 8,
                max_rps: 0,
                max_burst: 0,
                tool_class: gqep_executor::tool_plane::ToolClass::Io,
                access: AccessSet::default().with_write(ResourceRef::path("repo/shared")),
                input_schema: None,
            },
            ToolDescriptor {
                name: "probe.dynamic.read".into(),
                provider: "probe".into(),
                description: "argument-aware read".into(),
                side_effect: SideEffectDecl::ReadOnly,
                timeout_ms: 1000,
                max_concurrency: 8,
                max_rps: 0,
                max_burst: 0,
                tool_class: gqep_executor::tool_plane::ToolClass::Io,
                access: AccessSet::unknown(),
                input_schema: None,
            },
            ToolDescriptor {
                name: "probe.dynamic.write".into(),
                provider: "probe".into(),
                description: "argument-aware write".into(),
                side_effect: SideEffectDecl::Write,
                timeout_ms: 1000,
                max_concurrency: 8,
                max_rps: 0,
                max_burst: 0,
                tool_class: gqep_executor::tool_plane::ToolClass::Io,
                access: AccessSet::unknown(),
                input_schema: None,
            },
            ToolDescriptor {
                name: "probe.exclusive".into(),
                provider: "probe".into(),
                description: "exclusive".into(),
                side_effect: SideEffectDecl::Write,
                timeout_ms: 1000,
                max_concurrency: 8,
                max_rps: 0,
                max_burst: 0,
                tool_class: gqep_executor::tool_plane::ToolClass::Exclusive,
                access: AccessSet::default(),
                input_schema: None,
            },
        ]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(active, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok("ok".into())
    }
}

fn runtime(active: Arc<AtomicUsize>, peak: Arc<AtomicUsize>) -> ToolRuntime {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(Probe { active, peak })).unwrap();
    ToolRuntime::new(
        Arc::new(registry),
        Arc::new(ExecPolicy::with_default_action(PolicyAction::Allow)),
        Arc::new(BoundedToolScheduler::new(8, 8, 64, 8)),
        ToolRuntimeConfig::default(),
    )
}

fn invocation(tool: &str, id: &str) -> ToolInvocation {
    ToolInvocation {
        call_id: id.into(),
        tool: tool.into(),
        args_json: "{}".into(),
        timeout_ms: None,
        priority: ToolPriority::Normal,
        origin: ToolOrigin::Cli,
        quest_id: None,
        task_id: None,
        approved: true,
    }
}

fn invocation_with_path(tool: &str, id: &str, path: &str) -> ToolInvocation {
    ToolInvocation {
        args_json: format!(r#"{{"path":"{path}"}}"#),
        ..invocation(tool, id)
    }
}

#[tokio::test]
async fn metrics_snapshot_exposes_the_installed_shared_arbiter() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry
        .register(Arc::new(Probe {
            active: Arc::clone(&active),
            peak: Arc::clone(&peak),
        }))
        .unwrap();
    let arbiter = Arc::new(BudgetArbiter::new_with_mode(
        std::num::NonZeroUsize::new(3).unwrap(),
        BudgetMode::Apply,
    ));
    let scheduler = BoundedToolScheduler::new(2, 2, 8, 2).with_arbiter(Some(arbiter));
    let rt = ToolRuntime::new(
        Arc::new(registry),
        Arc::new(ExecPolicy::with_default_action(PolicyAction::Allow)),
        Arc::new(scheduler),
        ToolRuntimeConfig::default(),
    );
    let before = rt
        .metrics()
        .arbiter
        .expect("installed arbiter must be observable");
    assert_eq!(before.total, 3);
    assert_eq!(before.attempts_total, [0, 0, 0]);

    let outcome = rt
        .invoke(invocation("probe.read", "m1"), &CancellationToken::new())
        .await;
    assert!(outcome.status.is_ok());
    let snapshot = rt
        .metrics()
        .arbiter
        .expect("installed arbiter must be observable");
    assert_eq!(snapshot.total, 3);
    assert_eq!(snapshot.issued, 0);
    assert_eq!(snapshot.attempts_total[1], 1);
    assert_eq!(snapshot.acquired_total[1], 1);
}

#[tokio::test]
async fn argument_derived_resources_govern_runtime_admission() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let rt = runtime(Arc::clone(&active), Arc::clone(&peak));
    let token = CancellationToken::new();
    let (a, b) = tokio::join!(
        rt.invoke(
            invocation_with_path("probe.dynamic.read", "r1", "repo/a"),
            &token
        ),
        rt.invoke(
            invocation_with_path("probe.dynamic.read", "r2", "repo/a"),
            &token
        ),
    );
    assert!(a.status.is_ok() && b.status.is_ok());
    assert_eq!(peak.load(Ordering::SeqCst), 2, "同路径读仍应并行");

    peak.store(0, Ordering::SeqCst);
    let (a, b) = tokio::join!(
        rt.invoke(
            invocation_with_path("probe.dynamic.read", "r3", "repo/a"),
            &token
        ),
        rt.invoke(
            invocation_with_path("probe.dynamic.write", "w1", "repo/a"),
            &token
        ),
    );
    assert!(a.status.is_ok() && b.status.is_ok());
    assert_eq!(peak.load(Ordering::SeqCst), 1, "同路径读写必须串行");

    peak.store(0, Ordering::SeqCst);
    let (a, b) = tokio::join!(
        rt.invoke(
            invocation_with_path("probe.dynamic.write", "w2", "repo/a"),
            &token
        ),
        rt.invoke(
            invocation_with_path("probe.dynamic.write", "w3", "repo/b"),
            &token
        ),
    );
    assert!(a.status.is_ok() && b.status.is_ok());
    assert_eq!(peak.load(Ordering::SeqCst), 2, "不同路径写应并行");

    peak.store(0, Ordering::SeqCst);
    let (a, b) = tokio::join!(
        rt.invoke(
            ToolInvocation {
                args_json: "{".into(),
                ..invocation("probe.dynamic.read", "bad-1")
            },
            &token
        ),
        rt.invoke(
            ToolInvocation {
                args_json: "{".into(),
                ..invocation("probe.dynamic.read", "bad-2")
            },
            &token
        ),
    );
    assert!(a.status.is_ok() && b.status.is_ok());
    assert_eq!(
        peak.load(Ordering::SeqCst),
        1,
        "非法 JSON 必须保持 Unknown 全局串行"
    );
}

#[tokio::test]
async fn read_read_shares_but_read_write_is_serialized() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let rt = runtime(Arc::clone(&active), Arc::clone(&peak));
    let token = CancellationToken::new();
    let (a, b) = tokio::join!(
        rt.invoke(invocation("probe.read", "r1"), &token),
        rt.invoke(invocation("probe.read", "r2"), &token),
    );
    assert!(a.status.is_ok() && b.status.is_ok());
    assert_eq!(peak.load(Ordering::SeqCst), 2);

    peak.store(0, Ordering::SeqCst);
    let (a, b) = tokio::join!(
        rt.invoke(invocation("probe.read", "r3"), &token),
        rt.invoke(invocation("probe.write", "w1"), &token),
    );
    assert!(a.status.is_ok() && b.status.is_ok());
    assert_eq!(peak.load(Ordering::SeqCst), 1);

    peak.store(0, Ordering::SeqCst);
    let (a, b) = tokio::join!(
        rt.invoke(invocation("probe.read", "r4"), &token),
        rt.invoke(invocation("probe.exclusive", "x1"), &token),
    );
    assert!(a.status.is_ok() && b.status.is_ok());
    assert_eq!(peak.load(Ordering::SeqCst), 1);
}
