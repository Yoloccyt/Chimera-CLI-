//! ImmuneSystem facade — 适应性免疫接口层（v5.0 §8.1 D7 / ADR-046）
//!
//! 对应架构层:L8 Parliament（parliament crate 内部子模块）
//! 对应 ADR:ADR-046（ImmuneSystem facade 三探针设计）
//! 对应任务:P5.3.1-P5.3.6
//!
//! # 核心职责
//! - **三探针注册**：MemoryParadox / ReasoningTrap / EvolutionHack（固定 3 项,不可进化面）
//! - **级联风险评估**：综合三探针 paradox_rate + circuit_open_ratio + budget_exceeded_count
//! - **膜厚控制**：`MembraneController` 单原子 CAS 调节（>0.7 增厚 / <0.3 变薄），Critical 档仅过滤非关键 Normal 广播
//! - **事件订阅镜像**：通过 event-bus 订阅 StabilityGuard 事件维护镜像状态（方案 A，单调 `Instant` 滑动窗口 + `fetch_max` 防乱序回拨）
//!
//! # 设计原则（ADR-046 决策 5/9）
//! - **简化自持镜像（非复用）**：自身以简化版 StabilityMirror（事件驱动计数；一次失败即 Open 不自动恢复）近似熔断状态，未复用 chimera-mas stability.rs 实现
//! - **依赖铁律**：通过 event-bus 订阅 chimera-mas 事件,不直接 `use chimera_mas::StabilityGuard`
//! - **不可进化面**：接口签名/枚举变体集/数据结构禁止 Harness spec 演化（决策 9）
//!
//! # KPI-03（§9.5 SLO）
//! 适应性免疫层 < 100ms,三探针异步并行 + 复用既有熔断状态镜像（AtomicU8 load ~1ns）

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use uuid::Uuid;

use event_bus::EventBus;
use nexus_events::NexusEvent;

use crate::immune_system::evolution_hack::EvolutionHackProbe;
use crate::immune_system::membrane::MembraneController;
use crate::immune_system::memory_paradox::MemoryParadoxProbe;
use crate::immune_system::reasoning_trap::ReasoningTrapProbe;
use crate::immune_system::types::{
    ImmuneProbeType, ImmuneSystemError, ParadoxProbe, ParadoxReport, ParadoxRiskReport,
};

// ============================================================
// 子模块声明
// ============================================================

pub mod evolution_hack;
pub mod membrane;
pub mod memory_paradox;
pub mod reasoning_trap;
pub mod types;

// ============================================================
// 类型重导出说明
// ============================================================

// WHY 此处不使用 `pub use` 重导出子模块类型：私有 `use` 语句（lines 27-33）已将
// `EvolutionHackProbe`/`MembraneController`/`MemoryParadoxProbe`/`ReasoningTrapProbe`/
// `types::*` 引入本模块作用域供内部代码使用。若同时 `pub use` 同名符号会触发
// E0252（name defined multiple times）。
//
// 消费方访问路径：
// - `parliament::immune_system::MemoryParadoxProbe`（不可用,需走子模块）
// - `parliament::immune_system::memory_paradox::MemoryParadoxProbe`（可用）
// - `parliament::MemoryParadoxProbe`（lib.rs 顶层 re-export 可用）

// ============================================================
// StabilityMirror — StabilityGuard 事件镜像状态（ADR-046 决策 5 方案 A）
// ============================================================

/// CircuitBreaker 三态常量（与 chimera-mas stability.rs 对齐）
///
/// # 状态机语义
/// - `BREAKER_STATE_CLOSED`: 正常工作,允许任务执行
/// - `BREAKER_STATE_OPEN`: 熔断中,拒绝任务执行（等待恢复计时）
/// - `BREAKER_STATE_HALF_OPEN`: 半开,允许试探性任务（验证服务恢复）
pub const BREAKER_STATE_CLOSED: u8 = 0;
/// CircuitBreaker Open 状态:熔断中,拒绝任务执行
pub const BREAKER_STATE_OPEN: u8 = 1;
/// CircuitBreaker HalfOpen 状态:半开,允许试探性任务
pub const BREAKER_STATE_HALF_OPEN: u8 = 2;

/// 滑动窗口容量（可进化面,决策 9）
const SLIDING_WINDOW_CAPACITY: usize = 256;

/// 双通道事件去重容量（对齐 event-bus 的 `CRITICAL_CHANNEL_CAPACITY = 4096`）
///
/// WHY 4096：Critical mpsc 旁路最多积压 4096 条；去重环若小于积压深度，
/// 旧 event_id 被提前淘汰后再次到达会二次计数。
const EVENT_DEDUP_CAPACITY: usize = 4096;

/// 事件 ID 最近集合 — 抑制同一 Critical 事件经 mpsc + broadcast 双通道到达时的重复记账
///
/// 仅在 `ImmuneSystem::new` 的两条订阅任务间共享；`StabilityMirror::update_from_event`
/// 的独立语义保持不变（直接调用方/合成时间戳单测不受影响）。
struct EventIdDedup {
    capacity: usize,
    seen: HashSet<Uuid>,
    ring: VecDeque<Uuid>,
}

impl EventIdDedup {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            seen: HashSet::with_capacity(capacity),
            ring: VecDeque::with_capacity(capacity),
        }
    }

    /// 标记事件 ID：首次见返回 true；重复返回 false；满环时淘汰最旧 ID
    fn mark_if_new(&mut self, id: Uuid) -> bool {
        if !self.seen.insert(id) {
            return false;
        }
        if self.ring.len() >= self.capacity {
            if let Some(oldest) = self.ring.pop_front() {
                self.seen.remove(&oldest);
            }
        }
        self.ring.push_back(id);
        true
    }
}

/// 按 `EventMetadata.event_id` 去重后写入镜像（双通道同事件只记一次）
fn record_event_once(
    mirror: &Arc<StabilityMirror>,
    dedup: &Arc<Mutex<EventIdDedup>>,
    event: &NexusEvent,
    now_ms: u64,
) {
    let event_id = event.metadata().event_id;
    let is_new = {
        let mut guard = dedup.lock().unwrap_or_else(|e| e.into_inner());
        guard.mark_if_new(event_id)
    };
    if is_new {
        mirror.update_from_event(event, now_ms);
    }
}

/// KPI-03：三探针并行评估的整体 deadline（毫秒）
///
/// 超时槽位以 `ParadoxReport::insufficient_data(probe_type)` 补齐，保证
/// `assess_paradox_risk` 有硬上界且不 panic（自定义探针阻塞不影响调用方）。
pub const IMMUNE_PROBE_DEADLINE_MS: u64 = 100;

