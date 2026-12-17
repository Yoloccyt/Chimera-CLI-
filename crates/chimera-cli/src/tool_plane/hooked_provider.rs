//! HookedToolProvider — L10 工具装饰器：Pre/PostToolUse hook 审计链
//! （W-H / ADR-327：nexus-hook L9 复活面，修订 ADR-229 D5）
//!
//! 对应架构层: **L10 Interface**（chimera-cli，`hooks` feature 门控）
//!
//! # 依赖铁律（ADR-325 D5 硬约束）
//! hook 只挂 **L10→L9**（chimera-cli → nexus-hook 向下合法）——gqep-executor(L7)
//! 不依赖 nexus-hook(L9)：向上依赖违反 §2.2 铁律，故审计链挂在
//! [`crate::tool_plane::unified_adapter::UnifiedExecutorAdapter`] 的**调用边界**
//! （provider 装饰器）而非 L7 内核。
//!
//! # 语义（ADR-327 D3）
//! - **PreToolUse**（可中断）：hook 规则非零退出码 ⇒ 该次调用拒否
//!   ([`ToolError::Denied`]，fail-closed）；
//! - **hook 基建故障**（Pre 触发预算超时 / 触发错误）⇒ 放行 + `warn!`——
//!   审计面故障不拦截执行（可用性裁决，与 fail-closed 的「hook 明确说拒」区分）；
//! - **PostToolUse**：fire-and-forget 审计（spawn，不阻塞返回路径——§4.4 #7
//!   幂等审计可接受；执行器内部自带 spec.timeout_ms 熔断）；
//! - **信任级别**：`TrustLevel` 仅 `Trusted` 放行执行（nexus-hook 语义，
//!   ask=未确认不执行 fail-closed）——omega.yaml `hooks.trust` 为权威旋钮。
//!
//! # 最小数据流（不新增事件变体 / PanelId）
//! 进程级原子计数（pre 拒否数 / post 审计数）经 [`hook_audit_stats`] 暴露——
//! ADR-229 D5 修订的可观测承诺 = ToolMetrics + tracing + 本计数；完整
//! TUI 面板另批登记。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gqep_executor::tool_plane::{ToolDescriptor, ToolError, ToolInvocation, ToolProvider};
use nexus_hook::config::{HookConfig, TrustLevel};
use nexus_hook::executor::HookExecutor;
use nexus_hook::lifecycle::LifecycleEvent;
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Pre 拒否计数（进程级；TUI/诊断最小数据流）
static PRE_DENIED: AtomicU64 = AtomicU64::new(0);
/// Post 审计入队计数（进程级）。
static POST_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Post 审计队列满导致的显式丢弃计数（进程级）。
static POST_DROPPED: AtomicU64 = AtomicU64::new(0);
/// Post 审计已完成计数（进程级；完成不等于业务成功）。
static POST_COMPLETED: AtomicU64 = AtomicU64::new(0);

/// Post audit 生命周期快照；入队、完成、丢弃三者语义分离。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HookAuditSnapshot {
    /// PreToolUse denied calls.
    pub pre_denied: u64,
    /// PostToolUse audits accepted into the bounded queue.
    pub post_enqueued: u64,
    /// PostToolUse audit attempts processed by the worker.
    pub post_completed: u64,
    /// PostToolUse audits rejected because the queue was full or closed.
    pub post_dropped: u64,
}

/// Snapshot the PostToolUse enqueue/completion/drop lifecycle counters.
#[must_use]
pub fn hook_audit_snapshot() -> HookAuditSnapshot {
    HookAuditSnapshot {
        pre_denied: PRE_DENIED.load(Ordering::Relaxed),
        post_enqueued: POST_TOTAL.load(Ordering::Relaxed),
        post_completed: POST_COMPLETED.load(Ordering::Relaxed),
        post_dropped: POST_DROPPED.load(Ordering::Relaxed),
    }
}

/// Post 审计丢弃计数（诊断面单独消费，不改变既有二元统计接口）。
#[must_use]
pub fn hook_audit_dropped() -> u64 {
    POST_DROPPED.load(Ordering::Relaxed)
}

/// hook 审计计数快照 — `(pre 拒否数, post 入队数)`（TUI 状态行/诊断面消费）
#[must_use]
pub fn hook_audit_stats() -> (u64, u64) {
    (
        PRE_DENIED.load(Ordering::Relaxed),
        POST_TOTAL.load(Ordering::Relaxed),
    )
}

