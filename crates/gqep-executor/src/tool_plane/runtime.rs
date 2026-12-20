//! Tool runtime — policy → scheduler → provider → timeout/cancel → outcome.
//!
//! The runtime never panics and never lets a provider failure escape as an
//! exception: every invocation materializes into a [`ToolOutcome`]. Batch calls
//! preserve input order and isolate per-call failures.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::FuturesUnordered;
use futures::FutureExt;
use futures::StreamExt;
use seccore::execpolicy::{ExecPolicy, PolicyAction};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use nexus_contracts::tool_plan::{SideEffectDecl, ToolPlan};

use super::metrics::{ToolMetrics, ToolMetricsSnapshot};
use super::registry::ToolRegistry;
use super::scheduler::{SchedSnapshot, ToolScheduler};
use super::types::{
    CleanupState, ToolError, ToolInvocation, ToolOutcome, ToolPriority, ToolProvider, ToolStatus,
};
use crate::toolplan_runner::{
    NodeExecCtx, PlanGuards, PlanRunError, PlanRunOptions, PlanRunner, PlanSummary, ToolExecutor,
};

/// Runtime limits and defaults. Scheduler limits live only in `SchedulerLimits`.
#[derive(Debug, Clone)]
pub struct ToolRuntimeConfig {
    /// Default timeout when neither invocation nor descriptor specifies one.
    pub default_timeout_ms: u64,
    /// Payload budget; exceeded payloads are truncated on a UTF-8 boundary.
    pub max_payload_bytes: usize,
    /// Maximum invocations accepted by one `invoke_batch` call.
    pub max_batch: usize,
    /// Absolute deadline for draining an interrupted provider and then running cleanup.
    /// Expiry is reported as `CleanupState::Unknown`, never as completion.
    pub cleanup_timeout_ms: u64,
}

impl Default for ToolRuntimeConfig {
    fn default() -> Self {
        Self {
            default_timeout_ms: 30_000,
            max_payload_bytes: 64 * 1024,
            max_batch: 1024,
            cleanup_timeout_ms: 30_000,
        }
    }
}

/// 取消/超时清理屏障：drain 与 cleanup 共用同一个绝对 deadline。
///
/// provider 未在 deadline 内 drain 时不得与 cleanup 重叠；两个阶段任一超时都只能
/// 返回 `Unknown`，不能伪报远端清理完成。
pub struct CleanupBarrier {
    deadline: tokio::time::Instant,
}

impl CleanupBarrier {
    /// 构造以绝对 deadline 为上限的清理屏障。
    #[must_use]
    pub const fn new(deadline: tokio::time::Instant) -> Self {
        Self { deadline }
    }

    /// 等待 provider 确认清理；超时或 panic 保守返回 `Unknown`。
    ///
    /// cleanup future 由本调用直接持有并在 deadline 到期时丢弃，不 detach、不重叠执行。
    /// 独立 token 避免沿用已触发的 invocation 取消信号。
    pub async fn wait(&self, provider: &dyn ToolProvider, inv: &ToolInvocation) -> CleanupState {
        let cleanup = AssertUnwindSafe(tokio::time::timeout_at(
            self.deadline,
            provider.cleanup(inv, CancellationToken::new()),
        ))
        .catch_unwind()
        .await;
        match cleanup {
            Ok(Ok(state)) => state,
            Ok(Err(_)) => {
                tracing::warn!(
                    call_id = %inv.call_id,
                    provider = %provider.provider_id(),
                    deadline = ?self.deadline,
                    "provider cleanup timed out; future dropped and state remains unknown"
                );
                CleanupState::Unknown
            }
            Err(_) => {
                tracing::warn!(
                    call_id = %inv.call_id,
                    provider = %provider.provider_id(),
                    deadline = ?self.deadline,
                    "provider cleanup panicked; state remains unknown"
                );
                CleanupState::Unknown
            }
        }
    }
}

struct ProviderInterruption {
    status: ToolStatus,
    error: String,
}

enum ProviderPoll {
    Finished(Result<String, ToolError>),
    Interrupted(ProviderInterruption),
    Panicked(String),
}

/// provider task 的显式生命周期；只有 `Drained` 才允许进入 cleanup。
enum ProviderTaskState {
    Running,
    Drained,
    Detached,
}