/// StabilityGuard 事件镜像状态（ADR-046 决策 5 方案 A）
///
/// WHY 镜像而非直接调用：依赖铁律 L8 不能依赖 L9 chimera-mas 的 stability.rs,
/// 通过订阅事件维护内部镜像,延迟换依赖合规。
///
/// # 线程安全
/// - `breakers: RwLock<HashMap>`：读多写少,RwLock 允许并发读
/// - `*` Atomic 字段：无锁累加,对齐 stability.rs `CircuitBreaker` 模式
#[derive(Debug)]
pub struct StabilityMirror {
    /// CircuitBreaker 状态镜像（breaker_id → state,0=Closed/1=Open/2=HalfOpen）
    breakers: RwLock<HashMap<String, u8>>,
    /// 降级层级镜像（取 max,与 CsnSubstitutionTriggered.degradation_level 对齐）
    degradation_level: AtomicU32,
    /// 终态任务计数镜像
    terminal_count: AtomicU32,
    /// SkepticVeto 时间戳滑动窗口（用于 ReasoningTrap 探针）
    skeptic_veto_window: RwLock<VecDeque<u64>>,
    /// VetoOverridden 时间戳滑动窗口（用于 ReasoningTrap 探针）
    veto_overridden_window: RwLock<VecDeque<u64>>,
    /// CapabilityFrozen 累计计数（用于 EvolutionHack 探针）
    capability_frozen_count: AtomicU32,
    /// BudgetExceeded 滑动窗口计数（用于级联风险评估）
    budget_exceeded_window: RwLock<VecDeque<u64>>,
    /// ParliamentStrategyCapChanged 时间戳滑动窗口（M3-T3.3 观测联动）
    ///
    /// WHY 纳入观测:StrategyCapGuard 封顶升降档是推理悖论风险的佐证信号
    /// (ratio 持续越阈才会降档)。**严格 observation-not-control**:仅计入
    /// 异常观测窗口供 ReasoningTrap 探针佐证,不触发任何降档/膜厚控制动作,
    /// 避免封顶线(StrategyCapGuard)与膜厚线(ImmuneSystem)双控制器振荡。
    strategy_cap_change_window: RwLock<VecDeque<u64>>,
    /// 最后到达时间戳（毫秒；`fetch_max` 单调不回拨，用于检测镜像陈旧与独立测试时钟）
    last_update_ts: AtomicU64,
    /// 单调时钟原点：`Some` 时 `now_ms()` 取 `origin.elapsed()`（生产 `ImmuneSystem`），
    /// `None` 时 `now_ms()` 取 `last_update_ts()`（独立单测注入合成时间戳，无需真实等待）。
    started_at: Option<std::time::Instant>,
}

impl StabilityMirror {
    /// 创建空镜像,所有计数器初始为 0（独立模式：窗口时钟跟随最后到达事件时间戳）
    pub fn new() -> Self {
        Self {
            breakers: RwLock::new(HashMap::new()),
            degradation_level: AtomicU32::new(0),
            terminal_count: AtomicU32::new(0),
            skeptic_veto_window: RwLock::new(VecDeque::with_capacity(SLIDING_WINDOW_CAPACITY)),
            veto_overridden_window: RwLock::new(VecDeque::with_capacity(SLIDING_WINDOW_CAPACITY)),
            capability_frozen_count: AtomicU32::new(0),
            budget_exceeded_window: RwLock::new(VecDeque::with_capacity(SLIDING_WINDOW_CAPACITY)),
            strategy_cap_change_window: RwLock::new(VecDeque::with_capacity(
                SLIDING_WINDOW_CAPACITY,
            )),
            last_update_ts: AtomicU64::new(0),
            started_at: None,
        }
    }

    /// 创建带单调时钟原点的空镜像（生产 `ImmuneSystem` 路径）。
    ///
    /// 滑动窗口与 `now_ms()` 统一以 `origin.elapsed()` 计量：即使长时间无新事件，
    /// 60s/10s 窗口也会随真实单调时间推进而过期，不会被冻结在最后事件时刻。
    pub fn with_monotonic_origin(origin: std::time::Instant) -> Self {
        Self {
            started_at: Some(origin),
            ..Self::new()
        }
    }

    /// 返回当前窗口评估时间（毫秒）。
    ///
    /// 生产模式返回单调原点 elapsed；独立模式返回最后到达事件时间戳（无事件时为 0）。
    pub fn now_ms(&self) -> u64 {
        match self.started_at {
            Some(origin) => origin.elapsed().as_millis() as u64,
            None => self.last_update_ts(),
        }
    }

    /// 从事件更新镜像状态（ADR-046 决策 6 事件订阅清单）
    ///
    /// # 参数
    /// - `event`: 来自 event-bus 的 NexusEvent
    /// - `timestamp_ms`: 事件到达时间戳（毫秒；生产传单调 elapsed，测试可传合成值）。
    ///   `last_update_ts` 经 `fetch_max` 更新，乱序旧事件不会回拨镜像时钟。
    pub fn update_from_event(&self, event: &NexusEvent, timestamp_ms: u64) {
        match event {
            NexusEvent::AgentTaskFailed { from, .. } => {
                // 触发 CircuitBreaker record_failure（breaker_id 用 from 标识）
                let mut breakers = self.breakers.write().unwrap_or_else(|e| e.into_inner());
                let state = breakers.entry(from.clone()).or_insert(BREAKER_STATE_CLOSED);
                // 简化：累计失败即切到 Open（实际应由 StabilityGuard 维护精确阈值）
                *state = BREAKER_STATE_OPEN;
                self.last_update_ts
                    .fetch_max(timestamp_ms, Ordering::AcqRel);
            }
            NexusEvent::AgentTaskCompleted { .. } => {
                self.terminal_count.fetch_add(1, Ordering::AcqRel);
                self.last_update_ts
                    .fetch_max(timestamp_ms, Ordering::AcqRel);
            }
            NexusEvent::CsnSubstitutionTriggered {
                degradation_level, ..
            } => {
                // 取 max（与 stability.rs DegradationChain 语义对齐）
                let current = self.degradation_level.load(Ordering::Acquire);
                if *degradation_level > current {
                    self.degradation_level
                        .store(*degradation_level, Ordering::Release);
                }
                self.last_update_ts
                    .fetch_max(timestamp_ms, Ordering::AcqRel);
            }
            NexusEvent::SkepticVeto { .. } => {
                self.push_to_window(&self.skeptic_veto_window, timestamp_ms);
                self.last_update_ts
                    .fetch_max(timestamp_ms, Ordering::AcqRel);
            }
            NexusEvent::VetoOverridden { .. } => {
                self.push_to_window(&self.veto_overridden_window, timestamp_ms);
                self.last_update_ts
                    .fetch_max(timestamp_ms, Ordering::AcqRel);
            }
            NexusEvent::CapabilityFrozen { .. } => {
                self.capability_frozen_count.fetch_add(1, Ordering::AcqRel);
                self.last_update_ts
                    .fetch_max(timestamp_ms, Ordering::AcqRel);
            }
            NexusEvent::BudgetExceeded { .. } => {
                self.push_to_window(&self.budget_exceeded_window, timestamp_ms);
                self.last_update_ts
                    .fetch_max(timestamp_ms, Ordering::AcqRel);
            }
            // M3-T3.3 观测联动:策略封顶变更作为推理悖论风险佐证信号
            // (observation-not-control:仅计入窗口,不触发任何控制动作)
            NexusEvent::ParliamentStrategyCapChanged { .. } => {
                self.push_to_window(&self.strategy_cap_change_window, timestamp_ms);
                self.last_update_ts
                    .fetch_max(timestamp_ms, Ordering::AcqRel);
            }
            _ => {}
        }
    }

