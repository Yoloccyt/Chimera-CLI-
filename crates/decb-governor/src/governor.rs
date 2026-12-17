//! DECB 治理器主逻辑 — 预算系数计算、档位切换、溢出检测与消耗统计
//!
//! 对应架构层:L8 Parliament
//! 对应创新点:DECB(Dual-tier Cognitive Budget)
//!
//! # 设计决策(WHY)
//! - `tier_state` 用 `Arc<Mutex<TierState>>`:档位判定与切换是 check-then-act 模式,
//!   必须原子化(§6 架构红线:竞态防护)。Arc 允许后台溢出监控任务共享状态。
//! - `total_consumption` 用 `Arc<Mutex<f64>>`:消耗累加是读-改-写,需原子性。
//!   Arc 允许后台监控任务读取当前消耗。
//! - `consumption_count` 用 `AtomicU64`:无锁计数,高频写入无争抢。
//! - `current_coefficient` 用 `Arc<Mutex<f32>>`:compute_budget 写、get_stats 读,
//!   Arc 允许后台溢出监控克隆并读取真实系数(§4.3 锁策略)。
//! - `overflow_latch` 用 `Arc<OverflowLatch>`:同步记账与后台监控共享溢出边沿锁存,
//!   避免持续超支刷 `BudgetExceeded` Critical 风暴。
//! - `OverflowDetector` 为 Clone:后台任务持有独立副本,避免与主线程争抢。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use event_bus::EventBus;
use nexus_events::{BudgetMetricsPayload, EventMetadata, NexusEvent};
use tracing::{error, info, warn};

use crate::config::DecbConfig;
use crate::error::DecbError;
use crate::overflow::OverflowDetector;
use crate::types::{BudgetConsumption, BudgetStats, BudgetTier, QuestBudgetInput};

/// 每 N 次消耗记录发布一次统计
const STATS_REPORT_INTERVAL: u64 = 100;

/// 1 小时秒数(紧急度计算用)
const ONE_HOUR_SECS: i64 = 3_600;
/// 1 天秒数(紧急度计算用)
const ONE_DAY_SECS: i64 = 86_400;

/// 档位状态(原子操作单元,包含当前档位与上次切换时间)
///
/// WHY 合并到一个结构体:switch_tier 需要同时读取当前档位、检查滞后时间、
/// 更新档位与切换时间,必须在同一个锁中完成,保证 check-then-act 原子性。
#[derive(Debug)]
struct TierState {
    /// 当前档位
    current_tier: BudgetTier,
    /// 上次档位切换时间(UTC),用于滞后机制
    last_switch_time: Option<DateTime<Utc>>,
}

/// 档位优先级 — 判断升级路径(§16.4 孤儿治理 ResourceRecovered 发布辅助)
///
/// 升级顺序: Degraded(0) < LowTier(1) < HighTier(2)。
/// 降级为逆序;同级比较返回相等。
fn tier_priority(tier: BudgetTier) -> u8 {
    match tier {
        BudgetTier::HighTier => 2,
        BudgetTier::LowTier => 1,
        BudgetTier::Degraded => 0,
    }
}

/// 溢出事件边沿锁存 — 抑制持续超支期间的 `BudgetExceeded` Critical 风暴
///
/// - `degrade_crossed`:已跨越 `overflow_degrade_ratio`(首次跨越发送 `BudgetExceeded`)
/// - `degraded_rejected`:Degraded 模式下已拒绝过记账(首次拒绝边沿补发 `BudgetExceeded`)
/// - `overflow_degraded`:当前低档位由溢出降级触发(在 `tier_state` 锁内读写;
///   仅置位时后台监控才允许在消耗回落后自动恢复 `HighTier`)
///
/// 前两者在消耗回落至 `overflow_degrade_ratio` 以下时复位;三者均在 `reset_budget` 时复位。
#[derive(Debug, Default)]
struct OverflowLatch {
    degrade_crossed: AtomicBool,
    degraded_rejected: AtomicBool,
    overflow_degraded: AtomicBool,
}

impl OverflowLatch {
    /// 复位告警边沿锁存,保留 `overflow_degraded` 供后台监控完成溢出恢复
    fn reset_event_edges(&self) {
        self.degrade_crossed.store(false, Ordering::Relaxed);
        self.degraded_rejected.store(false, Ordering::Relaxed);
    }

    /// 预算重置时复位全部锁存状态
    fn reset_all(&self) {
        self.reset_event_edges();
        self.overflow_degraded.store(false, Ordering::Relaxed);
    }
}

/// 计算预算利用率(保留上界不截断,以支持 `overflow_critical_ratio > 1.0` 的合法配置)
fn utilization_ratio(total_consumption: f64, total_budget_limit: f64) -> f64 {
    if total_budget_limit > 0.0 {
        (total_consumption / total_budget_limit).max(0.0)
    } else {
        1.0
    }
}

/// 以锁内最新消耗复核溢出建议:实时溢出严重度高于请求档位时取更高严重度档位,
/// 防止并发旧快照(如 85% 时刻的 `LowTier`)覆盖已提交的 `Degraded` 或误触发恢复。
/// 返回 `(resolved_target, overflow_active)`。
fn resolve_overflow_target(
    requested: BudgetTier,
    current_total: f64,
    detector: &OverflowDetector,
) -> (BudgetTier, bool) {
    match detector.check_overflow(current_total) {
        Some(suggested) if tier_priority(suggested) < tier_priority(requested) => (suggested, true),
        Some(_) => (requested, true),
        None => (requested, false),
    }
}

/// 冷却判定(同步 `switch_tier` 与后台监控共用):
/// 临界安全升级豁免冷却;其余切换(含恢复升档)受 `tier_switch_lag_ms` 约束。
fn is_tier_switch_allowed(
    last_switch: Option<DateTime<Utc>>,
    lag_ms: u64,
    critical_escalation: bool,
    now: DateTime<Utc>,
) -> bool {
    if critical_escalation {
        return true;
    }
    last_switch.is_none_or(|last| {
        let elapsed = now.signed_duration_since(last);
        elapsed >= chrono::Duration::milliseconds(lag_ms as i64)
    })
}

/// 发布 `BudgetExceeded` `[Critical]` 事件(同步/后台路径共用)
///
/// WHY publish_blocking:与 `publish().await` 展开同一 `dispatch_one_impl!`,
/// 不依赖 tokio 运行时且同步投递,同步 `#[test]` 与后台任务均安全。
fn publish_budget_exceeded(event_bus: &EventBus, current_total: f64, total_budget_limit: f64) {
    let event = NexusEvent::BudgetExceeded {
        metadata: EventMetadata::new("decb-governor"),
        budget_type: "total_cost".to_string(),
        current: current_total as u64,
        limit: total_budget_limit as u64,
    };
    if let Err(e) = event_bus.publish_blocking(event) {
        warn!(error = %e, "发布 BudgetExceeded 事件失败");
    }
}

/// 档位切换事件统一出口 — 同步 `switch_tier` 与后台 `spawn_overflow_monitor` 共用
///
/// 读取真实 `current_coefficient` 发布 `BudgetAdjusted`;恢复升档
/// (`tier_priority(new) > tier_priority(old)`)时配对发布 `ResourceRecovered`(§16.4)。
/// 锁均在函数内短临界区获取并即刻释放,绝不持锁调用本函数或跨 `.await`。
fn publish_tier_transition(
    event_bus: &EventBus,
    current_coefficient: &Mutex<f32>,
    old_tier: BudgetTier,
    new_tier: BudgetTier,
    reason: &str,
) {
    info!(old_tier = %old_tier, new_tier = %new_tier, reason = %reason, "Budget tier switched");

    let coefficient = *current_coefficient
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let adjusted = NexusEvent::BudgetAdjusted {
        metadata: EventMetadata::new("decb-governor"),
        quest_id: String::new(),
        old_tier: old_tier.to_string(),
        new_tier: new_tier.to_string(),
        coefficient,
        reason: reason.to_string(),
    };
    if let Err(e) = event_bus.publish_blocking(adjusted) {
        warn!(error = %e, "发布 BudgetAdjusted 事件失败");
    }

    if tier_priority(new_tier) > tier_priority(old_tier) {
        let recovered = NexusEvent::ResourceRecovered {
            metadata: EventMetadata::new("decb-governor"),
            resource_type: "token".to_string(),
        };
        if let Err(e) = event_bus.publish_blocking(recovered) {
            warn!(error = %e, "发布 ResourceRecovered 事件失败");
        }
    }
}