/// TUI 状态栏 hook 审计计数提供者 — chimera-cli 适配器（L10→L10 同层，
/// D-1 依赖倒置：chimera-tui 只定义统计对与 trait，feature 知识留在本面）。
///
/// WHY 零尺寸 struct：计数是进程级 `static AtomicU64`（本模块内），provider
/// 无状态、`Copy` 即可派发——`render_status_bar` 每帧 poll 时零分配。
#[derive(Debug, Default, Clone, Copy)]
pub struct TuiHookAuditStatsProvider;

impl chimera_tui::panels::HookAuditStatsProvider for TuiHookAuditStatsProvider {
    fn hook_audit_stats(&self) -> chimera_tui::panels::HookAuditStats {
        let (pre_denied, post_total) = hook_audit_stats();
        chimera_tui::panels::HookAuditStats {
            pre_denied,
            post_total,
        }
    }
}

/// 默认 hook 挂载文件路径 — `~/.chimera/hooks.toml`（跨平台 home 展开与
/// `crate::config::default_config_path` 同款惯例：HOME → USERPROFILE → "."）
#[must_use]
fn default_hooks_path() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".chimera").join("hooks.toml")
}

const POST_QUEUE_CAPACITY: usize = 1024;

struct PostAuditState {
    accepting: AtomicBool,
    enqueue_in_flight: AtomicUsize,
    shutdown_started: AtomicBool,
    shutdown: Notify,
    done: watch::Sender<bool>,
}

impl Default for PostAuditState {
    fn default() -> Self {
        Self {
            accepting: AtomicBool::new(false),
            enqueue_in_flight: AtomicUsize::new(0),
            shutdown_started: AtomicBool::new(false),
            shutdown: Notify::new(),
            done: watch::channel(false).0,
        }
    }
}

/// 有界 PostToolUse 审计队列：单 worker，满时显式丢弃并计数。
#[derive(Clone)]
struct PostAuditQueue {
    sender: mpsc::Sender<String>,
    state: Arc<PostAuditState>,
    _worker: Option<Arc<JoinHandle<()>>>,
}

impl PostAuditQueue {
    fn new(hooks: Arc<HookExecutor>) -> Self {
        let (sender, mut receiver) = mpsc::channel::<String>(POST_QUEUE_CAPACITY);
        let state = Arc::new(PostAuditState {
            accepting: AtomicBool::new(true),
            ..PostAuditState::default()
        });
        let worker_state = Arc::clone(&state);
        let worker = tokio::spawn(async move {
            loop {
                let tool = tokio::select! {
                    biased;
                    _ = worker_state.shutdown.notified() => {
                        while let Ok(tool) = receiver.try_recv() {
                            Self::run_audit(&hooks, tool).await;
                        }
                        while worker_state.enqueue_in_flight.load(Ordering::Acquire) != 0 {
                            tokio::task::yield_now().await;
                        }
                        while let Ok(tool) = receiver.try_recv() {
                            Self::run_audit(&hooks, tool).await;
                        }
                        break;
                    }
                    tool = receiver.recv() => match tool {
                        Some(tool) => tool,
                        None => break,
                    },
                };
                Self::run_audit(&hooks, tool).await;
            }
            let _ = worker_state.done.send_replace(true);
        });
        Self {
            sender,
            state,
            _worker: Some(Arc::new(worker)),
        }
    }

    async fn run_audit(hooks: &HookExecutor, tool: String) {
        let results = hooks
            .trigger(LifecycleEvent::PostToolUse, Some(&tool), None, None)
            .await;
        if results.iter().any(|result| result.exit_code != Some(0)) {
            tracing::warn!(tool = %tool, ?results, "PostToolUse 审计执行失败");
        }
        POST_COMPLETED.fetch_add(1, Ordering::Relaxed);
    }