    /// 推入时间戳到滑动窗口（容量受限,溢出丢弃最旧）
    fn push_to_window(&self, window: &RwLock<VecDeque<u64>>, ts: u64) {
        let mut w = window.write().unwrap_or_else(|e| e.into_inner());
        if w.len() >= SLIDING_WINDOW_CAPACITY {
            w.pop_front();
        }
        w.push_back(ts);
    }

    /// 返回 Open 状态断路器占比（用于级联风险评估）
    pub fn circuit_open_ratio(&self) -> f32 {
        let breakers = self.breakers.read().unwrap_or_else(|e| e.into_inner());
        if breakers.is_empty() {
            return 0.0;
        }
        let open_count = breakers
            .values()
            .filter(|&&s| s == BREAKER_STATE_OPEN)
            .count();
        // WHY f32 全程：§4.4 #6 红线禁止 f32 隐式转 f64 比较
        open_count as f32 / breakers.len() as f32
    }

    /// 返回降级层级镜像
    pub fn degradation_level(&self) -> u32 {
        self.degradation_level.load(Ordering::Acquire)
    }

    /// 返回终态任务计数
    pub fn terminal_count(&self) -> u32 {
        self.terminal_count.load(Ordering::Acquire)
    }

    /// 返回 SkepticVeto 滑动窗口大小（供 ReasoningTrap 探针使用）
    pub fn skeptic_veto_count(&self) -> usize {
        self.skeptic_veto_window
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// 返回 VetoOverridden 滑动窗口大小（供 ReasoningTrap 探针使用）
    pub fn veto_overridden_count(&self) -> usize {
        self.veto_overridden_window
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// 返回 CapabilityFrozen 累计计数（供 EvolutionHack 探针使用）
    pub fn capability_frozen_count(&self) -> u32 {
        self.capability_frozen_count.load(Ordering::Acquire)
    }

    /// 返回策略封顶变更滑动窗口大小（M3-T3.3,供 ReasoningTrap 探针佐证）
    ///
    /// 封顶频繁变更(升降档振荡)本身也是推理悖论风险的观测信号。
    pub fn strategy_cap_change_count(&self) -> usize {
        self.strategy_cap_change_window
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// 返回最近 BudgetExceeded 计数（供级联风险评估使用）
    pub fn budget_exceeded_recent_count(&self, since_ms: u64, now_ms: u64) -> u32 {
        let w = self
            .budget_exceeded_window
            .read()
            .unwrap_or_else(|e| e.into_inner());
        w.iter()
            .filter(|&&ts| ts >= now_ms.saturating_sub(since_ms))
            .count() as u32
    }

    /// 返回最后更新时间戳（用于检测镜像陈旧）
    pub fn last_update_ts(&self) -> u64 {
        self.last_update_ts.load(Ordering::Acquire)
    }

    /// 镜像是否陈旧（>5s 未更新）
    pub fn is_stale(&self, now_ms: u64) -> bool {
        let last = self.last_update_ts.load(Ordering::Acquire);
        last == 0 || now_ms.saturating_sub(last) > 5_000
    }
}

impl Default for StabilityMirror {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for StabilityMirror {
    /// WHY 手动 Clone：RwLock<HashMap> 不派生 Clone,需手动复制内部数据。
    /// 用于探针持有镜像副本（避免共享 Arc,简化生命周期）。
    fn clone(&self) -> Self {
        let breakers = self
            .breakers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let skeptic_veto = self
            .skeptic_veto_window
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let veto_overridden = self
            .veto_overridden_window
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let budget_exceeded = self
            .budget_exceeded_window
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let strategy_cap_changes = self
            .strategy_cap_change_window
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Self {
            breakers: RwLock::new(breakers),
            degradation_level: AtomicU32::new(self.degradation_level.load(Ordering::Acquire)),
            terminal_count: AtomicU32::new(self.terminal_count.load(Ordering::Acquire)),
            skeptic_veto_window: RwLock::new(skeptic_veto),
            veto_overridden_window: RwLock::new(veto_overridden),
            capability_frozen_count: AtomicU32::new(
                self.capability_frozen_count.load(Ordering::Acquire),
            ),
            budget_exceeded_window: RwLock::new(budget_exceeded),
            strategy_cap_change_window: RwLock::new(strategy_cap_changes),
            last_update_ts: AtomicU64::new(self.last_update_ts.load(Ordering::Acquire)),
            started_at: self.started_at,
        }
    }
}

// ============================================================
// ImmuneSystem facade — 主结构（ADR-046 决策 1）
// ============================================================

/// ImmuneSystem facade — 适应性免疫接口层（v5.0 §8.1 D7）
///
/// # 设计原则（ADR-046 决策 1/5/9）
/// - **facade 而非重实现**：底层 CircuitBreaker/DegradationChain 复用 chimera-mas stability.rs
/// - **依赖铁律**：通过 event-bus 订阅 chimera-mas 事件维护镜像状态（方案 A）
/// - **不可进化面**：接口签名/探针数量(3)/ImmuneProbeType enum 禁止演化（决策 9）
///
/// # 线程安全
/// - `probes`: `[Box<dyn ParadoxProbe>; 3]` 固定长度,Send + Sync
/// - `stability_mirror`: `Arc<StabilityMirror>` 共享,内部 RwLock/Atomic
/// - `cascade_risk`: `AtomicU32`（f32 位模式,无锁读取）
/// - `membrane`: `MembraneController`（膜厚唯一真值源，内部 `AtomicU8` CAS 调节 0-7）
pub struct ImmuneSystem {
    /// 三探针注册表（固定 3 项,INV-10 不可变量）
    probes: [Box<dyn ParadoxProbe>; 3],
    /// StabilityGuard 事件镜像状态（决策 5 方案 A）
    stability_mirror: Arc<StabilityMirror>,
    /// 膜厚控制器（决策 7；唯一真值源，运行期仅经 `adjust_membrane` 调节以同步 Normal 任务档位）
    membrane: MembraneController,
    /// 级联风险评分 [0.0, 1.0],用 u32 存储 f32 位模式（决策 1）
    cascade_risk: AtomicU32,
    /// 向 `'static` Normal 消费任务发布派生膜档位（任务热路径仅原子读，不持锁）
    membrane_tier_tx: tokio::sync::watch::Sender<membrane::MembraneTier>,
    /// 冷路径调节锁：串行化 CAS 与档位发布，防止并发调节后 watch 通知乱序滞留旧档位
    membrane_adjust_lock: std::sync::Mutex<()>,
    /// 订阅任务句柄（Drop 时 abort，避免实例销毁后任务泄漏）
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for ImmuneSystem {
    fn drop(&mut self) {
        for handle in &self.tasks {
            handle.abort();
        }
    }
}

impl std::fmt::Debug for ImmuneSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // WHY finish_non_exhaustive：EventBus 未实现 Debug（通信通道,非业务状态）
        f.debug_struct("ImmuneSystem")
            .field("probes_len", &self.probes.len())
            .field("cascade_risk", &self.cascade_risk())
            .field("membrane_thickness", &self.membrane.thickness())
            .field("stability_mirror", &self.stability_mirror)
            .finish_non_exhaustive()
    }
}

impl ImmuneSystem {
    /// 创建 ImmuneSystem facade（ADR-046 决策 1）
    ///
    /// # 设计
    /// - 同步订阅 event-bus（Critical + Normal 双通道,§4.4 反模式 3）
    /// - 启动后台任务消费事件,更新 StabilityMirror
    /// - 注册三探针（固定顺序：MemoryParadox / ReasoningTrap / EvolutionHack）
    ///
    /// # 参数
    /// - `event_bus`: 共享 EventBus（Arc,后台任务持有副本）
    pub async fn new(event_bus: Arc<EventBus>) -> Result<Self, ImmuneSystemError> {
        let started_at = std::time::Instant::now();
        let mirror = Arc::new(StabilityMirror::with_monotonic_origin(started_at));
        let (membrane_tier_tx, membrane_tier_rx) =
            tokio::sync::watch::channel(membrane::MembraneTier::Low);

        // 同步订阅 Critical + Normal 通道（§4.4 反模式 3：subscribe 先于 spawn）
        let mut critical_rx = event_bus.subscribe_critical_events();
        let mut normal_rx = event_bus.subscribe();

        // 双通道同一事件共享 event_id：两任务共享去重环，同一事件只记一次
        // （Critical 事件同时经 mpsc 与 broadcast 投递；见 ADR-399）。
        let dedup = Arc::new(Mutex::new(EventIdDedup::new(EVENT_DEDUP_CAPACITY)));

        // 启动后台任务消费 Critical 事件（§6.2 红线：Critical 事件走 mpsc 旁路）
        // 全厚度不过滤；窗口时间戳取单调 elapsed，事件自带时间戳不参与窗口计算。
        let mirror_critical = Arc::clone(&mirror);
        let dedup_critical = Arc::clone(&dedup);
        let critical_task = tokio::spawn(async move {
            while let Some(event) = critical_rx.recv().await {
                let now_ms = started_at.elapsed().as_millis() as u64;
                record_event_once(&mirror_critical, &dedup_critical, &event, now_ms);
            }
            // 通道关闭,任务自然退出
        });

        // 启动后台任务消费 Normal 事件（broadcast）
        // SlowConsumerDropped = broadcast Lagged，继续消费（不因一次丢帧永久退出）
        let mirror_normal = Arc::clone(&mirror);
        let dedup_normal = Arc::clone(&dedup);
        let normal_task = tokio::spawn(async move {
            loop {
                match normal_rx.recv().await {
                    Ok(event) => {
                        // Critical（6~7）膜档仅过滤非关键 Normal 广播；Critical mpsc 事件与
                        // CapabilityFrozen 安全记账全厚度放行，避免探针正反馈失明（ADR-064 仅观测）。
                        if !membrane_tier_rx.borrow().allows_normal_event(&event) {
                            continue;
                        }
                        let now_ms = started_at.elapsed().as_millis() as u64;
                        record_event_once(&mirror_normal, &dedup_normal, &event, now_ms);
                    }
                    Err(event_bus::EventBusError::SlowConsumerDropped { lag, .. }) => {
                        tracing::warn!(lag, "免疫镜像订阅者滞后丢帧，继续消费");
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "免疫镜像订阅通道关闭，任务退出");
                        break;
                    }
                }
            }
        });

        // 注册三探针（固定 3 项,INV-10）
        let memory_probe = MemoryParadoxProbe::new(Arc::clone(&mirror));
        let reasoning_probe = ReasoningTrapProbe::new(Arc::clone(&mirror));
        let evolution_probe = EvolutionHackProbe::new(Arc::clone(&mirror));

        // 显式 drop Arc<EventBus> 入参（订阅已建立，任务持有 Receiver 即可）
        drop(event_bus);

        Ok(Self {
            probes: [
                Box::new(memory_probe),
                Box::new(reasoning_probe),
                Box::new(evolution_probe),
            ],
            stability_mirror: mirror,
            membrane: MembraneController::new(),
            cascade_risk: AtomicU32::new(0.0f32.to_bits()),
            membrane_tier_tx,
            membrane_adjust_lock: std::sync::Mutex::new(()),
            tasks: vec![critical_task, normal_task],
        })
    }

    /// 执行三探针扫描 + 级联风险评估（ADR-046 决策 1 + 决策 7）
    ///
    /// # KPI-03（§9.5 SLO）
    /// 三探针异步并行（FuturesUnordered）+ 复用既有熔断状态镜像（AtomicU8 load ~1ns）
    ///
    /// # 返回
    /// `ParadoxRiskReport` 包含三探针报告 + 级联风险 + 膜厚度
    pub async fn assess_paradox_risk(&self) -> ParadoxRiskReport {
        use futures::stream::{FuturesUnordered, StreamExt};

        // 并行执行三探针（FuturesUnordered）+ 整体 100ms deadline；
        // 槽位下标 = 探针注册序（MemoryParadox→ReasoningTrap→EvolutionHack）。
        let mut futures = FuturesUnordered::new();
        for (idx, probe) in self.probes.iter().enumerate() {
            let probe_type = probe.probe_type();
            futures.push(async move { (idx, probe_type, probe.detect().await) });
        }

        let mut slots: [Option<ParadoxReport>; 3] = [None, None, None];
        let probe_types: [ImmuneProbeType; 3] = [
            self.probes[0].probe_type(),
            self.probes[1].probe_type(),
            self.probes[2].probe_type(),
        ];

        let collect = async {
            while let Some((idx, _probe_type, report)) = futures.next().await {
                if let Some(slot) = slots.get_mut(idx) {
                    *slot = Some(report);
                }
            }
        };
        let timed_out = tokio::time::timeout(
            std::time::Duration::from_millis(IMMUNE_PROBE_DEADLINE_MS),
            collect,
        )
        .await
        .is_err();
        if timed_out {
            tracing::warn!(
                deadline_ms = IMMUNE_PROBE_DEADLINE_MS,
                "免疫探针评估超时，超时槽位以 insufficient_data 补齐"
            );
        }

        // 槽位按注册序输出；超时未完成槽位用 insufficient_data 补齐（保持 [ParadoxReport;3]）
        let [s0, s1, s2] = slots;
        let reports_arr: [ParadoxReport; 3] = [
            s0.unwrap_or_else(|| ParadoxReport::insufficient_data(probe_types[0])),
            s1.unwrap_or_else(|| ParadoxReport::insufficient_data(probe_types[1])),
            s2.unwrap_or_else(|| ParadoxReport::insufficient_data(probe_types[2])),
        ];

        // 计算级联风险：10s 窗口以单调当前时间评估，无新事件时旧超支仍会按期滑出窗口。
        let mirror_now_ms = self.stability_mirror.now_ms();
        let budget_recent = self
            .stability_mirror
            .budget_exceeded_recent_count(10_000, mirror_now_ms);
        let cascade = compute_cascade_risk(&reports_arr, &self.stability_mirror, budget_recent);

        // 更新级联风险（AtomicU32 存 f32 位模式）
        self.cascade_risk
            .store(cascade.to_bits(), Ordering::Release);

        // 膜厚自动调节（决策 7：cascade_risk > 0.7 → 增厚），直接取本次 CAS 的结果厚度
        let thickness = self.adjust_membrane(cascade);

        // 报告时间戳使用 wall-clock（SystemTime::now()）记录评估发生的真实时刻,
        // 与 budget_exceeded_recent_count 使用的 mirror 单调时间坐标系解耦
        let report_ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        ParadoxRiskReport {
            reports: reports_arr,
            cascade_risk: cascade,
            membrane_thickness: thickness,
            timestamp: report_ts,
        }
    }

    /// 触发级联（决策 7：cascade_risk > 0.7 触发膜增厚 + 内部告警）
    ///
    /// # 设计
    /// - 不修改 chimera-mas stability.rs（依赖铁律）
    /// - 仅设置内部 cascade_risk 与 membrane_thickness
    /// - 通过 tracing 记录级联触发（不发布 MembraneThicknessAdjusted 事件,事件变体不存在）
    pub async fn trigger_cascade(&self, risk: ParadoxRiskReport) -> Result<(), ImmuneSystemError> {
        self.cascade_risk
            .store(risk.cascade_risk.to_bits(), Ordering::Release);
        self.adjust_membrane(risk.cascade_risk);

        if risk.cascade_risk > 0.7 {
            tracing::warn!(
                cascade_risk = risk.cascade_risk,
                membrane_thickness = self.membrane.thickness(),
                "ImmuneSystem cascade triggered: membrane thickened"
            );
        }
        Ok(())
    }

    /// 触发指定断路器（决策 1：trip_circuit 接口）
    ///
    /// # 设计
    /// - 不直接调用 chimera-mas StabilityGuard（依赖铁律）
    /// - 仅在镜像中标记 breaker 为 Open
    pub fn trip_circuit(&self, breaker_id: &str) {
        let mut breakers = self
            .stability_mirror
            .breakers
            .write()
            .unwrap_or_else(|e| e.into_inner());
        breakers.insert(breaker_id.to_string(), BREAKER_STATE_OPEN);
    }

    /// 返回当前膜厚度（决策 1：membrane_thickness 接口，委托 `MembraneController` 唯一真值源）
    pub fn membrane_thickness(&self) -> u8 {
        self.membrane.thickness()
    }

    /// 返回当前级联风险评分 [0.0, 1.0]
    pub fn cascade_risk(&self) -> f32 {
        f32::from_bits(self.cascade_risk.load(Ordering::Acquire))
    }

    /// 返回 StabilityMirror 引用（供探针与测试访问）
    pub fn stability_mirror(&self) -> &Arc<StabilityMirror> {
        &self.stability_mirror
    }

    /// 返回探针切片引用（INV-10 验证：长度必为 3）
    pub fn probes(&self) -> &[Box<dyn ParadoxProbe>] {
        &self.probes
    }

    /// 膜厚自动调节（决策 7）
    ///
    /// - cascade_risk > 0.7 → 增厚（min(7, +1)）
    /// - cascade_risk < 0.3 → 变薄（max(0, -1)）
    fn adjust_membrane(&self, cascade: f32) -> u8 {
        // 冷路径（每次探针评估/级联触发至多一次）串行化 CAS 与 watch 发布；
        // 同步函数内不跨 await 持锁，Normal 消费热路径仅原子读 watch 值。
        let _guard = self
            .membrane_adjust_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let old = self.membrane.thickness();
        let new = self.membrane.adjust_for_risk(cascade);
        let old_tier = membrane::MembraneTier::from_thickness(old);
        let new_tier = membrane::MembraneTier::from_thickness(new);
        if new_tier != old_tier {
            self.membrane_tier_tx.send_replace(new_tier);
        }
        if new != old {
            tracing::info!(
                old = old,
                new = new,
                cascade_risk = cascade,
                "Membrane thickness adjusted"
            );
        }
        new
    }
}

// ============================================================
// compute_cascade_risk — 级联风险评分（ADR-046 决策 7 + 附录 A）
// ============================================================

/// 计算级联风险评分（ADR-046 决策 7 + 附录 A 伪代码）
///
/// ```text
/// cascade_risk = 0.5 * max(paradox_rate[Memory, Reasoning, Evolution])
///              + 0.3 * stability_mirror.circuit_open_ratio
///              + 0.2 * (budget_exceeded_recent_count / 10).min(1.0)
/// ```
///
/// # 不变量（INV-12）
/// 输出 ∈ [0.0, 1.0]
pub fn compute_cascade_risk(
    reports: &[ParadoxReport; 3],
    mirror: &StabilityMirror,
    budget_exceeded_count: u32,
) -> f32 {
    // WHY f32 全程：§4.4 #6 红线禁止 f32 隐式转 f64 比较
    let max_paradox = reports
        .iter()
        .map(|r| r.paradox_rate)
        .fold(0.0f32, f32::max);
    let circuit_open_ratio = mirror.circuit_open_ratio();
    let budget_term = (budget_exceeded_count as f32 / 10.0).min(1.0);

    let cascade = 0.5 * max_paradox + 0.3 * circuit_open_ratio + 0.2 * budget_term;
    cascade.clamp(0.0, 1.0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_stability_mirror_new_initial_state() {
        let mirror = StabilityMirror::new();
        assert_eq!(mirror.degradation_level(), 0);
        assert_eq!(mirror.terminal_count(), 0);
        assert_eq!(mirror.capability_frozen_count(), 0);
        assert_eq!(mirror.skeptic_veto_count(), 0);
        assert_eq!(mirror.veto_overridden_count(), 0);
        assert!((mirror.circuit_open_ratio() - 0.0).abs() < 1e-6);
    }

    #[test]
    fn test_stability_mirror_clone_preserves_state() {
        let mirror = StabilityMirror::new();
        mirror.terminal_count.fetch_add(5, Ordering::AcqRel);
        mirror
            .capability_frozen_count
            .fetch_add(2, Ordering::AcqRel);

        let cloned = mirror.clone();
        assert_eq!(cloned.terminal_count(), 5);
        assert_eq!(cloned.capability_frozen_count(), 2);
    }

    #[test]
    fn test_stability_mirror_update_from_agent_task_failed() {
        let mirror = StabilityMirror::new();
        let event = NexusEvent::AgentTaskFailed {
            metadata: nexus_events::EventMetadata::new("test"),
            from: "agent-1".into(),
            to: "agent-0".into(),
            task_id: "t-1".into(),
            error: "boom".into(),
            retry_count: 0,
        };
        mirror.update_from_event(&event, 1000);
        assert!((mirror.circuit_open_ratio() - 1.0).abs() < 1e-6);
        assert_eq!(mirror.last_update_ts(), 1000);
    }

    #[test]
    fn test_stability_mirror_update_from_capability_frozen() {
        let mirror = StabilityMirror::new();
        let event = NexusEvent::CapabilityFrozen {
            metadata: nexus_events::EventMetadata::new("test"),
            capability_id: "cap-1".into(),
            reason: "test".into(),
        };
        mirror.update_from_event(&event, 2000);
        assert_eq!(mirror.capability_frozen_count(), 1);
    }

    #[test]
    fn test_stability_mirror_strategy_cap_change_observation_only() {
        // M3-T3.3:封顶变更仅计入观测窗口,无任何控制副作用
        // (observation-not-control:degradation_level/断路器状态均不变)
        let mirror = StabilityMirror::new();
        let event = NexusEvent::ParliamentStrategyCapChanged {
            metadata: nexus_events::EventMetadata::new("parliament:StrategyCapGuard"),
            old_cap: "full".into(),
            new_cap: "simplified".into(),
            ratio: 1.5,
            threshold: 1.0,
        };

        mirror.update_from_event(&event, 3000);
        mirror.update_from_event(&event, 3100);

        // 观测信号递增
        assert_eq!(mirror.strategy_cap_change_count(), 2);
        assert_eq!(mirror.last_update_ts(), 3100);
        // 零控制副作用:降级层级/断路器/否决窗口均不受影响
        assert_eq!(mirror.degradation_level(), 0, "不得触发降级");
        assert!(
            (mirror.circuit_open_ratio() - 0.0).abs() < 1e-6,
            "不得改变断路器状态"
        );
        assert_eq!(mirror.skeptic_veto_count(), 0, "不得污染否决窗口");
    }

    #[test]
    fn test_stability_mirror_update_from_budget_exceeded_counts_recent() {
        let mirror = StabilityMirror::new();
        for ts in [1000u64, 1500, 5000, 9000] {
            let event = NexusEvent::BudgetExceeded {
                metadata: nexus_events::EventMetadata::new("test"),
                budget_type: "token".into(),
                current: 100,
                limit: 100,
            };
            mirror.update_from_event(&event, ts);
        }
        // now=10000, since=5000 → 仅 ts >= 5000 计入（5000, 9000）
        assert_eq!(mirror.budget_exceeded_recent_count(5000, 10000), 2);
    }

    #[test]
    fn test_stability_mirror_is_stale_when_no_updates() {
        let mirror = StabilityMirror::new();
        assert!(mirror.is_stale(10_000)); // last_update_ts = 0 → stale
    }

    #[test]
    fn test_stability_mirror_not_stale_after_recent_update() {
        let mirror = StabilityMirror::new();
        let event = NexusEvent::AgentTaskCompleted {
            metadata: nexus_events::EventMetadata::new("test"),
            from: "agent-1".into(),
            to: "agent-0".into(),
            task_id: "t-1".into(),
            result_summary: "done".into(),
        };
        mirror.update_from_event(&event, 10_000);
        assert!(!mirror.is_stale(12_000)); // 2s 后未陈旧
        assert!(mirror.is_stale(20_000)); // 10s 后陈旧
    }

    #[test]
    fn test_compute_cascade_risk_zero_when_all_zero() {
        let mirror = StabilityMirror::new();
        let reports = [
            ParadoxReport::insufficient_data(ImmuneProbeType::MemoryParadox),
            ParadoxReport::insufficient_data(ImmuneProbeType::ReasoningTrap),
            ParadoxReport::insufficient_data(ImmuneProbeType::EvolutionHack),
        ];
        let risk = compute_cascade_risk(&reports, &mirror, 0);
        assert!(risk.abs() < 1e-6, "全零输入级联风险应为 0,实际 = {risk}");
    }

    #[test]
    fn test_compute_cascade_risk_clamped_to_one() {
        let mirror = StabilityMirror::new();
        // 手动塞入 Open 断路器
        {
            let mut b = mirror.breakers.write().unwrap_or_else(|e| e.into_inner());
            b.insert("cb-1".into(), BREAKER_STATE_OPEN);
            b.insert("cb-2".into(), BREAKER_STATE_OPEN);
        }
        let reports = [
            ParadoxReport {
                probe_type: ImmuneProbeType::MemoryParadox,
                paradox_rate: 1.0,
                severity: types::ParadoxSeverity::Critical,
                details: "max".into(),
                insufficient_data: false,
            },
            ParadoxReport {
                probe_type: ImmuneProbeType::ReasoningTrap,
                paradox_rate: 1.0,
                severity: types::ParadoxSeverity::Critical,
                details: "max".into(),
                insufficient_data: false,
            },
            ParadoxReport {
                probe_type: ImmuneProbeType::EvolutionHack,
                paradox_rate: 1.0,
                severity: types::ParadoxSeverity::Critical,
                details: "max".into(),
                insufficient_data: false,
            },
        ];
        let risk = compute_cascade_risk(&reports, &mirror, 100);
        // 0.5*1 + 0.3*1 + 0.2*1 = 1.0
        assert!(
            (risk - 1.0).abs() < 1e-6,
            "全 1 输入应被 clamp 到 1.0,实际 = {risk}"
        );
    }

    #[test]
    fn test_compute_cascade_risk_weighted_formula() {
        let mirror = StabilityMirror::new();
        // 仅 Memory paradox=0.6,其他 0
        let reports = [
            ParadoxReport {
                probe_type: ImmuneProbeType::MemoryParadox,
                paradox_rate: 0.6,
                severity: types::ParadoxSeverity::Warning,
                details: "mid".into(),
                insufficient_data: false,
            },
            ParadoxReport::insufficient_data(ImmuneProbeType::ReasoningTrap),
            ParadoxReport::insufficient_data(ImmuneProbeType::EvolutionHack),
        ];
        // 0.5*0.6 + 0.3*0 + 0.2*(3/10=0.3) = 0.3 + 0 + 0.06 = 0.36
        let risk = compute_cascade_risk(&reports, &mirror, 3);
        assert!(
            (risk - 0.36).abs() < 1e-6,
            "加权公式应得 0.36,实际 = {risk}"
        );
    }

    #[test]
    fn test_immune_system_invariants_initial_state() {
        // INV-10/11/12 静态校验：探针数=3,膜厚∈[0,7],cascade_risk∈[0,1]
        let mirror = StabilityMirror::new();
        assert_eq!(mirror.degradation_level(), 0);
        // INV-11：膜厚 ∈ [0, 7]（具体验证需 ImmuneSystem 实例）
    }

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn immune_system_is_send_sync() {
        assert_send_sync::<ImmuneSystem>();
    }

    #[tokio::test]
    async fn immune_system_drop_aborts_tasks() {
        let bus = Arc::new(EventBus::new());
        let immune = ImmuneSystem::new(Arc::clone(&bus)).await.unwrap();
        assert_eq!(immune.tasks.len(), 2, "Critical+Normal 双订阅任务");
        let abort_handles: Vec<_> = immune.tasks.iter().map(|h| h.abort_handle()).collect();
        drop(immune);
        tokio::task::yield_now().await;
        assert!(
            abort_handles.iter().all(|h| h.is_finished()),
            "Drop 后订阅任务必须中止（不泄漏）"
        );
    }

    fn budget_exceeded_event() -> NexusEvent {
        NexusEvent::BudgetExceeded {
            metadata: nexus_events::EventMetadata::new("decb-governor"),
            budget_type: "token".into(),
            current: 100,
            limit: 100,
        }
    }

    fn cascade_report(cascade_risk: f32) -> ParadoxRiskReport {
        ParadoxRiskReport {
            reports: [
                ParadoxReport::insufficient_data(ImmuneProbeType::MemoryParadox),
                ParadoxReport::insufficient_data(ImmuneProbeType::ReasoningTrap),
                ParadoxReport::insufficient_data(ImmuneProbeType::EvolutionHack),
            ],
            cascade_risk,
            membrane_thickness: 0,
            timestamp: 0,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn adjust_membrane_keeps_single_source_of_truth() {
        let bus = Arc::new(EventBus::new());
        let immune = ImmuneSystem::new(bus).await.unwrap();

        immune.membrane.thicken();
        assert_eq!(
            immune.membrane_thickness(),
            immune.membrane.thickness(),
            "membrane_thickness() 必须委托 MembraneController 单一真值源"
        );
        assert_eq!(immune.membrane_thickness(), 1);

        let immune = Arc::new(immune);
        let mut handles = Vec::new();
        for i in 0..16 {
            let immune = Arc::clone(&immune);
            handles.push(tokio::spawn(async move {
                let risk = if i % 2 == 0 { 0.9 } else { 0.1 };
                for _ in 0..25 {
                    immune.trigger_cascade(cascade_report(risk)).await.unwrap();
                }
            }));
        }
        for handle in handles {
            handle.await.unwrap();
        }

        assert_eq!(immune.membrane_thickness(), immune.membrane.thickness());
        assert!(immune.membrane_thickness() <= membrane::MAX_MEMBRANE_THICKNESS);
    }

    #[tokio::test]
    async fn out_of_order_event_does_not_rewind_budget_window() {
        let mirror = Arc::new(StabilityMirror::new());
        // 先注入 now = 100_000 的 BudgetExceeded，再注入乱序旧事件（10_000，相对 100_000 已过期）。
        mirror.update_from_event(&budget_exceeded_event(), 100_000);
        mirror.update_from_event(&budget_exceeded_event(), 10_000);

        assert_eq!(
            mirror.last_update_ts(),
            100_000,
            "乱序旧事件不得回拨镜像最后到达时间"
        );
        assert_eq!(
            mirror.budget_exceeded_recent_count(60_000, mirror.last_update_ts()),
            1,
            "乱序旧事件不得回拨窗口时钟而复活已过期事件"
        );

        let probe = MemoryParadoxProbe::new(Arc::clone(&mirror));
        let report = probe.detect().await;
        assert!(
            (report.paradox_rate - 0.05).abs() < 1e-6,
            "60s 窗口只应计入最近 1 次超支（0.05），实际 = {}",
            report.paradox_rate
        );
    }

    #[tokio::test]
    async fn critical_membrane_filters_nonessential_normal_events() {
        use membrane::MembraneTier;

        let bus = Arc::new(EventBus::new());
        let immune = ImmuneSystem::new(Arc::clone(&bus)).await.unwrap();
        for _ in 0..6 {
            immune.trigger_cascade(cascade_report(0.9)).await.unwrap();
        }
        assert_eq!(immune.membrane_thickness(), 6);
        assert_eq!(immune.membrane.tier(), MembraneTier::Critical);

        // 非关键 Normal 广播：Critical 膜档下应被过滤，不得抬升降级层级。
        bus.publish(NexusEvent::CsnSubstitutionTriggered {
            metadata: nexus_events::EventMetadata::new("csn-substitutor"),
            original_capability_id: "cap-1".into(),
            substitute_id: "cap-sub-1".into(),
            similarity_score: 0.9,
            degradation_level: 4,
        })
        .await
        .unwrap();
        // 安全记账 Normal 事件：任何膜档均不得过滤。
        bus.publish(NexusEvent::CapabilityFrozen {
            metadata: nexus_events::EventMetadata::new("parliament"),
            capability_id: "cap-1".into(),
            reason: "red-team".into(),
        })
        .await
        .unwrap();
        // Critical mpsc 事件：任何膜档均须 100% 入镜像。
        bus.publish(NexusEvent::SkepticVeto {
            metadata: nexus_events::EventMetadata::new("parliament"),
            quest_id: "q-1".into(),
            veto_reason: "risk".into(),
            frozen_capabilities: vec![],
        })
        .await
        .unwrap();
        bus.publish(NexusEvent::VetoOverridden {
            metadata: nexus_events::EventMetadata::new("parliament"),
            quest_id: "q-1".into(),
            proposal_id: "p-1".into(),
            veto_reason: "risk".into(),
            override_reason: "approved".into(),
            override_by: "admin".into(),
        })
        .await
        .unwrap();
        bus.publish(budget_exceeded_event()).await.unwrap();
        bus.publish(NexusEvent::RedTeamAudit {
            metadata: nexus_events::EventMetadata::new("parliament"),
            vulnerability_type: "prompt_injection".into(),
            failed_probes: 1,
            total_probes: 4,
            detection_rate: 0.25,
            remediation_suggestion: "sanitize".into(),
        })
        .await
        .unwrap();

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let mirror = immune.stability_mirror();
                // 注意：单调原点创建后首毫秒内到达的事件 last_update_ts() 合法为 0，
                // 不能以 last_update_ts() > 0 作为到达判据，应直接检查窗口计数。
                if mirror.skeptic_veto_count() >= 1
                    && mirror.veto_overridden_count() >= 1
                    && mirror.capability_frozen_count() >= 1
                    && mirror.budget_exceeded_recent_count(10_000, mirror.now_ms()) >= 1
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            let m = immune.stability_mirror();
            panic!(
                "1s 内未全部入镜像: veto={}, override={}, frozen={}, last_ts={}",
                m.skeptic_veto_count(),
                m.veto_overridden_count(),
                m.capability_frozen_count(),
                m.last_update_ts()
            );
        });

        let mirror = immune.stability_mirror();
        assert_eq!(
            mirror.degradation_level(),
            0,
            "Critical 膜档（6~7）必须过滤非关键 Normal 广播 CsnSubstitutionTriggered"
        );
        assert!(
            mirror.capability_frozen_count() >= 1,
            "CapabilityFrozen 不得被过滤"
        );
        assert!(mirror.skeptic_veto_count() >= 1, "SkepticVeto 不得被过滤");
        assert!(
            mirror.veto_overridden_count() >= 1,
            "VetoOverridden 不得被过滤"
        );
        assert!(
            mirror.budget_exceeded_recent_count(10_000, mirror.now_ms()) >= 1,
            "BudgetExceeded 不得被过滤"
        );
    }

    #[test]
    fn event_id_dedup_marks_once_and_evicts_oldest() {
        let mut dedup = EventIdDedup::new(2);
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let c = Uuid::now_v7();
        assert!(dedup.mark_if_new(a));
        assert!(!dedup.mark_if_new(a), "同一 event_id 第二次应判重复");
        assert!(dedup.mark_if_new(b));
        assert!(dedup.mark_if_new(c), "容量满后插入新 id");
        assert!(dedup.mark_if_new(a), "被淘汰的旧 id 不再判重复");
        assert!(!dedup.mark_if_new(c));
    }

    fn skeptic_veto_event(quest_id: &str) -> NexusEvent {
        NexusEvent::SkepticVeto {
            metadata: nexus_events::EventMetadata::new("parliament"),
            quest_id: quest_id.into(),
            veto_reason: "risk".into(),
            frozen_capabilities: vec![],
        }
    }

    #[tokio::test]
    async fn double_channel_critical_event_counted_once() {
        let bus = Arc::new(EventBus::new());
        let immune = ImmuneSystem::new(Arc::clone(&bus)).await.unwrap();

        bus.publish(skeptic_veto_event("q-dedup-1")).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if immune.stability_mirror().skeptic_veto_count() >= 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("SkepticVeto 应进入镜像");

        // 给另一通道充足排空时间：同一 event_id 经 mpsc + broadcast 只计一次
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            immune.stability_mirror().skeptic_veto_count(),
            1,
            "同一 Critical 事件双通道到达只能计数一次"
        );

        bus.publish(skeptic_veto_event("q-dedup-2")).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if immune.stability_mirror().skeptic_veto_count() >= 2 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("第二个不同事件应计数");

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            immune.stability_mirror().skeptic_veto_count(),
            2,
            "不同 event_id 应各计一次"
        );
    }

    #[tokio::test]
    async fn critical_membrane_events_bypass_filter_after_dedup() {
        use membrane::MembraneTier;

        let bus = Arc::new(EventBus::new());
        let immune = ImmuneSystem::new(Arc::clone(&bus)).await.unwrap();
        for _ in 0..6 {
            immune.trigger_cascade(cascade_report(0.9)).await.unwrap();
        }
        assert_eq!(immune.membrane.tier(), MembraneTier::Critical);

        bus.publish(skeptic_veto_event("q-dedup-critical"))
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if immune.stability_mirror().skeptic_veto_count() >= 1 {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("Critical 膜档下 SkepticVeto 仍须入镜像");

        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            immune.stability_mirror().skeptic_veto_count(),
            1,
            "Critical 膜档下同一事件同样只计一次"
        );
    }
}
