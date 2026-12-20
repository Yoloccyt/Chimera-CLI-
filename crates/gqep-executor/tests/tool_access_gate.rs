//! A9 资源冲突门与装饰器声明透传机证。

#![allow(clippy::unwrap_used, clippy::expect_used)]
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gqep_executor::exec_tool_executor::ExecPolicyToolExecutor;
use gqep_executor::toolplan_runner::{
    PlanGuards, PlanRunOptions, PlanRunner, ToolExecutor, WriteWindowPolicy,
};
use gqep_executor::SandBoxedDispatchChain;
use nexus_contracts::spec::tool_access::{conflicts, AccessSet, ResourceRef};
use nexus_contracts::tool_plan::{SideEffectDecl, ToolNode, ToolOp, ToolPlan};
use seccore::execpolicy::{ExecPolicy, ExecPolicyRule, PolicyAction, RulePattern};

struct AccessExecutor {
    declarations: Vec<(String, AccessSet)>,
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl AccessExecutor {
    fn new(
        declarations: Vec<(&str, AccessSet)>,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            declarations: declarations
                .into_iter()
                .map(|(name, access)| (name.to_string(), access))
                .collect(),
            active,
            peak,
        }
    }
}

#[async_trait]
impl ToolExecutor for AccessExecutor {
    async fn execute(&self, _tool_name: &str, args_json: &str) -> Result<String, String> {
        let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(current, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(10)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(args_json.to_string())
    }

    fn declared_access(&self, tool_name: &str) -> AccessSet {
        self.declarations
            .iter()
            .find(|(name, _)| name == tool_name)
            .map(|(_, access)| access.clone())
            .unwrap_or_else(AccessSet::unknown)
    }
}

struct LegacyExecutor;

#[async_trait]
impl ToolExecutor for LegacyExecutor {
    async fn execute(&self, _tool_name: &str, _args_json: &str) -> Result<String, String> {
        Ok("legacy".to_string())
    }
}

fn path(name: &str) -> AccessSet {
    [ResourceRef::path(name)].into_iter().collect()
}

fn plan(ids: &[&str]) -> ToolPlan {
    ToolPlan {
        id: "resource-gate".into(),
        nodes: ids
            .iter()
            .map(|id| ToolNode {
                id: (*id).to_string(),
                op: ToolOp::ToolCall,
                tool_name: Some((*id).to_string()),
                args_json: Some(format!(r#"{{"id":"{id}"}}"#)),
                field: None,
                predicate: None,
                side_effect: Some(SideEffectDecl::Write),
            })
            .collect(),
        edges: Vec::new(),
    }
}

async fn run(declarations: Vec<(&str, AccessSet)>, ids: &[&str]) -> (usize, usize) {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let runner = PlanRunner::new(
        Box::new(AccessExecutor::new(
            declarations,
            Arc::clone(&active),
            Arc::clone(&peak),
        )),
        PlanGuards {
            write_window: WriteWindowPolicy::ConflictAware,
            ..PlanGuards::default()
        },
    );
    let summary = runner
        .run_with(
            &plan(ids),
            &PlanRunOptions {
                max_parallel: 4,
                approve_writes: true,
                ..PlanRunOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(summary.nodes_executed, ids.len());
    assert!(!summary.truncated);
    (peak.load(Ordering::SeqCst), active.load(Ordering::SeqCst))
}

#[test]
fn undeclared_access_defaults_to_unknown_and_conflicts_with_everything() {
    let unknown = LegacyExecutor.declared_access("legacy");
    assert!(unknown.has_unknown());
    assert!(conflicts(&unknown, &AccessSet::default()));
    assert!(conflicts(&path("repo/src"), &unknown));
}

#[tokio::test]
async fn unknown_or_conflicting_writes_are_serial() {
    let unknown = run(vec![], &["u0", "u1"]).await;
    assert_eq!(unknown, (1, 0));
    let same = run(
        vec![
            ("w0", path("repo/src")),
            (
                "w1",
                path(if cfg!(windows) {
                    "REPO/SRC/file.rs"
                } else {
                    "repo/src/file.rs"
                }),
            ),
        ],
        &["w0", "w1"],
    )
    .await;
    assert_eq!(same, (1, 0));
    let prefix = run(
        vec![("w0", path("repo")), ("w1", path("repo/src"))],
        &["w0", "w1"],
    )
    .await;
    assert_eq!(prefix, (1, 0));
}

#[tokio::test]
async fn conflict_aware_allows_disjoint_writes_in_parallel() {
    let got = run(
        vec![("w0", path("repo/a")), ("w1", path("repo/b"))],
        &["w0", "w1"],
    )
    .await;
    assert_eq!(got, (2, 0));
}

#[test]
fn conflicts_are_symmetric_and_paths_are_component_prefixes() {
    let repo = path("repo");
    let repository = path("repository");
    let child = path("repo/src");
    assert!(!conflicts(&repo, &repository));
    assert!(conflicts(&repo, &child));
    assert_eq!(conflicts(&repo, &child), conflicts(&child, &repo));
}

#[tokio::test]
async fn execpolicy_and_dispatch_chain_preserve_access_declarations() {
    let delegate: Arc<dyn ToolExecutor> = Arc::new(AccessExecutor::new(
        vec![("w", path("repo/src"))],
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicUsize::new(0)),
    ));
    let policy = Arc::new(ExecPolicy::new().add_rule(ExecPolicyRule {
        pattern: RulePattern::new("w", "*"),
        action: PolicyAction::Allow,
    }));
    let expected = delegate.declared_access("w");
    let guarded = ExecPolicyToolExecutor::new(policy.clone(), Arc::clone(&delegate));
    assert_eq!(guarded.declared_access("w"), expected);
    let chain = SandBoxedDispatchChain::new(delegate, policy).unwrap();
    assert_eq!(chain.declared_access("w"), expected);
    assert!(chain.declared_access("missing").has_unknown());
}

struct ArgsAccessExecutor {
    active: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolExecutor for ArgsAccessExecutor {
    async fn execute(&self, _tool_name: &str, args_json: &str) -> Result<String, String> {
        let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(current, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(10)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(args_json.to_string())
    }

    fn declared_access_for(&self, _tool_name: &str, args_json: &str) -> AccessSet {
        let args: serde_json::Value = serde_json::from_str(args_json).unwrap();
        AccessSet::write(ResourceRef::path(format!(
            "repo/{}",
            args["id"].as_str().unwrap()
        )))
    }
}

#[tokio::test]
async fn conflict_aware_uses_argument_aware_access_not_unknown_default() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let runner = PlanRunner::new(
        Box::new(ArgsAccessExecutor {
            active: Arc::clone(&active),
            peak: Arc::clone(&peak),
        }),
        PlanGuards {
            write_window: WriteWindowPolicy::ConflictAware,
            ..PlanGuards::default()
        },
    );
    let summary = runner
        .run_with(
            &plan(&["a", "b"]),
            &PlanRunOptions {
                max_parallel: 4,
                approve_writes: true,
                ..PlanRunOptions::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(summary.nodes_executed, 2);
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    assert_eq!(active.load(Ordering::SeqCst), 0);
}