/// DECB 治理器 — 双档认知预算治理核心
///
/// 维护预算系数、档位状态与消耗统计,提供:
/// - 连续可调预算系数计算(基于复杂度/紧急度/剩余预算)
/// - 高低档自动切换(带滞后机制,防止抖动)
/// - 预算溢出检测与降级(后台监控 + 自动降级链路)
/// - 预算消耗统计(累计消耗、利用率、剩余预算)
///
/// # 线程安全
/// - `tier_state` 用 `Arc<Mutex<TierState>>` 保护,check-then-act 原子化
/// - `total_consumption` 用 `Arc<Mutex<f64>>` 保护,读-改-写原子化
/// - `consumption_count` 用原子计数器,无锁统计
/// - `current_coefficient` 用 `Arc<Mutex<f32>>` 保护,供后台监控读取真实系数
/// - `overflow_latch` 用 `Arc<OverflowLatch>` 共享溢出边沿锁存
/// - `event_bus` 为 `EventBus`(内部 `Arc` 引用计数,Clone 廉价):后台溢出监控
///   任务持 Clone 副本发布事件,与主线程无争抢
pub struct DecbGovernor {
    /// DECB 配置(只读,构造后不变)
    config: DecbConfig,
    /// 档位状态(包含当前档位与上次切换时间,原子操作)
    tier_state: Arc<Mutex<TierState>>,
    /// 累计消耗(读写均衡,用 Mutex 保护)
    total_consumption: Arc<Mutex<f64>>,
    /// 消耗记录计数(用于每 100 次发布统计)
    consumption_count: AtomicU64,
    /// 当前预算系数(用于统计快照与后台监控事件)
    current_coefficient: Arc<Mutex<f32>>,
    /// 溢出事件边沿锁存(同步记账与后台监控共用)
    overflow_latch: Arc<OverflowLatch>,
    /// 溢出检测器(Clone 到后台任务)
    overflow_detector: OverflowDetector,
    /// 事件总线(发布 BudgetAdjusted/BudgetExceeded/BudgetStatsReported 事件)
    ///
    /// WHY:Ω-Event 定律要求所有状态变更经 EventBus 广播,打破"仅 tracing 日志"
    /// 的断裂。`EventBus` 内部为 `Arc<broadcast::Sender>`,Clone 廉价,后台任务
    /// 可持副本独立发布,避免与主线程争抢锁。
    event_bus: EventBus,
}

impl DecbGovernor {
    /// 创建新的 DECB 治理器(内部创建私有 EventBus,仅用于测试)
    ///
    /// WHY 保留 `new()`:DecbGovernor 有 27 处测试调用点,保留 `new()` 零测试修改。
    /// 生产代码(Week 6 集成时)改用 [`with_event_bus`](Self::with_event_bus) 注入共享总线。
    ///
    /// # 错误
    /// - `ConfigError`:配置校验失败(阈值倒挂、预算为负等)
    pub fn new(config: DecbConfig) -> Result<Self, DecbError> {
        Self::with_event_bus(config, EventBus::new())
    }

    /// 创建带共享 EventBus 的 DECB 治理器(生产代码推荐)
    ///
    /// WHY:生产代码需注入共享总线,使 `BudgetAdjusted` 等事件能被 Parliament/Quest
    /// 订阅。测试代码用 [`new`](Self::new) 创建私有总线,`publish` 静默丢弃,不影响
    /// 测试逻辑(无订阅者时 broadcast::send 返回 Err,被 publish 静默吞掉)。
    ///
    /// # 错误
    /// - `ConfigError`:配置校验失败(阈值倒挂、预算为负等)
    pub fn with_event_bus(config: DecbConfig, bus: EventBus) -> Result<Self, DecbError> {
        config.validate()?;
        let overflow_detector = OverflowDetector::new(&config);
        Ok(Self {
            config,
            tier_state: Arc::new(Mutex::new(TierState {
                current_tier: BudgetTier::HighTier,
                last_switch_time: None,
            })),
            total_consumption: Arc::new(Mutex::new(0.0)),
            consumption_count: AtomicU64::new(0),
            current_coefficient: Arc::new(Mutex::new(1.0)),
            overflow_latch: Arc::new(OverflowLatch::default()),
            overflow_detector,
            event_bus: bus,
        })
    }

    /// EventBus 访问器(供测试与上层共享总线)
    pub fn event_bus(&self) -> &EventBus {
        &self.event_bus
    }

    /// 计算连续可调预算系数
    ///
    /// 公式:`coefficient = base_budget × complexity_factor × urgency_factor × remaining_budget_ratio`
    ///
    /// 所有因子 clamp 到合法区间,最终系数 clamp 到 [0.0, 1.0]。
    /// 计算延迟 < 1ms(仅浮点运算 + 一次锁读取)。
    pub fn compute_budget(&self, quest_input: &QuestBudgetInput) -> f32 {
        let complexity_factor = self.compute_complexity_factor(quest_input);
        let urgency_factor = self.compute_urgency_factor(quest_input);
        let remaining_budget_ratio = self.compute_remaining_budget_ratio();

        let coefficient =
            self.config.base_budget * complexity_factor * urgency_factor * remaining_budget_ratio;

        let clamped = coefficient.clamp(0.0, 1.0);

        // 更新当前系数(用于统计快照)；毒锁自愈（状态仅单值，残留仅一次偏差）
        let mut coef = self
            .current_coefficient
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *coef = clamped;

        clamped
    }

    /// 计算复杂度因子 ∈ [complexity_factor_min, complexity_factor_max]
    ///
    /// 基于 task_count 和 dependency_depth:
    /// - task_count 越多,复杂度越高(20 个任务达到上限)
    /// - dependency_depth 越深,复杂度越高(深度 5 时 +50%)
    fn compute_complexity_factor(&self, quest_input: &QuestBudgetInput) -> f32 {
        let task_ratio = (quest_input.task_count as f32 / 20.0).clamp(0.0, 1.0);
        let mut factor = self.config.complexity_factor_min
            + task_ratio * (self.config.complexity_factor_max - self.config.complexity_factor_min);

        // 考虑依赖深度:深度 10 时 boost 1.5,但 clamp 到 [0, 0.5] 增量
        let depth_boost = 1.0 + (quest_input.dependency_depth as f32 / 10.0).clamp(0.0, 0.5);
        factor *= depth_boost;

        // 最终 clamp 到 [complexity_factor_min, complexity_factor_max]
        factor.clamp(
            self.config.complexity_factor_min,
            self.config.complexity_factor_max,
        )
    }

    /// 计算紧急度因子 ∈ [urgency_factor_min, urgency_factor_max]
    ///
    /// 基于 deadline:
    /// - 无 deadline:返回 1.0(标准,不加成也不降权)
    /// - 距 deadline <= 1 小时:urgency 最高(urgency_factor_max)
    /// - 距 deadline >= 1 天:urgency 最低(urgency_factor_min)
    /// - 1 小时 < 剩余 < 1 天:线性插值
    fn compute_urgency_factor(&self, quest_input: &QuestBudgetInput) -> f32 {
        match quest_input.deadline {
            None => {
                // WHY 1.0:无 deadline 的 Quest 不加成也不降权,保持中性
                1.0
            }
            Some(deadline) => {
                let now = Utc::now();
                let remaining = deadline.signed_duration_since(now);
                let remaining_secs = remaining.num_seconds();

                // urgency_ratio:1 小时以内=1.0,1 天以上=0.0,线性插值
                let urgency_ratio = if remaining_secs <= ONE_HOUR_SECS {
                    // 1 小时以内或已过期,urgency 最高
                    1.0
                } else if remaining_secs >= ONE_DAY_SECS {
                    // 1 天以上,urgency 最低
                    0.0
                } else {
                    // 线性插值:(ONE_DAY - remaining) / (ONE_DAY - ONE_HOUR)
                    let range = (ONE_DAY_SECS - ONE_HOUR_SECS) as f32;
                    ((ONE_DAY_SECS - remaining_secs) as f32 / range).clamp(0.0, 1.0)
                };

                self.config.urgency_factor_min
                    + urgency_ratio
                        * (self.config.urgency_factor_max - self.config.urgency_factor_min)
            }
        }
    }

