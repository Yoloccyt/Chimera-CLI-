//! R3-W2 peer 声明表容量属性测试 — 满表拒绝新 peer 且规模恒 ≤ 容量上限。
//!
//! ## 覆盖的不变量
//! 1. **规模有界**：任意 claim 序列下 `declared_peer_limits <= peer_capacity`。
//! 2. **新 peer 满表拒绝**：未声明 peer 在满表时的 claim 返回 `QuotaExceeded`
//!    并计入 `denied_peer_capacity`（不计入 `denied_quota_exceeded`）。
//! 3. **既有 peer 不受限**：已声明 peer 重新声明不增长表且仍被授予。
//! 4. **计数守恒**：`claims_granted + claims_denied == 尝试总数`。
//! 5. **拒绝零副作用**：满表拒绝不淘汰既有声明——handoff 配额约束继续生效。

#![forbid(unsafe_code)]

use mas_sched::{
    ClaimOutcome, DenyReason, PeerScheduler, Priority, SimplePeerScheduler, TodoClaim,
};
use proptest::prelude::*;

proptest! {
    /// 任意 peer 序列与容量下，声明表规模永不超帽且结果可由顺序模型复现。
    #[test]
    fn declared_peer_limits_never_exceed_capacity(
        capacity in 1usize..=8,
        peer_indices in proptest::collection::vec(0usize..12, 0..24),
    ) {
        let sched = SimplePeerScheduler::new().with_peer_capacity(capacity);
        let mut declared: Vec<String> = Vec::new();
        let mut expected_granted = 0u64;
        let mut expected_capacity_denied = 0u64;
        for (i, peer_idx) in peer_indices.iter().enumerate() {
            let peer = format!("peer-{peer_idx}");
            let mut claim = TodoClaim::new(
                format!("task-{i}"),
                peer.clone(),
                Priority::Medium,
                10_000,
            );
            claim.quota.max_concurrent = 100;
            let known = declared.iter().any(|p| p == &peer);
            match sched.claim(&claim) {
                ClaimOutcome::Granted(_) => {
                    prop_assert!(known || declared.len() < capacity);
                    if !known {
                        declared.push(peer);
                    }
                    expected_granted += 1;
                }
                ClaimOutcome::Denied(DenyReason::QuotaExceeded) => {
                    prop_assert!(!known, "已声明 peer 不得因容量被拒");
                    prop_assert_eq!(declared.len(), capacity, "仅满表时才可拒新 peer");
                    expected_capacity_denied += 1;
                }
                other => prop_assert!(false, "unexpected outcome: {:?}", other),
            }
        }
        let stats = sched.stats_snapshot();
        prop_assert!(stats.declared_peer_limits <= capacity);
        prop_assert_eq!(stats.declared_peer_limits, declared.len());
        prop_assert_eq!(stats.claims_granted, expected_granted);
        prop_assert_eq!(stats.denied_peer_capacity, expected_capacity_denied);
        prop_assert_eq!(stats.denied_quota_exceeded, 0);
        prop_assert_eq!(
            stats.claims_granted + stats.claims_denied,
            peer_indices.len() as u64
        );
    }

    /// 满表拒绝不淘汰既有声明：被声明 peer 的 handoff 配额约束继续生效。
    #[test]
    fn capacity_denial_preserves_existing_handoff_quota(extra_peers in 1usize..4) {
        let sched = SimplePeerScheduler::new().with_peer_capacity(2);
        let mut p1 = TodoClaim::new("t-p1", "p1", Priority::Medium, 10_000);
        p1.quota.max_concurrent = 4;
        prop_assert!(matches!(sched.claim(&p1), ClaimOutcome::Granted(_)));
        let mut target = TodoClaim::new("t-target", "target-p", Priority::Medium, 10_000);
        target.quota.max_concurrent = 1;
        prop_assert!(matches!(sched.claim(&target), ClaimOutcome::Granted(_)));
        for k in 0..extra_peers {
            let mut c = TodoClaim::new(
                format!("t-extra-{k}"),
                format!("intruder-{k}"),
                Priority::Medium,
                10_000,
            );
            c.quota.max_concurrent = 4;
            prop_assert_eq!(
                sched.claim(&c),
                ClaimOutcome::Denied(DenyReason::QuotaExceeded)
            );
        }
        // target-p 已声明上限 1 且 active=1：p1 的 handoff 必须继续被拒。
        let rejected = matches!(
            sched.handoff("t-p1", "target-p"),
            Err(mas_sched::SchedError::HandoffQuotaExceeded { .. })
        );
        prop_assert!(rejected, "被声明 peer 的 handoff 配额约束必须继续生效");
        prop_assert_eq!(sched.stats_snapshot().declared_peer_limits, 2);
    }
}
