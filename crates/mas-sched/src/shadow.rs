//! 影子模式 — 只决策不执行,决策日志可回放（P3-T2，ADR-145）
//!
//! 对应架构层: L9 Quest（mas-sched 控制面，ADR-145）
//!
//! # 影子语义（W16 门禁）
//! `ShadowScheduler<T>` 包装任意 [`PeerScheduler`]:
//! - **只决策不执行**:所有决策委托给内部调度器,但返回前记录完整输入/输出;
//! - **可回放**:[`ShadowLog::replay`] 逐条重放日志,良构序列下决策结果与原始逐位一致（Ω₂）;
//! - **ShadowReject 通道**:影子期 claim 以 `DenyReason::ShadowReject` 返回
//!   （只决策不真正授予——影子决策用于评估,不产生租约状态）。
//!
//! 转正流程:影子日志周度报告供议会审阅（ADR-142 口径,永不自动转正）。

use crate::error::SchedError;
use crate::scheduler::PeerScheduler;
use crate::types::{
    ClaimOutcome, DenyReason, Priority, Quota, RenewOutcome, ShouldRunVerdict, TaskId, TodoClaim,
};
use serde::{Deserialize, Serialize};

/// claim 决策的完整输入摘要（旧日志缺省时回退历史默认值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowClaimInput {
    /// 申请优先级。
    pub priority: Priority,
    /// 预估执行时长（ms）。
    pub est_duration_ms: u64,
    /// 申请配额。
    pub quota: Quota,
    /// 相对 ShadowScheduler 创建时刻的决策时间（ms，确定性回放用）。
    #[serde(default)]
    pub elapsed_ms: u64,
}

impl Default for ShadowClaimInput {
    fn default() -> Self {
        Self {
            priority: Priority::Medium,
            est_duration_ms: 10_000,
            quota: Quota::default(),
            elapsed_ms: 0,
        }
    }
}

/// 影子决策条目 — 输入 + 输出完整快照（可回放的最小闭环）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ShadowDecision {
    /// claim 决策（输入 claim 摘要 + 输出）
    Claim {
        /// 任务 ID
        task_id: TaskId,
        /// 申请 peer
        peer_id: String,
        /// 完整输入快照；旧日志缺失时为 None，回放报告为不可精确回放
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<ShadowClaimInput>,
        /// 决策输出
        outcome: ShadowClaimOutcome,
    },
    /// renew 决策
    Renew {
        /// 任务 ID
        task_id: TaskId,
        /// 续期请求 peer（旧日志缺省）
        #[serde(default)]
        peer_id: Option<String>,
        /// 相对调度器创建时刻的决策时间（ms）。
        #[serde(default)]
        elapsed_ms: u64,
        /// 结果
        outcome: RenewOutcome,
    },
    /// handoff 决策
    Handoff {
        /// 任务 ID
        task_id: TaskId,
        /// 目标 peer
        to_peer: String,
        /// 相对调度器创建时刻的决策时间（ms）。
        #[serde(default)]
        elapsed_ms: u64,
        /// 结果
        ok: bool,
    },
    /// should_run 决策
    ShouldRun {
        /// 任务 ID
        task_id: TaskId,
        /// 相对调度器创建时刻的决策时间（ms）。
        #[serde(default)]
        elapsed_ms: u64,
        /// 裁决
        verdict: ShouldRunVerdict,
    },
}

/// claim 决策的序列化输出（Granted 含租约摘要;Denied 含原因）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ShadowClaimOutcome {
    /// 授予（影子期不产生真实状态,但记录决策）
    Granted {
        /// 租约时长（ms,诊断）
        duration_ms: u64,
    },
    /// 拒绝
    Denied(DenyReason),
}

/// 影子日志默认窗口容量
///
/// WHY 4096(R11 W2c 尾款 / ADR-289 登记项裁决):影子期认领频率受 broker 护栏
/// 约束(`SimplePeerScheduler::with_rate_limit` 60 次/分同参),4096 ≈ 68 分钟
/// 决策窗口,覆盖近期诊断;更长时段的历史由消费方接线时按需导出,不进内存常驻。
pub const SHADOW_LOG_CAPACITY: usize = 4096;

