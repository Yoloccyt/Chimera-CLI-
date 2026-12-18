//! Hook 契约：有界审计、信任拒绝审计、超时 fail-closed、观测计数。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use nexus_contracts::command_validation::CommandPolicy;
use nexus_hook::{
    HookAudit, HookAuditEntry, HookConfig, HookExecutor, HookSpec, LifecycleEvent, TrustLevel,
};
use seccore::os_backend::{ProcessFence, SandboxMode};

fn resolve(cmd: &str) -> String {
    if cfg!(windows) {
        for dir in ["D:/msys64/usr/bin", "D:/msys64/mingw64/bin"] {
            let p = format!("{dir}/{cmd}.exe");
            if std::path::Path::new(&p).exists() {
                return p;
            }
        }
    }
    cmd.to_string()
}

fn executor(cfg: HookConfig, cmds: &[&str]) -> HookExecutor {
    let mut policy = CommandPolicy::new();
    for c in cmds {
        policy = policy.allow_command(resolve(c));
    }
    let fence = ProcessFence::new(Arc::new(policy), SandboxMode::Standard);
    HookExecutor::new(cfg, fence, Arc::new(HookAudit::new()))
}

fn entry(i: usize) -> HookAuditEntry {
    HookAuditEntry {
        event: LifecycleEvent::PostToolUse,
        command: format!("cmd-{i}"),
        exit_code: Some(0),
        duration_ms: 1,
        interrupted: false,
        sandbox_denied: false,
    }
}

#[test]
fn audit_is_bounded_and_keeps_most_recent_order() {
    let audit = HookAudit::with_capacity(3);
    for i in 0..5 {
        audit.push(entry(i));
    }
    assert_eq!(audit.len(), 3);
    assert_eq!(audit.dropped_count(), 2);
    let snap = audit.snapshot();
    assert_eq!(
        snap.iter().map(|e| e.command.as_str()).collect::<Vec<_>>(),
        ["cmd-2", "cmd-3", "cmd-4"]
    );

    let audit0 = HookAudit::with_capacity(0);
    audit0.push(entry(0));
    assert_eq!(audit0.len(), 1, "容量 0 钳制为 1");
}

#[tokio::test]
async fn trust_denial_is_audited_without_interrupting_tool() {
    let mut cfg = HookConfig {
        trust: TrustLevel::Ask,
        ..HookConfig::default()
    };
    cfg.hooks.insert(
        LifecycleEvent::PreToolUse,
        vec![HookSpec {
            command: resolve("true"),
            timeout_ms: 1000,
        }],
    );
    let ex = executor(cfg, &["true"]);
    let results = ex
        .trigger(LifecycleEvent::PreToolUse, None, None, None)
        .await;
    assert_eq!(results.len(), 1);
    assert!(results[0].sandbox_denied);
    assert!(
        !results[0].interrupted,
        "ADR-327 D2: 未授信仅表示 hook 不执行，不构成工具拒否信号"
    );
    assert_eq!(ex.audit().len(), 1, "信任拒绝也必须审计");
    let obs = ex.observability();
    assert_eq!(obs.trust_denials, 1);
    assert_eq!(obs.audit_entries, 1);
}

#[tokio::test]
async fn pre_single_timeout_is_fail_closed_and_audited() {
    let mut cfg = HookConfig {
        trust: TrustLevel::Trusted,
        ..HookConfig::default()
    };
    cfg.hooks.insert(
        LifecycleEvent::PreToolUse,
        vec![HookSpec {
            command: format!("{} 2", resolve("sleep")),
            timeout_ms: 50,
        }],
    );
    let ex = executor(cfg, &["sleep"]);
    let results = ex
        .trigger(LifecycleEvent::PreToolUse, None, None, None)
        .await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].exit_code, None);
    assert!(results[0].interrupted, "Pre 单条超时也必须 fail-closed");
    assert_eq!(ex.audit().len(), 1);
    assert_eq!(ex.audit().interrupted_count(), 1);
    assert_eq!(ex.observability().timeouts, 1);
}

#[tokio::test]
async fn trusted_success_records_audit_and_metrics() {
    let mut cfg = HookConfig {
        trust: TrustLevel::Trusted,
        ..HookConfig::default()
    };
    cfg.hooks.insert(
        LifecycleEvent::PostToolUse,
        vec![HookSpec {
            command: resolve("true"),
            timeout_ms: 1000,
        }],
    );
    let ex = executor(cfg, &["true"]);
    let results = ex
        .trigger(LifecycleEvent::PostToolUse, None, None, None)
        .await;
    assert_eq!(results[0].exit_code, Some(0));
    assert_eq!(ex.audit().len(), 1, "默认 NoopAuditSink 仍保留内存审计");
    let obs = ex.observability();
    assert_eq!(obs.triggers, 1);
    assert_eq!(obs.results, 1);
    assert_eq!(obs.audit_entries, 1);
    assert_eq!(obs.audit_dropped, 0);
    assert_eq!(obs.sandbox_denials, 0);
}
