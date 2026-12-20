//! 调度器核心 — PeerScheduler trait + SimplePeerScheduler（P3-T2，v4.0 WI-29）
//!
//! 对应架构层: L9 Quest（mas-sched 控制面，ADR-145）
//!
//! # 契约（v4.0 WI-29 接口）
//! ```text
//! PeerScheduler{claim / renew_lease / handoff / should_run}
//! ```
//! 控制面纯调度不碰工具执行。状态:租约表（task_id → Lease）+ 已声明配额表
//! （peer_id → 该 peer 最近一次成功 claim 声明的 `Quota::max_concurrent`）。
//!
//! # 并发
//! 单一 `Mutex<SchedulerState>` 承载全部可变状态:租约/peer 限额在同一临界区原子
//! 提交（无两表拆锁窗口）；`claim`/`renew`/`handoff`/`reap` 全部同步，无自旋、无持锁
//! 跨 await（本模块无 async）。频率护栏为独立 `Mutex<ClaimRateGovernor>`，仅在 `claim`
//! 通过全部状态校验后调用（被拒请求不消耗配额），锁序恒为 `state → rate_governor`。
//!
//! # 配额口径
//! - 并发占用不单独维护计数表：每 peer 活跃租约数由租约表中**未过期**条目现算
//!   （[`SchedulerState::active_leases`]），结构上消除"租约表与计数表漂移"；
//! - `claim` 按本次 claim 的 `Quota::max_concurrent` 判定；
//! - `handoff` 按目标 peer **已声明**的上限判定（`Quota` 是 claim 期声明，未声明过的
//!   peer 不臆造上限，保持既有"移交到具名新 peer"语义与影子回放契约兼容）。
//!
//! # 复杂度（控制面规模约束下的取舍）
//! - `active_leases` 为 O(租约数) 线性扫描：租约数受任务数约束，临界区内仅 HashMap
//!   遍历（无 IO、无 await），可读性优先于引入第二张会漂移的计数表；
//! - `handoff` 仅在目标 peer 已声明上限时才扫描统计活跃数，未声明时 O(1)；
//! - `reap_expired_at` 为 O(租约数)；过期条目由调用方定期 reap 或同任务 claim 接管清理。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::broker_guardrail::ClaimRateGovernor;
use crate::error::SchedError;
use crate::types::{
    ClaimOutcome, DenyReason, Lease, Priority, RenewOutcome, ShouldRunVerdict, TaskId, TodoClaim,
    HANDOFF,
};

/// 调度器 trait — 控制面四原语（v4.0 WI-29 契约）
pub trait PeerScheduler: Send + Sync {
    /// 申请任务租约（长任务 claim）
    fn claim(&self, claim: &TodoClaim) -> ClaimOutcome;
    /// 续期租约（持有者调用）
    fn renew_lease(&self, task_id: &str, peer_id: &str) -> Result<RenewOutcome, SchedError>;
    /// 移交任务（给指定 peer 或回编排层 HANDOFF）
    ///
    /// - `HANDOFF`：释放租约（含已过期租约），无租约返回 [`SchedError::TaskNotFound`]；
    /// - 具名目标：租约已过期返回 [`SchedError::LeaseExpired`]（即使目标为当前持有者）；
    /// - 目标为当前持有者且租约有效：幂等 `Ok`；
    /// - 目标 peer 已声明配额且活跃已满：返回 [`SchedError::HandoffQuotaExceeded`] 且状态不变。
    fn handoff(&self, task_id: &str, to_peer: &str) -> Result<(), SchedError>;
    /// 是否应运行（Loop 记分卡联动入口,WI-32 第四因子输入）
    fn should_run(&self, task_id: &str) -> ShouldRunVerdict;
    /// 当前租约数（诊断/遥测）
    fn lease_count(&self) -> usize;
}

/// 调度器可变状态 — 所有转换在同一 `Mutex` 临界区内原子完成
///
/// WHY 不维护独立 `peer_concurrency` 计数表：活跃数直接由 `leases` 中**未过期**租约
/// 现算，结构上消除"租约表与计数表漂移"整类缺陷（释放/移交/过期无需双表同步）。
/// 调度控制面统计快照（可观测性消费；所有计数在状态锁内更新）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedulerStats {
    /// 成功授予的 claim 数
    pub claims_granted: u64,
    /// 被拒绝的 claim 总数
    pub claims_denied: u64,
    /// 因任务已被占用拒绝
    pub denied_task_claimed: u64,
    /// 因 peer 并发配额拒绝
    pub denied_quota_exceeded: u64,
    /// 因预估时长超过配额拒绝
    pub denied_duration_exceeds_quota: u64,
    /// 因频率护栏拒绝
    pub denied_rate_limited: u64,
    /// 因 peer 声明表（`peer_limits`）容量上限拒绝的新 peer claim 数（R3-W2）
    pub denied_peer_capacity: u64,
    /// 成功续期数
    pub renewals_renewed: u64,
    /// 续期发现租约过期数
    pub renewals_expired: u64,
    /// 续期因不可续拒绝数
    pub renewals_not_renewable: u64,
    /// 成功 handoff（含幂等同持有者）数
    pub handoffs_ok: u64,
    /// HANDOFF 哨兵释放租约数
    pub handoffs_released: u64,
    /// handoff 因任务不存在拒绝数
    pub handoffs_not_found: u64,
    /// handoff 因租约过期拒绝数
    pub handoffs_expired: u64,
    /// handoff 因目标配额拒绝数
    pub handoffs_quota_exceeded: u64,
    /// reap 回收的过期租约数
    pub expired_reaped: u64,
    /// 快照时租约表总条目数
    pub total_leases: usize,
    /// 快照时未过期租约数
    pub active_leases: usize,
    /// 快照时已声明的 peer 上限条目数（随成功 claim 的 distinct peer 增长；上限 `peer_capacity`，默认 1024）
    pub declared_peer_limits: usize,
}

impl SchedulerStats {
    /// 渲染为 Prometheus 文本（供 L10 `/metrics` 聚合；不带 `# EOF`）。
    #[must_use]
    pub fn render_prometheus(&self) -> String {
        format!(
            "# HELP nexus_mas_sched_claims_granted_total Granted claims\n\
             # TYPE nexus_mas_sched_claims_granted_total counter\n\
             nexus_mas_sched_claims_granted_total {}\n\
             # HELP nexus_mas_sched_claims_denied_total Denied claims\n\
             # TYPE nexus_mas_sched_claims_denied_total counter\n\
             nexus_mas_sched_claims_denied_total {}\n\
             # HELP nexus_mas_sched_denied_task_claimed_total Denied: task claimed\n\
             # TYPE nexus_mas_sched_denied_task_claimed_total counter\n\
             nexus_mas_sched_denied_task_claimed_total {}\n\
             # HELP nexus_mas_sched_denied_quota_exceeded_total Denied: quota exceeded\n\
             # TYPE nexus_mas_sched_denied_quota_exceeded_total counter\n\
             nexus_mas_sched_denied_quota_exceeded_total {}\n\
             # HELP nexus_mas_sched_denied_duration_exceeds_quota_total Denied: duration\n\
             # TYPE nexus_mas_sched_denied_duration_exceeds_quota_total counter\n\
             nexus_mas_sched_denied_duration_exceeds_quota_total {}\n\
             # HELP nexus_mas_sched_denied_rate_limited_total Denied: rate limited\n\
             # TYPE nexus_mas_sched_denied_rate_limited_total counter\n\
             nexus_mas_sched_denied_rate_limited_total {}\n\
             # HELP nexus_mas_sched_denied_peer_capacity_total Denied: peer limits table capacity reached\n\
             # TYPE nexus_mas_sched_denied_peer_capacity_total counter\n\
             nexus_mas_sched_denied_peer_capacity_total {}\n\
             # HELP nexus_mas_sched_renewals_renewed_total Renewed leases\n\
             # TYPE nexus_mas_sched_renewals_renewed_total counter\n\
             nexus_mas_sched_renewals_renewed_total {}\n\
             # HELP nexus_mas_sched_renewals_expired_total Renew expired\n\
             # TYPE nexus_mas_sched_renewals_expired_total counter\n\
             nexus_mas_sched_renewals_expired_total {}\n\
             # HELP nexus_mas_sched_renewals_not_renewable_total Renew not renewable\n\
             # TYPE nexus_mas_sched_renewals_not_renewable_total counter\n\
             nexus_mas_sched_renewals_not_renewable_total {}\n\
             # HELP nexus_mas_sched_handoffs_ok_total Handoffs ok\n\
             # TYPE nexus_mas_sched_handoffs_ok_total counter\n\
             nexus_mas_sched_handoffs_ok_total {}\n\
             # HELP nexus_mas_sched_handoffs_released_total Handoffs released\n\
             # TYPE nexus_mas_sched_handoffs_released_total counter\n\
             nexus_mas_sched_handoffs_released_total {}\n\
             # HELP nexus_mas_sched_handoffs_not_found_total Handoffs not found\n\
             # TYPE nexus_mas_sched_handoffs_not_found_total counter\n\
             nexus_mas_sched_handoffs_not_found_total {}\n\
             # HELP nexus_mas_sched_handoffs_expired_total Handoffs expired\n\
             # TYPE nexus_mas_sched_handoffs_expired_total counter\n\
             nexus_mas_sched_handoffs_expired_total {}\n\
             # HELP nexus_mas_sched_handoffs_quota_exceeded_total Handoffs quota exceeded\n\
             # TYPE nexus_mas_sched_handoffs_quota_exceeded_total counter\n\
             nexus_mas_sched_handoffs_quota_exceeded_total {}\n\
             # HELP nexus_mas_sched_expired_reaped_total Expired leases reaped\n\
             # TYPE nexus_mas_sched_expired_reaped_total counter\n\
             nexus_mas_sched_expired_reaped_total {}\n\
             # HELP nexus_mas_sched_total_leases Total leases\n\
             # TYPE nexus_mas_sched_total_leases gauge\n\
             nexus_mas_sched_total_leases {}\n\
             # HELP nexus_mas_sched_active_leases Active leases\n\
             # TYPE nexus_mas_sched_active_leases gauge\n\
             nexus_mas_sched_active_leases {}\n\
             # HELP nexus_mas_sched_declared_peer_limits Declared peer limits\n\
             # TYPE nexus_mas_sched_declared_peer_limits gauge\n\
             nexus_mas_sched_declared_peer_limits {}\n",
            self.claims_granted,
            self.claims_denied,
            self.denied_task_claimed,
            self.denied_quota_exceeded,
            self.denied_duration_exceeds_quota,
            self.denied_rate_limited,
            self.denied_peer_capacity,
            self.renewals_renewed,
            self.renewals_expired,
            self.renewals_not_renewable,
            self.handoffs_ok,
            self.handoffs_released,
            self.handoffs_not_found,
            self.handoffs_expired,
            self.handoffs_quota_exceeded,
            self.expired_reaped,
            self.total_leases,
            self.active_leases,
            self.declared_peer_limits
        )
    }
}

