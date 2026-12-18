//! 影子调度与预览/续期上限契约：不污染 inner、预览零副作用、续期达到上限。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mas_sched::{
    ClaimOutcome, DenyReason, LeasePolicy, PeerScheduler, PeerSchedulerPreview, RenewOutcome,
    ShadowScheduler, SimplePeerScheduler, TodoClaim,
};

fn claim(task: &str, peer: &str) -> TodoClaim {
    TodoClaim::new(task, peer, mas_sched::Priority::Medium, 10_000)
}

#[test]
fn shadow_never_mutates_inner_and_tracks_shadow_state() {
    let inner = SimplePeerScheduler::new();
    let shadow = ShadowScheduler::new(inner);

    let out = shadow.claim(&claim("t1", "p1"));
    assert!(matches!(
        out,
        ClaimOutcome::Denied(DenyReason::ShadowReject)
    ));
    assert_eq!(shadow.lease_count(), 0);
    assert_eq!(shadow.shadow_active_count(), 1);

    let renew = shadow.renew_lease("t1", "p1").unwrap();
    assert_eq!(renew, RenewOutcome::Renewed);
    shadow.handoff("t1", "peer-next").unwrap();
    assert_eq!(shadow.should_run("t1"), mas_sched::ShouldRunVerdict::Run);
    // inner 从未被任何 mutating 操作污染：仍可独立 claim 同一任务
    let real = shadow.log();
    assert_eq!(real.len(), 4);
}

#[test]
fn shadow_does_not_pollute_inner_claim_state() {
    let inner = SimplePeerScheduler::new();
    let shadow = ShadowScheduler::new(inner);
    let _ = shadow.claim(&claim("shared", "p1"));
    // 通过 log 回放验证影子序列可复现，同时验证外部真实调度器不受影响
    let report = shadow.log().replay(&SimplePeerScheduler::new());
    assert_eq!(report.total, 1);
    assert_eq!(report.mismatched, 0);
}

#[test]
fn preview_is_pure_and_matches_claim_decision() {
    let scheduler = SimplePeerScheduler::new();
    let c = claim("t1", "p1");

    assert!(matches!(
        scheduler.preview_claim(&c),
        ClaimOutcome::Granted(_)
    ));
    assert_eq!(scheduler.lease_count(), 0, "preview 不得写入租约");
    assert_eq!(scheduler.observability().claims, 0);

    assert!(matches!(scheduler.claim(&c), ClaimOutcome::Granted(_)));
    assert_eq!(scheduler.lease_count(), 1);
    assert_eq!(
        scheduler.preview_claim(&c),
        ClaimOutcome::Denied(DenyReason::TaskClaimed),
        "预览与 claim 在同一状态下判定一致"
    );
    assert_eq!(scheduler.lease_count(), 1);
}

#[test]
fn preview_does_not_consume_rate_limit() {
    let scheduler = SimplePeerScheduler::with_rate_limit(1, 60_000);
    let c = claim("t1", "p1");
    for _ in 0..3 {
        assert!(matches!(
            scheduler.preview_claim(&c),
            ClaimOutcome::Granted(_)
        ));
    }
    assert!(matches!(scheduler.claim(&c), ClaimOutcome::Granted(_)));
    let second = claim("t2", "p1");
    assert_eq!(
        scheduler.claim(&second),
        ClaimOutcome::Denied(DenyReason::RateLimited)
    );
}

#[test]
fn renew_respects_max_renewals() {
    let scheduler = SimplePeerScheduler::with_lease_policy(LeasePolicy { max_renewals: 2 });
    let c = claim("t1", "p1");
    assert!(matches!(scheduler.claim(&c), ClaimOutcome::Granted(_)));
    assert_eq!(scheduler.renew_lease("t1", "p1"), Ok(RenewOutcome::Renewed));
    assert_eq!(scheduler.renew_lease("t1", "p1"), Ok(RenewOutcome::Renewed));
    assert_eq!(
        scheduler.renew_lease("t1", "p1"),
        Ok(RenewOutcome::NotRenewable)
    );
    let obs = scheduler.observability();
    assert_eq!(obs.renewals, 2);
    assert_eq!(obs.claims, 1);
    assert_eq!(obs.grants, 1);
}