/// 管理 provider task 的取消、drain 与 cleanup 生命周期。
struct ProviderTask {
    cancel: CancellationToken,
    tasks: JoinSet<Result<String, ToolError>>,
    state: ProviderTaskState,
}

impl ProviderTask {
    fn spawn(
        inv: ToolInvocation,
        cancel: CancellationToken,
        provider: Arc<dyn ToolProvider>,
    ) -> Self {
        let mut tasks = JoinSet::new();
        let task_cancel = cancel.clone();
        tasks.spawn(async move { provider.invoke(&inv, task_cancel).await });
        Self {
            cancel,
            tasks,
            state: ProviderTaskState::Running,
        }
    }

    async fn interrupt(
        mut self,
        barrier: &CleanupBarrier,
        inv: &ToolInvocation,
        provider_id: &str,
        provider: &dyn ToolProvider,
    ) -> CleanupState {
        self.cancel.cancel();
        self.tasks.abort_all();
        let drain = async { while self.tasks.join_next().await.is_some() {} };
        if tokio::time::timeout_at(barrier.deadline, drain)
            .await
            .is_err()
        {
            // 同步阻塞等病理 provider 无法响应 abort；detach 后仍有 Tokio 生命周期管理，
            // 但不能让它拖住调用方，也不能在它仍存活时并发执行 cleanup。
            self.tasks.abort_all();
            self.tasks.detach_all();
            self.state = ProviderTaskState::Detached;
            tracing::warn!(
                call_id = %inv.call_id,
                provider = %provider_id,
                deadline = ?barrier.deadline,
                "provider drain timed out; cleanup skipped and state remains unknown"
            );
            return CleanupState::Unknown;
        }
        self.state = ProviderTaskState::Drained;
        barrier.wait(provider, inv).await
    }
}

impl Drop for ProviderTask {
    fn drop(&mut self) {
        if matches!(self.state, ProviderTaskState::Running) {
            self.cancel.cancel();
            self.tasks.abort_all();
        }
    }
}

/// Unified tool execution runtime.
pub struct ToolRuntime {
    registry: Arc<ToolRegistry>,
    policy: Arc<ExecPolicy>,
    scheduler: Arc<dyn ToolScheduler>,
    cfg: ToolRuntimeConfig,
    metrics: Arc<ToolMetrics>,
}

impl ToolRuntime {
    /// Assemble a runtime from a populated registry, mandatory policy and scheduler.
    #[must_use]
    pub fn new(
        registry: Arc<ToolRegistry>,
        policy: Arc<ExecPolicy>,
        scheduler: Arc<dyn ToolScheduler>,
        cfg: ToolRuntimeConfig,
    ) -> Self {
        Self {
            registry,
            policy,
            scheduler,
            cfg,
            metrics: Arc::new(ToolMetrics::default()),
        }
    }

    /// Registry accessor (listing/introspection).
    #[must_use]
    pub fn registry(&self) -> &Arc<ToolRegistry> {
        &self.registry
    }

    /// Shared execution policy; composition roots must clone this exact `Arc`
    /// into every dispatch path so direct and four-ring calls cannot drift.
    #[must_use]
    pub fn exec_policy(&self) -> &Arc<ExecPolicy> {
        &self.policy
    }

    /// Cumulative metrics snapshot.
    #[must_use]
    pub fn metrics(&self) -> ToolMetricsSnapshot {
        let mut snapshot = self.metrics.snapshot();
        snapshot.arbiter = self
            .scheduler
            .shared_arbiter()
            .map(|arbiter| arbiter.snapshot());
        snapshot
    }

    /// Scheduler snapshot (queue depth / peak in-flight).
    #[must_use]
    pub fn scheduler_snapshot(&self) -> SchedSnapshot {
        self.scheduler.snapshot()
    }

    /// 共享准入实例；PlanRunner 以此确认底层 ToolPlane 已接管预算。
    #[must_use]
    pub fn shared_arbiter(&self) -> Option<&Arc<super::budget::BudgetArbiter>> {
        self.scheduler.shared_arbiter()
    }

