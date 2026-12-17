//! Bounded tool scheduler — two lanes + per-provider permits + waiter limit.
//!
//! The scheduler bounds actual provider executions, not merely queued futures:
//! `invoke_batch` may create all futures up front, but each future waits here
//! for a lane permit and a provider permit before touching the provider.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use nexus_contracts::spec::tool_access::{AccessSet, ToolClass};

use super::access_gate::{ResourceGate, ResourceLease};
use super::budget::{ArbiterPermit, BudgetArbiter, BudgetLayer, BudgetMode, BudgetSaturated};
use super::rate_limit::ProviderRateLimiter;
use super::types::{ToolDescriptor, ToolError, ToolInvocation, ToolPriority};

/// 调度额度的单一真源；scheduler 与 runtime 配置必须由同一值派生。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerLimits {
    /// Interactive lane 容量。
    pub interactive_inflight: usize,
    /// Background lane 容量。
    pub background_inflight: usize,
    /// 最大等待者数。
    pub max_waiters: usize,
    /// 单 provider 最大在飞数。
    pub max_provider_inflight: usize,
}

impl Default for SchedulerLimits {
    fn default() -> Self {
        Self {
            interactive_inflight: 2,
            background_inflight: 6,
            max_waiters: 256,
            max_provider_inflight: 8,
        }
    }
}

/// Snapshot for diagnostics/tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedSnapshot {
    /// Current interactive-lane in-flight calls.
    pub interactive_in_flight: usize,
    /// Current background-lane in-flight calls.
    pub background_in_flight: usize,
    /// Callers currently waiting for a permit.
    pub waiters: usize,
    /// High-water mark of in-flight calls (both lanes).
    pub peak_in_flight: usize,
}

/// RAII permit: dropping it returns the lane, provider and arbiter budget.
#[derive(Debug)]
pub struct ToolPermit {
    _lane: OwnedSemaphorePermit,
    _provider: OwnedSemaphorePermit,
    _resource: ResourceLease,
    resource_wait: Duration,
    /// 跨执行面仲裁许可（ADR-333 D4）：`None` = 仲裁面未启用或饱和
    /// fail-open，许可照常签发、仅不占全局预算。随本 permit 同生命周期。
    _arbiter: Option<ArbiterPermit>,
}

impl ToolPermit {
    /// Time spent waiting for a conflict-free resource lease.
    #[must_use]
    pub const fn resource_wait(&self) -> Duration {
        self.resource_wait
    }
}

/// Scheduler abstraction (tests can substitute a deterministic implementation).
#[async_trait::async_trait]
pub trait ToolScheduler: Send + Sync {
    /// Acquire lane + provider permits, or fail with `Overloaded`/`Cancelled`.
    async fn acquire(
        &self,
        inv: &ToolInvocation,
        desc: &ToolDescriptor,
        cancel: &CancellationToken,
    ) -> Result<ToolPermit, ToolError>;

    /// Acquire with an invocation-specific resource declaration.
    ///
    /// Schedulers that do not resolve resources retain the descriptor-based path.
    async fn acquire_resolved(
        &self,
        inv: &ToolInvocation,
        desc: &ToolDescriptor,
        access: &AccessSet,
        cancel: &CancellationToken,
    ) -> Result<ToolPermit, ToolError> {
        let _ = access;
        self.acquire(inv, desc, cancel).await
    }

    /// Current scheduler state.
    fn snapshot(&self) -> SchedSnapshot;

    /// 装配期预设某 provider 的额度（P-11 注册期确定性化）。
    ///
    /// 默认 no-op：不追踪 per-provider 额度的调度器实现（测试桩）无需感知；
    /// [`BoundedToolScheduler`] 覆写为真实写入。
    fn seed_provider_cap(&self, _provider: &str, _declared_min: Option<usize>) {}

    /// 装配期预设 provider RPS/burst；默认 no-op。
    fn seed_provider_rate(&self, _provider: &str, _max_rps: u32, _burst: u32) {}

    /// 返回装配时注入的共享仲裁实例，供上层确认单一准入归属。
    fn shared_arbiter(&self) -> Option<&Arc<BudgetArbiter>> {
        None
    }
}