    /// 计算剩余预算比例 ∈ [0.0, 1.0]
    ///
    /// `remaining_budget / total_budget_limit`,clamp 到 [0.0, 1.0]。
    fn compute_remaining_budget_ratio(&self) -> f32 {
        let total_consumption = self
            .total_consumption
            .lock()
            .map(|c| *c)
            .unwrap_or_else(|e| {
                error!("total_consumption lock poisoned: {e}");
                // 锁中毒时视为预算已耗尽,触发降级
                self.config.total_budget_limit
            });
        let remaining = (self.config.total_budget_limit - total_consumption).max(0.0);
        let ratio = if self.config.total_budget_limit > 0.0 {
            remaining / self.config.total_budget_limit
        } else {
            0.0
        };
        ratio.clamp(0.0, 1.0) as f32
    }

    /// 判定预算系数对应的档位
    ///
    /// - `coefficient >= high_tier_threshold` → HighTier
    /// - `low_tier_threshold <= coefficient < high_tier_threshold` → LowTier
    /// - `coefficient < low_tier_threshold` → Degraded
    pub fn determine_tier(&self, coefficient: f32) -> BudgetTier {
        if coefficient >= self.config.high_tier_threshold {
            BudgetTier::HighTier
        } else if coefficient >= self.config.low_tier_threshold {
            BudgetTier::LowTier
        } else {
            BudgetTier::Degraded
        }
    }

    /// 返回当前档位
    ///
    /// 锁中毒时安全降级到 Degraded(§6 架构红线:竞态防护)。
    pub fn current_tier(&self) -> BudgetTier {
        self.tier_state
            .lock()
            .map(|state| state.current_tier)
            .unwrap_or_else(|e| {
                error!("tier_state lock poisoned: {e}");
                BudgetTier::Degraded
            })
    }

    /// 临界安全升级判定：目标为 Degraded 且利用率已达 critical 阈值时，
    /// 属于不可逆资源耗尽信号，必须绕过 `tier_switch_lag_ms` 冷却。
    fn is_critical_escalation(
        current: BudgetTier,
        target: BudgetTier,
        utilization: f64,
        critical_ratio: f64,
    ) -> bool {
        target == BudgetTier::Degraded
            && current != BudgetTier::Degraded
            && utilization >= critical_ratio
    }

    /// 读取当前累计消耗(供锁内溢出复核;固定 `tier_state` → `total_consumption` 锁序)
    fn current_consumption(&self) -> Result<f64, DecbError> {
        let total = self
            .total_consumption
            .lock()
            .map_err(|e| DecbError::ConfigError {
                detail: format!("total_consumption lock poisoned: {e}"),
            })?;
        Ok(*total)
    }

    /// 切换档位(带滞后机制,同步与后台监控唯一状态迁移入口)
    ///
    /// # 滞后机制
    /// 档位变化后 `tier_switch_lag_ms` 内不再次切换,防止频繁切换(抖动)。
    /// 滞后期内的切换请求被静默忽略(返回 Ok,非错误)。
    /// 例外:达到 `overflow_critical_ratio` 的临界降级(`is_critical_escalation`)
    /// 豁免冷却立即执行;恢复升档(`tier_priority` 增大)仍受冷却约束。
    ///
    /// # 并发旧快照防护
    /// 持 `tier_state` 锁期间读取最新消耗并重跑 `check_overflow`:若实时溢出
    /// 严重度高于请求档位,自动取更高严重度档位,避免旧快照覆盖 `Degraded`。
    ///
    /// # 错误
    /// - `ConfigError`:tier_state / total_consumption 锁中毒
    ///
    /// 已集成 event-bus:档位切换成功后发布 `BudgetAdjusted` 事件(Ω-Event 定律),
    /// 恢复升档时配对发布 `ResourceRecovered` 事件。
    pub fn switch_tier(&self, new_tier: BudgetTier) -> Result<(), DecbError> {
        let mut state = self.tier_state.lock().map_err(|e| DecbError::ConfigError {
            detail: format!("tier_state lock poisoned: {e}"),
        })?;
        let current_total = self.current_consumption()?;
        let utilization = utilization_ratio(current_total, self.config.total_budget_limit);
        let (target, overflow_active) =
            resolve_overflow_target(new_tier, current_total, &self.overflow_detector);
        if overflow_active && target != BudgetTier::HighTier {
            self.overflow_latch
                .overflow_degraded
                .store(true, Ordering::Relaxed);
        }

        // 如果档位相同,无需切换(已是 HighTier 时顺便收敛溢出恢复标记)
        if state.current_tier == target {
            if target == BudgetTier::HighTier {
                self.overflow_latch
                    .overflow_degraded
                    .store(false, Ordering::Relaxed);
            }
            return Ok(());
        }

        let now = Utc::now();
        let critical_escalation = Self::is_critical_escalation(
            state.current_tier,
            target,
            utilization,
            self.config.overflow_critical_ratio,
        );
        if !is_tier_switch_allowed(
            state.last_switch_time,
            self.config.tier_switch_lag_ms,
            critical_escalation,
            now,
        ) {
            // 滞后期内,静默忽略(非错误,是预期行为)
            tracing::debug!(
                old_tier = %state.current_tier,
                new_tier = %target,
                "Tier switch skipped due to lag"
            );
            return Ok(());
        }

        let was_overflow_degraded = self
            .overflow_latch
            .overflow_degraded
            .load(Ordering::Relaxed);
        let old_tier = state.current_tier;
        state.current_tier = target;
        state.last_switch_time = Some(now);
        if target == BudgetTier::HighTier {
            self.overflow_latch
                .overflow_degraded
                .store(false, Ordering::Relaxed);
        }
        // check-then-act 已完成,提前释放 tier_state 锁,避免持锁发布事件
        drop(state);

        let reason = if overflow_active {
            "overflow detected, auto degrade"
        } else if was_overflow_degraded && tier_priority(target) > tier_priority(old_tier) {
            "overflow recovered, auto restore"
        } else {
            "manual tier switch"
        };
        publish_tier_transition(
            &self.event_bus,
            &self.current_coefficient,
            old_tier,
            target,
            reason,
        );

        Ok(())
    }

    /// 记录预算消耗并检查溢出
    ///
    /// # 流程
    /// 1. 计算消耗成本(优先用 total_cost,否则按单价计算)
    /// 2. 累加到 total_consumption
    /// 3. 每 100 次记录发布统计(`BudgetStatsReported` 事件)
    /// 4. 检查溢出,边沿触发 `BudgetExceeded` `[Critical]` 并触发降级
    /// 5. Degraded 模式下仍超预算时返回 `DegradedModeRejected`
    ///
    /// # 错误
    /// - `ConfigError`:锁中毒
    /// - `DegradedModeRejected`:Degraded 模式下仍超预算
    ///
    /// 已集成 event-bus:发布 `BudgetStatsReported`(每 100 次)与
    /// `BudgetExceeded` `[Critical]`(首次跨越 `overflow_degrade_ratio` 及
    /// Degraded 首次拒绝边沿各发一次,持续超支不重复刷 Critical)
    pub fn record_consumption(&self, consumption: &BudgetConsumption) -> Result<(), DecbError> {
        let cost = self.compute_cost(consumption);
        let current_total = self.accumulate_cost(cost)?;
        self.report_periodic_stats();
        self.enforce_overflow(current_total)
    }