    /// P-11 注册期确定性化：按 registry 声明预设全部 provider 额度。
    ///
    /// 遍历 descriptors 按 provider 分组，取「声明 `max_concurrency > 0`」的
    /// min（聚合定义单一来源：[`ToolRegistry::provider_min_concurrency`]），
    /// 逐个写入 scheduler；声明 0/无声明的 provider 跳过——保持首 acquire 的
    /// config 回落路径不变。
    ///
    /// # 前置条件（composition 装配期专用）
    /// 必须在任何 acquire 流量之前调用。WHY：消除「首个 acquire 调用者决定
    /// 容量」的已知偏差（同一 provider 多 descriptor 声明值不一致时），
    /// 注册期取 min 后容量与调用顺序无关。
    pub fn seed_provider_caps(&self) {
        let descriptors = self.registry.descriptors();
        let mut providers: Vec<&str> = descriptors.iter().map(|d| d.provider.as_str()).collect();
        providers.sort_unstable();
        providers.dedup();
        for provider in providers {
            if let Some(declared_min) = self.registry.provider_min_concurrency(provider) {
                self.scheduler
                    .seed_provider_cap(provider, Some(declared_min));
            }
            let (max_rps, burst) = self
                .registry
                .provider_rate_limit(provider)
                .unwrap_or((0, 0));
            self.scheduler.seed_provider_rate(provider, max_rps, burst);
        }
    }

    /// Execute one tool call.
    pub async fn invoke(&self, inv: ToolInvocation, cancel: &CancellationToken) -> ToolOutcome {
        let started = Instant::now();
        let entered_at = tokio::time::Instant::now();
        let _in_flight = self.metrics.record_start();

        let resolved = self.registry.resolve(&inv.tool);

        // Deny/ask rules are a security boundary and must also cover unregistered names;
        // otherwise a typo or removed provider could turn an explicit deny into a route miss.
        let action = self
            .policy
            .evaluate(&inv.tool, std::slice::from_ref(&inv.args_json));
        match action {
            PolicyAction::Deny => {
                let provider = resolved
                    .as_ref()
                    .map(|(_, descriptor)| descriptor.provider.as_str())
                    .unwrap_or("runtime");
                return self.finish_failed(
                    &inv,
                    provider,
                    ToolStatus::Denied,
                    format!("denied: execpolicy (tool={})", inv.tool),
                    started,
                );
            }
            PolicyAction::Ask if !inv.approved => {
                let provider = resolved
                    .as_ref()
                    .map(|(_, descriptor)| descriptor.provider.as_str())
                    .unwrap_or("runtime");
                return self.finish_failed(
                    &inv,
                    provider,
                    ToolStatus::AskRequired,
                    format!(
                        "ask_required: execpolicy needs approval (tool={})",
                        inv.tool
                    ),
                    started,
                );
            }
            _ => {}
        }

        let Some((provider, descriptor)) = resolved else {
            return self.finish_failed(
                &inv,
                "registry",
                ToolStatus::NotFound,
                format!("tool not found: {}", inv.tool),
                started,
            );
        };

        // descriptor 解析后立即定 deadlines；策略评估与调度等待都消耗同一 invocation 预算。
        let timeout_ms = effective_timeout(
            inv.timeout_ms,
            descriptor.timeout_ms,
            self.cfg.default_timeout_ms,
        );
        let deadline = deadline_after(entered_at, timeout_ms);

        // 许可等待单独记账，避免把取消/超时臂的等待混入调度成本。
        let access = self.registry.access_for(&inv.tool, &inv.args_json);
        let wait_t0 = Instant::now();
        let _permit = tokio::select! {
            permit = self.scheduler.acquire_resolved(&inv, &descriptor, &access, cancel) => match permit {
                Ok(permit) => {
                    self.metrics.record_permit_wait(wait_t0.elapsed());
                    self.metrics.record_resource_wait(permit.resource_wait());
                    permit
                }
                Err(err) => return self.finish_error(&inv, &descriptor.provider, err, started),
            },
            _ = cancel.cancelled() => {
                return self.finish_failed(
                    &inv,
                    &descriptor.provider,
                    ToolStatus::Cancelled,
                    format!("cancelled: {}", inv.call_id),
                    started,
                );
            }
            _ = tokio::time::sleep_until(deadline) => {
                return self.finish_failed(
                    &inv,
                    &descriptor.provider,
                    ToolStatus::Timeout,
                    format!("timeout: {} after {}ms", inv.call_id, timeout_ms),
                    started,
                );
            }
        };

        let mut provider_task =
            ProviderTask::spawn(inv.clone(), cancel.child_token(), Arc::clone(&provider));

        let polled = tokio::select! {
            joined = provider_task.tasks.join_next() => match joined {
                Some(Ok(result)) => ProviderPoll::Finished(result),
                Some(Err(join_error)) => ProviderPoll::Panicked(join_error.to_string()),
                None => ProviderPoll::Panicked("provider task ended without a result".into()),
            },
            _ = cancel.cancelled() => ProviderPoll::Interrupted(ProviderInterruption {
                status: ToolStatus::Cancelled,
                error: format!("cancelled: {}", inv.call_id),
            }),
            _ = tokio::time::sleep_until(deadline) => ProviderPoll::Interrupted(ProviderInterruption {
                status: ToolStatus::Timeout,
                error: format!("timeout: {} after {}ms", inv.call_id, timeout_ms),
            }),
        };

        if matches!(&polled, ProviderPoll::Finished(_)) {
            provider_task.state = ProviderTaskState::Drained;
        }
        match polled {
            ProviderPoll::Finished(Ok(payload)) => {
                let (payload, truncated) = truncate_payload(payload, self.cfg.max_payload_bytes);
                self.finish_ok(&inv, &descriptor.provider, payload, truncated, started)
            }
            ProviderPoll::Finished(Err(err)) => {
                self.finish_provider_error(&inv, provider.as_ref(), err, started, provider_task)
                    .await
            }
            ProviderPoll::Interrupted(interruption) => {
                self.finish_interrupted(
                    &inv,
                    provider.as_ref(),
                    interruption,
                    started,
                    provider_task,
                )
                .await
            }
            ProviderPoll::Panicked(message) => {
                let cleanup = provider_task
                    .interrupt(
                        &self.cleanup_barrier(),
                        &inv,
                        provider.provider_id(),
                        provider.as_ref(),
                    )
                    .await;
                self.finish_failed_with_cleanup(
                    &inv,
                    provider.provider_id(),
                    ToolStatus::ProviderError,
                    format!("provider task failed: {message}"),
                    cleanup,
                    started,
                )
            }
        }
    }