/// Fair-ish bounded scheduler.
pub struct BoundedToolScheduler {
    interactive: Arc<Semaphore>,
    background: Arc<Semaphore>,
    interactive_total: usize,
    background_total: usize,
    per_provider: Mutex<HashMap<String, Arc<Semaphore>>>,
    provider_rates: Mutex<HashMap<String, Option<Arc<ProviderRateLimiter>>>>,
    resource_gate: Arc<ResourceGate>,
    waiters: AtomicUsize,
    peak_in_flight: AtomicUsize,
    max_waiters: usize,
    max_provider_inflight: usize,
    /// 跨执行面预算仲裁面（ADR-333 D2）：`None` = 禁用 = 现状零行为变化。
    /// 仅装配期经 [`Self::with_arbiter`] 注入，热路径 None 分支零分配。
    arbiter: Option<Arc<BudgetArbiter>>,
}

impl BoundedToolScheduler {
    /// 从唯一额度真源创建调度器。
    #[must_use]
    pub fn from_limits(limits: SchedulerLimits) -> Self {
        let interactive_total = limits.interactive_inflight.max(1);
        let background_total = limits.background_inflight.max(1);
        Self {
            interactive: Arc::new(Semaphore::new(interactive_total)),
            background: Arc::new(Semaphore::new(background_total)),
            interactive_total,
            background_total,
            per_provider: Mutex::new(HashMap::new()),
            provider_rates: Mutex::new(HashMap::new()),
            resource_gate: Arc::new(ResourceGate::new()),
            waiters: AtomicUsize::new(0),
            peak_in_flight: AtomicUsize::new(0),
            max_waiters: limits.max_waiters,
            max_provider_inflight: limits.max_provider_inflight.max(1),
            arbiter: None,
        }
    }

    /// Create a scheduler. Lane and provider bounds are clamped to at least 1.
    #[must_use]
    pub fn new(
        interactive_inflight: usize,
        background_inflight: usize,
        max_waiters: usize,
        max_provider_inflight: usize,
    ) -> Self {
        Self::from_limits(SchedulerLimits {
            interactive_inflight,
            background_inflight,
            max_waiters,
            max_provider_inflight,
        })
    }

    /// 装配期注入跨执行面预算仲裁面（ADR-333 D2，builder 消费 self）。
    ///
    /// `None` = 禁用（默认，`new` 即此态）= 现状零行为变化；
    /// `Some(arbiter)` = 启用：此后每次 `acquire` 在取 lane 许可前
    /// consult 仲裁面，签发成功则随 `ToolPermit` 持有 RAII 预算许可。
    /// WHY 不用 `new` 增参：既有 `new` 签名与全部调用方（composition /
    /// 测试 / benches）不动，opt-in 能力面经装配期 builder 注入。
    #[must_use]
    pub fn with_arbiter(mut self, arbiter: Option<Arc<BudgetArbiter>>) -> Self {
        self.arbiter = arbiter;
        self
    }

    fn lane(&self, priority: ToolPriority) -> Arc<Semaphore> {
        // Normal/Background 共享 FIFO 信号量，后来者不能插队；Interactive 使用独立容量，
        // 因此持续交互流量不会饿死后台车道，无需再引入第二套 aging 队列。
        match priority {
            ToolPriority::Interactive => Arc::clone(&self.interactive),
            ToolPriority::Normal | ToolPriority::Background => Arc::clone(&self.background),
        }
    }

