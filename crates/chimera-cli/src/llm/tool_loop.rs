//! `LlmToolLoop` —— 模型 ↔ 工具的多轮闭环（Phase 7，ADR-232）
//!
//! 对应架构层: L10 Interface（chimera-cli）
//!
//! # 一条执行路径
//! 工具调用一律经 L7 `ToolRuntime::invoke`，本模块不自建执行/超时/并发内核：
//! 并行水位、payload 截断与 provider cleanup 都由 L7 负责。本层只做四件
//! 只有 L10 才该做的事：
//!
//! 1. 组装 `AffinityRequest`（含逐轮增长的 messages）；
//! 2. 把 `ContentBlock::ToolUse` 物化为 `ToolInvocation` 并做**审批前置**
//!    （未获批的调用根本不进 runtime —— 见 `approval.rs`）；
//! 3. 把 `ToolOutcome` 回填成 `ContentBlock::ToolResult`（未知工具/失败/被拒一律以
//!    `is_error` 喂回模型，而不是打断循环 —— 模型需要知道发生了什么才能收敛）；
//! 4. 轮数 / 调用数 / 重复次数 / token 预算四类硬上限与取消。
//!
//! # 守恒
//! `Thinking` 块原样进历史（`VerbatimThinking` 策略），不 strip、不重排；
//! 结果顺序与模型给出的调用顺序严格一致（按 `call_id` 归位；批内 seq 仅用于守恒报告）。

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use event_bus::EventBus;
use futures::stream::{FuturesUnordered, StreamExt};
use gqep_executor::tool_plane::{
    ToolDescriptor, ToolInvocation, ToolOrigin, ToolOutcome, ToolPriority, ToolRuntime, ToolStatus,
};
use nexus_contracts::affinity::{
    AffinityMessage, AffinityOverrides, AffinityRequest, AffinityResponse, ContentBlock,
    MessageRole, OutputFormat, SamplingParams, ThinkingPreference, UsageReport,
};
use nexus_contracts::tool_admission::{
    BatchPlan, BatchPolicy, BatchReport, CallOutcome, DenyReason, EffectClass, PlannedCall,
    TruncationCause,
};
use nexus_contracts::tool_dispatch::DispatchRequest;
use nexus_contracts::tool_effects::{resolve_effect_with_descriptor, SideEffectIndex};
use nexus_contracts::tool_name::{canonical_name, parse_tool_name, ParsedToolName};
use nexus_contracts::tool_plan::SideEffectDecl;
use nexus_events::{EventMetadata, NexusEvent};
use seccore::execpolicy::{ExecPolicy, PolicyAction};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use super::approval::ToolApproval;
use super::client::{LlmClient, LlmLoopError, LlmLoopOutcome, LlmLoopStop};
use super::tools::tool_decls;

/// 被拒调用回填给模型的固定标记（模型据此知道"这步不被允许"而非"工具坏了"）
pub const ASK_REQUIRED_MARKER: &str = "ask_required";

/// 结果无法按 `call_id` 归位时的标记（L7 少回/错回 call_id 的情形）。
///
/// WHY 单独一个标记而不是复用 `ask_required`：语义不同——那不是审批决策而是执行面
/// 契约破口，混在一起会让"被拒了几次"与"归位坏了几次"读成同一件事。
/// WHY 不 panic：`debug_assert` 在 release 档被编译掉，而 release 正是发布与
/// `bench_check`/`slo` 的档位；把可见性押在 debug 上等于在最需要它的构建里失明。
const ATTRIBUTION_MISMATCH_MARKER: &str = "attribution_mismatch";

/// 持有一次 LLM turn 的全部调用 future；批 token 取消后必须显式收齐，不能靠 Drop 跳过 cleanup。
///
/// `max_parallel_tools` 仍由 dispatch 的两把信号量约束；本结构只负责 future 生命周期，
/// 不重复实现 L7 调度器。
struct ToolCallSet<F> {
    futures: FuturesUnordered<F>,
    cancel: CancellationToken,
}

/// 有界 drain 的显式结果；`pending > 0` 表示对应 future 被丢弃且没有终态回执。
struct ToolCallDrain<T> {
    completed: Vec<T>,
    pending: usize,
}

impl<F> ToolCallSet<F> {
    fn new(parent: &CancellationToken) -> Self {
        Self {
            futures: FuturesUnordered::new(),
            cancel: parent.child_token(),
        }
    }

    fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    fn push(&mut self, future: F) {
        self.futures.push(future);
    }

    async fn next(&mut self) -> Option<F::Output>
    where
        F: Future,
    {
        self.futures.next().await
    }

    async fn cancel_and_drain(mut self, deadline: tokio::time::Instant) -> ToolCallDrain<F::Output>
    where
        F: Future,
    {
        self.cancel.cancel();
        let capacity = self.futures.len();
        let mut completed = Vec::with_capacity(capacity);
        let drain = async {
            while let Some(result) = self.futures.next().await {
                completed.push(result);
            }
        };
        let _ = tokio::time::timeout_at(deadline, drain).await;
        let pending = capacity - completed.len();
        if pending > 0 {
            warn!(
                pending,
                deadline = ?deadline,
                "tool-call cancellation drain timed out; pending futures dropped without outcomes"
            );
        }
        ToolCallDrain { completed, pending }
    }
}

impl<F> Drop for ToolCallSet<F> {
    fn drop(&mut self) {
        // 正常收齐后无害；异常丢弃循环 future 时仍会向 provider 传播取消。
        self.cancel.cancel();
    }
}

struct DispatchContext<'a> {
    ask_sem: Arc<Semaphore>,
    exec_sem: Arc<Semaphore>,
    cancel: CancellationToken,
    approval: &'a dyn ToolApproval,
}

/// 循环配置
#[derive(Debug, Clone)]
pub struct LlmToolLoopConfig {
    /// 最大补全轮数
    pub max_turns: usize,
    /// 整个循环最多派发多少个工具调用
    pub max_tool_calls: usize,
    /// 单轮的两个并发窗口宽度：同时在问的弹窗数 ≤ 此值，同时在飞的执行数 ≤ 此值。
    /// 两窗口各自独立计数（不共享额度），且**不是批次屏障** —— 一条调用在等人回答
    /// 不会按住同批里不需要等人的那些。
    pub max_parallel_tools: usize,
    /// 同一 `(tool, args)` 允许的重复次数上限（超出即判模型打转）
    pub max_repeat_tool_calls: usize,
    /// 累计 token 上限（input + output）
    pub max_total_tokens: u64,
    /// 取消工具批后收齐 invoke future 的绝对时限；future 数量另受 `max_tool_calls` 约束。
    pub cancel_drain_timeout_ms: u64,
    /// 系统提示
    pub system_prompt: String,
    /// 思考档位
    pub thinking_pref: ThinkingPreference,
    /// 预算提示（微元，透传给 provider）
    pub budget_hint_micro: Option<u64>,
}

impl Default for LlmToolLoopConfig {
    fn default() -> Self {
        Self {
            max_turns: 8,
            max_tool_calls: 32,
            max_parallel_tools: 8,
            max_repeat_tool_calls: 3,
            max_total_tokens: 128_000,
            cancel_drain_timeout_ms: 30_000,
            system_prompt: "你是 Chimera 工具编排助手。需要外部事实时必须调用工具，\
并在拿到结果后给出最终中文回答。"
                .to_string(),
            thinking_pref: ThinkingPreference::Standard,
            budget_hint_micro: None,
        }
    }
}

/// 一轮补全后的判定
enum TurnStep {
    /// 需要执行这些 `(调用 id, 工具名, args_json)` 并回填后继续
    ContinueTools(Vec<(String, String, String)>),
    /// 模型给出无 ToolUse 的最终文本
    Finished(String),
    /// 触到硬上限而停止（携带本轮已产出的文本）
    Stopped(LlmLoopStop, String),
}

/// 模型 ↔ 工具循环
pub struct LlmToolLoop {
    client: Arc<dyn LlmClient>,
    runtime: Arc<ToolRuntime>,
    bus: EventBus,
    cfg: LlmToolLoopConfig,
}

