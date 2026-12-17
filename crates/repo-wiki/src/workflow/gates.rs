//! repo-wiki 工作流资源门 + 排队等待度量 —— W-V7 P5 SubTask 5.2
//!
//! 对应架构层:L5 Knowledge（repo-wiki::workflow 的资源面）
//!
//! # 位置与边界
//! 本模块只做「per-`ResourceClass` 信号量 + 启动间隔 limiter」两段排队，并把
//! 两段等待时长如实交还给调用方；不持有任何业务状态，零审计、零遥测。
//!
//! # WHY 把等待时长抬成返回值
//! 资源门是「看不见的排队」：节点 future 挂在内核在飞窗口里，外界只能看到
//! 「节点慢」，无法区分「handler 本身慢」与「根本没拿到 permit」。把两段等待
//! 拆开计时，观测面才能回答「哪个资源类别在排队、排在第几段」。

use std::sync::Arc;
use std::time::{Duration, Instant};

use nexus_compute::workflow::{ExecutionLimiter, LimitOutcome};
use nexus_contracts::workflow_contract::{ResourceClass, WorkflowError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use super::WorkflowPortConfig;

/// 排队等待度量（毫秒）
///
/// `total_wait_ms == permit_wait_ms + limiter_wait_ms`（饱和加法）。
/// 未进入 limiter 段时 `limiter_wait_ms == 0`（默认配置 `io_start_interval` /
/// `subprocess_start_interval` 为 `ZERO`，limiter 结构性不存在）。
#[derive(Debug, Clone, Copy, Default)]
pub struct QueueWaitMetrics {
    /// 资源门（per-class 信号量）排队等待
    pub permit_wait_ms: u64,
    /// 启动间隔 limiter 排队等待
    pub limiter_wait_ms: u64,
    /// 两段合计
    pub total_wait_ms: u64,
}

/// 资源门 —— 每 `ResourceClass` 信号量 + 启动间隔 limiter
///
/// `DbWrite` 恒为 1（单写者纪律,Task 1/2 契约）,不进配置。
pub(super) struct ResourceGates {
    db_read: Arc<Semaphore>,
    db_write: Arc<Semaphore>,
    cpu: Arc<Semaphore>,
    io: Arc<Semaphore>,
    subprocess: Arc<Semaphore>,
    io_limiter: Option<ExecutionLimiter>,
    subprocess_limiter: Option<ExecutionLimiter>,
}

impl ResourceGates {
    pub(super) fn new(config: &WorkflowPortConfig) -> Self {
        let limiter_of = |interval: Duration| {
            if interval.is_zero() {
                None
            } else {
                let rate = u32::try_from(1_000_000_000u128 / interval.as_nanos().max(1))
                    .unwrap_or(u32::MAX)
                    .max(1);
                ExecutionLimiter::new(rate, 1)
            }
        };
        Self {
            db_read: Arc::new(Semaphore::new(config.db_read_concurrency.max(1))),
            // DbWrite=1:单写者纪律是存储面红线,不经配置放宽
            db_write: Arc::new(Semaphore::new(1)),
            cpu: Arc::new(Semaphore::new(config.cpu_concurrency.max(1))),
            io: Arc::new(Semaphore::new(config.io_concurrency.max(1))),
            subprocess: Arc::new(Semaphore::new(config.subprocess_concurrency.max(1))),
            io_limiter: limiter_of(config.io_start_interval),
            subprocess_limiter: limiter_of(config.subprocess_start_interval),
        }
    }

    fn gate(&self, class: ResourceClass) -> Arc<Semaphore> {
        match class {
            ResourceClass::DbRead => Arc::clone(&self.db_read),
            ResourceClass::DbWrite => Arc::clone(&self.db_write),
            ResourceClass::Cpu => Arc::clone(&self.cpu),
            ResourceClass::Io => Arc::clone(&self.io),
            ResourceClass::Subprocess => Arc::clone(&self.subprocess),
        }
    }

    fn limiter(&self, class: ResourceClass) -> Option<&ExecutionLimiter> {
        match class {
            ResourceClass::Io => self.io_limiter.as_ref(),
            ResourceClass::Subprocess => self.subprocess_limiter.as_ref(),
            _ => None,
        }
    }

    /// 取资源门 permit + 启动间隔令牌，并如实返回两段排队等待时长。
    ///
    /// # 语义（与重构前逐字等价）
    /// 1. 先取 per-class 信号量；`Err`（门已关闭）⇒ `Transient("resource gate closed")`;
    /// 2. 再取启动间隔 limiter（仅 Io/Subprocess 且配置了间隔时存在）；
    ///    `LimitOutcome::Cancelled` ⇒ `WorkflowError::Cancelled`。
    ///
    /// # WHY 返回 `OwnedSemaphorePermit`
    /// permit 必须覆盖整个节点执行区间，且要能移入 `'static` 的节点 future；
    /// 借用型 `SemaphorePermit<'_>` 无法满足后者。
    ///
    /// # WHY 传 `&CancellationToken`
    /// limiter 等待自身要响应取消（不再仅依赖内核 drop 节点 future），
    /// 与既有「传 per-run token」语义一致。
    pub(super) async fn acquire(
        &self,
        class: ResourceClass,
        cancel: &CancellationToken,
    ) -> Result<(OwnedSemaphorePermit, QueueWaitMetrics), WorkflowError> {
        let permit_started = Instant::now();
        let permit = self
            .gate(class)
            .acquire_owned()
            .await
            .map_err(|_| WorkflowError::Transient("resource gate closed".into()))?;
        let permit_wait_ms =
            u64::try_from(permit_started.elapsed().as_millis()).unwrap_or(u64::MAX);

        let limiter_started = Instant::now();
        if let Some(limiter) = self.limiter(class) {
            match limiter.acquire(cancel.clone()).await {
                LimitOutcome::Ready => {}
                LimitOutcome::Cancelled => return Err(WorkflowError::Cancelled),
            }
        }
        let limiter_wait_ms =
            u64::try_from(limiter_started.elapsed().as_millis()).unwrap_or(u64::MAX);

        Ok((
            permit,
            QueueWaitMetrics {
                permit_wait_ms,
                limiter_wait_ms,
                total_wait_ms: permit_wait_ms.saturating_add(limiter_wait_ms),
            },
        ))
    }
}