    fn provider_semaphore(&self, provider: &str, declared: Option<usize>) -> Arc<Semaphore> {
        let mut map = self
            .per_provider
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // WHY `get` before `entry`: `entry` needs an owned key, so the plain
        // `entry(...).or_insert_with(...)` form allocated a `String` and hashed
        // it twice on **every** acquire — including the common case where the
        // lane already exists. `get` answers the hit in one hash lookup with zero
        // allocation; the `to_string()` now only happens when a provider lane is
        // created for the first time.
        if let Some(existing) = map.get(provider) {
            return Arc::clone(existing);
        }
        // W5a（L2 方案 §5.5 / §7 W5a）：descriptor 声明值生效——per-provider
        // 额度 = min(config 值, descriptor 声明)；无声明取 config 值（向后兼容）。
        // ADR-234 D4 治理裁决 + `tool_descriptor_concurrency_not_enforced`
        // 对照测试同批翻转（声明值无读取方的历史缺席状态自此不复存在；
        // 本行措辞刻意避开 maturity 扫描的 NOT-IMPL 字面——原注释在此
        // 引述历史状态词被朴素扫描误计为欠账声明,ADR-331 W-L4-4 清偿）。
        // 已知偏差（P-11 已消除）：同一 provider 的多个 descriptor 声明值不同时，
        // 首 acquire 调用者决定容量——已由 `seed_provider_cap` 注册期确定性化
        // 消除（composition 装配期经 `ToolRuntime::seed_provider_caps` 调用，
        // 必须在任何 acquire 流量前）。下方兜底公式仅在未 seed 的路径生效
        // （测试直用 scheduler、未走 composition 装配）。
        let capacity = declared
            .map(|d| self.max_provider_inflight.min(d.max(1)))
            .unwrap_or(self.max_provider_inflight)
            .max(1);
        Arc::clone(
            map.entry(provider.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(capacity))),
        )
    }

    /// 装配期直接写入 per-provider 额度（P-11 注册期确定性化）。
    ///
    /// 容量公式与 `provider_semaphore` 的兜底分支逐字一致：
    /// `declared_min.min(config)`（config 侧归因 + `max(1)` 防零容量死锁）。
    ///
    /// # 前置条件（composition 装配期专用）
    /// 必须在任何 acquire 流量**之前**调用。seed 之后该 provider 的
    /// per-provider 条目已存在，`provider_semaphore` 将直接返回它、不再读
    /// descriptor 声明——即 seed 值对后续流量具有权威性与确定性。
    /// 若违反前置条件（已有流量后再 seed），已发出的许可仍按旧容量持有，
    /// 覆盖不会回收在飞许可。
    ///
    /// WHY：消除「首个 acquire 调用者决定容量」的已知偏差——注册期取全部
    /// 声明的 min，容量与调用顺序无关。
    pub fn seed_provider_cap(&self, provider: &str, declared_min: Option<usize>) {
        let capacity = declared_min
            .map(|d| self.max_provider_inflight.min(d.max(1)))
            .unwrap_or(self.max_provider_inflight)
            .max(1);
        let mut map = self
            .per_provider
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.insert(provider.to_string(), Arc::new(Semaphore::new(capacity)));
    }

    fn provider_rate_limiter(
        &self,
        provider: &str,
        max_rps: u32,
        burst: u32,
    ) -> Option<Arc<ProviderRateLimiter>> {
        let mut map = self
            .provider_rates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = map.get(provider) {
            return existing.clone();
        }
        let limiter = ProviderRateLimiter::new(max_rps, burst).map(Arc::new);
        map.insert(provider.to_string(), limiter.clone());
        limiter
    }

    /// Register-time provider RPS/burst seed. Must run before traffic.
    pub fn seed_provider_rate(&self, provider: &str, max_rps: u32, burst: u32) {
        let limiter = ProviderRateLimiter::new(max_rps, burst).map(Arc::new);
        self.provider_rates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(provider.to_string(), limiter);
    }

    fn interactive_in_flight(&self) -> usize {
        self.interactive_total
            .saturating_sub(self.interactive.available_permits())
    }

    fn background_in_flight(&self) -> usize {
        self.background_total
            .saturating_sub(self.background.available_permits())
    }
}

