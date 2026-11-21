//! Process provider — the first write-capable tool.
//!
//! ADR-330 W-B（命令派发接线，兑现 ADR-225 T-16）。
//! 每条命令经 `seccore::Sandbox::audit_and_execute` 全链执行——静态判决
//! （六类拦截 + Merkle 审计链）→ 零信任 env 白名单 → risk 分档升级 →
//! 隔离 spawn（kill_on_drop + 超时 kill_process_tree）。此前路径为
//! ProcessFence 判决 + 裸 spawn（判决与执行分离，隔离层零调用），本接线
//! 把判决与执行合并到同一沙箱链，进程级隔离首次在生产命令路径生效。
//!
//! ADR-330 W-B 上文续行（非列表项）。
//!
//! # 行为变化登记（ADR-330 D2）
//! - **判决语义**:ProcessFence 白名单拒绝 → Sandbox risk 分档拒绝（同一
//!   `CommandPolicy::default_secure()` 策略源，新增 risk_score ≥71 分档走
//!   升级通道——默认 handler 拒绝 Parliament 档 ⇒ 部分原放行命令可能被拒）。
//! - **env 零信任**:audit_and_execute 内部 env_clear + 白名单过滤
//!   （原路径完全不传 env,语义收紧）。
//! - **并发语义**:max_concurrency 2→1——Sandbox 审计链（Merkle 哈希块序）
//!   要求严格串行（并发追加会破坏哈希链完整性）,串行化即安全正确化。
//! - **取消语义**:invoke 入口 pre-check + 30s 内部超时兜底（无 tokio::select!
//!   ——串行化后无并发取消场景;超时由 Sandbox 内部 kill_process_tree 清理）。
//!
//! # 结构化编程（await_guard 红线合规）
//! tokio Mutex guard **不跨 await**——take/put-back 模式：
//! ① `take()` 取出 Sandbox（独占所有权）;② drop guard;
//! ③ 无 guard 状态下 await `audit_and_execute`;④ put-back 归还。
//! max_concurrency=1 保证 take 不会竞争失败（同一 provider 同时只有一个 invoke）。

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use gqep_executor::tool_plane::{ToolDescriptor, ToolError, ToolInvocation, ToolProvider};
use nexus_contracts::command_validation::CommandPolicy;
use nexus_contracts::tool_plan::SideEffectDecl;
use seccore::os_backend::{ProcessFence, SandboxMode};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Runs an allowlisted program through the full seccore sandbox chain.
///
/// ADR-330 W-B:execution face wired — 判决+隔离执行统一走
/// `Sandbox::audit_and_execute`（此前仅 ProcessFence 判决 + 裸 spawn）。
pub struct ProcessToolProvider {
    fence: Mutex<ProcessFence>,
    /// 零信任沙箱（判决 + 隔离执行 + 审计链）。`audit_and_execute` 需
    /// `&mut self` 且跨 await ⇒ tokio Mutex + `Option<Sandbox>` take/put-back
    /// （await_guard 红线合规:guard 不跨 await;max_concurrency=1 保证
    /// take 竞争不会失败）。
    sandbox: tokio::sync::Mutex<Option<seccore::Sandbox>>,
    max_output_bytes: usize,
}

impl std::fmt::Debug for ProcessToolProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessToolProvider")
            .field("max_output_bytes", &self.max_output_bytes)
            .finish_non_exhaustive()
    }
}

impl ProcessToolProvider {
    /// New provider with a `default_secure` process fence + full sandbox chain.
    #[must_use]
    pub fn new(max_output_bytes: usize) -> Self {
        let fence = ProcessFence::new(
            Arc::new(CommandPolicy::default_secure()),
            SandboxMode::Standard,
        );
        let sandbox = tokio::sync::Mutex::new(Some(
            seccore::Sandbox::with_default_policy()
                .with_timeout(std::time::Duration::from_millis(30_000)),
        ));
        Self {
            fence: Mutex::new(fence),
            sandbox,
            max_output_bytes,
        }
    }
}

