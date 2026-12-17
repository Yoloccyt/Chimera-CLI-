//! repo-wiki 工作流 per-class 失败率熔断 —— W-V7 P5 SubTask 5.4
//!
//! 对应架构层:L5 Knowledge（repo-wiki::workflow 的下游保护面）
//!
//! # WHY 需要熔断
//! 节点级 `RetryPolicy` 与 run 级重试预算都只在「已经决定要打下游」之后才生效。
//! 当某类资源（IO / 子进程 / DB）的下游已经系统性劣化时，继续派发只会把
//! 在飞窗口、permit 与重试预算全部耗在注定失败的调用上——熔断回答的是
//! 「现在还要不要打这一类下游」这个更早的问题。
//!
//! # WHY per-class 而不是一个全局开关
//! 五类 `ResourceClass` 的下游完全不同：DB 读劣化不代表子进程也坏了。全局开关
//! 会让「一个坏掉的下游」拖垮全部类别；per-class 才能只隔离真正劣化的那一类。
//!
//! # WHY port 级跨 run 共享而非 per-run
//! 熔断的价值在于**跨运行**保护已劣化的下游。per-run 每次重置等于没有熔断：
//! 每个新 run 都会重新把窗口打满一次，劣化的下游照样被打穿。
//!
//! # WHY fail-closed
//! 半开期只放行**一个**探测；在探测结果回来之前，其余同 class 节点一律拒绝。
//! 放行多个探测等于把「试探」变成「恢复流量」，冷却就失去意义。
//!
//! # WHY 不上提 L0 `WorkflowError::BreakerOpen`
//! L0 `WorkflowError` 无 `#[non_exhaustive]`，新增变体会让全仓所有穷举 `match`
//! 编译失败，属 L0 破坏式变更，且 L0 有只减不增的棘轮门。本层改用本地标记
//! 类型 [`BreakerOpen`] + 映射到 `WorkflowError::Permanent(..)`：`Permanent` 在
//! 语义上正确（熔断期内重试无意义 ⇒ 不进重试环），且 `Display` 的稳定前缀
//! `"breaker open"` 供测试与观测面匹配。
//!
//! # 锁纪律
//! 全部方法同步，`Mutex` 只在「读改一个 class 的窗口」这段短临界区内持有，
//! **锁内不得 await**（既有铁律）。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nexus_contracts::workflow_contract::ResourceClass;

use super::driver::resource_wire;
use crate::error::WikiError;

/// 熔断拒绝标记 —— 本层合成的「这一类下游现在不该被打」判定结果。
///
/// # WHY 是一个携带观测值的结构而非单元类型
/// 拒绝发生在任何 handler 执行之前，调用方拿不到任何执行期证据；把触发时的
/// 窗口读数（失败数 / 样本数 / 失败率 / 窗口 / 冷却）一并带出，排障时才知道
/// 「是被什么打开的」，而不必再去翻指标。
#[derive(Debug, Clone, PartialEq)]
pub struct BreakerOpen {
    /// 被拒绝的资源类别
    pub resource: ResourceClass,
    /// 触发时窗口内的失败样本数
    pub failures: usize,
    /// 触发时窗口内的样本总数
    pub samples: usize,
    /// 触发时的实际失败率（`failures / samples`；空窗口为 `0.0`）
    pub failure_ratio: f64,
    /// 策略窗口长度（样本上限）
    pub window: usize,
    /// 策略冷却时长
    pub cooldown: Duration,
}

impl std::fmt::Display for BreakerOpen {
    /// 稳定前缀 `"breaker open"` 是测试与观测面的匹配锚点，**不得改写**；
    /// 其后的字段用于排障（哪一类、被打成什么样、还要冷多久）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "breaker open: resource={} failures={}/{} ratio={:.3} window={} cooldown_ms={}",
            resource_wire(self.resource),
            self.failures,
            self.samples,
            self.failure_ratio,
            self.window,
            self.cooldown.as_millis()
        )
    }
}