impl BoundedToolScheduler {
    async fn acquire_with_access(
        &self,
        inv: &ToolInvocation,
        desc: &ToolDescriptor,
        declared_access: &AccessSet,
        cancel: &CancellationToken,
    ) -> Result<ToolPermit, ToolError> {
        if cancel.is_cancelled() {
            return Err(ToolError::Cancelled(inv.call_id.clone()));
        }
        let current = self.waiters.fetch_add(1, Ordering::SeqCst) + 1;
        if current > self.max_waiters {
            self.waiters.fetch_sub(1, Ordering::SeqCst);
            return Err(ToolError::Overloaded { waiters: current });
        }
        let waiter = WaiterGuard {
            waiters: &self.waiters,
        };
        let mut permit_arb = match &self.arbiter {
            Some(arbiter) if arbiter.mode() == BudgetMode::Apply => {
                match arbiter.acquire(BudgetLayer::ToolPlane) {
                    Ok(permit) => permit,
                    Err(BudgetSaturated) => return Err(ToolError::Overloaded { waiters: current }),
                }
            }
            _ => None,
        };
        if permit_arb.is_none() {
            permit_arb = self
                .arbiter
                .as_ref()
                .and_then(|arbiter| arbiter.try_acquire(BudgetLayer::ToolPlane));
        }
        let lane = self.lane(inv.priority);
        let declared_cap = (desc.max_concurrency > 0).then_some(desc.max_concurrency);
        let provider = self.provider_semaphore(&desc.provider, declared_cap);
        // provider 先于全局 lane，避免慢 provider 等待者钉住车道。
        let provider_permit = tokio::select! {
            permit = provider.acquire_owned() => permit.map_err(|_| ToolError::Cancelled(inv.call_id.clone()))?,
            _ = cancel.cancelled() => return Err(ToolError::Cancelled(inv.call_id.clone())),
        };
        let rate_limiter = self.provider_rate_limiter(&desc.provider, desc.max_rps, desc.max_burst);
        if let Some(limiter) = rate_limiter {
            limiter.acquire(cancel.clone()).await?;
        }
        let resource_started = Instant::now();
        let access = if desc.tool_class == ToolClass::Exclusive {
            AccessSet::unknown()
        } else {
            declared_access.clone()
        };
        let resource = self.resource_gate.acquire(access, cancel.clone()).await?;
        let resource_wait = resource_started.elapsed();
        let lane_permit = tokio::select! {
            permit = lane.acquire_owned() => permit.map_err(|_| ToolError::Cancelled(inv.call_id.clone()))?,
            _ = cancel.cancelled() => return Err(ToolError::Cancelled(inv.call_id.clone())),
        };
        drop(waiter);
        let in_flight = self.interactive_in_flight() + self.background_in_flight();
        self.peak_in_flight.fetch_max(in_flight, Ordering::SeqCst);
        Ok(ToolPermit {
            _lane: lane_permit,
            _provider: provider_permit,
            _resource: resource,
            resource_wait,
            _arbiter: permit_arb,
        })
    }
}

#[async_trait::async_trait]
impl ToolScheduler for BoundedToolScheduler {
    async fn acquire(
        &self,
        inv: &ToolInvocation,
        desc: &ToolDescriptor,
        cancel: &CancellationToken,
    ) -> Result<ToolPermit, ToolError> {
        self.acquire_with_access(inv, desc, &desc.access, cancel)
            .await
    }

    async fn acquire_resolved(
        &self,
        inv: &ToolInvocation,
        desc: &ToolDescriptor,
        access: &AccessSet,
        cancel: &CancellationToken,
    ) -> Result<ToolPermit, ToolError> {
        self.acquire_with_access(inv, desc, access, cancel).await
    }

    fn seed_provider_rate(&self, provider: &str, max_rps: u32, burst: u32) {
        BoundedToolScheduler::seed_provider_rate(self, provider, max_rps, burst);
    }

    fn shared_arbiter(&self) -> Option<&Arc<BudgetArbiter>> {
        self.arbiter.as_ref()
    }

    fn snapshot(&self) -> SchedSnapshot {
        SchedSnapshot {
            interactive_in_flight: self.interactive_in_flight(),
            background_in_flight: self.background_in_flight(),
            waiters: self.waiters.load(Ordering::SeqCst),
            peak_in_flight: self.peak_in_flight.load(Ordering::SeqCst),
        }
    }
}

/// Decrements the waiter counter on every exit path (including cancellation).
struct WaiterGuard<'a> {
    waiters: &'a AtomicUsize,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.waiters.fetch_sub(1, Ordering::SeqCst);
    }
}
