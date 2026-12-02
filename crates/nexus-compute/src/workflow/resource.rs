//! 共享 DAG 内核 — 执行限速与资源策略（x-23 Task 9，关 C-08）
//!
//! 对应架构层:L0-B 核心基础面（nexus-compute）
//!
//! # 设计
//! - [`ExecutionLimiter`]:自 gqep `tool_plane::rate_limit::ProviderRateLimiter`
//!   **逐字下沉**的整数 token bucket（纳秒累计精度）,领域无关——返回值只有
//!   `Ready / Cancelled / RetryAt` 三态,由 gqep / L5 adapter 各自映射错误面;
//! - **取消不耗 token**:取消在取 token 之前裁决,等待中被取消不扣减额度
//!   (gqep `a12_rate_limit` 测试语义原样保留);
//! - [`ResourcePolicy`]:L5 适配层的资源声明(`max_concurrent` 映射信号量、
//!   `min_start_interval` 映射 [`ExecutionLimiter`] 启动间隔);
//!   DbWrite/Cpu 默认只限并发,Io/Subprocess 启动间隔**待校准**(x-23 计划 §3.4)。
//!
//! WHY Mutex 而非 async 信号量:token 计量是两段纯算术(读时填充 + 尝试扣减),
//! 持锁区间为纳秒级、绝不跨 await,用 `std::sync::Mutex` 足够且无 runtime 依赖
//! (与 gqep 原实现同款;§4.4 #1 红线约束的是跨 `.await` 持锁,此处不涉)。

use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const NS_PER_TOKEN: u128 = 1_000_000_000;

#[derive(Debug)]
struct BucketState {
    tokens_ns: u128,
    updated_at: Instant,
}

/// 非阻塞探测结果 — `RetryAt` 给出最早可重试等待时长
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitProbe {
    /// 已取到一枚 token
    Ready,
    /// 桶空,最早 `Duration` 后重试
    RetryAt(Duration),
}

/// 阻塞获取结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitOutcome {
    /// 取到 token
    Ready,
    /// 等待中被取消(未消耗 token)
    Cancelled,
}

/// 整数 token bucket 限速器 — `max_rate == 0` 或 `burst == 0` 关闭限速
#[derive(Debug)]
pub struct ExecutionLimiter {
    max_rate: u32,
    capacity_ns: u128,
    state: Mutex<BucketState>,
}

impl ExecutionLimiter {
    /// 新建限速器;`max_rate_per_sec == 0` 或 `burst == 0` 返回 `None`(关闭限速)
    #[must_use]
    pub fn new(max_rate_per_sec: u32, burst: u32) -> Option<Self> {
        if max_rate_per_sec == 0 || burst == 0 {
            return None;
        }
        Some(Self {
            max_rate: max_rate_per_sec,
            capacity_ns: u128::from(burst) * NS_PER_TOKEN,
            state: Mutex::new(BucketState {
                tokens_ns: u128::from(burst) * NS_PER_TOKEN,
                updated_at: Instant::now(),
            }),
        })
    }

    /// 读时填充 + 尝试取一枚 token;返回 `Some(wait)` = 最早补充等待(纳秒→Duration)
    fn refill_and_take(&self, state: &mut BucketState) -> Option<Duration> {
        let now = Instant::now();
        let elapsed_ns = now.duration_since(state.updated_at).as_nanos();
        let refill_ns = elapsed_ns.saturating_mul(u128::from(self.max_rate));
        state.tokens_ns = state
            .tokens_ns
            .saturating_add(refill_ns)
            .min(self.capacity_ns);
        state.updated_at = now;
        if state.tokens_ns >= NS_PER_TOKEN {
            state.tokens_ns -= NS_PER_TOKEN;
            None
        } else {
            let deficit = NS_PER_TOKEN - state.tokens_ns;
            let rate = u128::from(self.max_rate);
            Some(Duration::from_nanos(deficit.div_ceil(rate).max(1) as u64))
        }
    }

    /// 非阻塞探测:有空余 token 即取一枚;否则给出最早重试等待
    pub fn probe(&self) -> LimitProbe {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match self.refill_and_take(&mut state) {
            None => LimitProbe::Ready,
            Some(wait) => LimitProbe::RetryAt(wait),
        }
    }

    /// 等待一枚 token,或返回 `Cancelled` 而不消耗
    ///
    /// 取消语义与 gqep 原实现逐位一致:进入时在取 token 前裁决一次;
    /// 等待中经 `select!` 取消臂返回——**取消路径不扣减 token**;
    /// 睡眠完成后的下一轮扣减不再回读取消(原实现同款竞态口径,不新增行为)。
    pub async fn acquire(&self, cancel: CancellationToken) -> LimitOutcome {
        if cancel.is_cancelled() {
            return LimitOutcome::Cancelled;
        }
        loop {
            let wait = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                self.refill_and_take(&mut state)
            };
            let Some(wait) = wait else {
                return LimitOutcome::Ready;
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = cancel.cancelled() => return LimitOutcome::Cancelled,
            }
        }
    }
}