/// 熔断策略 —— 字段全私有，只能经 [`BreakerPolicy::new`] 构造。
///
/// # WHY 字段私有 + 无 `Default`
/// 非法策略（窗口为 0、样本下限为 0、失败率是 `NaN`、冷却为零）如果能被构造
/// 出来，就会在运行时静默退化成「永不熔断」或「恒熔断」——两种都是「写错一个
/// 值得到一个与预期完全不同、且不报错的系统」。类型级 fail-closed 让非法策略
/// **无法被构造**，而不是构造之后再靠调用方记得校验。
///
/// # WHY 仍保留 `validate()`
/// 字段虽私有，但 `WorkflowPortConfig::validate()` 是配置面的统一入口；让策略
/// 自带复检，配置校验就不必复制一份规则（两处各写一份必然漂移）。
#[derive(Debug, Clone)]
pub struct BreakerPolicy {
    window: usize,
    min_samples: u32,
    failure_ratio: f64,
    cooldown: Duration,
}

impl BreakerPolicy {
    /// 构造并校验策略（非法即 `Err`，**不 clamp**）。
    ///
    /// # 校验口径
    /// - `window >= 1`：窗口为 0 时任何样本都入不了窗，熔断恒不触发；
    /// - `min_samples >= 1` 且 `min_samples <= window`：样本下限为 0 会让第一个
    ///   失败立刻熔断（把单次抖动当系统性劣化）；超过窗口则永不可达；
    /// - `failure_ratio` 必须是 `(0.0, 1.0]` 内的**有限数**：`NaN` 会让比较恒
    ///   false（永不熔断），`<= 0.0` 恒熔断，`> 1.0` 永不可达；
    /// - `cooldown` 非零：零冷却等于没有熔断（开合之间没有间隔）。
    ///
    /// # 错误
    /// 任一口径不满足 ⇒ [`WikiError::InvalidInput`]（点明违规字段）。
    pub fn new(
        window: usize,
        min_samples: u32,
        failure_ratio: f64,
        cooldown: Duration,
    ) -> Result<Self, WikiError> {
        let policy = Self {
            window,
            min_samples,
            failure_ratio,
            cooldown,
        };
        policy.validate()?;
        Ok(policy)
    }

    /// 防御性复检（与 [`Self::new`] 同源规则）。
    ///
    /// # 错误
    /// 任一口径不满足 ⇒ [`WikiError::InvalidInput`]。
    pub fn validate(&self) -> Result<(), WikiError> {
        if self.window < 1 {
            return Err(WikiError::InvalidInput(
                "workflow.breaker.window 必须 >= 1".to_string(),
            ));
        }
        if self.min_samples < 1 {
            return Err(WikiError::InvalidInput(
                "workflow.breaker.min_samples 必须 >= 1".to_string(),
            ));
        }
        // WHY 用 `as`：`u32 → usize` 在本仓支持的宿主上恒为宽化，无截断风险。
        if (self.min_samples as usize) > self.window {
            return Err(WikiError::InvalidInput(format!(
                "workflow.breaker.min_samples ({}) 不得超过 window ({})",
                self.min_samples, self.window
            )));
        }
        // WHY 显式判有限：`NaN` 与 `±inf` 的比较结果恒为 false，会静默退化成
        // 「永不熔断」/「恒熔断」，必须在这里拦掉而不是留给运行时。
        if !self.failure_ratio.is_finite() || self.failure_ratio <= 0.0 || self.failure_ratio > 1.0
        {
            return Err(WikiError::InvalidInput(format!(
                "workflow.breaker.failure_ratio 必须是 (0.0, 1.0] 内的有限数,实际为 {}",
                self.failure_ratio
            )));
        }
        if self.cooldown.is_zero() {
            return Err(WikiError::InvalidInput(
                "workflow.breaker.cooldown 必须 > 0".to_string(),
            ));
        }
        Ok(())
    }

    /// 滑动窗口长度（样本上限）
    #[must_use]
    pub fn window(&self) -> usize {
        self.window
    }

    /// 触发判定所需的最小样本数
    #[must_use]
    pub fn min_samples(&self) -> u32 {
        self.min_samples
    }

    /// 触发熔断的失败率阈值（`(0.0, 1.0]`）
    #[must_use]
    pub fn failure_ratio(&self) -> f64 {
        self.failure_ratio
    }