#[derive(Debug, Default)]
struct SchedulerCounters {
    claims_granted: u64,
    claims_denied: u64,
    denied_task_claimed: u64,
    denied_quota_exceeded: u64,
    denied_duration_exceeds_quota: u64,
    denied_rate_limited: u64,
    denied_peer_capacity: u64,
    renewals_renewed: u64,
    renewals_expired: u64,
    renewals_not_renewable: u64,
    handoffs_ok: u64,
    handoffs_released: u64,
    handoffs_not_found: u64,
    handoffs_expired: u64,
    handoffs_quota_exceeded: u64,
    expired_reaped: u64,
}

#[derive(Debug, Default)]
struct SchedulerState {
    /// 租约表（task_id → 租约；过期条目在 claim 接管、HANDOFF 或 reap 时移除）
    leases: HashMap<TaskId, Lease>,
    /// 每 peer 最近一次成功 claim 声明的 `max_concurrent`（handoff 目标配额唯一依据）
    ///
    /// 仅经成功 `claim` 写入：`Quota` 是 claim 期声明，未声明上限的 peer 不做 handoff
    /// 配额拒绝（保持既有移交语义与 `ShadowLog` 良构序列回放契约）。
    ///
    /// WHY 不在 `reap_expired_at` 中按"无活跃租约"裁剪：声明在 peer 空闲期间仍须生效，
    /// 否则空闲 peer 的声明被清除后可被连续 handoff 突破原上限（0→1 放行、1→2 因无条目
    /// 再次放行）。条目规模只随"曾成功 claim 的 distinct peer"增长（成功 claim 才写入），
    /// 不同于 `ClaimRateGovernor` 按任意尝试 peer_id 建条目，不构成输入放大。
    /// 容量上限 `SimplePeerScheduler::peer_capacity`（默认 1024，R3-W2）：满表后**新** peer
    /// 的 claim 在扣限流费前以 `DenyReason::QuotaExceeded` 拒绝并计入 `denied_peer_capacity`；
    /// 既有 peer 重新声明仍放行（不增长表）；**不淘汰**任何已声明条目（保持空闲声明对
    /// handoff 的约束不变量）。
    peer_limits: HashMap<String, usize>,
    /// 拒绝/过期/配额统计计数（单锁内与状态同事务）
    counters: SchedulerCounters,
}

impl SchedulerState {
    /// 统计某 peer 当前**未过期**的活跃租约数（配额判定唯一口径，O(租约数)）
    fn active_leases(&self, peer_id: &str, now: Instant) -> usize {
        self.leases
            .values()
            .filter(|lease| lease.peer_id == peer_id && lease.lease_until > now)
            .count()
    }

    /// 回收全部过期租约（单临界区原子移除；无第二张计数表需要同步；不裁剪 `peer_limits`）
    fn reap_expired_at(&mut self, now: Instant) -> Vec<String> {
        let expired_ids: Vec<TaskId> = self
            .leases
            .iter()
            .filter(|(_, lease)| lease.lease_until <= now)
            .map(|(task_id, _)| task_id.clone())
            .collect();
        let mut removed = Vec::with_capacity(expired_ids.len());
        for task_id in expired_ids {
            if self.leases.remove(&task_id).is_some() {
                removed.push(task_id.to_string());
            }
        }
        self.counters.expired_reaped += removed.len() as u64;
        removed
    }
}

/// `peer_limits` 声明表默认容量上限（R3-W2，Q-8 默认值：1024 peer）。
///
/// 满表后新 peer 的 claim 被拒绝（`DenyReason::QuotaExceeded` + `denied_peer_capacity`），
/// 既有 peer 重新声明不受限；不淘汰已声明条目（声明保留不变量优先）。
pub const DEFAULT_PEER_CAPACITY: usize = 1024;

/// 内存调度器 — 租约表 + peer 声明配额表 + 配额校验
#[derive(Debug)]
pub struct SimplePeerScheduler {
    /// 全部可变状态（单锁原子事务；短临界区，无 await）
    state: Mutex<SchedulerState>,
    /// v2.3 §(b.4)(2) 认领频率护栏（默认 `None`=不限流，保既有 claim 测试不受影响；
    /// 经 [`SimplePeerScheduler::with_rate_limit`] 启用，`claim` 取 `&self` 故用 `Mutex` 内部可变）
    rate_governor: Option<Mutex<ClaimRateGovernor>>,
    /// 限流窗口时钟基准（`claim` 内换算 `now_ms` 注入 governor，无忙等/无自旋）
    claim_clock: Instant,
    /// `peer_limits` 声明表容量上限（默认 [`DEFAULT_PEER_CAPACITY`]；经
    /// [`SimplePeerScheduler::with_peer_capacity`] 设置，`0` 钳到 `1`）。
    peer_capacity: usize,
}

impl Default for SimplePeerScheduler {
    fn default() -> Self {
        Self {
            state: Mutex::new(SchedulerState::default()),
            rate_governor: None,
            claim_clock: Instant::now(),
            peer_capacity: DEFAULT_PEER_CAPACITY,
        }
    }
}

impl SimplePeerScheduler {
    /// 新建调度器
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回调度控制面统计快照（拒绝原因/过期/配额/租约规模，可观测性消费）。
    #[must_use]
    pub fn stats_snapshot(&self) -> SchedulerStats {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let c = &state.counters;
        SchedulerStats {
            claims_granted: c.claims_granted,
            claims_denied: c.claims_denied,
            denied_task_claimed: c.denied_task_claimed,
            denied_quota_exceeded: c.denied_quota_exceeded,
            denied_duration_exceeds_quota: c.denied_duration_exceeds_quota,
            denied_rate_limited: c.denied_rate_limited,
            denied_peer_capacity: c.denied_peer_capacity,
            renewals_renewed: c.renewals_renewed,
            renewals_expired: c.renewals_expired,
            renewals_not_renewable: c.renewals_not_renewable,
            handoffs_ok: c.handoffs_ok,
            handoffs_released: c.handoffs_released,
            handoffs_not_found: c.handoffs_not_found,
            handoffs_expired: c.handoffs_expired,
            handoffs_quota_exceeded: c.handoffs_quota_exceeded,
            expired_reaped: c.expired_reaped,
            total_leases: state.leases.len(),
            active_leases: state
                .leases
                .values()
                .filter(|lease| lease.lease_until > now)
                .count(),
            declared_peer_limits: state.peer_limits.len(),
        }
    }

    /// 新建**带认领频率硬上限**的调度器（v2.3 §(b.4)(2) broker 护栏）。
    ///
    /// 单 peer 在一个 `window_ms` 窗口内至多 `max_claims_per_window` 次认领，
    /// 超频即以 [`DenyReason::RateLimited`] 拒绝（防轮询风暴）。默认 [`new`](Self::new)
    /// 不启用限流，此构造器为认领制 feature-gated 试点的显式接入点。
    #[must_use]
    pub fn with_rate_limit(max_claims_per_window: u32, window_ms: u64) -> Self {
        Self {
            rate_governor: Some(Mutex::new(ClaimRateGovernor::new(
                max_claims_per_window,
                window_ms,
            ))),
            ..Self::default()
        }
    }

    /// 设置 `peer_limits` 声明表容量上限（`0` 钳到 `1`，与 `ShadowLog::with_capacity` 同先例）。
    ///
    /// 满表后**新** peer 的 claim 以 [`DenyReason::QuotaExceeded`] 拒绝并计入
    /// `denied_peer_capacity`（而非并发配额拒绝计数）；既有 peer 重新声明不受限；
    /// 不淘汰已声明条目（保留 handoff 配额声明不变量）。默认 [`DEFAULT_PEER_CAPACITY`]。
    #[must_use]
    pub fn with_peer_capacity(mut self, capacity: usize) -> Self {
        self.peer_capacity = capacity.max(1);
        self
    }