    /// Execute a batch concurrently. Results preserve input order; one failure
    /// does not cancel the rest. Invocations beyond `max_batch` are returned as
    /// `Overloaded` outcomes (never silently dropped).
    pub async fn invoke_batch(
        &self,
        invocations: Vec<ToolInvocation>,
        cancel: &CancellationToken,
    ) -> Vec<ToolOutcome> {
        let mut invocations = invocations;
        let overflow = if invocations.len() > self.cfg.max_batch {
            invocations.split_off(self.cfg.max_batch)
        } else {
            Vec::new()
        };

        let mut futures = FuturesUnordered::new();
        let total = invocations.len();
        for (index, invocation) in invocations.into_iter().enumerate() {
            let cancel = cancel.clone();
            futures.push(async move { (index, self.invoke(invocation, &cancel).await) });
        }

        // 保序 = 按派发下标写槽位，O(n) 且没有第二次 collect（旧写法是
        // push 进 Vec<(usize, _)> 再 sort_by_key，O(n log n) + 一次额外搬运）。
        // WHY 这样替换是安全的：契约由 `prop_batch_order_survives_reversed_completions`
        // 守着，那条属性测试已实证"把排序键改坏 ⇒ 例证面 14 项全绿、属性面红"，
        // 所以换实现并不削弱保证。
        let mut slots: Vec<Option<ToolOutcome>> = (0..total).map(|_| None).collect();
        while let Some((index, outcome)) = futures.next().await {
            slots[index] = Some(outcome);
        }
        let mut outcomes: Vec<ToolOutcome> = slots.into_iter().flatten().collect();
        debug_assert_eq!(
            outcomes.len(),
            total,
            "a dispatched call returned no outcome — the batch lost a result"
        );
        for invocation in overflow {
            outcomes.push(ToolOutcome::failed(
                &invocation,
                "runtime",
                ToolStatus::Overloaded,
                format!("batch limit {} exceeded", self.cfg.max_batch),
                0,
            ));
        }
        outcomes
    }