    /// 步骤 1:计算单次消耗成本(优先用 `total_cost`,否则按 token/工具调用单价折算)
    fn compute_cost(&self, consumption: &BudgetConsumption) -> f64 {
        if consumption.total_cost > 0.0 {
            consumption.total_cost
        } else {
            consumption.token_count as f64 * self.config.cost_per_token
                + consumption.tool_call_count as f64 * self.config.cost_per_tool_call
        }
    }

    /// 步骤 2:原子累加到 `total_consumption` 并返回最新累计值
    fn accumulate_cost(&self, cost: f64) -> Result<f64, DecbError> {
        let mut total = self
            .total_consumption
            .lock()
            .map_err(|e| DecbError::ConfigError {
                detail: format!("total_consumption lock poisoned: {e}"),
            })?;
        *total += cost;
        Ok(*total)
    }

    /// 步骤 3:更新计数器,每 `STATS_REPORT_INTERVAL` 次发布统计与结构化预算指标
    fn report_periodic_stats(&self) {
        let count = self.consumption_count.fetch_add(1, Ordering::Relaxed) + 1;
        if !count.is_multiple_of(STATS_REPORT_INTERVAL) {
            return;
        }
        let stats = self.get_stats();
        info!(
            total_consumption = stats.total_consumption,
            remaining_budget = stats.remaining_budget,
            utilization_rate = stats.utilization_rate,
            "Budget stats reported"
        );
        // WHY publish_blocking:record_consumption 为同步方法,且被同步 #[test]
        // 调用;publish_blocking 不依赖 tokio 运行时,同步测试不 panic。
        let event = NexusEvent::BudgetStatsReported {
            metadata: EventMetadata::new("decb-governor"),
            total_consumption: stats.total_consumption,
            remaining_budget: stats.remaining_budget,
            utilization_rate: stats.utilization_rate,
        };
        if let Err(e) = self.event_bus.publish_blocking(event) {
            warn!(error = %e, "发布 BudgetStatsReported 事件失败");
        }

        // WS-4A: 同周期发布 BudgetMetricsUpdated 供 TUI Budget 面板/P1.2 实时面板消费
        let is_exceeded = stats.total_consumption >= self.config.total_budget_limit;
        let metrics_event = NexusEvent::BudgetMetricsUpdated {
            metadata: EventMetadata::new("decb-governor"),
            metrics: BudgetMetricsPayload {
                total_consumption: stats.total_consumption,
                remaining_budget: stats.remaining_budget,
                utilization_rate: stats.utilization_rate,
                current_tier: stats.current_tier.to_string(),
                coefficient: stats.current_coefficient,
                is_exceeded,
                alert: if is_exceeded {
                    Some("budget consumed to limit".to_string())
                } else {
                    None
                },
            },
        };
        if let Err(e) = self.event_bus.publish_blocking(metrics_event) {
            warn!(error = %e, "发布 BudgetMetricsUpdated 事件失败");
        }
    }

    /// 步骤 4+5:溢出治理 — 边沿触发 `BudgetExceeded`、Degraded 拒绝与自动降档
    fn enforce_overflow(&self, current_total: f64) -> Result<(), DecbError> {
        let Some(suggested_tier) = self.overflow_detector.check_overflow(current_total) else {
            // 回落至降级阈值以下:复位告警边沿锁存,允许下一周期重新告警
            self.overflow_latch.reset_event_edges();
            return Ok(());
        };

        // 边沿 1:首次跨越 overflow_degrade_ratio 发送 BudgetExceeded,持续超支不重复刷
        if !self
            .overflow_latch
            .degrade_crossed
            .swap(true, Ordering::Relaxed)
        {
            error!(
                budget_type = "total_cost",
                current = current_total,
                limit = self.config.total_budget_limit,
                "Budget exceeded, triggering degradation"
            );
            publish_budget_exceeded(
                &self.event_bus,
                current_total,
                self.config.total_budget_limit,
            );
        }

        if self.current_tier() == BudgetTier::Degraded {
            // 边沿 2:Degraded 首次拒绝补发 BudgetExceeded,后续拒绝由 latch 抑制
            if !self
                .overflow_latch
                .degraded_rejected
                .swap(true, Ordering::Relaxed)
            {
                publish_budget_exceeded(
                    &self.event_bus,
                    current_total,
                    self.config.total_budget_limit,
                );
            }
            return Err(DecbError::DegradedModeRejected {
                quest_id: String::new(),
                reason: format!(
                    "budget exhausted in Degraded mode: {current_total} / {}",
                    self.config.total_budget_limit
                ),
            });
        }

        // 触发降级(switch_tier 内部会发布 BudgetAdjusted 事件;临界降级豁免冷却)
        self.switch_tier(suggested_tier)
    }

    /// 返回当前预算统计快照
    pub fn get_stats(&self) -> BudgetStats {
        let total_consumption = self
            .total_consumption
            .lock()
            .map(|c| *c)
            .unwrap_or_else(|e| {
                error!("total_consumption lock poisoned: {e}");
                self.config.total_budget_limit
            });
        let remaining_budget = (self.config.total_budget_limit - total_consumption).max(0.0);
        let utilization_rate = if self.config.total_budget_limit > 0.0 {
            (total_consumption / self.config.total_budget_limit) as f32
        } else {
            1.0
        };
        let utilization_rate = utilization_rate.clamp(0.0, 1.0);
        let current_tier = self.current_tier();
        let current_coefficient = self
            .current_coefficient
            .lock()
            .map(|c| *c)
            .unwrap_or_else(|e| {
                error!("current_coefficient lock poisoned: {e}");
                0.0
            });

        BudgetStats {
            total_consumption,
            remaining_budget,
            utilization_rate,
            current_tier,
            current_coefficient,
        }
    }

    /// 重置预算(用于周期重置)
    ///
    /// 清零累计消耗、计数器,档位恢复到 HighTier。
    pub fn reset_budget(&self) {
        {
            let mut total = self
                .total_consumption
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *total = 0.0;
        }
        self.consumption_count.store(0, Ordering::Relaxed);
        {
            let mut coef = self
                .current_coefficient
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *coef = 1.0;
        }
        {
            let mut state = self.tier_state.lock().unwrap_or_else(|e| e.into_inner());
            state.current_tier = BudgetTier::HighTier;
            state.last_switch_time = None;
            // 在 tier_state 锁内复位 latch,避免与 switch_tier 的溢出标记写点交错
            self.overflow_latch.reset_all();
        }
        info!("Budget reset to initial state");
    }