#[async_trait]
impl ToolProvider for ProcessToolProvider {
    fn provider_id(&self) -> &str {
        "proc"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![ToolDescriptor {
            name: "proc.exec".to_string(),
            provider: "proc".to_string(),
            description: "Run an allowlisted program through the seccore sandbox chain \
                          (verdict + zero-trust env + isolated spawn)"
                .to_string(),
            side_effect: SideEffectDecl::Write,
            timeout_ms: 30_000,
            max_concurrency: 1,
            input_schema: Some(
                r#"{"type":"object","properties":{"program":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}},"required":["program"]}"#
                    .to_string(),
            ),
        }]
    }

    async fn invoke(
        &self,
        inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        if !inv.approved {
            return Err(ToolError::AskRequired(
                "proc.exec requires explicit approval (--yes / --no-permission or prompt)".into(),
            ));
        }

        let value: Value = serde_json::from_str(&inv.args_json).map_err(|error| {
            ToolError::InvalidArgs(format!("proc.exec args must be JSON: {error}"))
        })?;
        let program = value
            .get("program")
            .and_then(Value::as_str)
            .filter(|program| !program.is_empty())
            .ok_or_else(|| ToolError::InvalidArgs("proc.exec requires `program`".into()))?;
        let args = parse_args(value.get("args"))?;

        // 前置判决（ProcessFence,保持既有白名单+逃逸拒绝语义与报错形态——
        // 快速失败路径零变化;Sandbox 内的 validate_command 为第二道同源判决）
        {
            let mut fence = self
                .fence
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            fence
                .check(program, &args)
                .map_err(|error| ToolError::Denied(error.to_string()))?;
        }

        // 取消预检（串行化后无并发取消场景——入口 pre-check +
        // Sandbox 内部 30s 超时 kill_process_tree 兜底）
        if _cancel.is_cancelled() {
            return Err(ToolError::Cancelled(inv.call_id.clone()));
        }

        // ADR-330 W-B:全链沙箱执行（判决 + env 零信任 + risk 分档 + 隔离 spawn
        // + Merkle 审计链）。take/put-back 模式：guard 不跨 await（await_guard
        // 红线合规）;max_concurrency=1 保证 take 不会竞争失败。
        let mut sandbox_guard = self.sandbox.lock().await;
        let mut sandbox = sandbox_guard.take().ok_or_else(|| {
            ToolError::Provider(
                "sandbox invariant broken: max_concurrency=1 但 Sandbox 已被并发取出".into(),
            )
        })?;
        drop(sandbox_guard); // ← guard 在 await 之前释放（await_guard 合规）

        let command = seccore::Command {
            program: program.to_string(),
            args,
            env: std::collections::HashMap::new(),
        };
        let result = sandbox
            .audit_and_execute(command)
            .await
            .map_err(|error| ToolError::Provider(error.to_string()));

        // put-back 归还（无论成功失败——Sandbox 状态可复用）
        drop(self.sandbox.lock().await.replace(sandbox));

        let result = result?;
        let stdout = truncate_lossy(result.stdout.as_bytes(), self.max_output_bytes);
        let stderr = truncate_lossy(result.stderr.as_bytes(), self.max_output_bytes);
        // duration/audit_hash 为加性字段（原 JSON 三字段的超集,消费方向后兼容）
        Ok(serde_json::json!({
            "exit_code": result.exit_code,
            "stdout": stdout,
            "stderr": stderr,
            "duration_ms": result.duration.as_millis() as u64,
            "audit_hash": result.audit_hash,
        })
        .to_string())
    }
}

fn parse_args(value: Option<&Value>) -> Result<Vec<String>, ToolError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(ToString::to_string)
                    .ok_or_else(|| ToolError::InvalidArgs("args must be strings".into()))
            })
            .collect(),
        Some(_) => Err(ToolError::InvalidArgs("args must be an array".into())),
    }
}

fn truncate_lossy(bytes: &[u8], max_bytes: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    if text.len() <= max_bytes {
        return text.into_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}