    /// `Open` → `HalfOpen` 的冷却时长
    #[must_use]
    pub fn cooldown(&self) -> Duration {
        self.cooldown
    }
}

/// 单个资源类别的相位
#[derive(Debug, Clone, Copy)]
enum Phase {
    /// 正常放行，样本入窗
    Closed,
    /// 拒绝中；`opened_at` 用于判定冷却是否已过
    Open { opened_at: Instant },
    /// 半开：只放行一个探测，`probe_in_flight` 置位期间其余一律拒绝
    HalfOpen { probe_in_flight: bool },
}

/// 单个资源类别的状态（相位 + 定长滑动窗口，`true` = 失败）
#[derive(Debug)]
struct ClassState {
    phase: Phase,
    window: VecDeque<bool>,
}

impl Default for ClassState {
    fn default() -> Self {
        Self {
            phase: Phase::Closed,
            window: VecDeque::new(),
        }
    }
}

/// per-`ResourceClass` 失败率熔断器（`Mutex` 保护，**锁内不 await**）
#[derive(Debug)]
pub struct FailureRateBreaker {
    policy: BreakerPolicy,
    classes: Mutex<HashMap<ResourceClass, ClassState>>,
}

impl FailureRateBreaker {
    /// 由已校验的策略构造（策略非法时无法走到这里 —— 类型级 fail-closed）
    #[must_use]
    pub fn new(policy: BreakerPolicy) -> Self {
        Self {
            policy,
            classes: Mutex::new(HashMap::new()),
        }
    }

    /// 策略只读视图
    #[must_use]
    pub fn policy(&self) -> &BreakerPolicy {
        &self.policy
    }

    /// 前置判定：这一类现在能不能派发。
    ///
    /// # 语义
    /// - `Closed` ⇒ 放行；
    /// - `Open` 且冷却已过 ⇒ 转 `HalfOpen` 并放行**一个**探测；
    /// - `Open` 且冷却未过 ⇒ 拒绝；
    /// - `HalfOpen` 且探测已在飞 ⇒ 拒绝（fail-closed）；否则放行并置位。
    ///
    /// # 错误
    /// 拒绝时返回携带触发时窗口读数的 [`BreakerOpen`]。
    pub fn check(&self, class: ResourceClass) -> Result<(), BreakerOpen> {
        let mut classes = self
            .classes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = classes.entry(class).or_default();
        match state.phase {
            Phase::Closed => Ok(()),
            Phase::Open { opened_at } => {
                if opened_at.elapsed() >= self.policy.cooldown() {
                    state.phase = Phase::HalfOpen {
                        probe_in_flight: true,
                    };
                    Ok(())
                } else {
                    Err(self.reject(class, state))
                }
            }
            Phase::HalfOpen { probe_in_flight } => {
                if probe_in_flight {
                    Err(self.reject(class, state))
                } else {
                    state.phase = Phase::HalfOpen {
                        probe_in_flight: true,
                    };
                    Ok(())
                }
            }
        }
    }

    /// 记录一次 handler 结果（`success` = 本次尝试是否成功）。
    ///
    /// # 语义
    /// - `Closed` ⇒ 样本入定长窗口；当 `samples >= min_samples` 且
    ///   `failures / samples >= failure_ratio` ⇒ 转 `Open`；
    /// - `HalfOpen` ⇒ 探测成功转 `Closed`（清空窗口），探测失败转 `Open`
    ///   （重置 `opened_at`，即重新计冷却）；
    /// - `Open` ⇒ 忽略（冷却期内本就不该有样本进来；忽略可防迟到结果污染窗口）。
    pub fn record(&self, class: ResourceClass, success: bool) {
        let mut classes = self
            .classes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = classes.entry(class).or_default();
        match state.phase {
            Phase::Closed => {
                if state.window.len() >= self.policy.window() {
                    state.window.pop_front();
                }
                state.window.push_back(!success);
                let samples = state.window.len();
                let failures = state.window.iter().filter(|failed| **failed).count();
                if samples >= self.policy.min_samples() as usize
                    && (failures as f64) / (samples as f64) >= self.policy.failure_ratio()
                {
                    state.phase = Phase::Open {
                        opened_at: Instant::now(),
                    };
                }
            }
            Phase::HalfOpen { .. } => {
                if success {
                    // WHY 清空窗口：半开探测成功意味着下游已恢复，旧窗口里的失败
                    // 样本若留着，下一次单次抖动就会立刻重新熔断。
                    state.window.clear();
                    state.phase = Phase::Closed;
                } else {
                    state.phase = Phase::Open {
                        opened_at: Instant::now(),
                    };
                }
            }
            Phase::Open { .. } => {}
        }
    }