    /// Execute a `ToolPlan` DAG through the same runtime (policy/timeout/cancel).
    ///
    /// The plan runner keeps its legacy `run` untouched; this method uses the
    /// bounded `run_with` path and a private adapter that re-enters
    /// [`ToolRuntime::invoke`], never `run_plan` (no recursion).
    pub async fn run_plan(
        self: &Arc<Self>,
        plan: &ToolPlan,
        opts: PlanRunOptions,
    ) -> Result<PlanSummary, PlanRunError> {
        let max_parallel = if opts.max_parallel == 0 {
            8
        } else {
            opts.max_parallel
        };
        let timeout_ms = if opts.timeout_ms == 0 {
            self.cfg.default_timeout_ms
        } else {
            opts.timeout_ms
        };
        let runner = PlanRunner::new(
            Box::new(RuntimeExecutor {
                runtime: Arc::clone(self),
                root_cancel: CancellationToken::new(),
            }),
            PlanGuards {
                max_parallel,
                timeout_ms,
                ..Default::default()
            },
        );
        runner.run_with(plan, &opts).await
    }

    fn cleanup_barrier(&self) -> CleanupBarrier {
        CleanupBarrier::new(deadline_after(
            tokio::time::Instant::now(),
            self.cfg.cleanup_timeout_ms,
        ))
    }

    async fn finish_interrupted(
        &self,
        inv: &ToolInvocation,
        provider: &dyn ToolProvider,
        interruption: ProviderInterruption,
        started: Instant,
        provider_task: ProviderTask,
    ) -> ToolOutcome {
        let cleanup = provider_task
            .interrupt(
                &self.cleanup_barrier(),
                inv,
                provider.provider_id(),
                provider,
            )
            .await;
        self.finish_failed_with_cleanup(
            inv,
            provider.provider_id(),
            interruption.status,
            interruption.error,
            cleanup,
            started,
        )
    }

    async fn finish_provider_error(
        &self,
        inv: &ToolInvocation,
        provider: &dyn ToolProvider,
        err: ToolError,
        started: Instant,
        provider_task: ProviderTask,
    ) -> ToolOutcome {
        let status = tool_error_status(&err);
        if matches!(status, ToolStatus::Cancelled | ToolStatus::Timeout) {
            let cleanup = provider_task
                .interrupt(
                    &self.cleanup_barrier(),
                    inv,
                    provider.provider_id(),
                    provider,
                )
                .await;
            self.finish_failed_with_cleanup(
                inv,
                provider.provider_id(),
                status,
                err.to_string(),
                cleanup,
                started,
            )
        } else {
            self.finish_error(inv, provider.provider_id(), err, started)
        }
    }

    fn finish_failed_with_cleanup(
        &self,
        inv: &ToolInvocation,
        provider: &str,
        status: ToolStatus,
        error: String,
        cleanup: CleanupState,
        started: Instant,
    ) -> ToolOutcome {
        self.finish_failed_state(inv, provider, status, error, cleanup, started)
    }

    fn finish_ok(
        &self,
        inv: &ToolInvocation,
        provider: &str,
        payload: String,
        truncated: bool,
        started: Instant,
    ) -> ToolOutcome {
        let duration = started.elapsed();
        self.metrics
            .record_terminal(ToolStatus::Ok, duration, CleanupState::NotRequired);
        ToolOutcome::ok(
            inv,
            provider,
            payload,
            truncated,
            duration.as_millis().min(u128::from(u64::MAX)) as u64,
        )
    }

    fn finish_failed(
        &self,
        inv: &ToolInvocation,
        provider: &str,
        status: ToolStatus,
        error: String,
        started: Instant,
    ) -> ToolOutcome {
        self.finish_failed_state(
            inv,
            provider,
            status,
            error,
            CleanupState::NotRequired,
            started,
        )
    }

    fn finish_failed_state(
        &self,
        inv: &ToolInvocation,
        provider: &str,
        status: ToolStatus,
        error: String,
        cleanup: CleanupState,
        started: Instant,
    ) -> ToolOutcome {
        let duration = started.elapsed();
        self.metrics.record_terminal(status, duration, cleanup);
        let mut outcome = ToolOutcome::failed(
            inv,
            provider,
            status,
            error,
            duration.as_millis().min(u128::from(u64::MAX)) as u64,
        );
        outcome.cleanup = cleanup;
        outcome
    }