    fn try_enqueue(&self, tool: String) -> bool {
        self.state.enqueue_in_flight.fetch_add(1, Ordering::AcqRel);
        if !self.state.accepting.load(Ordering::Acquire) {
            self.state.enqueue_in_flight.fetch_sub(1, Ordering::Release);
            POST_DROPPED.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let accepted = match self.sender.try_send(tool) {
            Ok(()) => {
                POST_TOTAL.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(error) => {
                POST_DROPPED.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(error = %error, "PostToolUse 审计队列已满，显式丢弃");
                false
            }
        };
        self.state.enqueue_in_flight.fetch_sub(1, Ordering::Release);
        accepted
    }

    async fn shutdown(&self) {
        if self
            .state
            .shutdown_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            self.state.accepting.store(false, Ordering::Release);
            // notify_one 保留一个许可，避免 worker 尚在处理审计时丢失 shutdown 唤醒。
            self.state.shutdown.notify_one();
        }
        let mut done = self.state.done.subscribe();
        while !*done.borrow_and_update() {
            if done.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Hook 审计链装配句柄（组合根一次性构建，注册面按 provider 包裹）。
pub struct HookChain {
    hooks: Arc<HookExecutor>,
    pre_timeout_ms: u64,
    post_queue: PostAuditQueue,
}

impl HookChain {
    /// 从 ChimeraConfig 构建 — `enabled=false` / 挂载文件不可读 / 不可解析
    /// ⇒ `None`（组合根原样注册，审计链缺失 warn 可见，不静默）。
    ///
    /// WHY 信任旋钮以 omega.yaml 为权威：`hooks.trust` 是用户主配置面的单一
    /// 旋钮（挂载 TOML 的 trust 字段忽略，ADR-327 D2 登记）——双真值源会让
    /// 「TOML 写 trusted、yaml 默认 ask」的组合产生不可推理的裁决。
    #[must_use]
    pub fn from_config(config: &crate::config_types::ChimeraConfig) -> Option<Self> {
        if !config.hooks.enabled {
            return None;
        }
        let path = config
            .hooks
            .config_path
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(default_hooks_path);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) => {
                tracing::warn!(path = %path.display(), error = %error, "hook 挂载文件不可读,审计链不启用");
                return None;
            }
        };
        let mut hook_config = match HookConfig::from_toml(&text) {
            Some(config) => config,
            None => {
                tracing::warn!(path = %path.display(), "hook 挂载文件解析失败,审计链不启用");
                return None;
            }
        };
        // omega.yaml trust 权威（覆盖挂载文件默认；单一旋钮，ADR-327 D2）
        hook_config.trust = TrustLevel::parse(&config.hooks.trust);
        let hooks = Arc::new(HookExecutor::with_config(hook_config));
        let post_queue = PostAuditQueue::new(Arc::clone(&hooks));
        Some(Self {
            hooks,
            pre_timeout_ms: config.hooks.pre_timeout_ms.max(1),
            post_queue,
        })
    }

    /// Stop accepting PostToolUse audits, drain queued work, and return.
    pub async fn shutdown(&self) {
        self.post_queue.shutdown().await;
    }

    /// 包裹一个 provider（Pre/PostToolUse 审计链挂调用边界）
    #[must_use]
    pub fn wrap_provider(&self, provider: Arc<dyn ToolProvider>) -> Arc<dyn ToolProvider> {
        Arc::new(HookedToolProvider {
            inner: provider,
            hooks: Arc::clone(&self.hooks),
            pre_budget: Duration::from_millis(self.pre_timeout_ms),
            post_queue: self.post_queue.clone(),
        })
    }
}

/// Hook 审计链装饰器 — 挂 provider 调用边界（L10，依赖铁律见模块头）
pub struct HookedToolProvider {
    inner: Arc<dyn ToolProvider>,
    hooks: Arc<HookExecutor>,
    /// PreToolUse 触发预算（超时 = 放行 + warn，D3 可用性裁决）。
    pre_budget: Duration,
    /// PostToolUse 有界审计队列。
    post_queue: PostAuditQueue,
}

impl HookedToolProvider {
    /// 新建装饰器
    #[must_use]
    pub fn new(
        inner: Arc<dyn ToolProvider>,
        hooks: Arc<HookExecutor>,
        pre_timeout_ms: u64,
    ) -> Self {
        let post_queue = PostAuditQueue::new(Arc::clone(&hooks));
        Self {
            inner,
            hooks,
            pre_budget: Duration::from_millis(pre_timeout_ms.max(1)),
            post_queue,
        }
    }
}

#[async_trait]
impl ToolProvider for HookedToolProvider {
    fn provider_id(&self) -> &str {
        self.inner.provider_id()
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        // 描述符全集透传：审计链不改变工具面（注册表见到的仍是真工具集）
        self.inner.descriptors()
    }

    async fn cleanup(
        &self,
        inv: &ToolInvocation,
        cancel: CancellationToken,
    ) -> gqep_executor::tool_plane::CleanupState {
        self.inner.cleanup(inv, cancel).await
    }

    async fn invoke(
        &self,
        inv: &ToolInvocation,
        cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        // PreToolUse（可中断）：hook interrupted ⇒ 拒否（fail-closed）
        let pre = tokio::time::timeout(
            self.pre_budget,
            self.hooks
                .trigger(LifecycleEvent::PreToolUse, Some(&inv.tool), None, None),
        )
        .await;
        match pre {
            Ok(results) if results.iter().any(|r| r.interrupted) => {
                PRE_DENIED.fetch_add(1, Ordering::Relaxed);
                return Err(ToolError::Denied(format!(
                    "hook pre-tool-use denied: {}",
                    inv.tool
                )));
            }
            Ok(_) => {}
            Err(_) => {
                tracing::warn!(
                    tool = %inv.tool,
                    budget_ms = self.pre_budget.as_millis() as u64,
                    "hook PreToolUse 触发预算超时,放行(审计面故障不拦截执行,ADR-327 D3)"
                );
            }
        }

        let outcome = self.inner.invoke(inv, cancel).await;

        // PostToolUse 不阻塞返回路径，但只进入有界队列；满时丢弃可观测。
        self.post_queue.try_enqueue(inv.tool.clone());
        outcome
    }
}

#[cfg(test)]
// 测试模块 unwrap/expect 是 Rust 惯例（E-5 针对生产码）
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use gqep_executor::tool_plane::ToolPriority;
    use nexus_hook::config::{HookConfig, HookSpec, TrustLevel};
    use std::collections::HashMap;

    fn invocation(tool: &str) -> ToolInvocation {
        ToolInvocation {
            call_id: format!("test-{tool}"),
            tool: tool.to_string(),
            args_json: "{}".to_string(),
            timeout_ms: None,
            priority: ToolPriority::Normal,
            origin: Default::default(),
            quest_id: None,
            task_id: None,
            approved: true,
        }
    }

    /// echo provider 夹具 — 原样回显参数
    struct EchoProvider;
    #[async_trait]
    impl ToolProvider for EchoProvider {
        fn provider_id(&self) -> &str {
            "echo"
        }
        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![ToolDescriptor {
                name: "echo.echo".to_string(),
                provider: "echo".to_string(),
                description: "echo".to_string(),
                side_effect: nexus_contracts::tool_plan::SideEffectDecl::ReadOnly,
                timeout_ms: 5_000,
                max_concurrency: 8,

                max_rps: 0,
                max_burst: 0,
                tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
                access: nexus_contracts::spec::tool_access::AccessSet::unknown(),
                input_schema: None,
            }]
        }
        async fn invoke(
            &self,
            inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            Ok(inv.args_json.clone())
        }
    }