/// 影子日志 — 环形窗口决策记录（线程安全,可回放）
///
/// WHY 有界而非 append-only Vec(R11 W2c 尾款 / ADR-289 登记「长跑内存风险;
/// 需容量策略裁决(界/环形/分段)」):影子期(R2 解冻后,ADR-053 rev4)常驻
/// 运行,无界 Vec 是确定性的内存泄漏面。裁决 = **环形窗口**:满容量丢弃最旧,
/// 被挤出条目数计入 [`Self::dropped_total`](可观测性:消费方可判断窗口是否
/// 覆盖其关注的决策时段)。
///
/// 语义修订(相对原「append-only 历史不可变」):收窄为**「窗口内 append-only、
/// 顺序不可变」**——本日志是影子期决策的回放诊断面,真实审计链权威源是
/// session-store(ADR-141)与事件流,不因本窗口语义而弱化。
/// [`Self::replay`] 的回放覆盖范围随之为「保留窗口」。
#[derive(Debug)]
pub struct ShadowLog {
    /// 决策条目（追加序 = 决策序;满容量时丢弃最旧）
    entries: std::sync::Mutex<std::collections::VecDeque<ShadowDecision>>,
    /// 窗口容量
    capacity: usize,
    /// 累计被挤出条目数(诊断)
    dropped_total: std::sync::atomic::AtomicU64,
}

impl Default for ShadowLog {
    /// 默认 = [`Self::new`](默认窗口容量 [`SHADOW_LOG_CAPACITY`])——
    /// 保持既有 derive(Default) 公开 API 面(容量 0 的字节面默认已被 with_capacity 钳制)
    fn default() -> Self {
        Self::new()
    }
}