/// 资源策略 — L5 适配层按 `ResourceClass` 声明(L0 契约类型的领域映射在 adapter)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourcePolicy {
    /// 并发上限(映射 per-class 信号量;DbWrite 恒为 1——单写者纪律)
    pub max_concurrent: usize,
    /// 相邻两次启动的最小间隔(映射 [`ExecutionLimiter`];
    /// `Duration::ZERO` = 不限启动间隔)
    ///
    /// # 校准状态(x-23 计划 §3.4)
    /// DbWrite/Cpu 默认**只限并发**(本字段 ZERO);Io/Subprocess 的启动间隔
    /// 默认同样为 ZERO(待校准)——首轮 bench(`workflow_scheduler`)采样后再登记阈值。
    pub min_start_interval: Duration,
}

impl ResourcePolicy {
    /// 纯并发策略(不限启动间隔)
    #[must_use]
    pub const fn concurrent(max_concurrent: usize) -> Self {
        Self {
            max_concurrent,
            min_start_interval: Duration::ZERO,
        }
    }

    /// 由启动间隔导出等效 token bucket 参数(rate=每秒次数, burst=1)
    ///
    /// `min_start_interval` 为 ZERO 时返回 `None`(关闭限速,与
    /// [`ExecutionLimiter::new`] 的零值关闭语义衔接)。
    #[must_use]
    pub fn to_limiter(&self) -> Option<ExecutionLimiter> {
        if self.min_start_interval.is_zero() {
            return None;
        }
        let rate = u32::try_from(NS_PER_TOKEN / self.min_start_interval.as_nanos().max(1))
            .unwrap_or(u32::MAX)
            .max(1);
        ExecutionLimiter::new(rate, 1)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;

    #[test]
    fn zero_params_disable_limiting() {
        assert!(ExecutionLimiter::new(0, 0).is_none());
        assert!(ExecutionLimiter::new(0, 1).is_none());
        assert!(ExecutionLimiter::new(50, 0).is_none());
        assert!(ExecutionLimiter::new(50, 1).is_some());
    }

    #[tokio::test]
    async fn probe_drains_burst_then_reports_retry() {
        let limiter = ExecutionLimiter::new(1, 1).expect("limiter");
        assert_eq!(limiter.probe(), LimitProbe::Ready);
        match limiter.probe() {
            LimitProbe::RetryAt(wait) => assert!(!wait.is_zero()),
            LimitProbe::Ready => panic!("burst=1 的第二枚探测必须等待"),
        }
    }

    #[tokio::test]
    async fn pre_cancelled_acquire_consumes_no_token() {
        let limiter = ExecutionLimiter::new(50, 1).expect("limiter");
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(limiter.acquire(cancel).await, LimitOutcome::Cancelled);
        // 预取消未消耗 token:仍可立即取得
        assert_eq!(
            limiter.acquire(CancellationToken::new()).await,
            LimitOutcome::Ready
        );
    }

    #[tokio::test]
    async fn cancel_during_wait_consumes_no_token() {
        let limiter = std::sync::Arc::new(ExecutionLimiter::new(2, 1).expect("limiter"));
        assert_eq!(
            limiter.acquire(CancellationToken::new()).await,
            LimitOutcome::Ready,
            "预置:取空 burst"
        );
        let cancel = CancellationToken::new();
        let waiter = tokio::spawn({
            let limiter = std::sync::Arc::clone(&limiter);
            let cancel = cancel.clone();
            async move { limiter.acquire(cancel).await }
        });
        // 等待者挂起后取消:不得扣减未来 token
        tokio::task::yield_now().await;
        cancel.cancel();
        assert_eq!(waiter.await.expect("waiter"), LimitOutcome::Cancelled);
        // 给桶一拍补充时间后必须可取(若取消偷了 token,这里会再等一整拍)
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            limiter.probe(),
            LimitProbe::Ready,
            "取消不得消耗 token:补充后立即可取"
        );
    }

    #[test]
    fn policy_to_limiter_zero_interval_means_disabled() {
        let policy = ResourcePolicy::concurrent(4);
        assert!(policy.to_limiter().is_none());
        let spaced = ResourcePolicy {
            max_concurrent: 4,
            min_start_interval: Duration::from_millis(10),
        };
        assert!(spaced.to_limiter().is_some());
    }
}
