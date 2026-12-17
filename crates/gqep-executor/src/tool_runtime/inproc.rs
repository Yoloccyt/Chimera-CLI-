//! 进程内派发器 — `ToolExecutor` 到 `ToolDispatcher` 的适配（T1-2）
//!
//! 传输环的最小落地形态：把「一次派发请求」翻译为一次执行器调用。W4b
//! （ADR-325 D6）起走 [`ToolExecutor::execute_typed`] **typed 终点**：
//! - 成功：回填 `DispatchOutcome`（**截断标志透传**——层间熔断细粒度判定）；
//! - 失败：按 L0 `ToolExecStatus` 四层归因映射回 `DispatchError` **原生变体**
//!   （legacy 实现经默认桥接 + `from_legacy_err` 前缀解析，逐字回环 proptest
//!   已锁——四层文案不再被一刀切盖成 Transport 双前缀）。
//!
//! 策略与沙箱的拒绝在读到本层之前已由链上前置层归因完毕（`chain.rs` 顺序
//! 不变量），本层映射只影响传输环之后到达的错误。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use nexus_contracts::tool_result::ToolExecStatus;

use super::dispatch::{
    DispatchError, DispatchFuture, DispatchOutcome, DispatchRequest, ToolDispatcher,
};
use crate::toolplan_runner::{NodeExecCtx, PlanExecCtx, ToolExecutor};

/// 进程内派发器 — 持有注入的工具执行器
pub struct InProcDispatcher {
    /// 实际执行者（生产路径为 `ExecPolicyToolExecutor`，见 [`super::runtime`]）
    executor: Arc<dyn ToolExecutor>,
    /// 派发序号 —— 合成 `call_id` 的唯一性来源（`{plan_id}-{node_id}` =
    /// `dispatch-{seq}`）。WHY 需要唯一：适配器用它关联执行审计，非唯一
    /// call_id 是 W2 登记过的 legacy 缺陷，本层不得复刻。
    seq: AtomicU64,
}

impl InProcDispatcher {
    /// 新建 — 注入工具执行器
    #[must_use]
    pub fn new(executor: Arc<dyn ToolExecutor>) -> Self {
        Self {
            executor,
            seq: AtomicU64::new(0),
        }
    }
}

impl ToolDispatcher for InProcDispatcher {
    fn dispatch<'a>(&'a self, req: &'a DispatchRequest) -> DispatchFuture<'a> {
        // 先取出借用，再 move 进 future：future 借用 `req`（'a）与 `self`（'a），
        // 不克隆请求体 —— 派发是热路径，克隆 `args_json` 没有收益。
        let tool = req.tool_name.as_str();
        let args = req.args_json.as_str();
        if self.executor.typed_terminal() {
            // typed 快径（W4b / ADR-325 D6）：原生 typed 执行器——截断标志与
            // 四层归因透传（成本与 legacy 同量级，且信息不丢）。
            Box::pin(async move {
                // 合成 dispatch 级节点上下文：派发面没有计划身份，`approve_writes=false`
                // + `side_effect=None` 与 legacy `execute` 路径的审批口径逐位一致
                // （fail-closed）；取消令牌缺省由执行器自决。
                let seq = self.seq.fetch_add(1, Ordering::Relaxed);
                let node_id = seq.to_string();
                let ctx = NodeExecCtx {
                    plan: PlanExecCtx {
                        plan_id: "dispatch",
                        approve_writes: false,
                        cancel: None,
                    },
                    node_id: &node_id,
                    side_effect: None,
                };
                let result = self.executor.execute_typed(&ctx, tool, args).await;
                match result.status {
                    ToolExecStatus::Ok => Ok(DispatchOutcome {
                        content_json: result.payload.unwrap_or_default(),
                        truncated: result.truncated,
                    }),
                    // 四层归因原生变体（typed 实现零解析）——层归属不再被盖成 Transport
                    ToolExecStatus::Denied(err)
                    | ToolExecStatus::SandboxBlocked(err)
                    | ToolExecStatus::Routed(err)
                    | ToolExecStatus::Provider(err) => Err(err),
                    // 精确执行态（超时/取消/参数错）在四环契约里没有专属环
                    // （超时归 OpTimeoutExecutor 层、取消归调用方）——归 Transport
                    // 并保留 Display 原文（文案自包含，不冒充别的层）。
                    other => Err(DispatchError::Transport(other.to_string())),
                }
            })
        } else {
            // legacy 快径：未覆盖 typed 的执行器保持 legacy `execute` 直连——
            // 分配数与 W4b 前逐位一致（R4-1 分配棘轮实测口径不变）。
            #[allow(deprecated)]
            Box::pin(async move {
                self.executor
                    .execute(tool, args)
                    .await
                    .map(|content_json| DispatchOutcome {
                        content_json,
                        truncated: false,
                    })
                    .map_err(DispatchError::Transport)
            })
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// 回显型执行器（成功路径）+ 调用计数
    struct EchoExecutor {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl ToolExecutor for EchoExecutor {
        async fn execute(&self, _tool_name: &str, args_json: &str) -> Result<String, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(args_json.to_string())
        }
    }

    /// 失败型执行器（错误映射路径）
    struct FailingExecutor;

    #[async_trait::async_trait]
    impl ToolExecutor for FailingExecutor {
        async fn execute(&self, _tool_name: &str, _args_json: &str) -> Result<String, String> {
            Err("boom".to_string())
        }
    }

    fn request(tool_name: &str, args_json: &str) -> DispatchRequest {
        DispatchRequest {
            tool_name: tool_name.to_string(),
            args_json: args_json.to_string(),
        }
    }

    /// 成功路径：内容回显 + 执行器恰好被调用 1 次
    #[tokio::test]
    async fn echoes_content_and_calls_executor_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let dispatcher = InProcDispatcher::new(Arc::new(EchoExecutor {
            calls: Arc::clone(&calls),
        }));

        let outcome = dispatcher
            .dispatch(&request("echo", r#"{"k":"v"}"#))
            .await
            .expect("回显执行器不应失败");
        assert_eq!(outcome.content_json, r#"{"k":"v"}"#);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "执行器应被调用 1 次");
    }

    /// 失败路径：执行器 Err 归因为 `DispatchError::Transport`
    #[tokio::test]
    async fn executor_error_maps_to_transport() {
        let dispatcher = InProcDispatcher::new(Arc::new(FailingExecutor));

        match dispatcher.dispatch(&request("echo", "{}")).await {
            Err(DispatchError::Transport(msg)) => assert_eq!(msg, "boom"),
            other => panic!("期望 Transport 错误，实际: {other:?}"),
        }
    }
}