    /// 由当前窗口读数合成拒绝标记（窗口为空时失败率记 0.0）
    fn reject(&self, class: ResourceClass, state: &ClassState) -> BreakerOpen {
        let samples = state.window.len();
        let failures = state.window.iter().filter(|failed| **failed).count();
        BreakerOpen {
            resource: class,
            failures,
            samples,
            failure_ratio: if samples == 0 {
                0.0
            } else {
                (failures as f64) / (samples as f64)
            },
            window: self.policy.window(),
            cooldown: self.policy.cooldown(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom
mod tests {
    use super::*;

    fn policy() -> BreakerPolicy {
        BreakerPolicy::new(4, 2, 0.5, Duration::from_secs(60)).expect("策略必须合法")
    }

    /// 防御性复检：字段私有不等于规则可以不守——本模块内篡改字段后
    /// `validate()` 必须仍然拒绝（配置面统一入口依赖这条）。
    #[test]
    fn validate_rechecks_tampered_fields() {
        let mut forged = policy();
        forged.window = 0;
        assert!(
            forged.validate().is_err(),
            "validate() 必须复检 window（不得只在构造期校验）"
        );

        let mut forged = policy();
        forged.min_samples = 9;
        assert!(
            forged.validate().is_err(),
            "min_samples > window 必须被复检拒绝"
        );

        let mut forged = policy();
        forged.failure_ratio = f64::NAN;
        assert!(forged.validate().is_err(), "NaN 必须被复检拒绝");

        let mut forged = policy();
        forged.cooldown = Duration::ZERO;
        assert!(forged.validate().is_err(), "零冷却必须被复检拒绝");
    }

    /// 窗口定长（挤出最旧样本）+ `Open` 期记录被忽略。
    ///
    /// WHY 断言 `Open` 期忽略：熔断打开后仍可能有迟到的 handler 结果回写窗口；
    /// 若不忽略，一次迟到成功就能把已经熔断的类别拨回 `Closed`，冷却形同虚设。
    #[test]
    fn window_is_bounded_and_records_while_open_are_ignored() {
        // min_samples = 4 + ratio = 1.0：只有「窗口被失败样本占满」才熔断，
        // 便于把「窗口定长」与「Open 期忽略」两条语义分开观察。
        let bounded = BreakerPolicy::new(4, 4, 1.0, Duration::from_secs(60)).expect("策略必须合法");
        let breaker = FailureRateBreaker::new(bounded);

        // 8 次成功：窗口被 policy.window 钳在 4 条（最旧的被挤出，不无限增长）
        for _ in 0..8 {
            breaker.record(ResourceClass::Io, true);
        }
        // 前 3 次失败不足以占满窗口 ⇒ 不熔断
        for _ in 0..3 {
            breaker.record(ResourceClass::Io, false);
        }
        assert!(breaker.check(ResourceClass::Io).is_ok(), "未达阈值不得熔断");
        // 第 4 次失败把窗口整体换成失败样本 ⇒ 熔断
        breaker.record(ResourceClass::Io, false);
        let open = breaker
            .check(ResourceClass::Io)
            .expect_err("窗口被失败样本占满后必须熔断");
        assert_eq!(open.samples, 4, "窗口长度必须被 policy.window 钳住");
        assert_eq!(open.failures, 4);

        // Open 期的迟到结果必须被忽略：既不改写窗口，也不把相位拨回 Closed
        breaker.record(ResourceClass::Io, true);
        breaker.record(ResourceClass::Io, true);
        let still_open = breaker
            .check(ResourceClass::Io)
            .expect_err("Open 期记录不得改写状态");
        assert_eq!(still_open.samples, 4);
        assert_eq!(still_open.failures, 4, "Open 期记录必须被忽略");
    }
}