    /// 频率护栏校验（仅在启用限流时）：放行返回 `Ok(())`，超频返回 `Err(RateLimited)`。
    ///
    /// 只在 `claim` 通过任务/配额/时长校验后调用：被拒请求不消耗频率窗口配额；
    /// 调用时持有 `state` 锁，锁序固定 `state → rate_governor`（全模块唯一取用顺序）。
    fn check_rate_limit(&self, peer_id: &str) -> Result<(), DenyReason> {
        if let Some(governor) = &self.rate_governor {
            let now_ms = u64::try_from(self.claim_clock.elapsed().as_millis()).unwrap_or(u64::MAX);
            let admitted = governor
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .try_admit(peer_id, now_ms);
            if !admitted {
                return Err(DenyReason::RateLimited);
            }
        }
        Ok(())
    }

    /// 以指定时刻 `now` 执行 claim（`claim` 委托此函数；测试可注入确定性时间避免 sleep 抖动）
    ///
    /// 判定顺序（WHY）：时长 → 锁内任务独占（同任务过期租约自动回收接管）→ 配额 →
    /// 声明表容量（新 peer 满表拒绝）→ 频率护栏 → 提交。频率护栏放最后：被任务独占/配额/时长/
    /// 容量拒绝的请求不得消耗认领
    /// 窗口配额；限流命中也不修改任何状态。全部状态在同一 `Mutex` 内提交，不存在跨临界区
    /// 的中间窗口；本模块无 async，无持锁跨 await。
    pub(crate) fn claim_at(&self, claim: &TodoClaim, now: Instant) -> ClaimOutcome {
        // 1. 时长上限（纯字段比较，不触碰状态/限流窗口）；同时校验到期时刻可表示，
        //    极端 max_duration_ms 溢出按超配额拒绝（先于限流扣费：不 panic、不误计费）
        if claim.est_duration_ms > claim.quota.max_duration_ms {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.counters.claims_denied += 1;
            state.counters.denied_duration_exceeds_quota += 1;
            return ClaimOutcome::Denied(DenyReason::DurationExceedsQuota);
        }
        let Some(lease_until) = now.checked_add(Duration::from_millis(claim.quota.max_duration_ms))
        else {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            state.counters.claims_denied += 1;
            state.counters.denied_duration_exceeds_quota += 1;
            return ClaimOutcome::Denied(DenyReason::DurationExceedsQuota);
        };

        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());

        // 2. 同任务已有租约：未过期拒绝；已过期留待本次覆盖（过期租约不占配额）
        if let Some(existing) = state.leases.get(&claim.task_id) {
            if existing.lease_until > now {
                state.counters.claims_denied += 1;
                state.counters.denied_task_claimed += 1;
                return ClaimOutcome::Denied(DenyReason::TaskClaimed);
            }
        }

        // 3. peer 并发配额（显式声明的 max_concurrent；只统计未过期租约）
        if state.active_leases(&claim.peer_id, now) >= claim.quota.max_concurrent {
            state.counters.claims_denied += 1;
            state.counters.denied_quota_exceeded += 1;
            return ClaimOutcome::Denied(DenyReason::QuotaExceeded);
        }

        // 4. peer 声明表容量（R3-W2）：仅对**新** peer 生效（既有 peer 更新声明不增长表）。
        //    满表以既有 `DenyReason::QuotaExceeded` 拒绝新 peer——L0 `DenyReason` 为 closed 枚举
        //    （l0_extensibility_class_freeze），不新增变体；独立计数 `denied_peer_capacity` 可区分。
        //    先于限流判定：被拒请求不消耗频率窗口配额（与任务独占/配额/时长拒绝同序）。
        if !state.peer_limits.contains_key(&claim.peer_id)
            && state.peer_limits.len() >= self.peer_capacity
        {
            state.counters.claims_denied += 1;
            state.counters.denied_peer_capacity += 1;
            return ClaimOutcome::Denied(DenyReason::QuotaExceeded);
        }

        // 5. 所有状态校验通过后才扣频率配额（被拒请求不误计费）。
        // 锁序固定 state → rate_governor（全模块唯一取用顺序，无反向路径）。
        if let Err(reason) = self.check_rate_limit(&claim.peer_id) {
            state.counters.claims_denied += 1;
            state.counters.denied_rate_limited += 1;
            return ClaimOutcome::Denied(reason);
        }

        // 6. 原子提交：学习 peer 声明上限 + 插入/覆盖租约
        let lease = Lease {
            task_id: claim.task_id.clone(),
            peer_id: claim.peer_id.clone(),
            lease_until,
            renewable: true,
            duration_ms: claim.quota.max_duration_ms,
        };
        state
            .peer_limits
            .insert(claim.peer_id.clone(), claim.quota.max_concurrent);
        state.leases.insert(claim.task_id.clone(), lease.clone());
        state.counters.claims_granted += 1;
        ClaimOutcome::Granted(lease)
    }

    /// 以指定时刻 `now` 执行 handoff（`handoff` 委托此函数；测试可注入确定性时间）
    ///
    /// 判定顺序（全部在同一 `Mutex` 临界区内）：
    /// 1. `to_peer == HANDOFF` → 释放租约（含已过期租约的清理）；无租约则 `TaskNotFound`；
    /// 2. 无租约 → [`SchedError::TaskNotFound`]；
    /// 3. 租约已过期 → [`SchedError::LeaseExpired`]（即使目标为当前持有者），**零状态副作用**；
    /// 4. 目标为当前持有者 → 幂等 `Ok`（不改任何状态）；
    /// 5. 目标 peer 已声明上限且活跃租约已满 → [`SchedError::HandoffQuotaExceeded`]，
    ///    **零状态副作用**；未声明上限的 peer 不设配额拒绝；
    /// 6. 更新租约归属 `peer_id = to_peer`。
    pub(crate) fn handoff_at(
        &self,
        task_id: &str,
        to_peer: &str,
        now: Instant,
    ) -> Result<(), SchedError> {
        let key = TaskId::from(task_id);
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());

        // 回编排层：释放租约（HANDOFF 哨兵）；含已过期租约，单表移除即完成
        if to_peer == HANDOFF {
            return if state.leases.remove(&key).is_some() {
                state.counters.handoffs_released += 1;
                Ok(())
            } else {
                state.counters.handoffs_not_found += 1;
                Err(SchedError::TaskNotFound(key))
            };
        }

        let Some(lease) = state.leases.get(&key) else {
            state.counters.handoffs_not_found += 1;
            return Err(SchedError::TaskNotFound(key));
        };
        let (old_peer, lease_until) = (lease.peer_id.clone(), lease.lease_until);

        // 具名目标：过期租约不可移交（拒绝路径零副作用；即使目标为当前持有者；
        // 过期租约由 claim 接管或 reap 清理）
        if lease_until <= now {
            state.counters.handoffs_expired += 1;
            return Err(SchedError::LeaseExpired(key));
        }
        if old_peer == to_peer {
            state.counters.handoffs_ok += 1;
            return Ok(());
        }

        // 目标配额仅在目标 peer 已声明上限时校验（活跃数按未过期租约现算；
        // 本任务当前归属 old_peer，不重复计入 to_peer）
        if let Some(&limit) = state.peer_limits.get(to_peer) {
            let active = state.active_leases(to_peer, now);
            if active >= limit {
                state.counters.handoffs_quota_exceeded += 1;
                return Err(SchedError::HandoffQuotaExceeded {
                    task_id: key,
                    peer_id: to_peer.to_string(),
                    active,
                    limit,
                });
            }
        }

        if let Some(lease) = state.leases.get_mut(&key) {
            lease.peer_id = to_peer.to_string();
        }
        state.counters.handoffs_ok += 1;
        Ok(())
    }
}

impl PeerScheduler for SimplePeerScheduler {
    fn claim(&self, claim: &TodoClaim) -> ClaimOutcome {
        self.claim_at(claim, Instant::now())
    }

    fn renew_lease(&self, task_id: &str, peer_id: &str) -> Result<RenewOutcome, SchedError> {
        self.renew_lease_at(task_id, peer_id, Instant::now())
    }

    fn handoff(&self, task_id: &str, to_peer: &str) -> Result<(), SchedError> {
        self.handoff_at(task_id, to_peer, Instant::now())
    }

    fn should_run(&self, task_id: &str) -> ShouldRunVerdict {
        self.should_run_at(task_id, Instant::now())
    }

    fn lease_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .leases
            .len()
    }
}