impl LlmToolLoop {
    /// 装配循环 —— 客户端 / 工具运行时 / 事件总线 / 配置全部外部注入
    ///
    /// WHY 不收 `&Arc<ToolRuntime>`：`run` 内部把 runtime 交给各条 `invoke` future
    /// 并跨 await 持有，`Arc` 是本层的生命周期前提而非调用方偏好。
    #[must_use]
    pub fn new(
        client: Arc<dyn LlmClient>,
        runtime: Arc<ToolRuntime>,
        bus: EventBus,
        cfg: LlmToolLoopConfig,
    ) -> Self {
        Self {
            client,
            runtime,
            bus,
            cfg,
        }
    }

    /// 当前配置（诊断/测试断言用）
    #[must_use]
    pub fn config(&self) -> &LlmToolLoopConfig {
        &self.cfg
    }

    /// 跑完一条闭环
    ///
    /// # W3b 四级真值源（L2 Round-2 §7 W3b / ADR-325 D4）
    ///
    /// `declared` 是用户 `omega.yaml declared_side_effects` 的归一化索引（源 3）。
    /// LLM 面没有计划节点（源 1 恒 None），判定经 [`resolve_llm_side_effect`]
    /// 走 [`resolve_effect_with_descriptor`] 三参形态；空索引 ⇒ 判定逐位退化为
    /// 旧 descriptor-only 行为（灰度逃生门的实现机制，见 `run.rs` 供给方注释）。
    pub async fn run(
        &self,
        prompt: &str,
        tools: &[ToolDescriptor],
        declared: &SideEffectIndex,
        cancel: &CancellationToken,
        approval: &dyn ToolApproval,
    ) -> Result<LlmLoopOutcome, LlmLoopError> {
        let decls = tool_decls(tools);
        let side_effects: HashMap<&str, SideEffectDecl> = tools
            .iter()
            .map(|descriptor| (descriptor.name.as_str(), descriptor.side_effect))
            .collect();

        // 请求体常驻：`intent_id` / `tools` / 静态档位一次填好，每轮只往
        // `request.messages` 原地追加历史。
        //
        // WHY 不每轮新建 request：`LlmClient::complete` 收的是 `&AffinityRequest`
        // （借用，不是成本源），所以"每轮造一个新 request"唯一的产出就是把整段历史
        // 和整张声明表各深拷一遍。实测这一段在 26 条历史上要 4.4998 µs
        // （`llm_diag_request_rebuild/history_26`），而一条只发 Final 的整轮读数是
        // 4.4205 µs（`llm_loop_16_tools_notools`）——同一量级，说明每轮固定成本几乎
        // 全在这一处。改的只是"每轮交出一份新历史"变成"同一份历史留在原地追加"，
        // 请求的形状、字段与所有权语义都不变。
        let mut request = AffinityRequest {
            // WHY 常量:本层不拥有 intent 生命周期（上层 run/chat 才有),
            // 需要跨层追踪时由调用方传入,而不是在此伪造 UUID
            intent_id: "llm-tool-loop".to_string().into_boxed_str(),
            messages: vec![
                AffinityMessage {
                    role: MessageRole::System,
                    blocks: vec![text_block(&self.cfg.system_prompt)],
                },
                AffinityMessage {
                    role: MessageRole::User,
                    blocks: vec![text_block(prompt)],
                },
            ],
            tools: decls,
            thinking_pref: self.cfg.thinking_pref,
            budget_hint_micro: self.cfg.budget_hint_micro,
            overrides: AffinityOverrides::default(),
            sampling: SamplingParams::default(),
            output_format: OutputFormat::default(),
        };

        // WHY 初值给 MaxTurns 而非派生 Default:每条 return 路径都显式落 stop,
        // 万一有路径漏落,MaxTurns 是"耗尽轮数没收敛"的真实语义,
        // 而 `Final` 会把漏落伪装成正常结束（不给 LlmLoopOutcome 派生 Default 同理）。
        let mut outcome = LlmLoopOutcome {
            text: String::new(),
            turns: 0,
            tool_calls: 0,
            usage: UsageReport::default(),
            stop: LlmLoopStop::MaxTurns,
            denied_tool_calls: 0,
        };
        let mut repeats: HashMap<(String, String), usize> = HashMap::new();
        let mut last_text = String::new();

        for turn in 1..=self.cfg.max_turns {
            if cancel.is_cancelled() {
                return Err(cancelled(&outcome, None));
            }
            outcome.turns = turn;

            let response = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(cancelled(&outcome, None)),
                result = self.client.complete(&request) => result.map_err(LlmLoopError::Client)?,
            };

            accumulate_usage(&mut outcome.usage, response.usage);
            if total_tokens(&outcome.usage) > self.cfg.max_total_tokens {
                self.publish_budget_exceeded(&outcome);
                outcome.text = last_text;
                outcome.stop = LlmLoopStop::Budget;
                return Ok(outcome);
            }

            // 守恒:assistant 消息整体入历史(Thinking / ToolUse 块逐字保留)
            // 这里 `response.blocks.clone()` 是响应侧的一次拷贝（response 之后还要
            // 交给 `step_of` 判定），不是"整段历史重拷"——本批消掉的是后者。
            request.messages.push(AffinityMessage {
                role: MessageRole::Assistant,
                blocks: response.blocks.clone(),
            });

            match step_of(&response, &self.cfg, &outcome, &mut repeats) {
                TurnStep::Finished(text) => {
                    outcome.text = text;
                    outcome.stop = LlmLoopStop::Final;
                    return Ok(outcome);
                }
                TurnStep::Stopped(stop, text) => {
                    outcome.text = text;
                    outcome.stop = stop;
                    return Ok(outcome);
                }
                TurnStep::ContinueTools(calls) => {
                    last_text = super::tools::text_of(&response.blocks);
                    let results = self
                        .dispatch(
                            &calls,
                            &side_effects,
                            declared,
                            cancel,
                            approval,
                            &mut outcome,
                        )
                        .await?;
                    request.messages.push(AffinityMessage {
                        role: MessageRole::Tool,
                        blocks: results,
                    });
                }
            }
        }