    fn finish_error(
        &self,
        inv: &ToolInvocation,
        provider: &str,
        err: ToolError,
        started: Instant,
    ) -> ToolOutcome {
        let status = tool_error_status(&err);
        self.finish_failed(inv, provider, status, err.to_string(), started)
    }
}

fn tool_error_status(err: &ToolError) -> ToolStatus {
    match err {
        ToolError::NotFound(_) => ToolStatus::NotFound,
        ToolError::InvalidArgs(_) => ToolStatus::InvalidArgs,
        ToolError::Denied(_) => ToolStatus::Denied,
        ToolError::AskRequired(_) => ToolStatus::AskRequired,
        ToolError::Timeout { .. } => ToolStatus::Timeout,
        ToolError::Cancelled(_) => ToolStatus::Cancelled,
        ToolError::Overloaded { .. } => ToolStatus::Overloaded,
        ToolError::ProviderUnavailable(_) | ToolError::Provider(_) => ToolStatus::ProviderError,
    }
}

/// Adapter for `PlanRunner`; delegates each node to `ToolRuntime::invoke`.
///
/// `root_cancel` exists so the no-caller-token case does not allocate a fresh
/// cancellation root per node: `child_token()` of this one root is cheap and the
/// runner's `Drop` semantics are unchanged.
struct RuntimeExecutor {
    runtime: Arc<ToolRuntime>,
    root_cancel: CancellationToken,
}

#[async_trait::async_trait]
impl ToolExecutor for RuntimeExecutor {
    fn manages_shared_budget(&self, arbiter: &Arc<super::budget::BudgetArbiter>) -> bool {
        self.runtime
            .shared_arbiter()
            .is_some_and(|shared| Arc::ptr_eq(shared, arbiter))
    }

    /// No-context entry (legacy `run` with this executor, or a direct call):
    /// nothing is known about the node, so nothing is approved. Kept exactly as
    /// it behaved before the context-aware path existed.
    async fn execute(&self, tool_name: &str, args_json: &str) -> Result<String, String> {
        let invocation = ToolInvocation {
            call_id: format!("compat-{tool_name}"),
            tool: tool_name.to_string(),
            args_json: args_json.to_string(),
            timeout_ms: None,
            priority: ToolPriority::Normal,
            origin: super::types::ToolOrigin::Cli,
            quest_id: None,
            task_id: None,
            approved: false,
        };
        self.invoke_with(invocation, &self.root_cancel).await
    }

    /// Plan path: the node context decides approval, and the call id carries the
    /// node so two nodes on the same tool stay distinguishable.
    ///
    /// WHY approval is derived here instead of hardcoded `false`: a `Write` node
    /// must be放行 by an explicit `approve_writes` (CLI `--yes`), while a
    /// read-only node simply does not need approval. Fabricating `false` for both
    /// made every side-effecting tool unreachable through `chimera tool plan`
    /// while looking like a policy denial.
    async fn execute_node(
        &self,
        ctx: &NodeExecCtx<'_>,
        tool_name: &str,
        args_json: &str,
    ) -> Result<String, String> {
        let approved = ctx.plan.approve_writes || ctx.side_effect != Some(SideEffectDecl::Write);
        let invocation = ToolInvocation {
            call_id: format!("{}-{}", ctx.plan.plan_id, ctx.node_id),
            tool: tool_name.to_string(),
            args_json: args_json.to_string(),
            timeout_ms: None,
            priority: ToolPriority::Normal,
            origin: super::types::ToolOrigin::Cli,
            quest_id: None,
            task_id: None,
            approved,
        };
        // The caller's token must be the provider's token or an ancestor of it;
        // inventing a fresh root per node made plan-level cancel unreachable.
        let cancel = match ctx.plan.cancel {
            Some(parent) => parent.child_token(),
            None => self.root_cancel.clone(),
        };
        self.invoke_with(invocation, &cancel).await
    }

