//! Bounded tool scheduler — two lanes + per-provider permits + waiter limit.
//!
//! The scheduler bounds actual provider executions, not merely queued futures:
//! `invoke_batch` may create all futures up front, but each future waits here
//! for a lane permit and a provider permit before touching the provider.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use super::budget::{ArbiterPermit, BudgetArbiter, BudgetLayer};
use super::types::{ToolDescriptor, ToolError, ToolInvocation, ToolPriority};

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
    /// 跨执行面仲裁许可（ADR-333 D4）：`None` = 仲裁面未启用或饱和
    /// fail-open，许可照常签发、仅不占全局预算。随本 permit 同生命周期。
    _arbiter: Option<ArbiterPermit>,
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

    /// Current scheduler state.
    fn snapshot(&self) -> SchedSnapshot;

    /// 装配期预设某 provider 的额度（P-11 注册期确定性化）。
    ///
    /// 默认 no-op：不追踪 per-provider 额度的调度器实现（测试桩）无需感知；
    /// [`BoundedToolScheduler`] 覆写为真实写入。
    fn seed_provider_cap(&self, _provider: &str, _declared_min: Option<usize>) {}
}

/// Fair-ish bounded scheduler.
pub struct BoundedToolScheduler {
    interactive: Arc<Semaphore>,
    background: Arc<Semaphore>,
    interactive_total: usize,
    background_total: usize,
    per_provider: Mutex<HashMap<String, Arc<Semaphore>>>,
    waiters: AtomicUsize,
    peak_in_flight: AtomicUsize,
    max_waiters: usize,
    max_provider_inflight: usize,
    /// 跨执行面预算仲裁面（ADR-333 D2）：`None` = 禁用 = 现状零行为变化。
    /// 仅装配期经 [`Self::with_arbiter`] 注入，热路径 None 分支零分配。
    arbiter: Option<Arc<BudgetArbiter>>,
}

impl BoundedToolScheduler {
    /// Create a scheduler. Lane and provider bounds are clamped to at least 1
    /// (a zero-capacity semaphore would deadlock forever); `max_waiters` may be
    /// zero to reject all waiters (useful for fail-fast tests).
    #[must_use]
    pub fn new(
        interactive_inflight: usize,
        background_inflight: usize,
        max_waiters: usize,
        max_provider_inflight: usize,
    ) -> Self {
        let interactive_total = interactive_inflight.max(1);
        let background_total = background_inflight.max(1);
        Self {
            interactive: Arc::new(Semaphore::new(interactive_total)),
            background: Arc::new(Semaphore::new(background_total)),
            interactive_total,
            background_total,
            per_provider: Mutex::new(HashMap::new()),
            waiters: AtomicUsize::new(0),
            peak_in_flight: AtomicUsize::new(0),
            max_waiters,
            max_provider_inflight: max_provider_inflight.max(1),
            arbiter: None,
        }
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

    fn interactive_in_flight(&self) -> usize {
        self.interactive_total
            .saturating_sub(self.interactive.available_permits())
    }

    fn background_in_flight(&self) -> usize {
        self.background_total
            .saturating_sub(self.background.available_permits())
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
        let current = self.waiters.fetch_add(1, Ordering::SeqCst) + 1;
        if current > self.max_waiters {
            self.waiters.fetch_sub(1, Ordering::SeqCst);
            return Err(ToolError::Overloaded { waiters: current });
        }
        let waiter = WaiterGuard {
            waiters: &self.waiters,
        };

        let lane = self.lane(inv.priority);
        // W5a：descriptor 声明值生效（0 = 无声明，取 config 值）
        let declared_cap = (desc.max_concurrency > 0).then_some(desc.max_concurrency);
        let provider = self.provider_semaphore(&desc.provider, declared_cap);

        // WHY 取序是 provider 先、lane 后（`ADR-234` A2-1 / `ADR-233` 追加节九 D3）：
        // 车道是**全局**槽位，provider 槽位只约束它自己那个 provider。反过来取
        // （旧写法）时，慢 provider 的等待者会先占满全局车道再去等自己的 provider 许可，
        // 于是"别的 provider 明明有空位却一条也进不去"——实测完成序
        // `["p-slow","p-slow","p-fast",…]`（`tests/scheduler_permit_order.rs`）。
        // 两个否决项留此备查：① 换回 lane 先取＝现状；② `futures::join!` 两把许可
        // 也不解决问题——lane 一就绪就被取得并持有到 provider 就绪，钉槽位的行为一模一样。
        // 固定全局顺序（provider→lane）不存在环路，故无死锁；残留代价是"持 provider
        // 许可等车道"会挡住同 provider 的后来者，但那时车道本就是全局瓶颈，它们照样得等。
        let provider_permit = tokio::select! {
            permit = provider.acquire_owned() => permit.map_err(|_| {
                ToolError::Cancelled(inv.call_id.clone())
            })?,
            _ = cancel.cancelled() => {
                return Err(ToolError::Cancelled(inv.call_id.clone()));
            }
        };
        // ADR-333 D4：consult 仲裁面（取 lane 许可前）。**fail-open**——
        // `None`（未启用或饱和）直接继续，不拒绝、不挂起、不引入新错误面：
        // 仲裁面只做预算分配，准入语义仍由 lane/provider/窗口三层原样执行。
        // 未启用分支（`arbiter=None`）仅一次 None 判空，零分配、零行为变化。
        let permit_arb = match &self.arbiter {
            Some(arbiter) => arbiter.try_acquire(BudgetLayer::ToolPlane),
            None => None,
        };
        let lane_permit = tokio::select! {
            permit = lane.acquire_owned() => permit.map_err(|_| {
                ToolError::Cancelled(inv.call_id.clone())
            })?,
            _ = cancel.cancelled() => {
                return Err(ToolError::Cancelled(inv.call_id.clone()));
            }
        };
        drop(waiter);

        let in_flight = self.interactive_in_flight() + self.background_in_flight();
        self.peak_in_flight.fetch_max(in_flight, Ordering::SeqCst);

        Ok(ToolPermit {
            _lane: lane_permit,
            _provider: provider_permit,
            _arbiter: permit_arb,
        })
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