        // 轮数耗尽仍未收敛
        outcome.text = last_text;
        outcome.stop = LlmLoopStop::MaxTurns;
        Ok(outcome)
    }

    /// 派发一批工具调用，返回与调用同序的结果块
    ///
    /// 未获审批的调用**不进 runtime**：合成 `AskRequired` 结果，与执行结果一起交给同一个
    /// `attribute_results` 按 `call_id` 归位（那条函数与它的两条锁都不动）。
    ///
    /// # 两个独立窗口（第四波 S2，`ADR-233` 追加节九 D1）
    /// 旧写法是"审批 for 循环全部走完 → 再 `chunks(window)` 分批执行"，把问人与执行
    /// 写成前后两段：一批里一条待答的写调用会按住同批其余调用，而 `TuiApproval` 的回执
    /// await 没有超时（等人答才是正确语义），于是人的思考时长被计入整批启动延迟。
    /// 现在每条调用是一个独立 future：问人前取 **ask 窗口**、答完立刻归还；执行前取
    /// **exec 窗口**。两把闸互不相干 ⇒ "谁在等人"不再阻塞"不需要等人的那些"。
    ///
    /// WHY exec 窗口必须留着、不能整批交给 L7 自己限流：L7 `acquire` 在等待者超过
    /// `max_waiters` 时返回 `Overloaded`（`tool_plane/scheduler.rs`），一次交出整批会把
    /// **延后变成拒绝** —— 那是削减而非优化。窗口额度与今天的 chunk 尺寸同值
    /// （`max_parallel_tools`），故同时在飞的调用数逐位不变。
    async fn dispatch(
        &self,
        calls: &[(String, String, String)],
        side_effects: &HashMap<&str, SideEffectDecl>,
        declared: &SideEffectIndex,
        cancel: &CancellationToken,
        approval: &dyn ToolApproval,
        outcome: &mut LlmLoopOutcome,
    ) -> Result<Vec<ContentBlock>, LlmLoopError> {
        let window = self.cfg.max_parallel_tools.max(1);
        // W-U2（ADR-325 D4）：批准入载体——`BatchPolicy` 是三层额度的 **turn 层**
        // 旋钮（max_in_flight 与旧 exec 闸同值 ⇒ 在飞数逐位不变）；`fail_fast=false`
        // = LLM fail-soft（错误回喂模型而非终止批）；`deadline_ms=0` = 批级截止
        // 由 turn/预算上限承担，不在此处重复设闸。
        let plan = build_batch_plan(
            calls,
            side_effects,
            declared,
            BatchPolicy::new(window, false, 0),
            self.runtime.exec_policy(),
        );
        let ask_sem = Arc::new(Semaphore::new(window));
        let exec_sem = Arc::new(Semaphore::new(window));
        // 计数发生在派发之前、逐条累加 ⇒ "派发了几条"与旧结构逐位相同（不是"执行了几条"）。
        outcome.tool_calls = outcome.tool_calls.saturating_add(plan.calls.len());

        let drain_deadline = deadline_after(
            tokio::time::Instant::now(),
            self.cfg.cancel_drain_timeout_ms,
        );
        let mut call_set = ToolCallSet::new(cancel);
        let batch_cancel = call_set.cancel_token();
        for planned in &plan.calls {
            let seq = planned.seq as usize;
            let id = calls[seq].0.clone();
            call_set.push(self.dispatch_one(
                planned,
                id,
                DispatchContext {
                    ask_sem: Arc::clone(&ask_sem),
                    exec_sem: Arc::clone(&exec_sem),
                    cancel: batch_cancel.clone(),
                    approval,
                },
            ));
        }

        let mut executed: Vec<(usize, ToolOutcome, Option<DenyReason>)> =
            Vec::with_capacity(plan.calls.len());
        for _ in 0..plan.calls.len() {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    let drained = call_set.cancel_and_drain(drain_deadline).await;
                    if drained.pending > 0 {
                        warn!(
                            pending = drained.pending,
                            expected = plan.calls.len(),
                            "cancelled batch has unknown outcomes; missing receipts remain explicit"
                        );
                    }
                    executed.extend(drained.completed);
                    let report = report_from_executed(&executed, plan.calls.len(), Some(TruncationCause::Cancelled))?;
                    outcome.denied_tool_calls = outcome
                        .denied_tool_calls
                        .saturating_add(approval_denied_count(&executed));
                    return Err(cancelled(outcome, Some(report)));
                }
                item = call_set.next() => item,
            };
            match next {
                Some(triple) => executed.push(triple),
                None => break,
            }
        }

        report_from_executed(&executed, plan.calls.len(), None)?;
        outcome.denied_tool_calls = outcome
            .denied_tool_calls
            .saturating_add(approval_denied_count(&executed));

        let executed_outcomes: Vec<ToolOutcome> =
            executed.into_iter().map(|(_, oc, _)| oc).collect();
        let mut slots: Vec<Option<ContentBlock>> = vec![None; calls.len()];
        let all: Vec<usize> = (0..calls.len()).collect();
        attribute_results(&executed_outcomes, &all, calls, &mut slots);
        Ok(slots
            .into_iter()
            .enumerate()
            .map(|(i, slot)| {
                slot.unwrap_or_else(|| error_result(&calls[i].0, ATTRIBUTION_MISMATCH_MARKER))
            })
            .collect())
    }

    async fn dispatch_one(
        &self,
        planned: &nexus_contracts::tool_admission::PlannedCall,
        id: String,
        context: DispatchContext<'_>,
    ) -> (usize, ToolOutcome, Option<DenyReason>) {
        let seq = planned.seq as usize;
        let DispatchContext {
            ask_sem,
            exec_sem,
            cancel: batch_cancel,
            approval,
        } = context;
        // 审批判定入参：`Unknown` 按「可能写」fail-closed（与 W3b 前口径一致）。
        let side_effect = match planned.effect {
            EffectClass::ReadOnly => SideEffectDecl::ReadOnly,
            EffectClass::Write | EffectClass::Unknown => SideEffectDecl::Write,
        };
        let invocation = ToolInvocation {
            call_id: id,
            tool: planned.req.tool_name.clone(),
            args_json: planned.req.args_json.clone(),
            timeout_ms: None,
            priority: ToolPriority::Normal,
            origin: ToolOrigin::Llm,
            quest_id: None,
            task_id: None,
            approved: false,
        };

        if planned.approval_required {
            let _ask = tokio::select! {
                biased;
                _ = batch_cancel.cancelled() => {
                    return (seq, denied_result(&invocation), Some(DenyReason::Cancelled));
                }
                permit = ask_sem.acquire_owned() => match permit {
                    Ok(permit) => permit,
                    Err(_) => {
                        return (seq, denied_result(&invocation), Some(DenyReason::Overloaded));
                    }
                },
            };
            let allowed = tokio::select! {
                biased;
                _ = batch_cancel.cancelled() => {
                    return (seq, denied_result(&invocation), Some(DenyReason::Cancelled));
                }
                allowed = approval.approve(&invocation, side_effect) => allowed,
            };
            drop(_ask);
            if !allowed {
                return (
                    seq,
                    denied_result(&invocation),
                    Some(DenyReason::Policy("denied by approval".to_string())),
                );
            }
        }

        let mut invocation = invocation;
        // 只有实际经过审批的调用才携带批准事实；Allow 只读不需要伪造审批。
        invocation.approved = planned.approval_required;
        let _exec = tokio::select! {
            biased;
            _ = batch_cancel.cancelled() => {
                return (seq, denied_result(&invocation), Some(DenyReason::Cancelled));
            }
            permit = exec_sem.acquire_owned() => match permit {
                Ok(permit) => permit,
                Err(_) => {
                    return (seq, denied_result(&invocation), Some(DenyReason::Overloaded));
                }
            },
        };
        let call_cancel = batch_cancel.child_token();
        let executed = self.runtime.invoke(invocation, &call_cancel).await;
        drop(_exec);
        (seq, executed, None)
    }

    /// 发布既有 `BudgetExceeded`（Critical ⇒ `publish_critical` 走 mpsc 旁路）
    fn publish_budget_exceeded(&self, outcome: &LlmLoopOutcome) {
        let event = NexusEvent::BudgetExceeded {
            metadata: EventMetadata::new("chimera-cli:LlmToolLoop"),
            budget_type: "llm_total_tokens".to_string(),
            current: total_tokens(&outcome.usage),
            limit: self.cfg.max_total_tokens,
        };
        let bus = self.bus.clone();
        // WHY spawn:事件发布不得阻塞循环返回路径;Critical 走 mpsc 保证送达
        tokio::spawn(async move {
            if let Err(error) = bus.publish_critical(event).await {
                warn!(error = %error, "llm 预算事件发布失败");
            }
        });
    }
}