    /// Typed entry (W4b / ADR-325 D6): same approval derivation and call-id
    /// scheme as [`Self::execute_node`], but the terminal is the L0
    /// [`ToolExecResult`] — truncation survives the trip (layer-level
    /// circuit-breaker fine-grained recovery) and error attribution needs no
    /// prefix parsing.
    async fn execute_typed(
        &self,
        ctx: &NodeExecCtx<'_>,
        tool_name: &str,
        args_json: &str,
    ) -> nexus_contracts::tool_result::ToolExecResult {
        let approved = ctx.plan.approve_writes || ctx.side_effect != Some(SideEffectDecl::Write);
        let invocation = ToolInvocation {
            call_id: format!("{}-{}", ctx.plan.plan_id, ctx.node_id),
            tool: tool_name.to_string(),
            args_json: args_json.to_string(),
            timeout_ms: None,
            priority: ToolPriority::Normal,
            origin: super::types::ToolOrigin::Cli,
            quest_id: None,
            task_id: None,
            approved,
        };
        let cancel = match ctx.plan.cancel {
            Some(parent) => parent.child_token(),
            None => self.root_cancel.clone(),
        };
        let call_id = invocation.call_id.clone();
        let outcome = self.runtime.invoke(invocation, &cancel).await;
        super::types::tool_outcome_to_exec_result(outcome, &call_id)
    }

    /// 原生 typed 终点（W4b / ADR-325 D6）：`execute_typed` 直映 ToolOutcome。
    fn typed_terminal(&self) -> bool {
        true
    }
}

impl RuntimeExecutor {
    /// Shared tail: run one fully-built invocation and flatten the outcome into
    /// the `Result<String, String>` shape `PlanRunner` expects. Takes the
    /// invocation by value — `invoke` consumes it, so cloning here would be
    /// pure waste on every node.
    async fn invoke_with(
        &self,
        invocation: ToolInvocation,
        cancel: &CancellationToken,
    ) -> Result<String, String> {
        let outcome = self.runtime.invoke(invocation, cancel).await;
        match outcome.status {
            ToolStatus::Ok => Ok(outcome.payload.unwrap_or_default()),
            _ => Err(outcome
                .error
                .unwrap_or_else(|| format!("{:?}", outcome.status))),
        }
    }
}

/// Legacy `ToolExecutor` adapter: keeps the old trait usable without changing
/// any existing caller. Errors stay plain text (PlanRunner wraps them as JSON).
#[async_trait::async_trait]
impl ToolExecutor for ToolRuntime {
    fn manages_shared_budget(&self, arbiter: &Arc<super::budget::BudgetArbiter>) -> bool {
        self.shared_arbiter()
            .is_some_and(|shared| Arc::ptr_eq(shared, arbiter))
    }

    async fn execute(&self, tool_name: &str, args_json: &str) -> Result<String, String> {
        let invocation = ToolInvocation {
            call_id: format!("compat-{tool_name}"),
            tool: tool_name.to_string(),
            args_json: args_json.to_string(),
            timeout_ms: None,
            priority: ToolPriority::Normal,
            origin: super::types::ToolOrigin::Cli,
            quest_id: None,
            task_id: None,
            approved: false,
        };
        let outcome = self.invoke(invocation, &CancellationToken::new()).await;
        match outcome.status {
            ToolStatus::Ok => Ok(outcome.payload.unwrap_or_default()),
            _ => Err(outcome
                .error
                .unwrap_or_else(|| format!("{:?}", outcome.status))),
        }
    }
}

fn deadline_after(start: tokio::time::Instant, timeout_ms: u64) -> tokio::time::Instant {
    // 极端配置无法表示时按已到期处理，禁止溢出 panic 或退化成无界等待。
    start
        .checked_add(Duration::from_millis(timeout_ms))
        .unwrap_or(start)
}

fn effective_timeout(requested: Option<u64>, descriptor: u64, default: u64) -> u64 {
    let requested = requested.unwrap_or(descriptor);
    let requested = if requested == 0 { default } else { requested };
    if descriptor == 0 {
        requested
    } else {
        requested.min(descriptor)
    }
}

fn truncate_payload(mut payload: String, max_bytes: usize) -> (String, bool) {
    if payload.len() <= max_bytes {
        return (payload, false);
    }
    let mut end = max_bytes;
    while end > 0 && !payload.is_char_boundary(end) {
        end -= 1;
    }
    payload.truncate(end);
    (payload, true)
}