impl ShadowLog {
    /// 新建日志（默认窗口容量 [`SHADOW_LOG_CAPACITY`]）
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(SHADOW_LOG_CAPACITY)
    }

    /// 新建日志（自定义窗口容量;0 视为 1,保证 push 恒有落点）
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: std::sync::Mutex::new(std::collections::VecDeque::with_capacity(
                capacity.max(1),
            )),
            capacity: capacity.max(1),
            dropped_total: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// 追加条目（满容量时丢弃最旧,挤出计数 +1）
    pub fn push(&self, d: ShadowDecision) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        if entries.len() >= self.capacity {
            entries.pop_front();
            self.dropped_total
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        entries.push_back(d);
    }

    /// 窗口内条目数（诊断）
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// 空判定
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 累计被挤出条目数（诊断:窗口未覆盖时段的条目量）
    #[must_use]
    pub fn dropped_total(&self) -> u64 {
        self.dropped_total
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 窗口容量
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 快照（回放用）— 拷贝当前保留窗口条目（顺序不变）
    #[must_use]
    pub fn snapshot(&self) -> Vec<ShadowDecision> {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// 回放 — 兼容入口；`original` 参数只为接口兼容保留，不参与重放状态。
    /// 规范入口为 [`Self::replay_deterministic`]。
    #[must_use]
    pub fn replay(&self, original: &dyn PeerScheduler) -> ReplayReport {
        let _ = original;
        self.replay_deterministic()
    }

    /// 确定性回放 — 用独立生产控制面逐条重放并逐位比对。
    ///
    /// 旧日志缺输入（`None`）或无法构造时间时计入 `unreplayable` 并置
    /// `replayable=false`，不静默按默认值重放。
    #[must_use]
    pub fn replay_deterministic(&self) -> ReplayReport {
        let snap = self.snapshot();
        let mut matched = 0usize;
        let mut mismatched = 0usize;
        let mut unreplayable = 0usize;
        // 重放用独立调度器（不污染原调度器状态），复用同一控制面实现。
        let replay_sched = crate::scheduler::SimplePeerScheduler::new();
        let replay_base = std::time::Instant::now();
        let at =
            |elapsed_ms: u64| replay_base.checked_add(std::time::Duration::from_millis(elapsed_ms));
        for entry in &snap {
            let ok: Option<bool> = match entry {
                ShadowDecision::Claim {
                    task_id,
                    peer_id,
                    input,
                    outcome,
                } => {
                    let Some(input) = input else {
                        unreplayable += 1;
                        continue;
                    };
                    match at(input.elapsed_ms) {
                        Some(now) => {
                            let claim = TodoClaim {
                                task_id: task_id.clone(),
                                peer_id: peer_id.clone(),
                                priority: input.priority,
                                est_duration_ms: input.est_duration_ms,
                                quota: input.quota,
                            };
                            let actual = replay_sched.claim_at(&claim, now);
                            Some(match (outcome, actual) {
                                (
                                    ShadowClaimOutcome::Granted { duration_ms },
                                    ClaimOutcome::Granted(lease),
                                ) => lease.duration_ms == *duration_ms,
                                (
                                    ShadowClaimOutcome::Denied(expected),
                                    ClaimOutcome::Denied(actual),
                                ) => expected == &actual,
                                _ => false,
                            })
                        }
                        None => None,
                    }
                }
                ShadowDecision::Renew {
                    task_id,
                    peer_id,
                    elapsed_ms,
                    outcome,
                } => {
                    let Some(peer_id) = peer_id else {
                        unreplayable += 1;
                        continue;
                    };
                    at(*elapsed_ms).map(|now| {
                        replay_sched
                            .renew_lease_at(task_id, peer_id, now)
                            .map(|o| o == *outcome)
                            .unwrap_or(*outcome == RenewOutcome::NotRenewable)
                    })
                }
                ShadowDecision::Handoff {
                    task_id,
                    to_peer,
                    elapsed_ms,
                    ok,
                } => at(*elapsed_ms)
                    .map(|now| replay_sched.handoff_at(task_id, to_peer, now).is_ok() == *ok),
                ShadowDecision::ShouldRun {
                    task_id,
                    elapsed_ms,
                    verdict,
                } => {
                    at(*elapsed_ms).map(|now| replay_sched.should_run_at(task_id, now) == *verdict)
                }
            };
            match ok {
                Some(true) => matched += 1,
                Some(false) => mismatched += 1,
                None => unreplayable += 1,
            }
        }
        ReplayReport {
            total: snap.len(),
            matched,
            mismatched,
            unreplayable,
            replayable: unreplayable == 0,
        }
    }
}

/// 回放报告
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayReport {
    /// 总条目
    pub total: usize,
    /// 逐位一致条目
    pub matched: usize,
    /// 不一致条目
    pub mismatched: usize,
    /// 缺少输入而不可精确回放的条目
    pub unreplayable: usize,
    /// 是否全部条目均具备完整输入可重放
    pub replayable: bool,
}

impl ReplayReport {
    /// 可回放率（100% 为门禁达标）
    #[must_use]
    pub fn replay_rate(&self) -> f64 {
        if self.total == 0 {
            return 1.0;
        }
        self.matched as f64 / self.total as f64
    }
}

/// 影子调度器 — 包装真实调度器,记录全部决策（只决策不执行）
///
/// claim 返回 `DenyReason::ShadowReject`（影子期不真正授予——无租约状态变化）,
/// 但日志记录内部真实决策（评估用）。
#[derive(Debug)]
pub struct ShadowScheduler<T: PeerScheduler> {
    /// 内部真实调度器（决策引擎）
    inner: T,
    /// 决策日志（append-only）
    log: ShadowLog,
    /// 相对时间基准。
    created_at: std::time::Instant,
}

impl<T: PeerScheduler> ShadowScheduler<T> {
    /// 新建影子调度器（构造参数开启,非 feature 标志——禁 feature 红线）
    #[must_use]
    pub fn new(inner: T) -> Self {
        Self {
            inner,
            log: ShadowLog::new(),
            created_at: std::time::Instant::now(),
        }
    }

    /// 决策日志引用（审计/周度报告）
    #[must_use]
    pub fn log(&self) -> &ShadowLog {
        &self.log
    }

    fn elapsed_ms(&self) -> u64 {
        self.created_at.elapsed().as_millis() as u64
    }
}

impl<T: PeerScheduler> PeerScheduler for ShadowScheduler<T> {
    fn claim(&self, claim: &TodoClaim) -> ClaimOutcome {
        let real = self.inner.claim(claim);
        let shadow_outcome = match &real {
            ClaimOutcome::Granted(l) => ShadowClaimOutcome::Granted {
                duration_ms: l.duration_ms,
            },
            ClaimOutcome::Denied(r) => ShadowClaimOutcome::Denied(*r),
        };
        self.log.push(ShadowDecision::Claim {
            task_id: claim.task_id.clone(),
            peer_id: claim.peer_id.clone(),
            input: Some(ShadowClaimInput {
                priority: claim.priority,
                est_duration_ms: claim.est_duration_ms,
                quota: claim.quota,
                elapsed_ms: self.elapsed_ms(),
            }),
            outcome: shadow_outcome,
        });
        // 影子期:即使内部授予也对外 ShadowReject（只决策不执行）
        match real {
            ClaimOutcome::Granted(_) => ClaimOutcome::Denied(DenyReason::ShadowReject),
            ClaimOutcome::Denied(r) => ClaimOutcome::Denied(r),
        }
    }

    fn renew_lease(&self, task_id: &str, peer_id: &str) -> Result<RenewOutcome, SchedError> {
        let real = self.inner.renew_lease(task_id, peer_id);
        let outcome = real.clone().unwrap_or(RenewOutcome::NotRenewable);
        self.log.push(ShadowDecision::Renew {
            task_id: TaskId::from(task_id),
            peer_id: Some(peer_id.to_string()),
            elapsed_ms: self.elapsed_ms(),
            outcome,
        });
        real
    }

    fn handoff(&self, task_id: &str, to_peer: &str) -> Result<(), SchedError> {
        let real = self.inner.handoff(task_id, to_peer);
        let ok = real.is_ok();
        self.log.push(ShadowDecision::Handoff {
            task_id: TaskId::from(task_id),
            to_peer: to_peer.to_string(),
            elapsed_ms: self.elapsed_ms(),
            ok,
        });
        real
    }

    fn should_run(&self, task_id: &str) -> ShouldRunVerdict {
        let v = self.inner.should_run(task_id);
        self.log.push(ShadowDecision::ShouldRun {
            task_id: TaskId::from(task_id),
            elapsed_ms: self.elapsed_ms(),
            verdict: v,
        });
        v
    }

    fn lease_count(&self) -> usize {
        // 影子期不产生租约,恒 0（只决策不执行）
        0
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // 测试码 unwrap 为 Rust 惯用法；E-5 lint 意在治理生产码
mod tests {
    use super::*;
    use crate::scheduler::SimplePeerScheduler;
    use crate::types::Priority;

    fn claim(task: &str, peer: &str) -> TodoClaim {
        TodoClaim::new(task, peer, Priority::Medium, 10_000)
    }

    /// 影子 claim — 只决策不执行:对外 ShadowReject,日志记录真实决策
    #[test]
    fn shadow_claim_rejects_externally() {
        let inner = SimplePeerScheduler::new();
        let s = ShadowScheduler::new(inner);
        let out = s.claim(&claim("t1", "peer-a"));
        assert_eq!(
            out,
            ClaimOutcome::Denied(DenyReason::ShadowReject),
            "影子期必须拒绝"
        );
        assert_eq!(s.lease_count(), 0, "影子期不产生租约");
        assert_eq!(s.log().len(), 1, "决策必须留痕");
        // 日志记录真实决策为 Granted
        let snap = s.log().snapshot();
        match &snap[0] {
            ShadowDecision::Claim {
                outcome: ShadowClaimOutcome::Granted { .. },
                ..
            } => {}
            other => panic!("真实决策应为 Granted,got {other:?}"),
        }
    }

    /// 影子日志可回放 — 100% 逐位一致（W16 门禁）
    #[test]
    fn shadow_log_replay_100pct() {
        let inner = SimplePeerScheduler::new();
        let s = ShadowScheduler::new(inner);
        // 决策序列:claim ×2 + renew + should_run + handoff
        let _ = s.claim(&claim("t1", "peer-a"));
        let _ = s.claim(&claim("t2", "peer-a"));
        let _ = s.renew_lease("t1", "peer-a");
        let _ = s.should_run("t1");
        let _ = s.handoff("t1", "peer-b");
        let report = s.log().replay(&s.inner);
        assert_eq!(report.total, 5);
        assert_eq!(report.mismatched, 0, "回放必须零差异");
        assert!(
            (report.replay_rate() - 1.0).abs() < 1e-9,
            "可回放率必须 100%"
        );
    }

    /// R11 W2c 尾款(ADR-289 登记项裁决):环形窗口——满容量丢弃最旧 + 挤出计数,
    /// 窗口内顺序不可变(修订后的 append-only 语义)
    #[test]
    fn shadow_log_ring_evicts_oldest_and_counts_dropped() {
        let log = ShadowLog::with_capacity(3);
        for i in 0..5 {
            log.push(ShadowDecision::ShouldRun {
                task_id: TaskId::from(format!("t{i}").as_str()),
                elapsed_ms: 0,
                verdict: ShouldRunVerdict::Run,
            });
        }
        assert_eq!(log.len(), 3, "窗口恒等于容量");
        assert_eq!(log.dropped_total(), 2, "挤出计数 = 超量条目数");
        let snap = log.snapshot();
        assert_eq!(snap.len(), 3);
        // 窗口保留最新 3 条(t2/t3/t4)且顺序不变
        for (k, entry) in snap.iter().enumerate() {
            match entry {
                ShadowDecision::ShouldRun { task_id, .. } => {
                    assert_eq!(
                        task_id.as_str(),
                        format!("t{}", k + 2),
                        "保留窗口 = 最新 3 条且保序"
                    );
                }
                other => panic!("应为 ShouldRun,got {other:?}"),
            }
        }
    }

    /// 容量 0 钳到 1(push 恒有落点,挤出计数如实增长——防除零/空窗歧义)
    #[test]
    fn shadow_log_zero_capacity_clamps_to_one() {
        let log = ShadowLog::with_capacity(0);
        log.push(ShadowDecision::ShouldRun {
            task_id: TaskId::from("t0"),
            elapsed_ms: 0,
            verdict: ShouldRunVerdict::Run,
        });
        log.push(ShadowDecision::ShouldRun {
            task_id: TaskId::from("t1"),
            elapsed_ms: 0,
            verdict: ShouldRunVerdict::Run,
        });
        assert_eq!(log.len(), 1);
        assert_eq!(log.dropped_total(), 1);
        assert_eq!(log.capacity(), 1);
    }

    /// 空日志回放 — 满分（无风险即达标）
    #[test]
    fn empty_log_replay_full() {
        let inner = SimplePeerScheduler::new();
        let s = ShadowScheduler::new(inner);
        let report = s.log().replay(&s.inner);
        assert_eq!(report.total, 0);
        assert!((report.replay_rate() - 1.0).abs() < 1e-9);
    }

    /// 影子 should_run 日志 — 留痕且可回放
    #[test]
    fn shadow_should_run_logged() {
        let inner = SimplePeerScheduler::new();
        let s = ShadowScheduler::new(inner);
        let _ = s.claim(&claim("t1", "peer-a"));
        let v = s.should_run("t1");
        // 影子对外与真实裁决一致（should_run 无副作用,不拒绝）
        assert_eq!(v, ShouldRunVerdict::Run);
        let snap = s.log().snapshot();
        assert!(snap.iter().any(
            |d| matches!(d, ShadowDecision::ShouldRun { task_id, .. } if task_id.as_str() == "t1")
        ));
    }

    /// 序列化往返 — ShadowDecision serde 可编解码（审计持久化）
    #[test]
    fn shadow_decision_serde_roundtrip() {
        let d = ShadowDecision::Claim {
            task_id: "t1".into(),
            peer_id: "p1".into(),
            input: Some(ShadowClaimInput::default()),
            outcome: ShadowClaimOutcome::Denied(DenyReason::QuotaExceeded),
        };
        let json = serde_json::to_string(&d).expect("编码必须成功");
        let back: ShadowDecision = serde_json::from_str(&json).expect("解码必须成功");
        assert_eq!(back, d, "序列化往返必须逐位一致");
    }

    #[test]
    fn legacy_log_without_claim_input_reports_not_replayable() {
        let modern = ShadowDecision::Claim {
            task_id: "t1".into(),
            peer_id: "p1".into(),
            input: Some(ShadowClaimInput::default()),
            outcome: ShadowClaimOutcome::Granted { duration_ms: 1000 },
        };
        let mut value = serde_json::to_value(&modern).unwrap();
        value
            .get_mut("Claim")
            .and_then(|v| v.as_object_mut())
            .unwrap()
            .remove("input");
        let legacy: ShadowDecision = serde_json::from_value(value).unwrap();
        assert!(matches!(legacy, ShadowDecision::Claim { input: None, .. }));

        let log = ShadowLog::new();
        log.push(legacy);
        let report = log.replay(&SimplePeerScheduler::new());
        assert_eq!(report.total, 1);
        assert_eq!(report.unreplayable, 1);
        assert_eq!(report.mismatched, 0);
        assert!(!report.replayable);
    }
}