impl LlmToolLoopConfig {
    /// 从 `CHIMERA_LLM_*` env 读取上限（非法/0 值回退默认，不 panic）
    ///
    /// WHY env 而非配置文件：与 `CHIMERA_TOOL_*` / `CHIMERA_QUEST_*` 同族，
    /// 灰度与限额属运行期调参面；系统提示词刻意**不**走 env（多行文本经 shell
    /// 传参必坏，且它会改变模型行为，应经代码/配置显式给出）。
    #[must_use]
    pub fn from_env() -> Self {
        let defaults = Self::default();
        Self {
            max_turns: env_usize("CHIMERA_LLM_MAX_TURNS", defaults.max_turns),
            max_tool_calls: env_usize("CHIMERA_LLM_MAX_TOOL_CALLS", defaults.max_tool_calls),
            max_parallel_tools: env_usize(
                "CHIMERA_LLM_MAX_PARALLEL_TOOLS",
                defaults.max_parallel_tools,
            ),
            max_repeat_tool_calls: env_usize(
                "CHIMERA_LLM_MAX_REPEAT",
                defaults.max_repeat_tool_calls,
            ),
            max_total_tokens: env_u64("CHIMERA_LLM_MAX_TOTAL_TOKENS", defaults.max_total_tokens),
            cancel_drain_timeout_ms: env_u64(
                "CHIMERA_LLM_CANCEL_DRAIN_TIMEOUT_MS",
                defaults.cancel_drain_timeout_ms,
            ),
            system_prompt: defaults.system_prompt,
            thinking_pref: match std::env::var("CHIMERA_LLM_THINKING").ok().as_deref() {
                Some("fast") => ThinkingPreference::Fast,
                Some("deep") => ThinkingPreference::Deep,
                _ => defaults.thinking_pref,
            },
            budget_hint_micro: std::env::var("CHIMERA_LLM_BUDGET_MICRO")
                .ok()
                .and_then(|value| value.parse().ok()),
        }
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

fn deadline_after(start: tokio::time::Instant, timeout_ms: u64) -> tokio::time::Instant {
    start
        .checked_add(std::time::Duration::from_millis(timeout_ms))
        .unwrap_or(start)
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

/// LLM 面四级真值源判定 — 单一入口（W3b / L2 Round-2 方案 §7 W3b / ADR-325 D4）
///
/// LLM 面没有计划节点（源 1 恒 `None`），判定走 [`resolve_effect_with_descriptor`]。
/// 源 2 / 源 4 的映射裁决（tool_plane 单描述符模型的证据切分）：
///
/// - `Plain`（内置 `echo.echo` / `fs.read` / `fs.list` / `proc.exec`）：
///   `descriptor.side_effect` 是 provider const **强自报** ⇒ 归源 2 `capability`；
/// - `Mcp`：`descriptor.side_effect` 是 server hints 派生**弱信号**
///   （`trust_readonly_hints`，ADR-235 D1 默认 false ⇒ 无 hint 恒 Write）
///   ⇒ 归源 4 `descriptor`，`capability` 恒 `None`；
/// - 源 3 = 用户 `omega.yaml declared_side_effects` 索引（键已由供给方归一为
///   canonical 斜杠格式，见 `run.rs::declared_index_from_config`）。
///
/// WHY 查找键先归一：模型偶发回发点号格式（`mcp.<s>.<t>`）也能命中注册表与
/// 声明表——W1「双格式等价接受」契约的 LLM 面落地；旧行为下点号名 miss 表
/// ⇒ 恒 Write，归一后命中真实声明（仅放宽误判场景，fail-closed 面不变）。
///
/// 皆无 ⇒ `None` ⇒ 调用方 `unwrap_or(Write)` fail-closed（既有语义不变）。
fn resolve_llm_side_effect(
    tool_name: &str,
    registry: &HashMap<&str, SideEffectDecl>,
    declared: &SideEffectIndex,
) -> Option<SideEffectDecl> {
    let parsed = parse_tool_name(tool_name);
    let lookup_key = match &parsed {
        Ok(name) => canonical_name(name),
        Err(_) => tool_name.to_string(),
    };
    let from_registry = registry.get(lookup_key.as_str()).copied();
    let declared_effect = declared.lookup(&lookup_key);
    match parsed {
        // MCP 描述符是 hints 弱信号 ⇒ 只配源 4；capability 让位给用户声明（源 3）
        Ok(ParsedToolName::Mcp { .. }) => {
            resolve_effect_with_descriptor(None, declared_effect, from_registry)
        }
        // 内置工具描述符是 provider const 强自报 ⇒ 归源 2；descriptor 源不再重放
        // （同一张表填两源 = 双计，且会让源 3 永远无法生效——registry 值短路）
        _ => resolve_effect_with_descriptor(from_registry, declared_effect, None),
    }
}

/// LLM turn 批计划构造 —— L0 `tool_admission` 批准入载体（W-U2 / ADR-325 D4）
///
/// 纯函数：模型回发的平批 `(id, name, args)` → 结构化 [`BatchPlan`]。
/// - `seq` = 批内声明序（= 调用下标；报告归因键，V12 从 call_id 平移——
///   槽位面的 call_id 防御原样保留）；
/// - `effect`: [`resolve_llm_side_effect`] 判定 → 三态分类
///   （None = 未声明 → `Unknown` ⇒ 按可能写 fail-closed）；
/// - `approval_required` = 非 Deny 且（effect ≠ ReadOnly 或 ExecPolicy 为 Ask）：
///   默认 Allow 的只读调用不占审批窗口，显式 Ask 则必须逐条取得批准。
///
/// # 三层额度职责（ADR-325 D4，各旋钮单载体，禁止跨层写入）
/// 1. **turn 层** = [`BatchPolicy::max_in_flight`]（本函数入参 policy，源自
///    `CHIMERA_LLM_MAX_PARALLEL_TOOLS`）——LLM 单 turn 派发节流；
/// 2. **provider 层** = `BoundedToolScheduler` lane+provider 双 Semaphore
///    （tool_plane 内部，容量 = `min(config, descriptor)`，W5a 治理翻转）——
///    provider 保护；
/// 3. **计划层** = `PlanGuards::max_parallel`（PlanRunner `run_with` 窗口）——
///    计划面在飞上界。
fn build_batch_plan(
    calls: &[(String, String, String)],
    registry: &HashMap<&str, SideEffectDecl>,
    declared: &SideEffectIndex,
    policy: BatchPolicy,
    exec_policy: &ExecPolicy,
) -> BatchPlan {
    let planned: Vec<PlannedCall> = calls
        .iter()
        .enumerate()
        .map(|(seq, (_id, name, args_json))| {
            let effect = match resolve_llm_side_effect(name, registry, declared) {
                Some(SideEffectDecl::ReadOnly) => EffectClass::ReadOnly,
                Some(SideEffectDecl::Write) => EffectClass::Write,
                None => EffectClass::Unknown,
            };
            let policy_action = exec_policy.evaluate(name, std::slice::from_ref(args_json));
            let approval_required = policy_action != PolicyAction::Deny
                && (policy_action == PolicyAction::Ask || effect != EffectClass::ReadOnly);
            PlannedCall::new(
                seq as u32,
                DispatchRequest {
                    tool_name: name.clone(),
                    args_json: args_json.clone(),
                },
                effect,
                approval_required,
            )
        })
        .collect();
    BatchPlan::new(planned, policy)
}

/// 判定本轮该继续、收敛还是因上限停止
fn step_of(
    response: &AffinityResponse,
    cfg: &LlmToolLoopConfig,
    outcome: &LlmLoopOutcome,
    repeats: &mut HashMap<(String, String), usize>,
) -> TurnStep {
    let text = super::tools::text_of(&response.blocks);
    let calls: Vec<(String, String, String)> = response
        .blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse {
                id,
                name,
                input_json,
            } => Some((id.to_string(), name.to_string(), input_json.to_string())),
            _ => None,
        })
        .collect();

    if calls.is_empty() {
        return TurnStep::Finished(text);
    }
    // 先判调用数上限：它比"重复检测"更先，因为一次调用风暴就是打转本身
    if outcome.tool_calls.saturating_add(calls.len()) > cfg.max_tool_calls {
        return TurnStep::Stopped(LlmLoopStop::MaxToolCalls, text);
    }
    for (_, name, input_json) in &calls {
        let count = repeats
            .entry((name.clone(), input_json.clone()))
            .or_insert(0);
        *count = count.saturating_add(1);
        if *count > cfg.max_repeat_tool_calls {
            return TurnStep::Stopped(LlmLoopStop::MaxRepeatToolCalls, text);
        }
    }
    TurnStep::ContinueTools(calls)
}

fn total_tokens(usage: &UsageReport) -> u64 {
    usage.input_tokens.saturating_add(usage.output_tokens)
}

/// 缺失回执显式物化为 NotStarted；重复或越界 seq 仍是执行面契约错误。
fn report_from_executed(
    executed: &[(usize, ToolOutcome, Option<DenyReason>)],
    expected: usize,
    truncated: Option<TruncationCause>,
) -> Result<BatchReport, LlmLoopError> {
    let outcomes = executed
        .iter()
        .map(|(seq, oc, denied)| match denied {
            Some(reason) => CallOutcome::Denied {
                seq: *seq as u32,
                reason: reason.clone(),
            },
            None if oc.status == ToolStatus::Ok => CallOutcome::Succeeded {
                seq: *seq as u32,
                output: oc.payload.clone().unwrap_or_default(),
            },
            None if matches!(oc.status, ToolStatus::Denied | ToolStatus::AskRequired) => {
                CallOutcome::Denied {
                    seq: *seq as u32,
                    reason: DenyReason::Policy(
                        oc.error
                            .clone()
                            .unwrap_or_else(|| format!("{:?}", oc.status)),
                    ),
                }
            }
            None => CallOutcome::Failed {
                seq: *seq as u32,
                error: failure_detail(oc),
            },
        })
        .collect();
    conserved_batch_report(outcomes, expected, truncated)
}

/// 四段回执不扩充状态枚举，但在失败文本中保留结构化终态，避免 Timeout/Cancelled/
/// Overloaded/ProviderError 被压成同一种不可诊断的 Failed。
fn failure_detail(outcome: &ToolOutcome) -> String {
    let status = match outcome.status {
        ToolStatus::Skipped => "skipped",
        ToolStatus::NotFound => "not_found",
        ToolStatus::InvalidArgs => "invalid_args",
        ToolStatus::Timeout => "timeout",
        ToolStatus::Cancelled => "cancelled",
        ToolStatus::Overloaded => "overloaded",
        ToolStatus::ProviderError => "provider_error",
        ToolStatus::Ok | ToolStatus::Denied | ToolStatus::AskRequired => {
            return outcome
                .error
                .clone()
                .unwrap_or_else(|| format!("{:?}", outcome.status));
        }
    };
    match &outcome.error {
        Some(error) => format!("{status}: {error}"),
        None => status.to_string(),
    }
}

/// 公开 outcome 的计数口径仍是“审批未通过”，不含 runtime 策略拒绝。
fn approval_denied_count(executed: &[(usize, ToolOutcome, Option<DenyReason>)]) -> usize {
    executed
        .iter()
        .filter(|(_, _, denied)| denied.is_some())
        .count()
}

fn conserved_batch_report(
    mut outcomes: Vec<CallOutcome>,
    expected: usize,
    truncated: Option<TruncationCause>,
) -> Result<BatchReport, LlmLoopError> {
    let mut seen = vec![false; expected];
    for outcome in &outcomes {
        let seq = outcome.seq() as usize;
        if seq >= expected || seen[seq] {
            return Err(LlmLoopError::BatchConservation {
                expected,
                actual: outcomes.len(),
            });
        }
        seen[seq] = true;
    }
    for (seq, present) in seen.iter().enumerate() {
        if !present {
            outcomes.push(CallOutcome::NotStarted { seq: seq as u32 });
        }
    }
    let report = BatchReport::new(outcomes, truncated);
    if !report.is_conserved(expected) {
        return Err(LlmLoopError::BatchConservation {
            expected,
            actual: report.outcomes.len(),
        });
    }
    Ok(report)
}

fn cancelled(outcome: &LlmLoopOutcome, report: Option<BatchReport>) -> LlmLoopError {
    LlmLoopError::Cancelled {
        turns: outcome.turns,
        tool_calls: outcome.tool_calls,
        report,
    }
}

/// 累计 usage（逐轮相加，不回退）
fn accumulate_usage(total: &mut UsageReport, added: UsageReport) {
    total.input_tokens = total.input_tokens.saturating_add(added.input_tokens);
    total.output_tokens = total.output_tokens.saturating_add(added.output_tokens);
    total.cache_hit_tokens = total
        .cache_hit_tokens
        .saturating_add(added.cache_hit_tokens);
    total.thinking_tokens = match (total.thinking_tokens, added.thinking_tokens) {
        (Some(a), Some(b)) => Some(a.saturating_add(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
}

fn text_block(text: &str) -> ContentBlock {
    ContentBlock::Text {
        text: text.to_string().into_boxed_str(),
    }
}

fn error_result(tool_use_id: &str, content: &str) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: tool_use_id.to_string().into_boxed_str(),
        content: content.to_string().into_boxed_str(),
        is_error: true,
    }
}

/// `ToolOutcome` → `ToolResult` 块（非 Ok 一律 `is_error`，内容取 provider 错误文本）
/// 合成"未获审批"的结果 —— 该调用**从未进 runtime**，故 provider 记成本层、attempts=0。
///
/// WHY 造 `ToolOutcome` 而不是直接造 `ContentBlock`：新结构下被拒结果与执行结果走同一条
/// `attribute_results` 归位路径，两条锁（无 debug_assert、缺位有显式标记）因此继续有效；
/// 模型侧看到的仍是 `is_error` + `ask_required` 标记，与旧结构逐位相同。
fn denied_result(inv: &ToolInvocation) -> ToolOutcome {
    ToolOutcome {
        call_id: inv.call_id.clone(),
        tool: inv.tool.clone(),
        provider: "approval".to_string(),
        status: ToolStatus::AskRequired,
        payload: None,
        error: Some(ASK_REQUIRED_MARKER.to_string()),
        duration_ms: 0,
        attempts: 0,
        truncated: false,
        cleanup: gqep_executor::tool_plane::CleanupState::NotRequired,
    }
}

fn result_block(executed: &ToolOutcome) -> ContentBlock {
    let ok = executed.status == ToolStatus::Ok;
    let content = if ok {
        executed.payload.clone().unwrap_or_default()
    } else {
        executed
            .error
            .clone()
            .unwrap_or_else(|| format!("{:?}", executed.status))
    };
    ContentBlock::ToolResult {
        tool_use_id: executed.call_id.clone().into_boxed_str(),
        content: content.into_boxed_str(),
        is_error: !ok,
    }
}

/// 把一批执行结果按 **`call_id`** 写回各自的槽位。
///
/// WHY 键化而不是逐位 `zip`：逐位对应的前提是"两侧同序"，而它原先唯一的防线是
/// `debug_assert_eq!(result.call_id, invocation.call_id)`。`debug_assertions` 在
/// release 档是关闭的（`bench_check.yml` / `slo.yml` 与发布构建都在那一档），于是
/// 一次 L7 保序破口在 release 下静默变成"把 A 的结果写进 B 的槽位"，块里的
/// `tool_use_id` 也跟着错——模型读到的是一个从未发起过的配对。少回一条时更糟：
/// `zip` 截断 ⇒ 那个槽位干脆没有结果，回填给模型的历史里 tool_use 与 tool_result
/// 数量不齐（本仓红线：结果不许丢）。
///
/// 键化后错配既**可见**（`warn!` + 显式标记块）又**不炸批**：不 panic、不 unwrap，
/// 每个槽位都拿到一个属于自己 `tool_use_id` 的结果。同 id 的多条结果逐条取用
/// （`pop` 从尾开始，而同 id 的结果彼此不可区分，故取用次序无关语义），一条都不丢。
fn attribute_results(
    executed: &[ToolOutcome],
    group: &[usize],
    calls: &[(String, String, String)],
    slots: &mut [Option<ContentBlock>],
) {
    let mut by_call_id: HashMap<&str, Vec<&ToolOutcome>> = HashMap::with_capacity(group.len());
    for result in executed {
        by_call_id
            .entry(result.call_id.as_str())
            .or_default()
            .push(result);
    }

    let mut consumed = 0usize;
    for &slot in group {
        let id = calls[slot].0.as_str();
        match by_call_id.get_mut(id).and_then(Vec::pop) {
            Some(result) => {
                consumed += 1;
                slots[slot] = Some(result_block(result));
            }
            None => {
                warn!(
                    call_id = id,
                    "工具结果无法按 call_id 归位（批内缺条或 L7 回错了 id）"
                );
                slots[slot] = Some(error_result(id, ATTRIBUTION_MISMATCH_MARKER));
            }
        }
    }

    if consumed != executed.len() {
        // 有结果不属于本批任何派发 ⇒ 无处可归。不假装塞得下，只把事实说清楚。
        warn!(
            consumed,
            returned = executed.len(),
            "invoke_batch 返回了本批之外的 call_id，多余结果无槽位可归"
        );
    }
}

#[cfg(test)]
mod tests {
    //! 归位逻辑的单元面。
    //!
    //! WHY 单元面而不是集成面：`LlmToolLoop` 持有的 `runtime` 是具体的
    //! `Arc<ToolRuntime>`（不是 trait），外部测试无法让 `invoke_batch` 返回乱序或
    //! 缺条 —— 而"乱序/缺条时不静默错配"正是这里要钉的契约。被测对象就是被替换的
    //! 那段逻辑本身，不是它的替身。
    //!
    //! WHY 这些断言不依赖 debug 档：归位是**运行时分支**，不是 `debug_assert`。
    //! 旧实现里唯一的防线是 `debug_assert_eq!(result.call_id, invocation.call_id)`，
    //! 而 `debug_assertions` 在 release 档（CI 的 `bench_check.yml` / `slo.yml`、
    //! 以及发布构建）是关闭的 —— 于是一次 L7 保序破口在 release 下静默变成
    //! "把 A 调用的结果写进 B 的槽位"，模型收到的 tool_result 还带着另一个调用的 id。

    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn outcome(call_id: &str, payload: &str) -> ToolOutcome {
        ToolOutcome {
            call_id: call_id.to_string(),
            tool: "bench.t0".to_string(),
            provider: "bench".to_string(),
            status: ToolStatus::Ok,
            payload: Some(payload.to_string()),
            error: None,
            duration_ms: 0,
            attempts: 1,
            truncated: false,
            cleanup: gqep_executor::tool_plane::CleanupState::NotRequired,
        }
    }

    fn failed_outcome(call_id: &str, status: ToolStatus, error: &str) -> ToolOutcome {
        ToolOutcome {
            call_id: call_id.to_string(),
            tool: "echo.echo".to_string(),
            provider: "echo".to_string(),
            status,
            payload: None,
            error: Some(error.to_string()),
            duration_ms: 0,
            attempts: 1,
            truncated: false,
            cleanup: gqep_executor::tool_plane::CleanupState::NotRequired,
        }
    }

    fn call(id: &str, name: &str) -> (String, String, String) {
        (id.to_string(), name.to_string(), "{}".to_string())
    }

    /// 槽位里的结果块 → (`tool_use_id`, 文本)。空槽位直接 panic：那正是"这个槽位
    /// 没被归位"的失败形状，不需要再额外写一层 `expect`（crate 面 `expect_used`
    /// 是 deny，测试面也不该靠 unwrap/expect 才能表达断言）。
    fn parts(slot: Option<&ContentBlock>) -> (String, String) {
        match slot {
            Some(ContentBlock::ToolResult {
                tool_use_id,
                content,
                ..
            }) => (tool_use_id.to_string(), content.to_string()),
            other => panic!("expected a tool result block in the slot, got {other:?}"),
        }
    }

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn cancel_and_drain_returns_after_its_own_bound_and_drops_pending_futures() {
        let dropped = Arc::new(AtomicBool::new(false));
        let mut calls = ToolCallSet::new(&CancellationToken::new());
        calls.push({
            let dropped = Arc::clone(&dropped);
            async move {
                let _probe = DropFlag(dropped);
                std::future::pending::<usize>().await
            }
        });

        let started = std::time::Instant::now();
        let drained = match tokio::time::timeout(
            Duration::from_millis(250),
            calls.cancel_and_drain(tokio::time::Instant::now() + Duration::from_millis(40)),
        )
        .await
        {
            Ok(drained) => drained,
            Err(_) => panic!("cancel_and_drain 必须由自身 deadline 返回，不能靠外层丢弃 future"),
        };
        assert!(started.elapsed() < Duration::from_millis(200));
        assert!(drained.completed.is_empty());
        assert_eq!(drained.pending, 1);
        assert!(dropped.load(Ordering::SeqCst), "超时的 future 必须被丢弃");
    }

    #[tokio::test]
    async fn cancel_and_drain_keeps_completed_results_and_counts_pending() {
        let mut calls = ToolCallSet::new(&CancellationToken::new());
        calls.push(Box::pin(async { 7_usize }) as std::pin::Pin<Box<dyn Future<Output = usize>>>);
        calls.push(Box::pin(async { std::future::pending::<usize>().await }));

        let drained = calls
            .cancel_and_drain(tokio::time::Instant::now() + Duration::from_millis(40))
            .await;
        assert_eq!(drained.completed, vec![7]);
        assert_eq!(drained.pending, 1);
    }

    #[test]
    fn results_are_keyed_by_call_id_not_by_position() {
        let calls = vec![
            call("a", "bench.t0"),
            call("b", "bench.t1"),
            call("c", "bench.t2"),
        ];
        let group = vec![0usize, 1, 2];
        let mut slots: Vec<Option<ContentBlock>> = vec![None; 3];
        // 测试侧把返回序整个倒过来 —— 这正是 L7 保序一旦破裂时的形状。
        let executed = vec![
            outcome("c", "third"),
            outcome("b", "second"),
            outcome("a", "first"),
        ];

        attribute_results(&executed, &group, &calls, &mut slots);

        let got: Vec<(String, String)> = slots.iter().map(|slot| parts(slot.as_ref())).collect();
        assert_eq!(
            got,
            vec![
                ("a".to_string(), "first".to_string()),
                ("b".to_string(), "second".to_string()),
                ("c".to_string(), "third".to_string()),
            ],
            "归位必须按 call_id：每个槽位拿到的结果内容与其 tool_use_id 同源"
        );
    }

    #[test]
    fn missing_result_becomes_visible_error_not_a_silent_hole() {
        let calls = vec![call("a", "bench.t0"), call("b", "bench.t1")];
        let group = vec![0usize, 1];
        let mut slots: Vec<Option<ContentBlock>> = vec![None; 2];
        // 只回来 a ⇒ b 没有结果（缺条，不是错序）。
        let executed = vec![outcome("a", "first")];

        attribute_results(&executed, &group, &calls, &mut slots);

        let (id_a, text_a) = parts(slots[0].as_ref());
        assert_eq!((id_a.as_str(), text_a.as_str()), ("a", "first"));
        let (id_b, text_b) = parts(slots[1].as_ref());
        assert_eq!(id_b, "b", "缺失结果的槽位仍要带自己的 tool_use_id");
        assert_eq!(
            text_b, ATTRIBUTION_MISMATCH_MARKER,
            "b 必须显式可见为归位失败，而不是把 a 的结果写进来或被静默丢弃"
        );
    }

    #[test]
    fn result_with_unknown_call_id_is_not_placed_anywhere() {
        let calls = vec![call("a", "bench.t0"), call("b", "bench.t1")];
        let group = vec![0usize, 1];
        let mut slots: Vec<Option<ContentBlock>> = vec![None; 2];
        // 两条结果都带着批外的 id（L7 若把 call_id 写错到这里）。
        let executed = vec![outcome("x", "stray-1"), outcome("y", "stray-2")];

        attribute_results(&executed, &group, &calls, &mut slots);

        for (index, slot) in slots.iter().enumerate() {
            let (id, text) = parts(slot.as_ref());
            assert_eq!(id, calls[index].0, "槽位 {index} 的 id 必须是自己那条");
            assert_eq!(
                text, ATTRIBUTION_MISMATCH_MARKER,
                "批外 id 的结果不许被塞进任何槽位"
            );
        }
    }

    /// 归位不依赖 `debug_assertions`——这条是**机制层面**的锁。
    ///
    /// WHY 需要这一条：本文件里 `dispatch` 确实还留着 `debug_assert_eq!`（结果数与
    /// 派发数不等时中止测试构建），而 release 档（`bench_check.yml` / `slo.yml` /
    /// 发布构建）会把它编译掉。若归位行为也押在那类断言上，"测试全绿"就只在 debug
    /// 档成立 —— 那正是"假绿"的形状。
    /// WHY 用源码扫描而不是"在 release 档再跑一次"：release 跑一遍只能证明"没失败"，
    /// 不能说明**为什么**不依赖档位；而"helper 体内没有 debug_assert"是可直接机检的
    /// 结构性事实，且有人在归位路径上加回 debug_assert 时这条会立刻红。
    #[test]
    fn attribution_behavior_is_not_debug_only() {
        const SRC: &str = include_str!("tool_loop.rs");
        let Some(start) = SRC.find("fn attribute_results(") else {
            panic!("attribute_results 不在了——这条结构断言的锚点需要先更新");
        };
        // 行尾无关：Windows 检出可能把源码转成 CRLF，找 `"\n}\n"` 会假红。
        // 函数体收尾 = 锚点之后第一个「行首 `}`」（函数内层块均缩进，不会误命中）。
        let Some(end) = SRC[start..].find("\n}") else {
            panic!("找不到 attribute_results 的函数体结尾");
        };
        let body = &SRC[start..start + end];
        assert!(
            !body.contains("debug_assert"),
            "归位函数体内出现了 debug_assert ⇒ 该行为在 release 档会被编译掉:
{body}"
        );
        assert!(
            body.contains("ATTRIBUTION_MISMATCH_MARKER"),
            "归位失败必须有运行时可见性，而不是只在中止时可见"
        );
    }

    #[test]
    fn duplicate_tool_use_ids_keep_every_result() {
        // 模型侧用同一个 tool_use_id 发两次调用是可能发生的（本层不替它去重）。
        // 逐位实现会把两条结果按位置分给两个槽；键化实现必须**一条都不丢**。
        let calls = vec![call("dup", "bench.t0"), call("dup", "bench.t0")];
        let group = vec![0usize, 1];
        let mut slots: Vec<Option<ContentBlock>> = vec![None; 2];
        let executed = vec![outcome("dup", "one"), outcome("dup", "two")];

        attribute_results(&executed, &group, &calls, &mut slots);

        let texts: Vec<String> = slots.iter().map(|slot| parts(slot.as_ref()).1).collect();
        assert!(
            texts.iter().all(|text| text != ATTRIBUTION_MISMATCH_MARKER),
            "同 id 的多条结果不该被判成归位失败: {texts:?}"
        );
        assert_eq!(texts.len(), 2);
        assert_ne!(
            texts[0], texts[1],
            "两条结果都必须进入历史，不能一条覆盖另一条: {texts:?}"
        );
    }

    // === W3b 四级真值源（resolve_llm_side_effect） ===

    /// registry 表构造（键 = descriptor.name，canonical 斜杠/内置名）
    fn registry_table<'a>(
        entries: &[(&'a str, SideEffectDecl)],
    ) -> HashMap<&'a str, SideEffectDecl> {
        entries.iter().copied().collect()
    }

    #[test]
    fn mcp_declared_readonly_overrides_hintless_write() {
        // V10 核心场景：server 无 hint（registry 按 Write），用户显式声明 readonly
        // ⇒ LLM 面按只读审批（旧行为 = Write 最严审批弹窗）。
        let registry = registry_table(&[("mcp:fsy/deploy", SideEffectDecl::Write)]);
        let declared = SideEffectIndex::from_declarations(vec![(
            "mcp:fsy/deploy".to_string(),
            SideEffectDecl::ReadOnly,
        )]);
        assert_eq!(
            resolve_llm_side_effect("mcp:fsy/deploy", &registry, &declared),
            Some(SideEffectDecl::ReadOnly),
            "用户显式声明是比 server hints 更强的意图信号（tool_effects.rs 四级序源 3 > 源 4）"
        );
    }

    #[test]
    fn dotted_model_name_and_declaration_meet_at_canonical() {
        // 模型回发点号格式 + 配置声明点号格式（omega.yaml 惯例，供给方归一为
        // canonical 后存索引）⇒ 查找方归一后命中：两端各归一一次，中间全 canonical。
        let registry = registry_table(&[("mcp:fsy/deploy", SideEffectDecl::Write)]);
        let declared = SideEffectIndex::from_declarations(vec![(
            "mcp:fsy/deploy".to_string(),
            SideEffectDecl::ReadOnly,
        )]);
        assert_eq!(
            resolve_llm_side_effect("mcp.fsy.deploy", &registry, &declared),
            Some(SideEffectDecl::ReadOnly)
        );
    }

    #[test]
    fn mcp_without_declaration_stays_fail_closed() {
        // 契约 2 等价面：无 hint、无声明 ⇒ registry Write（最严审批），不许静默放行
        let registry = registry_table(&[("mcp:x/deploy", SideEffectDecl::Write)]);
        let declared = SideEffectIndex::empty();
        assert_eq!(
            resolve_llm_side_effect("mcp:x/deploy", &registry, &declared),
            Some(SideEffectDecl::Write)
        );
    }

    #[test]
    fn mcp_declared_write_cannot_loosen_hint_readonly() {
        // 反向：server hints 判 ReadOnly（trust_readonly_hints=true）而用户声明 Write
        // ⇒ 用户显式声明赢（源 3 > 源 4 的对称性——配置可收紧也可放宽）。
        let registry = registry_table(&[("mcp:a/t", SideEffectDecl::ReadOnly)]);
        let declared = SideEffectIndex::from_declarations(vec![(
            "mcp:a/t".to_string(),
            SideEffectDecl::Write,
        )]);
        assert_eq!(
            resolve_llm_side_effect("mcp:a/t", &registry, &declared),
            Some(SideEffectDecl::Write)
        );
    }

    #[test]
    fn builtin_plain_tools_keep_registry_truth() {
        // 内置工具：descriptor 是 provider const 强自报 ⇒ 源 2 直通（逐位不变）；
        // declared 对 Plain 也生效（registry miss 时兜底），但内置名恒命中 registry。
        let registry = registry_table(&[
            ("echo.echo", SideEffectDecl::ReadOnly),
            ("proc.exec", SideEffectDecl::Write),
        ]);
        let declared = SideEffectIndex::empty();
        assert_eq!(
            resolve_llm_side_effect("echo.echo", &registry, &declared),
            Some(SideEffectDecl::ReadOnly)
        );
        assert_eq!(
            resolve_llm_side_effect("proc.exec", &registry, &declared),
            Some(SideEffectDecl::Write)
        );
    }

    #[test]
    fn unknown_tool_resolves_none() {
        // 未知工具（registry 与配置皆无）⇒ None ⇒ dispatch 的 unwrap_or(Write)
        // fail-closed 收口（既有语义，此处只锁 None 形态）。
        let registry = registry_table(&[]);
        let declared = SideEffectIndex::empty();
        assert_eq!(
            resolve_llm_side_effect("ghost.tool", &registry, &declared),
            None
        );
    }

    #[test]
    fn empty_declared_index_degrades_to_legacy_table() {
        // 灰度逃生门（CHIMERA_LLM_SIDE_EFFECT_RESOLVER=off）的等价性构造：
        // declared 置空 ⇒ 对 canonical 斜杠名与内置名**逐位等于**旧 descriptor-only
        // 查表；点号名由「miss→Write」变「命中真实声明」——那属 V10 归一化面
        // （W1 双格式等价契约的 LLM 落地），不在逃生门保证范围内。
        let registry = registry_table(&[
            ("mcp:a/t", SideEffectDecl::Write),
            ("echo.echo", SideEffectDecl::ReadOnly),
        ]);
        let declared = SideEffectIndex::empty();
        assert_eq!(
            resolve_llm_side_effect("mcp:a/t", &registry, &declared),
            Some(SideEffectDecl::Write)
        );
        assert_eq!(
            resolve_llm_side_effect("echo.echo", &registry, &declared),
            Some(SideEffectDecl::ReadOnly)
        );
        assert_eq!(resolve_llm_side_effect("ghost", &registry, &declared), None);
    }

    // === W-U2 批准入载体（build_batch_plan） ===

    use nexus_contracts::tool_admission::EffectClass as WUEffect;

    #[test]
    fn batch_plan_seq_and_effect_mapping() {
        // seq = 批内声明序；effect 三态映射（Unknown = 未知工具 fail-closed）；
        // 默认 Allow 下 approval_required = effect ≠ ReadOnly。
        let registry = registry_table(&[
            ("echo.echo", SideEffectDecl::ReadOnly),
            ("proc.exec", SideEffectDecl::Write),
        ]);
        let declared = SideEffectIndex::empty();
        let calls = vec![
            call("c0", "echo.echo"),
            call("c1", "proc.exec"),
            call("c2", "ghost.tool"),
        ];
        let exec_policy = ExecPolicy::with_default_action(PolicyAction::Allow);
        let plan = build_batch_plan(
            &calls,
            &registry,
            &declared,
            BatchPolicy::new(8, false, 0),
            &exec_policy,
        );
        let effects: Vec<WUEffect> = plan.calls.iter().map(|c| c.effect).collect();
        assert_eq!(
            effects,
            vec![WUEffect::ReadOnly, WUEffect::Write, WUEffect::Unknown],
            "三态映射：只读/写/未知（未声明按可能写）"
        );
        for (seq, planned) in plan.calls.iter().enumerate() {
            assert_eq!(planned.seq as usize, seq, "seq 必须等于批内下标（归因键）");
            assert_eq!(planned.req.tool_name, calls[seq].1);
            assert_eq!(planned.req.args_json, calls[seq].2);
            assert_eq!(
                planned.approval_required,
                planned.effect != WUEffect::ReadOnly,
                "默认 Allow 下 approval_required = 非 ReadOnly"
            );
        }
        assert_eq!(plan.policy.max_in_flight, 8);
        assert!(!plan.policy.fail_fast, "LLM fail-soft：错误回喂模型");
        assert_eq!(plan.policy.deadline_ms, 0, "批级截止由 turn/预算承担");
        assert_eq!(plan.read_safe_count(), 1);
    }

    #[test]
    fn batch_plan_policy_ask_and_deny_override_side_effect_approval() {
        let registry = registry_table(&[
            ("echo.echo", SideEffectDecl::ReadOnly),
            ("proc.exec", SideEffectDecl::Write),
        ]);
        let declared = SideEffectIndex::empty();
        let calls = vec![call("c0", "echo.echo"), call("c1", "proc.exec")];
        let exec_policy = ExecPolicy::with_default_action(PolicyAction::Allow)
            .add_rule(seccore::execpolicy::ExecPolicyRule {
                pattern: seccore::execpolicy::RulePattern::new("echo.echo", "*"),
                action: PolicyAction::Ask,
            })
            .add_rule(seccore::execpolicy::ExecPolicyRule {
                pattern: seccore::execpolicy::RulePattern::new("proc.exec", "*"),
                action: PolicyAction::Deny,
            });

        let plan = build_batch_plan(
            &calls,
            &registry,
            &declared,
            BatchPolicy::new(8, false, 0),
            &exec_policy,
        );

        assert!(plan.calls[0].approval_required, "只读 Ask 也必须经过审批");
        assert!(
            !plan.calls[1].approval_required,
            "Deny 应直接交给 runtime 拒绝，不先问人"
        );
    }

    #[test]
    fn batch_plan_declared_readonly_flips_approval() {
        // V10 × W-U2 组合面：用户 declared readonly 的 MCP 工具在批载体上
        // 也表现为 ReadOnly ⇒ 不占 ask 窗口（与审批面行为一致）。
        let registry = registry_table(&[("mcp:fsy/deploy", SideEffectDecl::Write)]);
        let declared = SideEffectIndex::from_declarations(vec![(
            "mcp:fsy/deploy".to_string(),
            SideEffectDecl::ReadOnly,
        )]);
        let calls = vec![call("c0", "mcp:fsy/deploy")];
        let exec_policy = ExecPolicy::with_default_action(PolicyAction::Allow);
        let plan = build_batch_plan(
            &calls,
            &registry,
            &declared,
            BatchPolicy::new(8, false, 0),
            &exec_policy,
        );
        assert_eq!(plan.calls[0].effect, WUEffect::ReadOnly);
        assert!(!plan.calls[0].approval_required);
    }

    #[test]
    fn runtime_policy_denials_are_reported_as_denied_not_failed() {
        let executed = vec![
            (
                0,
                failed_outcome("denied", ToolStatus::Denied, "denied by execpolicy"),
                None,
            ),
            (
                1,
                failed_outcome("asked", ToolStatus::AskRequired, "ask_required"),
                None,
            ),
        ];

        let report = match report_from_executed(&executed, 3, Some(TruncationCause::Cancelled)) {
            Ok(report) => report,
            Err(error) => panic!("runtime 拒绝也必须形成守恒回执: {error:?}"),
        };

        assert!(report.is_conserved(3));
        assert_eq!(report.segment_counts(), (0, 0, 2, 1));
        assert_eq!(approval_denied_count(&executed), 0);
        assert!(matches!(
            &report.outcomes[0],
            CallOutcome::Denied {
                seq: 0,
                reason: DenyReason::Policy(_),
            }
        ));
        assert!(matches!(
            &report.outcomes[1],
            CallOutcome::Denied {
                seq: 1,
                reason: DenyReason::Policy(_),
            }
        ));
    }

    #[test]
    fn failed_receipts_preserve_each_runtime_terminal_status() {
        let statuses = [
            ToolStatus::Skipped,
            ToolStatus::NotFound,
            ToolStatus::InvalidArgs,
            ToolStatus::Timeout,
            ToolStatus::Cancelled,
            ToolStatus::Overloaded,
            ToolStatus::ProviderError,
        ];
        let executed: Vec<_> = statuses
            .iter()
            .copied()
            .enumerate()
            .map(|(seq, status)| (seq, failed_outcome("call", status, "detail"), None))
            .collect();
        let report = match report_from_executed(&executed, statuses.len(), None) {
            Ok(report) => report,
            Err(error) => panic!("终态回执应守恒: {error:?}"),
        };
        let expected = [
            "skipped: detail",
            "not_found: detail",
            "invalid_args: detail",
            "timeout: detail",
            "cancelled: detail",
            "overloaded: detail",
            "provider_error: detail",
        ];
        for (outcome, expected) in report.outcomes.iter().zip(expected) {
            assert!(matches!(outcome, CallOutcome::Failed { error, .. } if error == expected));
        }
    }

    #[test]
    fn missing_batch_results_are_materialized_as_not_started() {
        let report = match conserved_batch_report(
            vec![CallOutcome::Succeeded {
                seq: 1,
                output: "ok".into(),
            }],
            3,
            None,
        ) {
            Ok(report) => report,
            Err(error) => panic!("缺失回执应显式物化: {error:?}"),
        };
        assert!(report.is_conserved(3));
        assert_eq!(report.segment_counts(), (1, 0, 0, 2));
        assert!(report
            .outcomes
            .contains(&CallOutcome::NotStarted { seq: 0 }));
        assert!(report
            .outcomes
            .contains(&CallOutcome::NotStarted { seq: 2 }));
    }

    #[test]
    fn duplicate_batch_result_is_a_contract_error() {
        let error = match conserved_batch_report(
            vec![
                CallOutcome::Failed {
                    seq: 0,
                    error: "first".into(),
                },
                CallOutcome::Failed {
                    seq: 0,
                    error: "duplicate".into(),
                },
            ],
            1,
            None,
        ) {
            Err(error) => error,
            Ok(report) => panic!("重复 seq 必须拒绝，实际: {report:?}"),
        };
        assert!(matches!(
            error,
            LlmLoopError::BatchConservation {
                expected: 1,
                actual: 2
            }
        ));
    }

    proptest::proptest! {
        /// 批载体不变量：默认 Allow 下，seq 单调 == 下标、
        /// approval_required ≡ effect ≠ ReadOnly、read_safe_count 与逐条计数一致。
        #[test]
        fn batch_plan_carrier_invariants(
            tool_kinds in proptest::prelude::prop::collection::vec(0u8..3, 1..8usize),
        ) {
            // 0=只读内置 1=写内置 2=未知
            let registry = registry_table(&[
                ("echo.echo", SideEffectDecl::ReadOnly),
                ("proc.exec", SideEffectDecl::Write),
            ]);
            let declared = SideEffectIndex::empty();
            let calls: Vec<(String, String, String)> = tool_kinds
                .iter()
                .enumerate()
                .map(|(i, k)| {
                    let name = match k {
                        0 => "echo.echo",
                        1 => "proc.exec",
                        _ => "ghost.tool",
                    };
                    (format!("c{i}"), name.to_string(), "{}".to_string())
                })
                .collect();
            let exec_policy = ExecPolicy::with_default_action(PolicyAction::Allow);
            let plan = build_batch_plan(
                &calls,
                &registry,
                &declared,
                BatchPolicy::new(8, false, 0),
                &exec_policy,
            );
            let mut read_safe = 0usize;
            for (seq, planned) in plan.calls.iter().enumerate() {
                proptest::prop_assert_eq!(planned.seq as usize, seq);
                proptest::prop_assert_eq!(planned.approval_required, planned.effect != WUEffect::ReadOnly);
                if planned.effect == WUEffect::ReadOnly {
                    read_safe += 1;
                }
                proptest::prop_assert_eq!(&planned.req.tool_name, &calls[seq].1);
            }
            proptest::prop_assert_eq!(plan.read_safe_count(), read_safe);
        }
    }
}