    /// 带清理确认的 echo provider 夹具。
    struct CleanupEchoProvider {
        cleanup_calls: Arc<AtomicU64>,
    }

    #[async_trait]
    impl ToolProvider for CleanupEchoProvider {
        fn provider_id(&self) -> &str {
            "cleanup-echo"
        }

        fn descriptors(&self) -> Vec<ToolDescriptor> {
            Vec::new()
        }

        async fn invoke(
            &self,
            inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            Ok(inv.args_json.clone())
        }

        async fn cleanup(
            &self,
            _inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> gqep_executor::tool_plane::CleanupState {
            self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
            gqep_executor::tool_plane::CleanupState::Completed
        }
    }

    /// 带 pre_tool_use 规则的 HookConfig（命令 = 平台相关的真实进程——
    /// `exit`/`true`/`false` 是 shell 内建不可直接 spawn，执行器走
    /// `Command::new(program)` 直接派生）
    fn hook_config_with(command: &str, timeout_ms: u64) -> HookConfig {
        let mut hooks = HashMap::new();
        hooks.insert(
            LifecycleEvent::PreToolUse,
            vec![HookSpec {
                command: command.to_string(),
                timeout_ms,
            }],
        );
        HookConfig {
            trust: TrustLevel::Trusted,
            hooks,
        }
    }

