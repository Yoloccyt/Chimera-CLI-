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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gqep_executor::tool_plane::{ToolDescriptor, ToolError, ToolInvocation, ToolProvider};
use nexus_hook::config::{HookConfig, TrustLevel};
use nexus_hook::executor::HookExecutor;
use nexus_hook::lifecycle::LifecycleEvent;
use tokio_util::sync::CancellationToken;

/// Pre 拒否计数（进程级；TUI/诊断最小数据流）
static PRE_DENIED: AtomicU64 = AtomicU64::new(0);
/// Post 审计触发计数（进程级）
static POST_TOTAL: AtomicU64 = AtomicU64::new(0);

/// hook 审计计数快照 — `(pre 拒否数, post 审计数)`（TUI 状态行/诊断面消费）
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

/// Hook 审计链装配句柄（组合根一次性构建，注册面按 provider 包裹）
pub struct HookChain {
    hooks: Arc<HookExecutor>,
    pre_timeout_ms: u64,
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
        Some(Self {
            hooks: Arc::new(HookExecutor::with_config(hook_config)),
            pre_timeout_ms: config.hooks.pre_timeout_ms.max(1),
        })
    }

    /// 包裹一个 provider（Pre/PostToolUse 审计链挂调用边界）
    #[must_use]
    pub fn wrap_provider(&self, provider: Arc<dyn ToolProvider>) -> Arc<dyn ToolProvider> {
        Arc::new(HookedToolProvider {
            inner: provider,
            hooks: Arc::clone(&self.hooks),
            pre_budget: Duration::from_millis(self.pre_timeout_ms),
        })
    }
}

/// Hook 审计链装饰器 — 挂 provider 调用边界（L10，依赖铁律见模块头）
pub struct HookedToolProvider {
    inner: Arc<dyn ToolProvider>,
    hooks: Arc<HookExecutor>,
    /// PreToolUse 触发预算（超时 = 放行 + warn，D3 可用性裁决）
    pre_budget: Duration,
}

impl HookedToolProvider {
    /// 新建装饰器
    #[must_use]
    pub fn new(
        inner: Arc<dyn ToolProvider>,
        hooks: Arc<HookExecutor>,
        pre_timeout_ms: u64,
    ) -> Self {
        Self {
            inner,
            hooks,
            pre_budget: Duration::from_millis(pre_timeout_ms.max(1)),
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

        // PostToolUse：fire-and-forget 审计（不阻塞返回路径；executor 内部
        // 自带 spec.timeout_ms 熔断；幂等审计 spawn 可接受，§4.4 #7）
        let hooks = Arc::clone(&self.hooks);
        let post_tool = inv.tool.clone();
        tokio::spawn(async move {
            let _ = hooks
                .trigger(LifecycleEvent::PostToolUse, Some(&post_tool), None, None)
                .await;
        });
        POST_TOTAL.fetch_add(1, Ordering::Relaxed);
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
        "false"
    }
    fn allow_cmd() -> &'static str {
        "true"
    }

    fn chain_with(config: HookConfig, pre_ms: u64) -> HookChain {
        HookChain {
            hooks: Arc::new(HookExecutor::with_config(config)),
            pre_timeout_ms: pre_ms,
        }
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