impl SimplePeerScheduler {
    pub(crate) fn renew_lease_at(
        &self,
        task_id: &str,
        peer_id: &str,
        now: Instant,
    ) -> Result<RenewOutcome, SchedError> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let lease = state
            .leases
            .get_mut(task_id)
            .ok_or_else(|| SchedError::TaskNotFound(TaskId::from(task_id)))?;
        if lease.peer_id != peer_id {
            return Err(SchedError::LeaseHolderMismatch(
                TaskId::from(task_id),
                lease.peer_id.clone(),
                peer_id.to_string(),
            ));
        }
        if !lease.renewable {
            state.counters.renewals_not_renewable += 1;
            return Ok(RenewOutcome::NotRenewable);
        }
        if lease.lease_until <= now {
            state.counters.renewals_expired += 1;
            return Ok(RenewOutcome::Expired);
        }
        let Some(extended) = lease
            .lease_until
            .checked_add(Duration::from_millis(lease.duration_ms))
        else {
            state.counters.renewals_not_renewable += 1;
            return Ok(RenewOutcome::NotRenewable);
        };
        lease.lease_until = extended;
        state.counters.renewals_renewed += 1;
        Ok(RenewOutcome::Renewed)
    }

    pub(crate) fn should_run_at(&self, task_id: &str, now: Instant) -> ShouldRunVerdict {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        match state.leases.get(task_id) {
            None => ShouldRunVerdict::NoActionableWork,
            Some(lease) if lease.lease_until > now => ShouldRunVerdict::Run,
            Some(_) => ShouldRunVerdict::Defer,
        }
    }

    /// 回收过期租约（Phase 5）— 单临界区原子移除；活跃数由租约表现算，无需额外同步。
    ///
    /// 返回被移除的 task_id（按哈希表遍历序，调用方不应依赖顺序）。
    pub fn reap_expired_at(&self, now: Instant) -> Vec<String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.reap_expired_at(now)
    }

    /// 回收所有已过期租约（`Instant::now()`）。
    #[must_use]
    pub fn reap_expired(&self) -> Vec<String> {
        self.reap_expired_at(Instant::now())
    }

    /// 优先级辅助 — 高优先级任务在配额竞争时优先（未来扩展:priority_weight 加权）
    #[allow(dead_code)]
    fn priority_rank(p: Priority) -> u8 {
        match p {
            Priority::Low => 0,
            Priority::Medium => 1,
            Priority::High => 2,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // 测试码 unwrap 为 Rust 惯用法；E-5 lint 意在治理生产码
mod tests {
    use super::*;

    fn claim(task: &str, peer: &str) -> TodoClaim {
        TodoClaim::new(task, peer, Priority::Medium, 10_000)
    }

    fn short_quota(max_concurrent: usize, max_duration_ms: u64) -> crate::types::Quota {
        crate::types::Quota {
            max_concurrent,
            max_duration_ms,
            priority_weight: 1.0,
        }
    }

    /// claim 授予 — 正常路径返回租约
    #[test]
    fn claim_granted() {
        let s = SimplePeerScheduler::new();
        match s.claim(&claim("t1", "peer-a")) {
            ClaimOutcome::Granted(l) => {
                assert_eq!(l.task_id.as_str(), "t1");
                assert_eq!(l.peer_id, "peer-a");
                assert!(l.renewable);
            }
            ClaimOutcome::Denied(r) => panic!("不应拒绝: {r:?}"),
        }
        assert_eq!(s.lease_count(), 1);
    }

    /// 重复 claim 拒绝 — 任务独占（TaskClaimed）
    #[test]
    fn duplicate_claim_denied() {
        let s = SimplePeerScheduler::new();
        assert!(matches!(
            s.claim(&claim("t1", "peer-a")),
            ClaimOutcome::Granted(_)
        ));
        assert_eq!(
            s.claim(&claim("t1", "peer-b")),
            ClaimOutcome::Denied(DenyReason::TaskClaimed),
            "任务已被 claim 必须拒绝"
        );
    }

    /// 配额拒绝 — 并发超限（QuotaExceeded）
    #[test]
    fn quota_exceeded_denied() {
        let s = SimplePeerScheduler::new();
        let mut c = TodoClaim::new("t1", "peer-a", Priority::Medium, 10_000);
        c.quota.max_concurrent = 2;
        assert!(matches!(s.claim(&c), ClaimOutcome::Granted(_)));
        let mut c2 = TodoClaim::new("t2", "peer-a", Priority::Medium, 10_000);
        c2.quota.max_concurrent = 2;
        assert!(matches!(s.claim(&c2), ClaimOutcome::Granted(_)));
        let mut c3 = TodoClaim::new("t3", "peer-a", Priority::Medium, 10_000);
        c3.quota.max_concurrent = 2;
        assert_eq!(
            s.claim(&c3),
            ClaimOutcome::Denied(DenyReason::QuotaExceeded),
            "并发超限必须拒绝"
        );
    }

    /// 时长超限拒绝 — DurationExceedsQuota
    #[test]
    fn duration_exceeds_quota_denied() {
        let s = SimplePeerScheduler::new();
        let mut c = TodoClaim::new("t1", "peer-a", Priority::Medium, 999_999);
        c.quota.max_duration_ms = 1000;
        assert_eq!(
            s.claim(&c),
            ClaimOutcome::Denied(DenyReason::DurationExceedsQuota)
        );
    }

    /// renew — 持有者可续,非持有者报错,不存在任务报错
    #[test]
    fn renew_semantics() {
        let s = SimplePeerScheduler::new();
        let mut c = claim("t1", "peer-a");
        c.quota.max_duration_ms = 60_000;
        let _ = s.claim(&c);
        // 非持有者
        assert!(s.renew_lease("t1", "peer-b").is_err(), "非持有者必须报错");
        // 持有者
        assert_eq!(s.renew_lease("t1", "peer-a"), Ok(RenewOutcome::Renewed));
        // 不存在
        assert!(s.renew_lease("t-x", "peer-a").is_err());
    }

    /// handoff — 移交到 peer 与回编排层（HANDOFF）
    #[test]
    fn handoff_semantics() {
        let s = SimplePeerScheduler::new();
        let _ = s.claim(&claim("t1", "peer-a"));
        // 移交到 peer-b（未声明上限 → 允许）
        s.handoff("t1", "peer-b").expect("移交必须成功");
        let state = s.state.lock().unwrap();
        assert_eq!(
            state.leases.get("t1").map(|lease| lease.peer_id.as_str()),
            Some("peer-b")
        );
        drop(state);
        // 回编排层:租约释放
        s.handoff("t1", HANDOFF).expect("回编排层必须成功");
        assert_eq!(s.lease_count(), 0);
        // 不存在任务
        assert!(s.handoff("t-x", "peer-a").is_err());
    }

    /// should_run — 无租约=无工作;有效租约=Run;过期=Defer
    #[test]
    fn should_run_verdict() {
        let s = SimplePeerScheduler::new();
        assert_eq!(s.should_run("t1"), ShouldRunVerdict::NoActionableWork);
        let _ = s.claim(&claim("t1", "peer-a"));
        assert_eq!(s.should_run("t1"), ShouldRunVerdict::Run);
        // 过期租约:手动构造过期 lease
        {
            let mut state = s.state.lock().unwrap();
            state.leases.get_mut("t1").unwrap().lease_until =
                Instant::now() - Duration::from_secs(1);
        }
        assert_eq!(s.should_run("t1"), ShouldRunVerdict::Defer);
    }

    /// 并发 claim — 多线程无 panic 无竞争（单锁原子）;默认配额上限生效
    ///
    /// 期望:每 peer 默认 max_concurrent=4 → 8 线程 × 4 = 32 授予,
    /// 其余 48 被 QuotaExceeded 拒绝（并发上限是控制面硬约束,非丢失）。
    /// 租约时长取默认 `Quota::max_duration_ms`（300s），测试毫秒级完成不会过期。
    #[test]
    fn concurrent_claims() {
        let s = std::sync::Arc::new(SimplePeerScheduler::new());
        let mut granted = 0usize;
        let mut denied = 0usize;
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let s = std::sync::Arc::clone(&s);
                std::thread::spawn(move || {
                    let mut g = 0usize;
                    let mut d = 0usize;
                    for j in 0..10usize {
                        let c = TodoClaim::new(
                            format!("t{i}-{j}"),
                            format!("peer-{i}"),
                            Priority::Medium,
                            1_000,
                        );
                        match s.claim(&c) {
                            ClaimOutcome::Granted(_) => g += 1,
                            ClaimOutcome::Denied(DenyReason::QuotaExceeded) => d += 1,
                            ClaimOutcome::Denied(_) => {}
                        }
                    }
                    (g, d)
                })
            })
            .collect();
        for h in handles {
            let (g, d) = h.join().expect("线程应正常退出");
            granted += g;
            denied += d;
        }
        assert_eq!(granted, 8 * 4, "每 peer 恰 4 个授予（配额上限）");
        assert_eq!(denied, 8 * 6, "其余被配额拒绝");
        assert_eq!(s.lease_count(), 32, "全部授予必须可见");
    }

    /// 同 task_id 并发 claim 恰一个授予 — 锁定"独占检查与插入同一临界区"不变量
    ///
    /// WHY 需要此测（`duplicate_claim_denied` 单线程串行、`concurrent_claims` 各线程用
    /// **不同** task_id）：用 Barrier 对齐起跑放大竞态窗口，各线程用 distinct peer +
    /// 放宽配额，把"任务独占"与配额约束隔离；无论内部锁如何演进，同任务并发 claim 必须
    /// 恰一个 Granted 且租约表不出现双授予。
    #[test]
    fn concurrent_same_task_claim_grants_exactly_one() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        const N: usize = 16;
        let s = Arc::new(SimplePeerScheduler::new());
        let gate = Arc::new(Barrier::new(N));
        let granted = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..N)
            .map(|i| {
                let (s, gate, granted) = (Arc::clone(&s), Arc::clone(&gate), Arc::clone(&granted));
                std::thread::spawn(move || {
                    let mut c =
                        TodoClaim::new("t-race", format!("peer-{i}"), Priority::Medium, 10_000);
                    // 放宽配额:隔离"任务独占"竞态,拒绝只因 TaskClaimed 非 QuotaExceeded
                    c.quota.max_concurrent = 100;
                    gate.wait();
                    if matches!(s.claim(&c), ClaimOutcome::Granted(_)) {
                        granted.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("并发 claim 线程应正常退出");
        }
        assert_eq!(
            granted.load(Ordering::SeqCst),
            1,
            "同 task_id 并发 claim 必须恰一个 Granted"
        );
        assert_eq!(s.lease_count(), 1, "租约表不得出现双授予");
    }

    /// 同 peer 并发 claim 不超配额 — 锁定"配额判定与提交必须原子"不变量
    ///
    /// WHY：`max_concurrent=1` + distinct task_id + 同一 peer。若配额检查与提交分处
    /// 两个临界区，各线程都可能在检查窗口看到 active=0 而全部放行；单锁把判定与插入
    /// 并入同一临界区后，首个进入者提交 active=1，其余看到 active=1≥1 遭拒。
    /// 与 task 独占维度正交（各线程 task_id 唯一），Barrier 对齐放大竞态窗口。
    #[test]
    fn concurrent_distinct_task_respects_per_peer_quota() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        const N: usize = 16;
        let s = Arc::new(SimplePeerScheduler::new());
        let gate = Arc::new(Barrier::new(N));
        let granted = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..N)
            .map(|i| {
                let (s, gate, granted) = (Arc::clone(&s), Arc::clone(&gate), Arc::clone(&granted));
                std::thread::spawn(move || {
                    // 同一 peer、各用 distinct task_id → 只隔离配额维度,不触发 TaskClaimed
                    let mut c =
                        TodoClaim::new(format!("t-{i}"), "peer-shared", Priority::Medium, 10_000);
                    c.quota.max_concurrent = 1;
                    gate.wait();
                    if matches!(s.claim(&c), ClaimOutcome::Granted(_)) {
                        granted.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("并发 claim 线程应正常退出");
        }
        assert_eq!(
            granted.load(Ordering::SeqCst),
            1,
            "同 peer max_concurrent=1 并发下必须恰一个授予"
        );
        assert_eq!(s.lease_count(), 1, "并发计数不得被突破");
    }

    /// 默认 new() 不限流 — 同一 peer 多次认领均成功（只要不超并发配额）
    #[test]
    fn default_new_has_no_rate_limit() {
        let s = SimplePeerScheduler::new();
        for i in 0..50 {
            let mut c = TodoClaim::new(format!("t{i}"), "peer-a", Priority::Medium, 1_000);
            c.quota.max_concurrent = 100; // 放宽并发,隔离出“无频率限制”
            assert!(
                matches!(s.claim(&c), ClaimOutcome::Granted(_)),
                "默认调度器不得引入频率限制（§(b.4)(2) 默认 off）"
            );
        }
    }

    /// with_rate_limit 超频拒绝 — 同窗口内第 3 次认领遭 RateLimited
    #[test]
    fn rate_limit_denies_after_cap() {
        // 窗口 100s（足以覆盖测试执行时长）→ 同一窗口内上限 2 次
        let s = SimplePeerScheduler::with_rate_limit(2, 100_000);
        let mut c1 = claim("t1", "peer-a");
        c1.quota.max_concurrent = 100;
        let mut c2 = claim("t2", "peer-a");
        c2.quota.max_concurrent = 100;
        let mut c3 = claim("t3", "peer-a");
        c3.quota.max_concurrent = 100;
        assert!(matches!(s.claim(&c1), ClaimOutcome::Granted(_)));
        assert!(matches!(s.claim(&c2), ClaimOutcome::Granted(_)));
        assert_eq!(
            s.claim(&c3),
            ClaimOutcome::Denied(DenyReason::RateLimited),
            "超频率硬上限必须拒绝（防轮询风暴）"
        );
    }

    /// 频率护栏按 peer 隔离 — a 超频不影响 b 的独立配额
    #[test]
    fn rate_limit_is_per_peer() {
        let s = SimplePeerScheduler::with_rate_limit(1, 100_000);
        let mut ca = claim("t1", "peer-a");
        ca.quota.max_concurrent = 100;
        let mut cb = claim("t2", "peer-b");
        cb.quota.max_concurrent = 100;
        assert!(matches!(s.claim(&ca), ClaimOutcome::Granted(_)));
        let mut ca2 = claim("t3", "peer-a");
        ca2.quota.max_concurrent = 100;
        assert_eq!(s.claim(&ca2), ClaimOutcome::Denied(DenyReason::RateLimited));
        assert!(
            matches!(s.claim(&cb), ClaimOutcome::Granted(_)),
            "peer-b 有独立频率配额,不因 a 超频受连累"
        );
    }

    /// Phase 5:过期租约回收后释放 peer 并发容量。
    #[test]
    fn reap_expired_releases_capacity() {
        let s = SimplePeerScheduler::new();
        let mut c1 = claim("t1", "p1");
        c1.est_duration_ms = 10;
        c1.quota = short_quota(1, 10);
        assert!(matches!(s.claim(&c1), ClaimOutcome::Granted(_)));
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(s.reap_expired(), vec!["t1".to_string()]);
        assert_eq!(s.lease_count(), 0);
        let mut c2 = claim("t2", "p1");
        c2.est_duration_ms = 10;
        c2.quota = short_quota(1, 60_000);
        assert!(
            matches!(s.claim(&c2), ClaimOutcome::Granted(_)),
            "回收后同 peer 应能重新 claim（容量已释放）"
        );
    }

    /// Phase 5:续期不产生第二份租约。
    #[test]
    fn renew_lease_extends_without_double_count() {
        let s = SimplePeerScheduler::new();
        let c = claim("t1", "p1");
        assert!(matches!(s.claim(&c), ClaimOutcome::Granted(_)));
        assert_eq!(
            s.renew_lease("t1", "p1").expect("renew"),
            RenewOutcome::Renewed
        );
        assert_eq!(s.lease_count(), 1);
    }

    /// Phase 5:移交与回编排层释放租约。
    #[test]
    fn handoff_transfers_and_releases() {
        let s = SimplePeerScheduler::new();
        let c = claim("t1", "p1");
        assert!(matches!(s.claim(&c), ClaimOutcome::Granted(_)));
        s.handoff("t1", "p2").expect("handoff");
        assert_eq!(s.lease_count(), 1);
        assert_eq!(s.should_run("t1"), ShouldRunVerdict::Run);
        s.handoff("t1", HANDOFF).expect("handoff to orchestrator");
        assert_eq!(s.lease_count(), 0);
        assert_eq!(s.should_run("t1"), ShouldRunVerdict::NoActionableWork);
    }

    /// 过期租约可被同任务的新 claim 接管（无需外部先调 reap_expired），不残留旧 peer 占用
    #[test]
    fn claim_takes_over_expired_lease_for_same_task() {
        let s = SimplePeerScheduler::new();
        let base = Instant::now();
        let mut first = claim("t1", "p1");
        first.est_duration_ms = 10;
        first.quota = short_quota(1, 10);
        assert!(matches!(s.claim_at(&first, base), ClaimOutcome::Granted(_)));

        let later = base + Duration::from_millis(20);
        let mut second = claim("t1", "p2");
        second.est_duration_ms = 10;
        second.quota = short_quota(1, 60_000);
        match s.claim_at(&second, later) {
            ClaimOutcome::Granted(lease) => assert_eq!(lease.peer_id, "p2"),
            other => panic!("过期租约应可被接管,实际: {other:?}"),
        }
        assert_eq!(s.lease_count(), 1, "接管是覆盖而非追加租约");
        {
            let state = s.state.lock().unwrap();
            assert_eq!(
                state.active_leases("p1", later),
                0,
                "旧 peer 的过期租约不得再占配额"
            );
            assert_eq!(state.active_leases("p2", later), 1);
            assert_eq!(state.peer_limits.get("p2"), Some(&1));
        }
        assert_eq!(s.should_run("t1"), ShouldRunVerdict::Run);
    }

    /// handoff 目标 peer 已声明配额且活跃已满时必须拒绝，且租约/配额状态完全不变
    #[test]
    fn handoff_rejects_target_quota_exceeded_without_state_change() {
        let s = SimplePeerScheduler::new();
        // 先让 p2 认领一个任务：声明其上限 max_concurrent=1（active=1，已满）
        let mut p2_claim = claim("t0", "p2");
        p2_claim.quota.max_concurrent = 1;
        assert!(matches!(s.claim(&p2_claim), ClaimOutcome::Granted(_)));

        let mut p1_claim = claim("t1", "p1");
        p1_claim.quota.max_concurrent = 4;
        assert!(matches!(s.claim(&p1_claim), ClaimOutcome::Granted(_)));

        let err = s.handoff("t1", "p2").unwrap_err();
        assert_eq!(
            err,
            SchedError::HandoffQuotaExceeded {
                task_id: TaskId::from("t1"),
                peer_id: "p2".to_string(),
                active: 1,
                limit: 1,
            }
        );
        let now = Instant::now();
        let state = s.state.lock().unwrap();
        assert_eq!(state.leases.len(), 2, "拒绝后租约数不变");
        assert_eq!(
            state.leases.get("t1").map(|lease| lease.peer_id.as_str()),
            Some("p1"),
            "拒绝后租约归属不变"
        );
        assert_eq!(state.active_leases("p1", now), 1);
        assert_eq!(state.active_leases("p2", now), 1);
        assert_eq!(state.peer_limits.get("p1"), Some(&4));
        assert_eq!(state.peer_limits.get("p2"), Some(&1));
    }

    /// 同 peer 移交幂等；未声明上限的目标 peer 允许移交且不写入臆造限额
    #[test]
    fn handoff_same_peer_idempotent_and_undeclared_target_allowed() {
        let s = SimplePeerScheduler::new();
        let c = claim("t1", "p1");
        assert!(matches!(s.claim(&c), ClaimOutcome::Granted(_)));
        s.handoff("t1", "p1").expect("同 peer 移交应幂等成功");
        {
            let state = s.state.lock().unwrap();
            assert_eq!(state.leases.len(), 1);
            assert_eq!(
                state.leases.get("t1").map(|lease| lease.peer_id.as_str()),
                Some("p1")
            );
        }
        // 未声明上限的目标（从未成功 claim）：保持既有移交契约，允许且不生成 peer_limits 条目
        s.handoff("t1", "unknown-peer")
            .expect("未声明上限的 peer 移交应成功");
        let state = s.state.lock().unwrap();
        assert_eq!(
            state.leases.get("t1").map(|lease| lease.peer_id.as_str()),
            Some("unknown-peer")
        );
        assert_eq!(
            state.peer_limits.get("unknown-peer"),
            None,
            "不得为未声明上限的 peer 臆造配额"
        );
    }

    /// 目标 peer 一旦声明上限，后续移交即受该上限约束；重新声明后按新上限放行
    #[test]
    fn handoff_quota_enforced_only_after_target_declares_limit() {
        let s = SimplePeerScheduler::new();
        // p1 持有 t1/t2/t3
        for task in ["t1", "t2", "t3"] {
            let mut c = claim(task, "p1");
            c.quota.max_concurrent = 4;
            assert!(matches!(s.claim(&c), ClaimOutcome::Granted(_)));
        }
        // p2 声明上限 2（active=1）
        let mut p2_a = claim("x1", "p2");
        p2_a.quota.max_concurrent = 2;
        assert!(matches!(s.claim(&p2_a), ClaimOutcome::Granted(_)));

        // 首次移交：active 1 < 2 → 放行（此后 p2 active=2）
        s.handoff("t1", "p2").expect("目标尚有余量应放行");
        // 再次移交：active 2 >= 2 → 拒绝且不改归属
        assert_eq!(
            s.handoff("t2", "p2").unwrap_err(),
            SchedError::HandoffQuotaExceeded {
                task_id: TaskId::from("t2"),
                peer_id: "p2".to_string(),
                active: 2,
                limit: 2,
            }
        );
        assert_eq!(
            s.state
                .lock()
                .unwrap()
                .leases
                .get("t2")
                .map(|lease| lease.peer_id.as_str()),
            Some("p1")
        );

        // p2 重新声明上限为 4（active 2 < 4 → 可 claim，声明更新，active 变 3）
        let mut p2_b = claim("x2", "p2");
        p2_b.quota.max_concurrent = 4;
        assert!(matches!(s.claim(&p2_b), ClaimOutcome::Granted(_)));
        // 新上限 4 下 active 3 < 4 → 移交放行
        s.handoff("t2", "p2").expect("重新声明上限后应放行");
        assert_eq!(
            s.state.lock().unwrap().peer_limits.get("p2"),
            Some(&4),
            "peer 上限以最近一次成功声明为准"
        );
    }

    /// 过期租约具名移交拒绝且零副作用；HANDOFF 可清理过期租约并释放容量
    #[test]
    fn handoff_expired_lease_rejected_and_release_reclaims_capacity() {
        let s = SimplePeerScheduler::new();
        let mut c = claim("t1", "p1");
        c.est_duration_ms = 10;
        c.quota = short_quota(1, 10);
        assert!(matches!(s.claim(&c), ClaimOutcome::Granted(_)));
        std::thread::sleep(Duration::from_millis(25));

        // 过期租约：续期返回 Expired，具名移交返回 LeaseExpired 且不改变状态
        assert_eq!(s.renew_lease("t1", "p1"), Ok(RenewOutcome::Expired));
        assert_eq!(
            s.handoff("t1", "p2").unwrap_err(),
            SchedError::LeaseExpired(TaskId::from("t1"))
        );
        assert_eq!(s.lease_count(), 1, "拒绝路径不得移除租约");
        assert_eq!(
            s.state
                .lock()
                .unwrap()
                .leases
                .get("t1")
                .map(|lease| lease.peer_id.as_str()),
            Some("p1")
        );

        // 回编排层：清理过期租约并释放容量
        s.handoff("t1", HANDOFF).expect("HANDOFF 应清理过期租约");
        assert_eq!(s.lease_count(), 0);
        let mut next = claim("t2", "p1");
        next.est_duration_ms = 10;
        next.quota = short_quota(1, 60_000);
        assert!(
            matches!(s.claim(&next), ClaimOutcome::Granted(_)),
            "过期租约清理后同 peer 应可重新 claim"
        );
    }

    /// 被任务独占/配额/时长拒绝的 claim 不得消耗频率窗口配额
    #[test]
    fn rate_limit_not_consumed_by_rejected_claims() {
        let s = SimplePeerScheduler::with_rate_limit(1, 100_000);

        // 1) 时长超限拒绝不计费
        let mut bad = claim("t1", "p");
        bad.est_duration_ms = 2_000;
        bad.quota.max_duration_ms = 1_000;
        assert_eq!(
            s.claim(&bad),
            ClaimOutcome::Denied(DenyReason::DurationExceedsQuota)
        );

        // 2) 有效请求仍可获得唯一配额
        let mut good = claim("t1", "p");
        good.quota.max_concurrent = 100;
        assert!(
            matches!(s.claim(&good), ClaimOutcome::Granted(_)),
            "时长拒绝不应消耗限流配额"
        );

        // 3) 重复 claim 先命中任务独占（先于限流判定）
        let mut dup = claim("t1", "p");
        dup.quota.max_concurrent = 100;
        assert_eq!(s.claim(&dup), ClaimOutcome::Denied(DenyReason::TaskClaimed));

        // 4) 新任务此时才撞上频率上限，且拒绝不改变租约表
        let mut next = claim("t2", "p");
        next.quota.max_concurrent = 100;
        assert_eq!(
            s.claim(&next),
            ClaimOutcome::Denied(DenyReason::RateLimited)
        );
        assert_eq!(s.lease_count(), 1, "限流拒绝不得产生租约");

        // 配额拒绝同样不计费（独立调度器，上限 2：配额拒绝后仍剩第 2 个令牌）
        let quota_sched = SimplePeerScheduler::with_rate_limit(2, 100_000);
        let mut held = claim("t0", "p");
        held.quota.max_concurrent = 1;
        assert!(matches!(quota_sched.claim(&held), ClaimOutcome::Granted(_)));
        let mut over = claim("t1", "p");
        over.quota.max_concurrent = 1;
        assert_eq!(
            quota_sched.claim(&over),
            ClaimOutcome::Denied(DenyReason::QuotaExceeded),
            "配额拒绝应先于限流判定且不消耗窗口配额"
        );
        quota_sched.handoff("t0", HANDOFF).expect("释放 t0");
        let mut retry = claim("t1", "p");
        retry.quota.max_concurrent = 1;
        assert!(
            matches!(quota_sched.claim(&retry), ClaimOutcome::Granted(_)),
            "配额拒绝未消耗令牌，第 2 次有效 claim 应放行"
        );
        quota_sched.handoff("t1", HANDOFF).expect("释放 t1");
        let mut third = claim("t2", "p");
        third.quota.max_concurrent = 1;
        assert_eq!(
            quota_sched.claim(&third),
            ClaimOutcome::Denied(DenyReason::RateLimited),
            "两次有效 claim 后第 3 次撞上频率上限"
        );
    }

    /// claim 过期边界：`now == lease_until` 即视为过期可接管，早 1ms 仍独占
    #[test]
    fn claim_expiry_boundary_takes_over_only_when_expired() {
        let s = SimplePeerScheduler::new();
        let base = Instant::now();
        let mut first = claim("t1", "p1");
        first.est_duration_ms = 0;
        first.quota = short_quota(1, 10);
        assert!(matches!(s.claim_at(&first, base), ClaimOutcome::Granted(_)));

        let mut challenger = claim("t1", "p2");
        challenger.est_duration_ms = 10;
        challenger.quota = short_quota(1, 60_000);

        // 早 1ms：未过期 → TaskClaimed，租约仍归 p1
        assert_eq!(
            s.claim_at(&challenger, base + Duration::from_millis(9)),
            ClaimOutcome::Denied(DenyReason::TaskClaimed)
        );
        // 临界点 now == lease_until：按 `<=` 判定过期 → 可接管
        match s.claim_at(&challenger, base + Duration::from_millis(10)) {
            ClaimOutcome::Granted(lease) => assert_eq!(lease.peer_id, "p2"),
            other => panic!("now == lease_until 应判定过期并可接管,实际: {other:?}"),
        }
        assert_eq!(s.lease_count(), 1, "接管为覆盖而非追加");
        {
            let state = s.state.lock().unwrap();
            assert_eq!(
                state.active_leases("p1", base + Duration::from_millis(10)),
                0
            );
            assert_eq!(
                state.active_leases("p2", base + Duration::from_millis(10)),
                1
            );
        }
    }

    /// handoff 过期边界：`now == lease_until` 拒绝（含同 peer），早 1ms 放行；HANDOFF 可释放过期租约
    #[test]
    fn handoff_expiry_boundary_and_expired_same_peer_rejected() {
        let base = Instant::now();
        let mut c = claim("t1", "p1");
        c.est_duration_ms = 0;
        c.quota = short_quota(1, 10);

        // 早 1ms：未过期 → 具名移交成功
        let s_ok = SimplePeerScheduler::new();
        assert!(matches!(s_ok.claim_at(&c, base), ClaimOutcome::Granted(_)));
        s_ok.handoff_at("t1", "p2", base + Duration::from_millis(9))
            .expect("未过期应可移交");
        assert_eq!(
            s_ok.state
                .lock()
                .unwrap()
                .leases
                .get("t1")
                .map(|l| l.peer_id.as_str()),
            Some("p2")
        );

        // 临界点：具名移交（含同 peer）→ LeaseExpired 且零副作用
        let s_exp = SimplePeerScheduler::new();
        assert!(matches!(s_exp.claim_at(&c, base), ClaimOutcome::Granted(_)));
        let boundary = base + Duration::from_millis(10);
        assert_eq!(
            s_exp.handoff_at("t1", "p2", boundary).unwrap_err(),
            SchedError::LeaseExpired(TaskId::from("t1"))
        );
        assert_eq!(
            s_exp.handoff_at("t1", "p1", boundary).unwrap_err(),
            SchedError::LeaseExpired(TaskId::from("t1")),
            "过期租约即使目标为当前持有者也必须拒绝"
        );
        {
            let state = s_exp.state.lock().unwrap();
            assert_eq!(state.leases.len(), 1);
            assert_eq!(
                state.leases.get("t1").map(|l| l.peer_id.as_str()),
                Some("p1")
            );
        }
        // HANDOFF：释放过期租约
        s_exp
            .handoff_at("t1", HANDOFF, boundary)
            .expect("HANDOFF 应释放过期租约");
        assert_eq!(s_exp.lease_count(), 0);
    }

    /// reap 过期边界：`now == lease_until` 即回收，早 1ms 保留
    #[test]
    fn reap_expiry_boundary_is_inclusive() {
        let s = SimplePeerScheduler::new();
        let base = Instant::now();
        let mut c = claim("t1", "p1");
        c.est_duration_ms = 0;
        c.quota = short_quota(1, 10);
        assert!(matches!(s.claim_at(&c, base), ClaimOutcome::Granted(_)));

        assert!(s
            .reap_expired_at(base + Duration::from_millis(9))
            .is_empty());
        assert_eq!(s.lease_count(), 1);
        assert_eq!(
            s.reap_expired_at(base + Duration::from_millis(10)),
            vec!["t1".to_string()]
        );
        assert_eq!(s.lease_count(), 0);
    }

    /// handoff 目标配额只统计目标**未过期**租约：目标已有租约过期时不误拒
    #[test]
    fn handoff_counts_only_target_unexpired_leases() {
        let s = SimplePeerScheduler::new();
        let base = Instant::now();
        // p2 声明上限 1 并持有一份 10ms 短租约
        let mut p2_old = claim("x0", "p2");
        p2_old.est_duration_ms = 0;
        p2_old.quota = short_quota(1, 10);
        assert!(matches!(
            s.claim_at(&p2_old, base),
            ClaimOutcome::Granted(_)
        ));
        // p1 持有长租约 t1
        let mut p1_job = claim("t1", "p1");
        p1_job.est_duration_ms = 0;
        p1_job.quota = short_quota(4, 60_000);
        assert!(matches!(
            s.claim_at(&p1_job, base),
            ClaimOutcome::Granted(_)
        ));

        // 20ms 后 p2 的租约已过期但未 reap：活跃数现算为 0 → 移交放行
        let later = base + Duration::from_millis(20);
        s.handoff_at("t1", "p2", later)
            .expect("目标过期租约不应占用配额");
        let state = s.state.lock().unwrap();
        assert_eq!(state.leases.len(), 2, "过期租约仍留待 reap，不因移交被删");
        assert_eq!(state.active_leases("p2", later), 1, "仅 t1 计入 p2 活跃");
    }

    /// 限流拒绝时对过期租约的同任务接管零副作用（不得覆盖/移除原租约）
    #[test]
    fn rate_limited_takeover_of_expired_lease_is_side_effect_free() {
        let s = SimplePeerScheduler::with_rate_limit(1, 100_000);
        let base = Instant::now();
        // p2 先用掉本窗口唯一限流令牌（配额放宽以隔离限流维度）
        let mut p2_other = claim("u1", "p2");
        p2_other.est_duration_ms = 0;
        p2_other.quota.max_concurrent = 100;
        assert!(matches!(
            s.claim_at(&p2_other, base),
            ClaimOutcome::Granted(_)
        ));
        // p1 持有 10ms 短租约 t1
        let mut p1_job = claim("t1", "p1");
        p1_job.est_duration_ms = 0;
        p1_job.quota = short_quota(1, 10);
        assert!(matches!(
            s.claim_at(&p1_job, base),
            ClaimOutcome::Granted(_)
        ));

        // 20ms 后 p2 尝试接管过期租约 t1：状态校验通过（已过期 + 配额 1<100），但限流命中
        let later = base + Duration::from_millis(20);
        let mut takeover = claim("t1", "p2");
        takeover.est_duration_ms = 0;
        takeover.quota = short_quota(100, 60_000);
        assert_eq!(
            s.claim_at(&takeover, later),
            ClaimOutcome::Denied(DenyReason::RateLimited)
        );
        let state = s.state.lock().unwrap();
        assert_eq!(state.leases.len(), 2, "限流拒绝不得删除/覆盖过期租约");
        assert_eq!(
            state.leases.get("t1").map(|l| l.peer_id.as_str()),
            Some("p1")
        );
        assert_eq!(
            state.leases.get("t1").map(|l| l.lease_until),
            Some(base + Duration::from_millis(10)),
            "原租约到期时刻不得被改写"
        );
    }

    /// peer 配额声明在租约释放/过期回收后仍保留，防止空闲 peer 被连续 handoff 突破原上限
    #[test]
    fn declared_limit_is_retained_after_handoff_release_and_reap() {
        let base = Instant::now();
        // 路径 A：p2 声明上限 1 后主动释放租约
        let s = SimplePeerScheduler::new();
        let mut decl = claim("x0", "p2");
        decl.est_duration_ms = 0;
        decl.quota = short_quota(1, 60_000);
        assert!(matches!(s.claim_at(&decl, base), ClaimOutcome::Granted(_)));
        s.handoff_at("x0", HANDOFF, base).expect("释放 p2 租约");
        let mut t1 = claim("t1", "p1");
        t1.est_duration_ms = 0;
        t1.quota = short_quota(4, 60_000);
        let mut t2 = claim("t2", "p1");
        t2.est_duration_ms = 0;
        t2.quota = short_quota(4, 60_000);
        assert!(matches!(s.claim_at(&t1, base), ClaimOutcome::Granted(_)));
        assert!(matches!(s.claim_at(&t2, base), ClaimOutcome::Granted(_)));
        // 空闲后第 1 个 handoff 放行（0 < 1），第 2 个仍受保留的声明上限约束
        s.handoff_at("t1", "p2", base)
            .expect("空闲目标首个 handoff 放行");
        assert_eq!(
            s.handoff_at("t2", "p2", base).unwrap_err(),
            SchedError::HandoffQuotaExceeded {
                task_id: TaskId::from("t2"),
                peer_id: "p2".to_string(),
                active: 1,
                limit: 1,
            }
        );

        // 路径 B：p2 声明上限 1 后租约到期被 reap，声明同样保留
        let s2 = SimplePeerScheduler::new();
        let mut decl2 = claim("y0", "p2");
        decl2.est_duration_ms = 0;
        decl2.quota = short_quota(1, 10);
        assert!(matches!(
            s2.claim_at(&decl2, base),
            ClaimOutcome::Granted(_)
        ));
        let later = base + Duration::from_millis(20);
        assert_eq!(s2.reap_expired_at(later), vec!["y0".to_string()]);
        let mut a1 = claim("t1", "p1");
        a1.est_duration_ms = 0;
        a1.quota = short_quota(4, 60_000);
        let mut a2 = claim("t2", "p1");
        a2.est_duration_ms = 0;
        a2.quota = short_quota(4, 60_000);
        assert!(matches!(s2.claim_at(&a1, base), ClaimOutcome::Granted(_)));
        assert!(matches!(s2.claim_at(&a2, base), ClaimOutcome::Granted(_)));
        s2.handoff_at("t1", "p2", later)
            .expect("reap 后目标声明应仍生效且首个 handoff 放行");
        assert_eq!(
            s2.handoff_at("t2", "p2", later).unwrap_err(),
            SchedError::HandoffQuotaExceeded {
                task_id: TaskId::from("t2"),
                peer_id: "p2".to_string(),
                active: 1,
                limit: 1,
            }
        );
    }

    /// 到期时刻不可表示时拒绝而不 panic，且拒绝发生在限流扣费前
    #[test]
    fn unrepresentable_lease_deadline_is_denied_without_charging_rate_limit() {
        let s = SimplePeerScheduler::with_rate_limit(1, 100_000);
        let mut c = claim("t1", "p");
        c.est_duration_ms = 0;
        c.quota.max_duration_ms = u64::MAX;
        // 平台相关：部分平台 Instant 可表示 u64::MAX 毫秒偏移（按正常租约授予），
        // 不可表示时必须在步骤 1 以 DurationExceedsQuota 拒绝
        let representable = Instant::now()
            .checked_add(Duration::from_millis(u64::MAX))
            .is_some();
        match s.claim(&c) {
            ClaimOutcome::Denied(DenyReason::DurationExceedsQuota) => {
                assert!(!representable, "可表示的到期时刻不应被拒绝");
                assert!(
                    matches!(s.claim(&claim("t2", "p")), ClaimOutcome::Granted(_)),
                    "溢出拒绝发生在限流扣费前，唯一令牌仍应可用"
                );
            }
            ClaimOutcome::Granted(_) => assert!(representable, "不可表示的到期时刻必须拒绝"),
            other => panic!("意外结果: {other:?}"),
        }
    }

    #[test]
    fn stats_snapshot_counts_denials_expiry_and_quota() {
        let s = SimplePeerScheduler::new();
        let base = Instant::now();

        let mut first = claim("t1", "p1");
        first.est_duration_ms = 0;
        first.quota = short_quota(1, 100);
        assert!(matches!(s.claim_at(&first, base), ClaimOutcome::Granted(_)));

        let duplicate = claim("t1", "p2");
        assert_eq!(
            s.claim_at(&duplicate, base),
            ClaimOutcome::Denied(DenyReason::TaskClaimed)
        );

        let mut quota_denied = claim("t3", "p1");
        quota_denied.est_duration_ms = 0;
        quota_denied.quota = short_quota(1, 100);
        assert_eq!(
            s.claim_at(&quota_denied, base),
            ClaimOutcome::Denied(DenyReason::QuotaExceeded)
        );

        let mut duration_denied = claim("t4", "p2");
        duration_denied.est_duration_ms = 200;
        duration_denied.quota = short_quota(1, 100);
        assert_eq!(
            s.claim_at(&duration_denied, base),
            ClaimOutcome::Denied(DenyReason::DurationExceedsQuota)
        );

        let expired_at = base + Duration::from_millis(150);
        assert_eq!(
            s.handoff_at("t1", "p2", expired_at),
            Err(SchedError::LeaseExpired(TaskId::from("t1")))
        );
        assert_eq!(s.reap_expired_at(expired_at), vec!["t1".to_string()]);

        let stats = s.stats_snapshot();
        assert_eq!(stats.claims_granted, 1);
        assert_eq!(stats.claims_denied, 3);
        assert_eq!(stats.denied_task_claimed, 1);
        assert_eq!(stats.denied_quota_exceeded, 1);
        assert_eq!(stats.denied_duration_exceeds_quota, 1);
        assert_eq!(stats.handoffs_expired, 1);
        assert_eq!(stats.expired_reaped, 1);
        assert_eq!(stats.total_leases, 0);
        assert_eq!(stats.active_leases, 0);
        assert_eq!(stats.declared_peer_limits, 1);
        let text = stats.render_prometheus();
        assert!(text.contains("nexus_mas_sched_claims_granted_total 1"));
        assert!(text.contains("nexus_mas_sched_claims_denied_total 3"));
        assert!(text.contains("nexus_mas_sched_declared_peer_limits 1"));
        assert!(!text.contains("# EOF"));
        assert_eq!(stats.denied_peer_capacity, 0);
    }

    /// R3-W2：peer 声明表满（新 peer）→ 拒绝且计入 denied_peer_capacity，既有 peer 仍可重声明。
    #[test]
    fn peer_capacity_rejects_new_peer_when_full_and_counts() {
        let s = SimplePeerScheduler::new().with_peer_capacity(2);
        let mut a = claim("t-a", "peer-a");
        a.quota.max_concurrent = 4;
        let mut b = claim("t-b", "peer-b");
        b.quota.max_concurrent = 4;
        let mut c = claim("t-c", "peer-c");
        c.quota.max_concurrent = 4;
        assert!(matches!(s.claim(&a), ClaimOutcome::Granted(_)));
        assert!(matches!(s.claim(&b), ClaimOutcome::Granted(_)));
        // 表已满：新 peer 拒绝
        assert_eq!(
            s.claim(&c),
            ClaimOutcome::Denied(DenyReason::QuotaExceeded),
            "peer_limits 满表时新 peer 必须以既有 QuotaExceeded 拒绝（L0 闭枚举）"
        );
        // 既有 peer 重声明仍放行（不增长表）
        let mut a2 = claim("t-a2", "peer-a");
        a2.quota.max_concurrent = 2;
        assert!(
            matches!(s.claim(&a2), ClaimOutcome::Granted(_)),
            "既有 peer 重新声明不受容量上限限制"
        );
        let stats = s.stats_snapshot();
        assert_eq!(stats.declared_peer_limits, 2, "声明表规模恒 ≤ 容量上限");
        assert_eq!(stats.denied_peer_capacity, 1, "满表拒绝单独计数");
        assert_eq!(stats.denied_quota_exceeded, 0, "不得计入并发配额拒绝");
        assert_eq!(stats.claims_denied, 1);
        assert_eq!(stats.claims_granted, 3);
        let text = stats.render_prometheus();
        assert!(text.contains("nexus_mas_sched_denied_peer_capacity_total 1"));
    }

    /// R3-W2：容量边界——恰满 N 个 distinct peer 放行，第 N+1 个拒绝；重声明会刷新上限值。
    #[test]
    fn peer_capacity_boundary_exact_and_redeclare_updates_limit() {
        let s = SimplePeerScheduler::new().with_peer_capacity(2);
        let mut a = claim("t1", "p1");
        a.quota.max_concurrent = 3;
        let mut b = claim("t2", "p2");
        b.quota.max_concurrent = 3;
        assert!(matches!(s.claim(&a), ClaimOutcome::Granted(_)));
        assert!(matches!(s.claim(&b), ClaimOutcome::Granted(_)));
        assert_eq!(s.stats_snapshot().declared_peer_limits, 2);
        // p2 重新声明更大上限：条目原地更新而非新增
        let mut b2 = claim("t3", "p2");
        b2.quota.max_concurrent = 5;
        assert!(matches!(s.claim(&b2), ClaimOutcome::Granted(_)));
        assert_eq!(s.stats_snapshot().declared_peer_limits, 2, "重声明不增长表");
        {
            let state = s.state.lock().unwrap();
            assert_eq!(state.peer_limits.get("p2"), Some(&5));
        }
        // 第 3 个 distinct peer 拒绝
        let mut d = claim("t4", "p3");
        d.quota.max_concurrent = 1;
        assert_eq!(s.claim(&d), ClaimOutcome::Denied(DenyReason::QuotaExceeded));
        assert_eq!(s.stats_snapshot().declared_peer_limits, 2);
        assert_eq!(s.stats_snapshot().denied_peer_capacity, 1);
    }

    /// R3-W2：容量拒绝发生在限流扣费前 —— 被拒的新 peer 不进入限流窗口跟踪。
    #[test]
    fn peer_capacity_denial_does_not_consume_rate_limit_token() {
        let s = SimplePeerScheduler::with_rate_limit(1, 100_000).with_peer_capacity(1);
        let mut a = claim("t1", "p1");
        a.quota.max_concurrent = 100;
        assert!(matches!(s.claim(&a), ClaimOutcome::Granted(_)));
        // 新 peer 撞满表容量：拒绝且不进入频率护栏跟踪（未被扣费）
        let mut b = claim("t2", "p2");
        b.quota.max_concurrent = 100;
        assert_eq!(s.claim(&b), ClaimOutcome::Denied(DenyReason::QuotaExceeded));
        let tracked = s
            .rate_governor
            .as_ref()
            .map(|g| g.lock().unwrap().tracked_agents())
            .unwrap_or(0);
        assert_eq!(
            tracked, 1,
            "容量拒绝必须发生在限流扣费前（p2 不得进入限流窗口）"
        );
        // p1 已有 1 次（上限 1），本次才撞限流 → p1 的窗口仍按 1 计
        assert_eq!(
            s.claim(&claim("t3", "p1")),
            ClaimOutcome::Denied(DenyReason::RateLimited)
        );
    }

    /// R3-W2：容量 0 钳到 1（与 ShadowLog::with_capacity 同先例），至少容纳 1 个声明。
    #[test]
    fn peer_capacity_zero_clamps_to_one() {
        let s = SimplePeerScheduler::new().with_peer_capacity(0);
        assert!(matches!(
            s.claim(&claim("t1", "p1")),
            ClaimOutcome::Granted(_)
        ));
        assert_eq!(
            s.claim(&claim("t2", "p2")),
            ClaimOutcome::Denied(DenyReason::QuotaExceeded)
        );
        assert_eq!(s.stats_snapshot().declared_peer_limits, 1);
        assert_eq!(s.stats_snapshot().denied_peer_capacity, 1);
    }
}