    /// 启动后台溢出监控任务
    ///
    /// 每 `overflow_check_interval_ms` 毫秒检查一次总消耗:
    /// - 溢出时边沿触发 `BudgetExceeded` 并降级(临界降级豁免冷却)
    /// - 仅当此前发生过溢出降级、且消耗回落至降级阈值以下并度过冷却期后,
    ///   才恢复 `HighTier` 并发布 `ResourceRecovered`(不覆盖非溢出手动降档)
    ///
    /// 返回 `JoinHandle`,调用方可用于取消监控。
    ///
    /// # 线程安全
    /// 后台任务持有共享全部状态 `Arc` 的轻量句柄,与主线程通过 Mutex/原子同步;
    /// 循环内 `monitor_overflow_tick` 为纯同步调用,所有锁均在返回前释放,无持锁跨 `.await`。
    pub fn spawn_overflow_monitor(&self) -> tokio::task::JoinHandle<()> {
        // 共享同一组 Arc 状态的监控句柄;consumption_count 仅服务 record_consumption,监控不使用
        let monitor = Self {
            config: self.config.clone(),
            tier_state: Arc::clone(&self.tier_state),
            total_consumption: Arc::clone(&self.total_consumption),
            consumption_count: AtomicU64::new(0),
            current_coefficient: Arc::clone(&self.current_coefficient),
            overflow_latch: Arc::clone(&self.overflow_latch),
            overflow_detector: self.overflow_detector.clone(),
            event_bus: self.event_bus.clone(),
        };
        let interval_ms = monitor.config.overflow_check_interval_ms;

        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(interval_ms));
            loop {
                interval.tick().await;
                monitor.monitor_overflow_tick();
            }
        })
    }

    /// 后台溢出监控单步检查 — 复用 `switch_tier` 唯一状态迁移入口
    ///
    /// 未溢出时仅复位告警边沿;只有 `overflow_degraded` 置位(此前确由溢出降级)
    /// 才以 `HighTier` 为目标调用 `switch_tier`,由其在锁内完成冷却判定与恢复事件发布。
    fn monitor_overflow_tick(&self) {
        let current_total = match self.current_consumption() {
            Ok(total) => total,
            Err(e) => {
                error!("{e}");
                return;
            }
        };
        let target = match self.overflow_detector.check_overflow(current_total) {
            Some(suggested_tier) => {
                if !self
                    .overflow_latch
                    .degrade_crossed
                    .swap(true, Ordering::Relaxed)
                {
                    error!(
                        budget_type = "total_cost",
                        current = current_total,
                        limit = self.config.total_budget_limit,
                        "Budget exceeded, triggering degradation"
                    );
                    publish_budget_exceeded(
                        &self.event_bus,
                        current_total,
                        self.config.total_budget_limit,
                    );
                }
                suggested_tier
            }
            None => {
                self.overflow_latch.reset_event_edges();
                if !self
                    .overflow_latch
                    .overflow_degraded
                    .load(Ordering::Relaxed)
                {
                    return;
                }
                BudgetTier::HighTier
            }
        };

        if let Err(e) = self.switch_tier(target) {
            error!(error = %e, "overflow monitor switch_tier failed");
        }
    }

    /// 返回配置引用(测试与监控用)
    pub fn config(&self) -> &DecbConfig {
        &self.config
    }

    /// 返回溢出检测器引用(测试用)
    pub fn overflow_detector(&self) -> &OverflowDetector {
        &self.overflow_detector
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;
    use chrono::Duration as ChronoDuration;

    fn make_governor() -> DecbGovernor {
        DecbGovernor::new(DecbConfig::default()).unwrap()
    }

    fn make_governor_with_lag(lag_ms: u64) -> DecbGovernor {
        DecbGovernor::new(DecbConfig {
            tier_switch_lag_ms: lag_ms,
            ..Default::default()
        })
        .unwrap()
    }

    // ============================================================
    // SubTask 34.2: 预算系数计算测试
    // ============================================================

    #[test]
    fn test_compute_budget_simple_quest_low_coefficient() {
        // WHY 简单任务:单任务、无依赖、无 deadline,复杂度因子最低
        let governor = make_governor();
        let quest = QuestBudgetInput::simple("quest-simple");
        let coef = governor.compute_budget(&quest);

        // 简单任务计算:
        // task_ratio = 1/20 = 0.05,complexity = 0.5 + 0.05 * 1.0 = 0.55
        // depth_boost = 1.0,urgency = 1.0,remaining = 1.0
        // coefficient = 0.8 * 0.55 * 1.0 * 1.0 = 0.44
        assert!(
            (coef - 0.44).abs() < 1e-3,
            "simple quest coefficient should be ~0.44, got {coef}"
        );
    }

    #[test]
    fn test_compute_budget_complex_quest_higher_coefficient() {
        let governor = make_governor();
        // 复杂任务:20 个任务,依赖深度 5
        let quest = QuestBudgetInput::new("quest-complex", 20, 5, None, 1000);
        let coef_complex = governor.compute_budget(&quest);

        // 简单任务作为对比
        let simple = QuestBudgetInput::simple("quest-simple");
        let coef_simple = governor.compute_budget(&simple);

        assert!(
            coef_complex > coef_simple,
            "complex quest ({coef_complex}) should have higher coefficient than simple ({coef_simple})"
        );
    }

    #[test]
    fn test_compute_budget_urgent_quest_boost() {
        let governor = make_governor();
        // 紧急任务:deadline 30 分钟后
        let urgent_deadline = Utc::now() + ChronoDuration::minutes(30);
        let urgent = QuestBudgetInput::new("quest-urgent", 5, 2, Some(urgent_deadline), 100);

        // 非紧急任务:deadline 2 天后
        let far_deadline = Utc::now() + ChronoDuration::days(2);
        let not_urgent = QuestBudgetInput::new("quest-not-urgent", 5, 2, Some(far_deadline), 100);

        let coef_urgent = governor.compute_budget(&urgent);
        let coef_not_urgent = governor.compute_budget(&not_urgent);

        assert!(
            coef_urgent > coef_not_urgent,
            "urgent quest ({coef_urgent}) should have higher coefficient than not-urgent ({coef_not_urgent})"
        );
    }

    #[test]
    fn test_compute_budget_no_deadline_default() {
        let governor = make_governor();
        let quest = QuestBudgetInput::new("quest-no-deadline", 5, 2, None, 100);
        let coef = governor.compute_budget(&quest);

        // 无 deadline:urgency = 1.0,不应加成也不应降权
        // coefficient = 0.8 * complexity * 1.0 * 1.0
        assert!(coef > 0.0, "coefficient should be positive");
        assert!(coef <= 1.0, "coefficient should be <= 1.0");
    }

    #[test]
    fn test_compute_budget_budget_exhausted_degradation() {
        let governor = make_governor();

        // 模拟预算耗尽:手动设置 total_consumption
        {
            let mut total = governor.total_consumption.lock().unwrap();
            *total = governor.config.total_budget_limit;
        }

        let quest = QuestBudgetInput::simple("quest-after-exhaust");
        let coef = governor.compute_budget(&quest);

        // 预算耗尽:remaining_budget_ratio = 0.0,coefficient = 0.0
        assert!(
            (coef - 0.0).abs() < 1e-6,
            "exhausted budget should yield 0 coefficient, got {coef}"
        );
    }

    #[test]
    fn test_compute_budget_clamped_to_unit_interval() {
        let governor = make_governor();
        // 极端复杂任务,确保 clamp 到 [0, 1]
        let quest = QuestBudgetInput::new("quest-extreme", 100, 100, None, 10000);
        let coef = governor.compute_budget(&quest);
        assert!(
            (0.0..=1.0).contains(&coef),
            "coefficient must be in [0, 1], got {coef}"
        );
    }

    #[test]
    fn test_compute_complexity_factor_bounds() {
        let governor = make_governor();
        // 最低复杂度:0 任务,0 深度
        let simple = QuestBudgetInput::new("q", 0, 0, None, 0);
        let factor_low = governor.compute_complexity_factor(&simple);
        assert!(factor_low >= governor.config.complexity_factor_min);

        // 最高复杂度:20+ 任务,10+ 深度
        let complex = QuestBudgetInput::new("q", 30, 20, None, 0);
        let factor_high = governor.compute_complexity_factor(&complex);
        assert!(factor_high <= governor.config.complexity_factor_max);
        assert!(factor_high > factor_low);
    }

    #[test]
    fn test_compute_urgency_factor_no_deadline() {
        let governor = make_governor();
        let quest = QuestBudgetInput::new("q", 1, 0, None, 0);
        let factor = governor.compute_urgency_factor(&quest);
        assert!((factor - 1.0).abs() < 1e-6, "no deadline should yield 1.0");
    }

    #[test]
    fn test_compute_urgency_factor_within_one_hour() {
        let governor = make_governor();
        let deadline = Utc::now() + ChronoDuration::minutes(30);
        let quest = QuestBudgetInput::new("q", 1, 0, Some(deadline), 0);
        let factor = governor.compute_urgency_factor(&quest);
        // 1 小时以内:urgency_ratio = 1.0,factor = urgency_factor_max = 1.2
        assert!(
            (factor - governor.config.urgency_factor_max).abs() < 1e-3,
            "within 1h should yield urgency_factor_max, got {factor}"
        );
    }

    #[test]
    fn test_compute_urgency_factor_beyond_one_day() {
        let governor = make_governor();
        let deadline = Utc::now() + ChronoDuration::days(2);
        let quest = QuestBudgetInput::new("q", 1, 0, Some(deadline), 0);
        let factor = governor.compute_urgency_factor(&quest);
        // 1 天以上:urgency_ratio = 0.0,factor = urgency_factor_min = 0.8
        assert!(
            (factor - governor.config.urgency_factor_min).abs() < 1e-3,
            "beyond 1 day should yield urgency_factor_min, got {factor}"
        );
    }

    // ============================================================
    // SubTask 34.3: 档位切换测试
    // ============================================================

    #[test]
    fn test_determine_tier_high() {
        let governor = make_governor();
        assert_eq!(governor.determine_tier(0.8), BudgetTier::HighTier);
        assert_eq!(
            governor.determine_tier(governor.config.high_tier_threshold),
            BudgetTier::HighTier
        );
    }

    #[test]
    fn test_determine_tier_low() {
        let governor = make_governor();
        assert_eq!(governor.determine_tier(0.4), BudgetTier::LowTier);
        assert_eq!(
            governor.determine_tier(governor.config.low_tier_threshold),
            BudgetTier::LowTier
        );
    }

    #[test]
    fn test_determine_tier_degraded() {
        let governor = make_governor();
        assert_eq!(governor.determine_tier(0.1), BudgetTier::Degraded);
        assert_eq!(governor.determine_tier(0.0), BudgetTier::Degraded);
    }

    #[test]
    fn test_switch_tier_high_to_low() {
        let governor = make_governor();
        assert_eq!(governor.current_tier(), BudgetTier::HighTier);

        governor.switch_tier(BudgetTier::LowTier).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::LowTier);
    }

    #[test]
    fn test_switch_tier_low_to_high() {
        let governor = make_governor();
        // 先切换到 LowTier
        governor.switch_tier(BudgetTier::LowTier).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::LowTier);

        // 使用 lag_ms = 0 的配置,允许立即切换
        let governor2 = make_governor_with_lag(0);
        // governor2 初始为 HighTier,先切换到 LowTier
        governor2.switch_tier(BudgetTier::LowTier).unwrap();
        // 立即切换回 HighTier(lag = 0 允许)
        governor2.switch_tier(BudgetTier::HighTier).unwrap();
        assert_eq!(governor2.current_tier(), BudgetTier::HighTier);
    }

    #[test]
    fn test_switch_tier_high_to_degraded() {
        let governor = make_governor_with_lag(0);
        governor.switch_tier(BudgetTier::Degraded).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::Degraded);
    }

    #[test]
    fn test_switch_tier_low_to_degraded() {
        let governor = make_governor_with_lag(0);
        governor.switch_tier(BudgetTier::LowTier).unwrap();
        governor.switch_tier(BudgetTier::Degraded).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::Degraded);
    }

    #[test]
    fn test_switch_tier_same_tier_noop() {
        let governor = make_governor();
        // 切换到相同档位应为 no-op
        governor.switch_tier(BudgetTier::HighTier).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::HighTier);
    }

    #[test]
    fn test_switch_tier_lag_mechanism() {
        // WHY 滞后机制:切换后立即再次切换应被阻止
        let governor = make_governor_with_lag(10_000); // 10 秒滞后
        assert_eq!(governor.current_tier(), BudgetTier::HighTier);

        // 第一次切换:HighTier → LowTier,成功
        governor.switch_tier(BudgetTier::LowTier).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::LowTier);

        // 立即再次切换:LowTier → HighTier,应被滞后机制阻止
        governor.switch_tier(BudgetTier::HighTier).unwrap();
        assert_eq!(
            governor.current_tier(),
            BudgetTier::LowTier,
            "tier should remain LowTier due to lag"
        );
    }

    #[test]
    fn test_switch_tier_lag_expired() {
        // lag_ms = 1,等待 10ms 后应允许切换
        let governor = make_governor_with_lag(1);
        governor.switch_tier(BudgetTier::LowTier).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::LowTier);

        // 等待滞后过期
        std::thread::sleep(Duration::from_millis(20));

        // 滞后过期后应允许切换
        governor.switch_tier(BudgetTier::HighTier).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::HighTier);
    }

    // ============================================================
    // SubTask 34.4: 溢出检测与降级测试
    // ============================================================

    #[test]
    fn test_record_consumption_triggers_degradation() {
        let governor = make_governor_with_lag(0);
        assert_eq!(governor.current_tier(), BudgetTier::HighTier);

        // 消耗超过 80% 预算,触发降级到 LowTier
        let consumption = BudgetConsumption {
            token_count: 0,
            tool_call_count: 0,
            context_load_count: 0,
            total_cost: governor.config.total_budget_limit * 0.85,
        };
        governor.record_consumption(&consumption).unwrap();

        assert_eq!(
            governor.current_tier(),
            BudgetTier::LowTier,
            "85% consumption should trigger degradation to LowTier"
        );
    }

    #[test]
    fn test_record_consumption_critical_degradation() {
        let governor = make_governor_with_lag(0);

        // 消耗超过 100% 预算,触发降级到 Degraded
        let consumption = BudgetConsumption {
            token_count: 0,
            tool_call_count: 0,
            context_load_count: 0,
            total_cost: governor.config.total_budget_limit * 1.1,
        };
        governor.record_consumption(&consumption).unwrap();

        assert_eq!(
            governor.current_tier(),
            BudgetTier::Degraded,
            "110% consumption should trigger degradation to Degraded"
        );
    }

    #[test]
    fn test_record_consumption_degraded_mode_rejected() {
        let governor = make_governor_with_lag(0);

        // 先消耗到 Degraded
        let critical = BudgetConsumption {
            total_cost: governor.config.total_budget_limit * 1.1,
            ..BudgetConsumption::zero()
        };
        governor.record_consumption(&critical).unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::Degraded);

        // Degraded 模式下继续消耗,应返回 DegradedModeRejected
        let more = BudgetConsumption {
            total_cost: 100.0,
            ..BudgetConsumption::zero()
        };
        let result = governor.record_consumption(&more);
        assert!(
            matches!(result, Err(DecbError::DegradedModeRejected { .. })),
            "Degraded mode should reject further consumption"
        );
    }

    #[test]
    fn test_record_consumption_no_overflow() {
        let governor = make_governor();
        let initial_tier = governor.current_tier();

        // 少量消耗,不触发溢出
        let consumption = BudgetConsumption::new(1000, 5, 2);
        governor.record_consumption(&consumption).unwrap();

        assert_eq!(governor.current_tier(), initial_tier);
    }

    #[test]
    fn test_record_consumption_cost_calculation() {
        let governor = make_governor();
        let consumption = BudgetConsumption::new(1000, 5, 2);
        governor.record_consumption(&consumption).unwrap();

        let stats = governor.get_stats();
        let expected =
            1000.0 * governor.config.cost_per_token + 5.0 * governor.config.cost_per_tool_call;
        assert!(
            (stats.total_consumption - expected).abs() < 1e-6,
            "consumption should be {expected}, got {}",
            stats.total_consumption
        );
    }

    #[tokio::test]
    async fn test_spawn_overflow_monitor_runs() {
        // 配置短间隔用于测试
        let config = DecbConfig {
            overflow_check_interval_ms: 10,
            tier_switch_lag_ms: 0,
            total_budget_limit: 100.0,
            ..DecbConfig::default()
        };
        let governor = DecbGovernor::new(config).unwrap();

        // 手动设置高消耗
        {
            let mut total = governor.total_consumption.lock().unwrap();
            *total = 90.0; // 90% > 80%,触发 LowTier 降级
        }

        let handle = governor.spawn_overflow_monitor();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 后台任务应已触发降级
        assert_eq!(
            governor.current_tier(),
            BudgetTier::LowTier,
            "overflow monitor should degrade to LowTier"
        );

        handle.abort();
    }

    // ============================================================
    // SubTask 34.5: 消耗统计测试
    // ============================================================

    #[test]
    fn test_get_stats_initial() {
        let governor = make_governor();
        let stats = governor.get_stats();

        assert!((stats.total_consumption - 0.0).abs() < 1e-6);
        assert!((stats.remaining_budget - governor.config.total_budget_limit).abs() < 1e-6);
        assert!((stats.utilization_rate - 0.0).abs() < 1e-6);
        assert_eq!(stats.current_tier, BudgetTier::HighTier);
        assert!((stats.current_coefficient - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_get_stats_after_consumption() {
        let governor = make_governor();
        let consumption = BudgetConsumption {
            total_cost: 100_000.0,
            ..BudgetConsumption::zero()
        };
        governor.record_consumption(&consumption).unwrap();

        let stats = governor.get_stats();
        assert!((stats.total_consumption - 100_000.0).abs() < 1e-6);
        assert!(
            (stats.remaining_budget - (governor.config.total_budget_limit - 100_000.0)).abs()
                < 1e-6
        );
        let expected_rate = 100_000.0 / governor.config.total_budget_limit;
        assert!((stats.utilization_rate - expected_rate as f32).abs() < 1e-3);
    }

    #[test]
    fn test_reset_budget() {
        let governor = make_governor();

        // 记录一些消耗
        let consumption = BudgetConsumption {
            total_cost: 100_000.0,
            ..BudgetConsumption::zero()
        };
        governor.record_consumption(&consumption).unwrap();

        // 重置预算
        governor.reset_budget();

        let stats = governor.get_stats();
        assert!((stats.total_consumption - 0.0).abs() < 1e-6);
        assert!((stats.remaining_budget - governor.config.total_budget_limit).abs() < 1e-6);
        assert!((stats.utilization_rate - 0.0).abs() < 1e-6);
        assert_eq!(stats.current_tier, BudgetTier::HighTier);
    }

    #[test]
    fn test_multiple_consumption_accumulation() {
        let governor = make_governor();

        for i in 0..5 {
            let consumption = BudgetConsumption {
                total_cost: 10_000.0 * (i as f64 + 1.0),
                ..BudgetConsumption::zero()
            };
            governor.record_consumption(&consumption).unwrap();
        }

        let stats = governor.get_stats();
        // 累计:10000 + 20000 + 30000 + 40000 + 50000 = 150000
        assert!((stats.total_consumption - 150_000.0).abs() < 1e-6);
    }

    #[test]
    fn test_stats_report_at_interval() {
        // WHY 每 100 次记录发布统计:验证计数器正确递增
        let governor = make_governor();

        for _ in 0..150 {
            let consumption = BudgetConsumption::new(1, 0, 0);
            governor.record_consumption(&consumption).unwrap();
        }

        // 150 次记录后,计数器应为 150
        let count = governor.consumption_count.load(Ordering::Relaxed);
        assert_eq!(count, 150);
    }

    // ============================================================
    // 配置错误测试
    // ============================================================

    #[test]
    fn test_invalid_config_rejected() {
        let config = DecbConfig {
            base_budget: 1.5,
            ..Default::default()
        };
        assert!(DecbGovernor::new(config).is_err());
    }

    #[test]
    fn test_config_accessor() {
        let governor = make_governor();
        assert!((governor.config().base_budget - 0.8).abs() < 1e-6);
    }

    // ============================================================
    // WS-4A: BudgetMetricsUpdated 幽灵事件生产者(预算统计上报点)
    // ============================================================

    #[test]
    fn test_budget_metrics_updated_published_on_stats_report() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let governor = DecbGovernor::with_event_bus(DecbConfig::default(), bus).unwrap();

        // 每 100 次消耗触发统计上报(含 BudgetStatsReported + BudgetMetricsUpdated)
        for _ in 0..100 {
            governor
                .record_consumption(&BudgetConsumption::new(1, 0, 0))
                .unwrap();
        }

        // 循环消费 broadcast 缓冲,断言收到 BudgetMetricsUpdated 且 payload 字段正确
        let mut found = false;
        for _ in 0..8 {
            match rx.try_recv() {
                Ok(Some(NexusEvent::BudgetMetricsUpdated { metadata, metrics })) => {
                    assert_eq!(metadata.source, "decb-governor");
                    assert!(metrics.total_consumption > 0.0);
                    assert!(metrics.remaining_budget > 0.0);
                    assert!(metrics.utilization_rate > 0.0);
                    assert_eq!(metrics.current_tier, "high_tier");
                    assert!((metrics.coefficient - 1.0).abs() < 1e-6);
                    assert!(!metrics.is_exceeded);
                    assert!(metrics.alert.is_none());
                    found = true;
                    break;
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        assert!(found, "应收到 BudgetMetricsUpdated 事件");
    }

    // ============================================================
    // R2-T1: 临界降级豁免冷却、非临界冷却保持与监控单源化
    // ============================================================

    #[test]
    fn critical_escalation_bypasses_tier_cooldown() {
        let governor = make_governor_with_lag(60_000);
        let limit = governor.config.total_budget_limit;

        // 首次记账至 85%：HighTier → LowTier，开启 60s 冷却窗口
        governor
            .record_consumption(&BudgetConsumption {
                total_cost: limit * 0.85,
                ..BudgetConsumption::zero()
            })
            .unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::LowTier);

        // 冷却期内追加至 105%：达到临界阈值，必须绕过冷却立即降级 Degraded
        governor
            .record_consumption(&BudgetConsumption {
                total_cost: limit * 0.20,
                ..BudgetConsumption::zero()
            })
            .unwrap();
        assert_eq!(
            governor.current_tier(),
            BudgetTier::Degraded,
            "冷却期内突破 100% 必须立即降级到 Degraded"
        );

        // Degraded 模式下再次记账必须返回 DegradedModeRejected
        let rejected = governor.record_consumption(&BudgetConsumption {
            total_cost: 1.0,
            ..BudgetConsumption::zero()
        });
        assert!(
            matches!(rejected, Err(DecbError::DegradedModeRejected { .. })),
            "Degraded 模式下继续记账应返回 DegradedModeRejected，实际: {rejected:?}"
        );
    }

    #[test]
    fn non_critical_switch_still_respects_cooldown() {
        let governor = make_governor_with_lag(60_000);
        let limit = governor.config.total_budget_limit;

        governor
            .record_consumption(&BudgetConsumption {
                total_cost: limit * 0.85,
                ..BudgetConsumption::zero()
            })
            .unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::LowTier);

        // 消耗回落至 50%（非临界恢复），冷却期内不得升回 HighTier
        {
            let mut total = governor.total_consumption.lock().unwrap();
            *total = limit * 0.50;
        }
        let recovered = governor.compute_budget(&QuestBudgetInput::new("recover", 20, 5, None, 0));
        assert_eq!(governor.determine_tier(recovered), BudgetTier::HighTier);
        governor.switch_tier(BudgetTier::HighTier).unwrap();

        assert_eq!(
            governor.current_tier(),
            BudgetTier::LowTier,
            "非临界升档在冷却期内仍应保持 LowTier"
        );
    }

    #[tokio::test]
    async fn overflow_monitor_publishes_real_coefficient_and_budget_exceeded() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let governor = DecbGovernor::with_event_bus(
            DecbConfig {
                overflow_check_interval_ms: 10,
                tier_switch_lag_ms: 50,
                total_budget_limit: 1_000.0,
                ..DecbConfig::default()
            },
            bus,
        )
        .unwrap();

        let expected_coef = governor.compute_budget(&QuestBudgetInput::simple("monitor-quest"));
        assert!(expected_coef > 0.0, "预计算系数必须非零");

        let handle = governor.spawn_overflow_monitor();

        // 直接注入 105% 消耗，由后台监控独立检测并降级（绕过冷却）
        {
            let mut total = governor.total_consumption.lock().unwrap();
            *total = 1_050.0;
        }

        let mut saw_exceeded = false;
        let mut saw_degraded_adjusted = false;
        tokio::time::timeout(Duration::from_secs(2), async {
            while !(saw_exceeded && saw_degraded_adjusted) {
                match rx.recv().await {
                    Ok(NexusEvent::BudgetExceeded { .. }) => saw_exceeded = true,
                    Ok(NexusEvent::BudgetAdjusted {
                        ref old_tier,
                        ref new_tier,
                        coefficient,
                        ..
                    }) if old_tier == "high_tier" && new_tier == "degraded" => {
                        assert!(
                            (coefficient - expected_coef).abs() < 1e-6,
                            "BudgetAdjusted.coefficient 应为实际系数 {expected_coef}，got {coefficient}"
                        );
                        saw_degraded_adjusted = true;
                    }
                    Ok(_) => {}
                    Err(e) => panic!("事件接收失败: {e}"),
                }
            }
        })
        .await
        .expect("后台监控应发布 BudgetExceeded 与携带真实系数的 BudgetAdjusted");
        assert_eq!(governor.current_tier(), BudgetTier::Degraded);

        // 消耗恢复至 10%：冷却期结束后后台监控应升回 HighTier 并发布 ResourceRecovered
        {
            let mut total = governor.total_consumption.lock().unwrap();
            *total = 100.0;
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match rx.recv().await {
                    Ok(NexusEvent::ResourceRecovered { .. }) => break,
                    Ok(_) => continue,
                    Err(e) => panic!("事件接收失败: {e}"),
                }
            }
        })
        .await
        .expect("消耗恢复后后台监控应发布 ResourceRecovered");
        assert_eq!(governor.current_tier(), BudgetTier::HighTier);

        handle.abort();
    }

    #[test]
    fn budget_exceeded_is_edge_triggered_across_sustained_overflow() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let governor = DecbGovernor::with_event_bus(
            DecbConfig {
                tier_switch_lag_ms: 0,
                ..DecbConfig::default()
            },
            bus,
        )
        .unwrap();
        let limit = governor.config.total_budget_limit;

        // 首次跨越 80%：发送 1 次 BudgetExceeded
        governor
            .record_consumption(&BudgetConsumption {
                total_cost: limit * 0.85,
                ..BudgetConsumption::zero()
            })
            .unwrap();
        // 持续超支（85% → 88%）：不得重复刷 Critical 事件
        for _ in 0..3 {
            governor
                .record_consumption(&BudgetConsumption {
                    total_cost: limit * 0.01,
                    ..BudgetConsumption::zero()
                })
                .unwrap();
        }
        let count_exceeded = |rx: &mut event_bus::EventReceiver| {
            let mut n = 0;
            while let Ok(Some(event)) = rx.try_recv() {
                if matches!(event, NexusEvent::BudgetExceeded { .. }) {
                    n += 1;
                }
            }
            n
        };
        assert_eq!(
            count_exceeded(&mut rx),
            1,
            "首次跨越 80% 只应发送一次 BudgetExceeded"
        );

        // 突破 100% 进入 Degraded 后，首次拒绝边沿发送 1 次，后续拒绝不风暴
        governor
            .record_consumption(&BudgetConsumption {
                total_cost: limit * 0.20,
                ..BudgetConsumption::zero()
            })
            .unwrap();
        for _ in 0..3 {
            let res = governor.record_consumption(&BudgetConsumption {
                total_cost: 1.0,
                ..BudgetConsumption::zero()
            });
            assert!(matches!(res, Err(DecbError::DegradedModeRejected { .. })));
        }
        assert_eq!(
            count_exceeded(&mut rx),
            1,
            "Degraded 拒绝边沿只应补发一次 BudgetExceeded"
        );

        // reset_budget 复位锁存后，再次跨越 80% 应重新发送
        governor.reset_budget();
        governor
            .record_consumption(&BudgetConsumption {
                total_cost: limit * 0.90,
                ..BudgetConsumption::zero()
            })
            .unwrap();
        assert_eq!(
            count_exceeded(&mut rx),
            1,
            "reset_budget 后再次跨越 80% 应重新发送 BudgetExceeded"
        );
    }

    // ============================================================
    // R2-T1 Fix Round 1: 监控仅恢复溢出降级 & 锁内旧快照防护
    // ============================================================

    #[test]
    fn monitor_does_not_override_non_overflow_low_tier() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let governor = DecbGovernor::with_event_bus(
            DecbConfig {
                tier_switch_lag_ms: 0,
                total_budget_limit: 1_000.0,
                ..DecbConfig::default()
            },
            bus,
        )
        .unwrap();

        let tick = |gov: &DecbGovernor| gov.monitor_overflow_tick();
        let drain_recovered = |rx: &mut event_bus::EventReceiver| {
            let mut n = 0;
            while let Ok(Some(event)) = rx.try_recv() {
                if matches!(event, NexusEvent::ResourceRecovered { .. }) {
                    n += 1;
                }
            }
            n
        };

        // 非溢出场景:利用率 30% 时调用方按 Quest 决策手动降入 LowTier
        {
            let mut total = governor.total_consumption.lock().unwrap();
            *total = 300.0;
        }
        governor.switch_tier(BudgetTier::LowTier).unwrap();
        assert_eq!(drain_recovered(&mut rx), 0);

        // 监控 tick 不得覆盖非溢出 LowTier,也不得误发 ResourceRecovered
        tick(&governor);
        assert_eq!(
            governor.current_tier(),
            BudgetTier::LowTier,
            "非溢出导致的 LowTier 不应被监控强制升回 HighTier"
        );
        assert_eq!(
            drain_recovered(&mut rx),
            0,
            "无前置溢出降级时不得发布 ResourceRecovered"
        );

        // 同步记账真实溢出至 105%(Degraded)后回落至 30%:监控才恢复 HighTier 并发一次 ResourceRecovered
        governor
            .record_consumption(&BudgetConsumption {
                total_cost: 750.0,
                ..BudgetConsumption::zero()
            })
            .unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::Degraded);
        drain_recovered(&mut rx);
        {
            let mut total = governor.total_consumption.lock().unwrap();
            *total = 300.0;
        }
        tick(&governor);
        assert_eq!(governor.current_tier(), BudgetTier::HighTier);
        assert_eq!(
            drain_recovered(&mut rx),
            1,
            "溢出降级恢复后应恰好发布一次 ResourceRecovered"
        );

        // 后续 tick 幂等,不重复发布 ResourceRecovered
        tick(&governor);
        assert_eq!(drain_recovered(&mut rx), 0);
    }

    #[test]
    fn stale_low_tier_snapshot_does_not_downgrade_degraded() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let governor = DecbGovernor::with_event_bus(
            DecbConfig {
                tier_switch_lag_ms: 0,
                total_budget_limit: 1_000.0,
                ..DecbConfig::default()
            },
            bus,
        )
        .unwrap();

        // 线程 B 已记账至 105% 并提交 Degraded
        governor
            .record_consumption(&BudgetConsumption {
                total_cost: 1_050.0,
                ..BudgetConsumption::zero()
            })
            .unwrap();
        assert_eq!(governor.current_tier(), BudgetTier::Degraded);
        while let Ok(Some(_)) = rx.try_recv() {}

        // 线程 A 恢复执行,携带 85% 时刻的旧快照建议 LowTier
        governor.switch_tier(BudgetTier::LowTier).unwrap();

        assert_eq!(
            governor.current_tier(),
            BudgetTier::Degraded,
            "旧快照 LowTier 不得覆盖锁内最新 105% 消耗对应的 Degraded"
        );
        let mut recovered_count = 0;
        while let Ok(Some(event)) = rx.try_recv() {
            if matches!(event, NexusEvent::ResourceRecovered { .. }) {
                recovered_count += 1;
            }
        }
        assert_eq!(
            recovered_count, 0,
            "陈旧降级快照不得将 Degraded 升回 LowTier 并误发 ResourceRecovered"
        );
    }
}