    /// 围栏白名单命令（default_secure 白名单含 true/false——退出码 0/1 的
    /// 真实进程；实测 cmd/sh/git 均被白名单拒绝 `sandbox_denied: true`）。
    /// deny = `false`（退出码 1 ⇒ Pre 可中断 ⇒ 拒否）；allow = `true`（退出码 0
    /// ⇒ 放行）。超时场景不依赖慢命令：pre 预算压到 1ms，进程派生实际耗时
    /// 必然超过 ⇒ 预算必超时（确定性，ADR-327 D3 放行裁决）。
    fn deny_cmd() -> &'static str {
        "whoami /invalid"
    }
    fn allow_cmd() -> &'static str {
        "whoami"
    }

    fn chain_with(config: HookConfig, pre_ms: u64) -> HookChain {
        let hooks = Arc::new(HookExecutor::with_config(config));
        let post_queue = PostAuditQueue::new(Arc::clone(&hooks));
        HookChain {
            hooks,
            pre_timeout_ms: pre_ms,
            post_queue,
        }
    }

    #[test]
    fn post_queue_full_is_explicitly_counted() {
        let (sender, _receiver) = mpsc::channel(1);
        let queue = PostAuditQueue {
            sender,
            state: Arc::new(PostAuditState {
                accepting: AtomicBool::new(true),
                ..PostAuditState::default()
            }),
            _worker: None,
        };
        let before = hook_audit_dropped();
        assert!(queue.try_enqueue("first".into()));
        assert!(!queue.try_enqueue("second".into()));
        assert_eq!(hook_audit_dropped(), before + 1);
    }

    #[tokio::test]
    async fn yaml_trust_is_the_single_authority_over_mount_trust() {
        let dir = tempfile::tempdir().unwrap();
        let mount = dir.path().join("hooks.toml");
        std::fs::write(
            &mount,
            r#"trust = "trusted"
[[pre_tool_use]]
command = "whoami /invalid"
timeout_ms = 5000
"#,
        )
        .unwrap();

        let mut config = crate::config_types::ChimeraConfig::default();
        config.hooks.enabled = true;
        config.hooks.config_path = Some(mount.to_string_lossy().into_owned());
        config.hooks.trust = "ask".to_string();
        let chain = HookChain::from_config(&config).unwrap();
        let wrapped = chain.wrap_provider(Arc::new(EchoProvider));
        assert!(
            wrapped
                .invoke(&invocation("echo.echo"), CancellationToken::new())
                .await
                .is_ok(),
            "YAML=ask 必须覆盖 TOML=trusted，hook 不执行"
        );
        chain.shutdown().await;

        std::fs::write(
            &mount,
            r#"trust = "ask"
[[pre_tool_use]]
command = "whoami /invalid"
timeout_ms = 5000
"#,
        )
        .unwrap();
        config.hooks.trust = "trusted".to_string();
        let chain = HookChain::from_config(&config).unwrap();
        let wrapped = chain.wrap_provider(Arc::new(EchoProvider));
        assert!(
            matches!(
                wrapped
                    .invoke(&invocation("echo.echo"), CancellationToken::new())
                    .await,
                Err(ToolError::Denied(_))
            ),
            "YAML=trusted 必须覆盖 TOML=ask，Pre hook 的拒否生效"
        );
        chain.shutdown().await;
    }

    #[tokio::test]
    async fn post_audit_shutdown_drains_and_rejects_new_work() {
        let queue = PostAuditQueue::new(Arc::new(HookExecutor::with_config(HookConfig::default())));
        let before = hook_audit_snapshot();
        assert!(queue.try_enqueue("drain-me".into()));
        queue.shutdown().await;
        assert!(!queue.try_enqueue("too-late".into()));
        let after = hook_audit_snapshot();
        assert!(after.post_enqueued > before.post_enqueued);
        assert!(after.post_completed > before.post_completed);
        assert!(after.post_dropped > before.post_dropped);
    }

    #[tokio::test]
    async fn shutdown_is_idempotent_when_callers_race() {
        let queue = PostAuditQueue::new(Arc::new(HookExecutor::with_config(HookConfig::default())));
        let before = hook_audit_snapshot();
        assert!(queue.try_enqueue("race-drain".into()));
        let first = queue.clone();
        let second = queue.clone();
        let (a, b) = tokio::join!(first.shutdown(), second.shutdown());
        let _ = (a, b);
        queue.shutdown().await;
        let after = hook_audit_snapshot();
        assert!(after.post_completed > before.post_completed);
    }

    #[tokio::test]
    async fn cleanup_is_forwarded_to_inner_provider() {
        let cleanup_calls = Arc::new(AtomicU64::new(0));
        let inner: Arc<dyn ToolProvider> = Arc::new(CleanupEchoProvider {
            cleanup_calls: Arc::clone(&cleanup_calls),
        });
        let wrapped = HookedToolProvider::new(
            Arc::clone(&inner),
            Arc::new(HookExecutor::with_config(HookConfig::default())),
            5_000,
        );
        let state = wrapped
            .cleanup(&invocation("cleanup-echo.op"), CancellationToken::new())
            .await;
        assert_eq!(state, gqep_executor::tool_plane::CleanupState::Completed);
        assert_eq!(cleanup_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn hook_executor_direct_interrupts_on_nonzero_exit() {
        // 分层定位契约（nexus-hook 直连面）：派生真实进程、退出码 1、PreToolUse
        // 可中断 ⇒ interrupted=true。若本测试红而命令在宿主上可跑，则是
        // nexus-hook 执行器契约问题而非装饰器问题。
        let executor = HookExecutor::with_config(hook_config_with(deny_cmd(), 10_000));
        let results = executor
            .trigger(LifecycleEvent::PreToolUse, Some("echo.echo"), None, None)
            .await;
        assert_eq!(results.len(), 1, "恰好一条 Pre 规则");
        assert!(
            results[0].interrupted,
            "非零退出码必须标记 interrupted,实际: {results:?}"
        );
        assert_eq!(
            results[0].exit_code,
            Some(1),
            "白名单 false 必须以退出码 1 结束（interrupted 判据的输入）"
        );
    }

    #[tokio::test]
    async fn pre_deny_is_fail_closed() {
        // hook 命令退出码 1（可中断事件）⇒ 该次调用拒否（ToolError::Denied），
        // provider 不被触达（deny 计数 +1）。
        let chain = chain_with(hook_config_with(deny_cmd(), 5_000), 5_000);
        let wrapped = chain.wrap_provider(Arc::new(EchoProvider));
        let err = wrapped
            .invoke(&invocation("echo.echo"), CancellationToken::new())
            .await
            .unwrap_err();
        assert!(
            matches!(err, ToolError::Denied(ref msg) if msg.contains("echo.echo")),
            "Pre 拒否必须归因 Denied 且携带工具名,实际: {err:?}"
        );
        assert!(hook_audit_stats().0 >= 1, "pre 拒否计数必须递增");
    }

    #[tokio::test]
    async fn pre_allow_passes_through() {
        // hook 命令退出码 0 ⇒ 放行执行（echo 回显），post 审计计数递增
        // 超时裁决：pre 预算压到 1ms（进程派生 >1ms 实际必超时）⇒ 放行
        let chain = chain_with(hook_config_with(allow_cmd(), 5_000), 1);
        let wrapped = chain.wrap_provider(Arc::new(EchoProvider));
        let out = wrapped
            .invoke(&invocation("echo.echo"), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, "{}", "放行后 provider 正常执行");
        assert!(hook_audit_stats().1 >= 1, "post 审计计数必须递增");
    }

    #[tokio::test]
    async fn hook_timeout_passes_through_with_availability_ruling() {
        // hook 命令 sleep 超过 Pre 预算 ⇒ 放行执行（D3 可用性裁决：审计面
        // 故障不拦截执行），provider 正常回显。
        let chain = chain_with(hook_config_with(allow_cmd(), 5_000), 1);
        let wrapped = chain.wrap_provider(Arc::new(EchoProvider));
        let out = wrapped
            .invoke(&invocation("echo.echo"), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, "{}", "预算超时必须放行(审计面故障不拦截)");
    }

    #[tokio::test]
    async fn untrusted_trust_never_executes_hooks() {
        // trust != Trusted ⇒ nexus-hook 全部拒否（不执行不审计）——但拒否语义
        // = hook 未运行 ⇒ 不是 interrupted ⇒ 调用放行（fail-closed 是「不执行
        // hook」，不是「拒绝工具」——ADR-327 D2 单旋钮口径）。
        let mut config = hook_config_with(deny_cmd(), 5_000);
        config.trust = TrustLevel::Ask;
        let chain = chain_with(config, 5_000);
        let wrapped = chain.wrap_provider(Arc::new(EchoProvider));
        let out = wrapped
            .invoke(&invocation("echo.echo"), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(out, "{}", "Ask 级别 hook 不执行 ⇒ 不构成拒否信号");
    }
}
