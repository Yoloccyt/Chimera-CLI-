//! `chimera run <prompt>` — 单次任务运行,真实接入 L9 QuestEngine
//!
//! v2.9.0-omega Task 1.1:替换 NotImplemented 占位,真实调用 QuestEngine 分解任务。
//!
//! # 流程
//! 1. 从组合根 AppContext 取共享 bus + engine（dispatch 共享装配；独立调用经
//!    wrapper 转组合根 ephemeral 装配，M4-P1 后无自建 EventBus::new）
//! 2. 将 prompt 封装为 `UserIntent`,交由 `QuestEngine::create_quest` 分解为任务 DAG
//! 3. 成功:复用 `orchestrator::build_quest_reply` 生成回复文本,逐字符流式打印到 stdout
//! 4. 完成后输出 `[done]` 标记(SubTask 1.1.3)
//! 5. `--json` 时输出 Quest 结构的 envelope JSON(替代流式文本)
//!
//! # 设计决策(WHY)
//! - **进程内 ephemeral 引擎**:CLI 单次运行不共享 TUI 的长生命周期 QuestEngine,
//!   每次调用创建独立实例。Quest 分解结果不持久化,适合"快速分解看任务图"场景。
//!   需要持久化的 Quest 管理请用 `chimera tui`。
//! - **复用 orchestrator 纯函数**:`build_quest_reply` / `plan_chunks` 已在 TUI 编排器
//!   实现,此处直接复用,保证 CLI 与 TUI 输出格式一致(单一真相源)。
//! - **流式输出到 stdout 而非 EventBus**:spec SubTask 1.1.2 明确要求"非 EventBus",
//!   逐字符打印到 stdout 供 shell 管道消费(`chimera run "..." | tee log.txt`)。
//!
//! v2.9.0-omega Task 1.7:接受 `json` flag(JSON 成功 envelope 在本命令输出)
//! v2.9.0-omega Task 1.11:接受 `perm`(Task 1.1 真实接入外部命令执行时使用)

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use gqep_executor::tool_runtime::{
    BatchLimits, BatchOutcome, DispatchError, DispatchOutcome, DispatchRequest,
};
use gqep_executor::MAX_GATHER_FANOUT;
use nexus_contracts::tool_effects::SideEffectIndex;
use nexus_contracts::tool_name::{canonical_name, parse_tool_name};
use nexus_contracts::{MultimodalInput, Quest, UserIntent};
use quest_engine::decompose::DependencyMode;
use std::collections::HashMap;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::call_budget::{call_with_budget, CallBudgetError, DEFAULT_CALL_BUDGET};
use crate::composition::AppContext;
use crate::config::ChimeraConfig;
use crate::error::ChimeraCliError;
use crate::orchestrator::{build_error_reply, build_quest_reply};
use crate::output;
use crate::permission::{confirm_with, PermissionCtx, PermissionDecision, PermissionGate};

/// 批量派发并发度配置开关（R9 / W4-T1）
///
/// 未设置 ⇒ `BatchLimits::default()`（8/30s/120s，与改造前逐字一致）；
/// 合法 `c ∈ [1, MAX_GATHER_FANOUT]` ⇒ 仅覆盖 `concurrency`；
/// `0` ⇒ 串行（与 `BatchLimits` 既有口径一致）；非法 ⇒ 回退默认 8 + 一次 warn。
const ENV_TOOL_BATCH_CONCURRENCY: &str = "CHIMERA_TOOL_BATCH_CONCURRENCY";

/// 纯函数解析：便于单测覆盖全部边界（不触碰进程环境）
fn resolve_batch_limits_from(raw: Option<&str>) -> BatchLimits {
    let mut limits = BatchLimits::default();
    let Some(raw) = raw else {
        return limits;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return limits;
    }
    match trimmed.parse::<usize>() {
        Ok(0) => limits.concurrency = 0,
        Ok(value) if value <= MAX_GATHER_FANOUT => limits.concurrency = value,
        Ok(value) => {
            tracing::warn!(
                value,
                max = MAX_GATHER_FANOUT,
                "CHIMERA_TOOL_BATCH_CONCURRENCY 超上限，回退默认并发"
            );
        }
        Err(_) => {
            tracing::warn!(raw, "CHIMERA_TOOL_BATCH_CONCURRENCY 非数字，回退默认并发");
        }
    }
    limits
}

/// 读取环境变量并解析批量派发限额（每次调用读一次 env，非热路径）
fn resolve_batch_limits() -> BatchLimits {
    let raw = std::env::var(ENV_TOOL_BATCH_CONCURRENCY).ok();
    resolve_batch_limits_from(raw.as_deref())
}

/// CallBudgetError → ChimeraCliError 映射(M2 接入点共用)
///
/// WHY 走既有矩阵而非新增变体:`Timeout` 对应 ADR-060 退出码 6(timeout),
/// `Cancelled` 对应退出码 4(user_cancelled)——纯增量防护复用既有语义,
/// 不扩展错误面(对外 CLI 行为无感)。
fn call_budget_to_cli_error(e: CallBudgetError) -> ChimeraCliError {
    match e {
        CallBudgetError::Timeout {
            operation_id,
            budget_ms,
        } => ChimeraCliError::Timeout(format!("{operation_id} 超过 {budget_ms}ms 未返回")),
        CallBudgetError::Cancelled { .. } => ChimeraCliError::UserCancelled,
    }
}

/// 流式 chunk 之间的延迟(制造逐字符浮现观感)
///
/// WHY 固定 20ms:与 TUI 编排器默认值一致(OrchestratorConfig::default().chunk_delay),
/// 每 tick 约 12 字符,视觉流畅且不拖慢脚本消费。测试场景可通过环境变量
/// `CHIMERA_RUN_CHUNK_DELAY_MS=0` 设为零延迟(仅 CLI run 路径生效)。
///
/// W8 清理: chat.rs 原同值常量去重,统一引用本定义(单点维护)
pub(crate) const DEFAULT_CHUNK_DELAY_MS: u64 = 20;

/// `--execute` 未获授权时的稳定拒绝文案(可被测试与文档引用)
///
/// WHY 文案在 ADR-247 后再次修正：传输环与四环链自 ADR-244 起在组合根真实
/// 装配，且 `run --execute` 已真实接入 `execute_batch`（F-13 首个生产调用方）——
/// 拒绝的根因**不再是「不消费工具运行时」**，而是**授权前置未通过**：
/// 非交互环境的权限三态为 `Unknown`，按 fail-closed 语义降级为 `Deny`
/// （`PermissionGate::authorize`），不读 stdin、零副作用。需要执行时：交互
/// 终端确认、`--yes` 显式授权，或改用 `chimera exec --plan`（CI 管道场景）。
///
/// 稳定前缀 `execute_not_enabled:` 不变（脚本按前缀 grep）；文案正文保留
/// 既有 5 条断言所需的子串（sandbox / composition root / chimera exec --plan /
/// without --execute），既有测试零修改。
pub const EXECUTE_REFUSAL_MSG: &str =
    "execute_not_enabled: tool execution was not authorized (non-interactive session: the \
     permission gate fail-closed an Unknown decision to Deny — pass --yes, confirm in a \
     terminal, or run without --execute). The four-ring chain (policy/sandbox/route/transport) \
     and the ToolExecutor are wired at the composition root; non-interactive pipelines should \
     use `chimera exec --plan <PATH|->` instead";

/// 构造 `--execute` 拒绝错误(`NotImplemented`,退出码 2)
#[must_use]
pub fn execute_refusal() -> ChimeraCliError {
    ChimeraCliError::NotImplemented(EXECUTE_REFUSAL_MSG.to_string())
}

/// `--execute` 授权前置（ADR-247 D1,fail-closed）
///
/// - `Allow`（`--yes` / `--no-permission`）→ 直接放行,不读 stdin;
/// - 非交互 `Unknown` → gate 已 fail-closed 降级为 `Deny`（计数器 + warn）
///   → 稳定前缀拒绝（退出码 2、零副作用、不读 stdin）——脚本 grep 契约不变;
/// - 交互 `Unknown` → confirm prompt（Ctrl+C 竞争返回 `UserCancelled`）;
///   用户明确拒绝 → `UserCancelled`（退出码 4,而非 2——主动放弃不是「未实装」）。
async fn ensure_execute_authorized(
    gate: &PermissionGate,
    perm: &PermissionCtx,
    action: &str,
) -> Result<(), ChimeraCliError> {
    match gate.authorize(perm).decision {
        PermissionDecision::Allow => Ok(()),
        PermissionDecision::Deny => Err(execute_refusal()),
        PermissionDecision::Unknown => {
            if confirm_with(gate, perm, "run --execute 工具执行", action).await? {
                Ok(())
            } else {
                Err(ChimeraCliError::UserCancelled)
            }
        }
    }
}

/// Quest 任务 → `text.echo` 派发请求批量（ADR-247 D3,纯函数）
///
/// WHY 固定 `text.echo`:首个生产批量的工具来源为内置只读执行器（任务描述
/// 回显,可端到端验证输入序契约);真实工具路由（P1 McpToolExecutor 等）扩展
/// 此映射,不在本批引入网络/进程副作用面。
#[must_use]
pub fn build_batch_requests(quest: &Quest) -> Vec<DispatchRequest> {
    quest
        .tasks
        .iter()
        .map(|task| DispatchRequest {
            tool_name: "text.echo".to_string(),
            args_json: serde_json::json!({ "text": task.description }).to_string(),
        })
        .collect()
}

/// 经组合根唯一 SandBoxedDispatchChain 批量执行 Quest 任务（F-13 首个生产调用方）
///
/// # 语义契约
/// - 有界并发 + 输入序结果（`results[i]` ↔ 任务列表第 i 项,gqep 契约）;
/// - `BatchLimits`（默认 8/30s/120s 双层超时）——并发度经
///   `CHIMERA_TOOL_BATCH_CONCURRENCY` 配置（未设 = 默认 8，逐字不变）;
/// - `call_with_budget` 包裹整批（120s 进程级预算 + 取消令牌,超时发既有
///   `OperationTimedOut` 事件）——与 `create_quest` 同一防护口径;
/// - 空分解（0 任务）为合法成功:零派发、退出码 0。
///
/// # WP-E 方案 C(用户裁决):依赖感知分派
/// 执行侧开关 = quest-engine 配置的 `dependency_mode`（经 `ctx.engine.config()`
/// 读取——AppContext 不携带 ChimeraConfig,engine 的公开访问器是 L10→L9
/// 合法向下通道 §2.2;签名保持 `(ctx, quest)` 不变,既有调用方零修改）:
/// - `Linear`（默认）→ 完全走旧路径单批派发,逐字节等价,零行为变化;
/// - `HeuristicDag` → 按 `topological_layers` 波次执行（波内并行、波间串行,
///   结果仍按任务列表输入序回填,与 Linear 的结果序契约一致）。
pub async fn execute_quest_tool_batch(ctx: &AppContext, quest: &Quest) -> Result<BatchOutcome> {
    if quest.tasks.is_empty() {
        return Ok(BatchOutcome::empty());
    }
    let dependency_mode = ctx.engine.config().dependency_mode;
    let token = crate::call_budget::cancel_root().clone();
    let outcome = match dependency_mode {
        // Linear(默认):完全走旧路径——单批派发,逐字节等价,零行为变化
        DependencyMode::Linear => {
            let requests = build_batch_requests(quest);
            call_with_budget(
                ctx.tool_runtime
                    .execute_batch(&requests, resolve_batch_limits()),
                DEFAULT_CALL_BUDGET,
                &token,
                "run.execute_batch",
                &ctx.bus,
            )
            .await
            .map_err(call_budget_to_cli_error)?
        }
        // HeuristicDag:按拓扑分层波次执行(信任 quest.tasks 的 dependencies;
        // 波内并行、波间 await 串行,结果按输入序回填——契约与 Linear 一致)
        DependencyMode::HeuristicDag => dispatch_in_waves(ctx, quest, &token).await?,
    };
    tracing::info!(
        total = outcome.results.len(),
        succeeded = outcome.succeeded,
        failed = outcome.failed,
        abandoned = outcome.abandoned,
        not_started = outcome.not_started,
        mode = ?dependency_mode,
        "run --execute 批量派发完成(F-13 首个生产调用方,ADR-247;WP-E 依赖感知分派)"
    );
    Ok(outcome)
}

/// HeuristicDag 波次执行 — 按拓扑分层逐波派发（WP-E 方案 C）
///
/// # 语义契约
/// - 波内复用 `execute_batch` 有界并发,波间 await 串行(依赖序);
/// - 层数 ≤ 1 时退化为单批(与 Linear 旧路径等价——单层无需分波);
/// - `BatchOutcome.results` 按**任务列表输入序**回填:波内结果按波内序产出,
///   经 task_id → 输入序索引映射写回槽位,`batch_outcome_to_cli_error` 的
///   「首个失败归因 = 输入序首败」契约不破坏;
/// - 整个波次序列共享一个 `call_with_budget` 预算(120s 进程级 + 取消令牌),
///   与 Linear 路径同一防护口径,不因分波放大预算。
async fn dispatch_in_waves(
    ctx: &AppContext,
    quest: &Quest,
    token: &CancellationToken,
) -> Result<BatchOutcome> {
    // 分层失败(悬空依赖/成环)→ EngineError:create_quest 入口已 validate_dag,
    // 此错误只在绕过引擎直改 quest.tasks 的调用方出现,fail-fast 合理。
    let layers = quest_engine::dag::topological_layers(&quest.tasks)
        .map_err(|e| ChimeraCliError::EngineError(format!("topological layering failed: {e}")))?;
    if layers.len() <= 1 {
        // 单层(0/1 层)等价旧路径:单批派发,结果天然输入序
        let requests = build_batch_requests(quest);
        return Ok(call_with_budget(
            ctx.tool_runtime
                .execute_batch(&requests, resolve_batch_limits()),
            DEFAULT_CALL_BUDGET,
            token,
            "run.execute_batch",
            &ctx.bus,
        )
        .await
        .map_err(call_budget_to_cli_error)?);
    }

    // task_id → 输入序索引。topological_layers 的输出 id 集与 quest.tasks 同源
    // (其排列守恒由 proptest 锁定),查找缺失只可能是分层实现 bug——
    // 显式报错而非静默丢请求。
    let index_of: HashMap<&str, usize> = quest
        .tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.task_id.as_str(), i))
        .collect();
    let wave_indices: Vec<Vec<usize>> = layers
        .iter()
        .map(|wave| {
            wave.iter()
                .map(|id| {
                    index_of.get(id.as_str()).copied().ok_or_else(|| {
                        anyhow::anyhow!(
                            "layered dispatch: unknown task id {id} from topological_layers"
                        )
                    })
                })
                .collect::<Result<Vec<usize>>>()
        })
        .collect::<Result<Vec<_>>>()?;

    // 输入序槽位:None = 未回填;全部波次完成后必须清零(全覆盖不变量)
    let mut slots: Vec<Option<Result<DispatchOutcome, DispatchError>>> =
        (0..quest.tasks.len()).map(|_| None).collect();
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut abandoned = 0usize;
    let mut not_started = 0usize;
    let wave_count = wave_indices.len();

    let dispatch_waves = async {
        for (wave_no, indices) in wave_indices.iter().enumerate() {
            // 波内请求按层内序构造;execute_batch 结果与请求一一对应(输入序契约)
            let wave_requests: Vec<DispatchRequest> = indices
                .iter()
                .map(|&idx| DispatchRequest {
                    tool_name: "text.echo".to_string(),
                    args_json: serde_json::json!({ "text": quest.tasks[idx].description })
                        .to_string(),
                })
                .collect();
            let wave_outcome = ctx
                .tool_runtime
                .execute_batch(&wave_requests, resolve_batch_limits())
                .await;
            for (&idx, result) in indices.iter().zip(wave_outcome.results) {
                slots[idx] = Some(result);
            }
            succeeded += wave_outcome.succeeded;
            failed += wave_outcome.failed;
            abandoned += wave_outcome.abandoned;
            not_started += wave_outcome.not_started;
            tracing::debug!(
                wave = wave_no + 1,
                of = wave_count,
                tasks = indices.len(),
                "波次派发完成"
            );
        }
    };
    call_with_budget(
        dispatch_waves,
        DEFAULT_CALL_BUDGET,
        token,
        "run.execute_batch",
        &ctx.bus,
    )
    .await
    .map_err(call_budget_to_cli_error)?;

    // 波次全覆盖不变量:topological_layers 保证层拼接 = 全部任务(proptest
    // prop_layers_cover_all_and_dep_earlier 锁定),未回填即分层实现 bug——
    // 显式报错而非静默丢结果(静默 flatten 会掩盖上游契约破坏)。
    let results: Vec<Result<DispatchOutcome, DispatchError>> = slots
        .into_iter()
        .map(|slot| {
            slot.ok_or_else(|| {
                anyhow::anyhow!(
                    "wave dispatch left an unfilled result slot (topological_layers bug)"
                )
            })
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(BatchOutcome {
        results,
        succeeded,
        failed,
        abandoned,
        not_started,
    })
}

/// 批量结果 → CLI 错误归因（ADR-060 单一真值源,纯函数,不新造退出码）
///
/// 取**首个**失败逐条归因（顺序即输入序,可定位到第几条任务）:
/// 策略/沙箱拒绝 → `PermissionDenied`(5);路由或非 deadline 传输失败 →
/// `EngineError`(3);整批 deadline 超时 → `Timeout`(6)。
/// WHY 无 `#[must_use]`:返回 `Result` 本身已天然 must_use（叠加即 double_must_use）。
pub fn batch_outcome_to_cli_error(outcome: &BatchOutcome) -> Result<(), ChimeraCliError> {
    for res in &outcome.results {
        match res {
            Ok(_) => {}
            Err(DispatchError::Policy(msg)) | Err(DispatchError::Sandbox(msg)) => {
                return Err(ChimeraCliError::PermissionDenied(msg.clone()));
            }
            Err(DispatchError::Route(msg)) => {
                return Err(ChimeraCliError::EngineError(format!("route: {msg}")));
            }
            Err(DispatchError::Transport(msg)) => {
                if msg.starts_with(gqep_executor::tool_runtime::BATCH_DEADLINE_PREFIX) {
                    return Err(ChimeraCliError::Timeout(msg.clone()));
                }
                return Err(ChimeraCliError::EngineError(format!("transport: {msg}")));
            }
        }
    }
    Ok(())
}

/// 输出批量结果摘要（`json=true` 输出机器可读 envelope,否则人类可读逐条行）
fn report_batch_outcome(outcome: &BatchOutcome, json: bool) -> Result<()> {
    if json {
        let items: Vec<serde_json::Value> = outcome
            .results
            .iter()
            .map(|r| match r {
                Ok(o) => serde_json::json!({ "status": "ok", "content": o.content_json }),
                Err(e) => serde_json::json!({ "status": "error", "error": e.to_string() }),
            })
            .collect();
        output::print_json(&serde_json::json!({
            "results": items,
            "succeeded": outcome.succeeded,
            "failed": outcome.failed,
            "abandoned": outcome.abandoned,
            "not_started": outcome.not_started,
        }))?;
        return Ok(());
    }
    let total = outcome.results.len();
    for (i, r) in outcome.results.iter().enumerate() {
        match r {
            Ok(o) => println!("[tool {}/{}] ok: {}", i + 1, total, o.content_json),
            Err(e) => println!("[tool {}/{}] failed: {e}", i + 1, total),
        }
    }
    println!("[done]");
    Ok(())
}

/// 执行 run 命令 — 兼容层 thin wrapper（M4-P1）
///
/// 独立调用场景（库调用方/既有测试）经组合根装配 ephemeral AppContext，
/// 语义与迁移前"进程内 ephemeral 引擎"一致。dispatch 主链不走本 wrapper，
/// 直接调 [`execute_with_ctx`] 共享 dispatch 级 AppContext（C12 唯一装配点）。
///
/// `prompt` 为用户意图原始文本,`config` 为已加载的合并配置。
///
/// `json` flag(Task 1.7):`true` 时输出 JSON envelope,取代逐字符流式文本。
///
/// `gate`(ADR-247):权限门（生产入口传 `PermissionGate::from_stdin()`，测试
/// 注入 `PermissionGate::new(interactive)`）——授权逻辑统收在
/// [`execute_with_ctx`]，本 wrapper 不自带拒绝分支（E-1 半闭环由构造消除）。
///
/// `perm`(Task 1.11):`--yes` / `--no-permission` 上下文，经 gate 消费。
///
/// `execute`(T1-3 + ADR-247):`true` 时先经 [`ensure_execute_authorized`]
/// 授权前置（非交互 fail-closed 拒绝），通过后走 [`execute_quest_tool_batch`]
/// 真实批量执行;`false`(默认)时行为与改动前逐字等价。
pub async fn execute(
    prompt: &str,
    config: &ChimeraConfig,
    json: bool,
    gate: &PermissionGate,
    perm: &PermissionCtx,
    execute: bool,
) -> Result<()> {
    let ctx = crate::composition::build(config)?;
    execute_with_ctx(&ctx, prompt, json, gate, perm, execute).await
}

/// run 命令主体 — 从组合根 AppContext 取共享 bus + engine（M4-P1）
///
/// 迁移要点：原 `EventBus::new() + QuestEngine::new()` 样板删除，bus/engine
/// 一律来自 `ctx`（dispatch 持有 AppContext，命令借用；engine 为 owned，
/// 经 `&ctx.engine` 借用调用 `create_quest(&self)`）。
///
/// `execute`(T1-3 + ADR-247):`true` 时在**任何副作用之前**（未建 Quest、未发
/// 事件）做授权前置——非交互 `Unknown → Deny` 返回 [`execute_refusal`]（退出码
/// 2、稳定前缀、不读 stdin），交互 `Unknown` 走 confirm prompt，仅 `Allow` 才
/// 继续;通过后 Quest 分解结果经 [`execute_quest_tool_batch`] 真实批量执行
/// （F-13 首个生产调用方），结果按 ADR-060 矩阵归因退出码。
pub async fn execute_with_ctx(
    ctx: &AppContext,
    prompt: &str,
    json: bool,
    gate: &PermissionGate,
    perm: &PermissionCtx,
    execute: bool,
) -> Result<()> {
    // ADR-247 D1:授权前置必须在 create_quest 之前（拒绝路径零副作用——
    // 既有测试锁定共享 bus 上零 Quest 事件）。授权点全命令唯一（E-1）。
    if execute {
        ensure_execute_authorized(gate, perm, prompt).await?;
    }

    tracing::info!(prompt = %prompt, "收到单次任务");

    // 1. 共享 bus/engine 来自组合根（C12）。WHY 非 with_checkpoints:CLI 单次
    //    运行无需持久化,且 ~/.chimera 目录可能不存在导致 CheckpointManager 初始化失败。
    //    WHY bus 引用:call_with_budget 需持 bus 发布 OperationTimedOut
    //    事件(M2 本层超时兜底,engine 只消费不持有发布权)。
    let bus = &ctx.bus;
    let engine = &ctx.engine;
    // 无头单次运行也使用同一 L9 生命周期桥；Ambient 留给长驻 TUI/宿主。
    // R3-W1：运行时所有权归 AppContext（幂等共享，命令层不再直启 QuestRuntime）。
    let _l9_runtime = ctx.ensure_quest_runtime(
        std::sync::Arc::new(engine.clone()),
        quest_engine::QuestRuntimeConfig {
            ambient: false,
            lifecycle_bridge: true,
        },
        crate::composition::default_quest_runtime_ports(None),
    );

    // 2. 封装 UserIntent(UUIDv7 时间有序,便于审计追溯)
    let intent = UserIntent {
        intent_id: format!("intent-{}", Uuid::now_v7()),
        raw_text: prompt.to_string(),
        multimodal_inputs: vec![MultimodalInput::Text(prompt.to_string())],
        risk_level: 0,
    };

    // 3. 真实 L9 分解:query → UserIntent → Quest
    //    create_quest 内部会广播 QuestCreated 事件——经共享 bus 对 dispatch 级
    //    订阅者可见(M4-P1 前:私有 bus,事件零可见)。
    //    M2:经 call_with_budget 注入本层超时(120s,对齐 mca-gateway per-endpoint
    //    口径)——绕过 gateway 时 create_quest 挂起不再永久阻塞;超时发
    //    OperationTimedOut 事件并映射为既有 Timeout 退出码 6(纯增量防护,
    //    不收紧正常路径行为)。token 取进程级取消根（ADR-270）：Ctrl+C 即取消。
    let token = crate::call_budget::cancel_root().clone();
    let quest = call_with_budget(
        engine.create_quest(intent),
        DEFAULT_CALL_BUDGET,
        &token,
        "run.create_quest",
        bus,
    )
    .await
    .map_err(call_budget_to_cli_error)?
    .map_err(|e| ChimeraCliError::EngineError(build_error_reply(&e)))?;

    // 4. 输出 / 执行
    if execute {
        // ADR-247(F-02/F-13):授权已通过——Quest 分解结果映射为 text.echo 批量,
        // 经组合根唯一 SandBoxedDispatchChain 有界并发派发(F-13 首个生产调用方),结果按
        // ADR-060 矩阵归因退出码。W3 起逐批归因统一由 ToolBatchAttributed 承载,
        // 本处 tracing::info! 为过渡态(不新增事件变体,棘轮余量 I2 顶格)。
        let outcome = execute_quest_tool_batch(ctx, &quest).await?;
        report_batch_outcome(&outcome, json)?;
        batch_outcome_to_cli_error(&outcome)?;
        return Ok(());
    }
    if json {
        // JSON 模式:输出 Quest 结构的 envelope(机器可读)
        output::print_json(&quest)?;
    } else {
        // 人类可读模式:逐字符流式输出回复文本 + [done] 标记
        let reply = build_quest_reply(&quest);
        stream_to_stdout(&reply).await;
        println!("[done]");
    }

    Ok(())
}

/// 逐字符将回复文本流式打印到 stdout(SubTask 1.1.2)
///
/// WHY 独立 async fn:chunk_delay 涉及 `tokio::time::sleep`,需在 async 上下文执行。
/// 测试可通过 `CHIMERA_RUN_CHUNK_DELAY_MS=0` 环境变量禁用延迟以加速。
///
/// Phase 6A/T6A.1:写入下沉到 [`stream_to`],批量宽度经
/// `CHIMERA_STREAM_BATCH_CHARS` 控制(默认 1 = 逐字符,与旧行为逐字节相同)。
async fn stream_to_stdout(reply: &str) {
    // ADR-280：env 显式值 > TTY 判定 > 默认。非 TTY（管道/脚本）自动归零，
    // 消除 N×20ms 的纯观感睡眠；TTY 下输出逐字节不变。
    let delay = crate::orchestrator::stream_chunk_delay(
        "CHIMERA_RUN_CHUNK_DELAY_MS",
        DEFAULT_CHUNK_DELAY_MS,
    );
    // WHY 借 `Stdout` 句柄而非 `StdoutLock`：句柄每次 write 内部取放锁,
    // 不会把**进程级全局锁**跨 `sleep().await` 持有(旧实现靠逐次 lock 作用域达成)。
    let _ = stream_to(
        reply,
        delay,
        stream_batch_chars_from_env(),
        &mut std::io::stdout(),
    )
    .await;
}

/// stdout 流式输出的默认批宽（1 = 逐字符,保持既有观感与 flush 语义）
///
/// WHY 默认 1 而非 8:事件发布面(H-a `orchestrator`)早已批聚合,但**终端逐字符
/// 打字机节奏是用户可见行为**;批宽只减少 write/flush 次数,总延迟经
/// [`batch_delay`] 摊销保持不变,故启用批量是用户显式选择而非默认变更。
pub const DEFAULT_STREAM_BATCH_CHARS: usize = 1;

/// 每批的 sleep 时长 = 单字符延迟 × 该批字符数（保持总墙钟与逐字符路径一致）
#[must_use]
pub fn batch_delay(per_char_delay: Duration, chars: usize) -> Duration {
    per_char_delay.saturating_mul(chars.max(1) as u32)
}

/// 从 `CHIMERA_STREAM_BATCH_CHARS` 读批宽（非法/0 值回退默认,不 panic）
#[must_use]
pub fn stream_batch_chars_from_env() -> usize {
    std::env::var("CHIMERA_STREAM_BATCH_CHARS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_STREAM_BATCH_CHARS)
}

/// 按批把 `reply` 写入任意 `sink`,每批一次 write + flush,末尾补一个换行
///
/// # 语义
/// - **字节等价**:`batch=1` 与 `batch>1` 写出的字节完全相同（切分复用
///   `orchestrator::plan_chunks_batched`,按 `char` 而非 byte,多字节安全）;
/// - **节奏不变**:每批 sleep = [`batch_delay`],故总墙钟与逐字符路径相同;
///   `per_char_delay` 为零时完全不 sleep（测试/CI 加速路径）;
/// - **不吞换行**:末尾 `writeln!` 与旧实现一致（只 write,不额外 flush）。
///
/// WHY 泛型 sink:`run` / `chat` 两条流式路径此前各抄一份逐字符循环,
/// 批量语义只能改两处；抽到这里后测试可用内存 sink 断言字节与写次数,
/// 不必捕获进程 stdout。
pub async fn stream_to<W: std::io::Write>(
    reply: &str,
    per_char_delay: Duration,
    batch: usize,
    sink: &mut W,
) -> std::io::Result<()> {
    use crate::orchestrator::plan_chunks_batched;
    for delta in plan_chunks_batched(reply, batch) {
        write!(sink, "{delta}")?;
        sink.flush()?;
        let sleep_for = batch_delay(per_char_delay, delta.chars().count());
        if !sleep_for.is_zero() {
            tokio::time::sleep(sleep_for).await;
        }
    }
    writeln!(sink)?;
    Ok(())
}

// ============================================================
// Phase 7（ADR-232）—— LLM 工具循环入口，默认关闭
// ============================================================

/// 无旗调用点（chat / TUI `agent.chat`）的灰度判据：`CHIMERA_LLM_LOOP=apply|on`
///
/// WHY 不在这里看 `--llm`：`--llm` 是 `run` 的单次旗，chat/TUI 没有该旗；
/// 两条路径共用 [llm_answer]，但启用方式不同（显式旗 vs 环境档）。
#[must_use]
pub fn llm_loop_enabled() -> bool {
    matches!(
        std::env::var("CHIMERA_LLM_LOOP").ok().as_deref(),
        Some("apply") | Some("on")
    )
}

/// 跑一轮 LLM 工具循环，返回循环产出（最终文本 + 计数 + 停止原因）
///
/// WHY 公开给 chat / TUI 复用：三条入口各自抄一份"装配客户端 + 运行时 + 审批"
/// 一定会漂（工具集、审批口径、预算配置三处最容易分叉），收敛成一个函数后
/// 只有输出形态不同。
pub async fn llm_answer(
    bus: &event_bus::EventBus,
    prompt: &str,
    perm: &PermissionCtx,
) -> Result<crate::llm::LlmLoopOutcome> {
    llm_answer_with(bus, prompt, &crate::llm::approval::CliApproval::new(*perm)).await
}

/// 用户 `omega.yaml declared_side_effects` → LLM 面查表索引（W3b 配置流打通）
///
/// WHY 键归一到 canonical 斜杠格式：LLM tools 表发布的是 `descriptor.name`
/// （`mcp:<server>/<tool>`），而配置声明沿用计划面点号历史格式（omega.yaml 惯例，
/// 见 `tool_effects.rs` SideEffectIndex 键格式说明）——不归一则 LLM 面按斜杠名
/// 查表恒 miss，用户声明静默失效。解析失败的键原样透传（lookup miss ⇒ fail-closed）。
fn declared_index_from_config(mcp: &crate::config_types::McpConfig) -> SideEffectIndex {
    SideEffectIndex::from_declarations(mcp.declared_side_effects.iter().map(|entry| {
        let key = match parse_tool_name(&entry.tool) {
            Ok(parsed) => canonical_name(&parsed),
            Err(_) => entry.tool.clone(),
        };
        (key, entry.effect)
    }))
}

/// 灰度逃生门（ADR-325 D4 / L2 Round-2 方案 §7 W3b）
///
/// `CHIMERA_LLM_SIDE_EFFECT_RESOLVER=off`（或 `0`/`false`）⇒ declared 索引置空
/// ⇒ `resolve_llm_side_effect` 逐位退化为旧 descriptor-only 判定（等价性由构造
/// 保证：三级全空时 resolver 恰为单源查表，见 tool_loop.rs 锁测试）。默认开。
fn llm_side_effect_resolver_enabled() -> bool {
    !matches!(
        std::env::var("CHIMERA_LLM_SIDE_EFFECT_RESOLVER")
            .ok()
            .as_deref(),
        Some("off") | Some("0") | Some("false")
    )
}

/// [`llm_answer`] 的审批注入版
///
/// WHY 拆两层：CLI/chat 有 stdin 可以用 `CliApproval` 逐条问人，而 TUI 拥有终端
/// 控制权、不能从后台任务读 stdin —— 它必须换一档（当前取 `DenyWrites`，
/// 写工具的 TUI 弹窗审批属后续波次，见 ADR-232 待办）。
pub async fn llm_answer_with(
    bus: &event_bus::EventBus,
    prompt: &str,
    approval: &dyn crate::llm::approval::ToolApproval,
) -> Result<crate::llm::LlmLoopOutcome> {
    // 共享 ToolPlane 的首次装配决定进程内策略与 MCP 发现快照，必须先加载真实配置。
    let config = crate::config::load(None)
        .map_err(|e| ChimeraCliError::ConfigError(format!("配置加载失败: {e}")))?;
    llm_answer_with_config(bus, prompt, approval, &config).await
}

/// 显式配置版 LLM 入口；首次共享装配前由调用方提供完整配置。
pub async fn llm_answer_with_config(
    bus: &event_bus::EventBus,
    prompt: &str,
    approval: &dyn crate::llm::approval::ToolApproval,
    config: &ChimeraConfig,
) -> Result<crate::llm::LlmLoopOutcome> {
    use crate::llm::tool_loop::{LlmToolLoop, LlmToolLoopConfig};

    let declared_index = if llm_side_effect_resolver_enabled() {
        declared_index_from_config(&config.mcp)
    } else {
        SideEffectIndex::empty()
    };
    let client = crate::composition::build_llm_client(config)?;
    // ADR-234 S4：执行面进程内只装配一次，这里取的是共享实例；工具声明全集
    // 也是装配点取好的**借用**，不再每次应答重跑一遍 clone + sort。
    let plane = crate::composition::ensure_tool_plane_from_config(config)
        .map_err(|e| ChimeraCliError::EngineError(format!("工具执行面装配失败: {e}")))?;
    let chain = LlmToolLoop::new(
        client,
        Arc::clone(plane.runtime()),
        bus.clone(),
        LlmToolLoopConfig::from_env(),
    );
    let outcome = chain
        .run(
            prompt,
            plane.descriptors(),
            &declared_index,
            &crate::call_budget::cancel_root().clone(),
            approval,
        )
        .await
        .map_err(llm_loop_to_cli_error)?;
    Ok(outcome)
}

/// 循环错误 → CLI 错误码映射
///
/// WHY 分流：provider 未配置属"用户可纠正的配置问题"(退出码 1)；
/// 取消沿用既有 `UserCancelled`(4)；其余按引擎故障(3)。
fn llm_loop_to_cli_error(error: crate::llm::LlmLoopError) -> ChimeraCliError {
    use crate::llm::client::{LlmError, LlmLoopError};
    match error {
        LlmLoopError::Cancelled { .. } => ChimeraCliError::UserCancelled,
        LlmLoopError::Client(LlmError::ProviderUnavailable(message)) => {
            ChimeraCliError::ConfigError(format!("LLM provider 不可用: {message}"))
        }
        LlmLoopError::Client(other) => ChimeraCliError::EngineError(other.to_string()),
        LlmLoopError::BatchConservation { expected, actual } => ChimeraCliError::EngineError(
            format!("工具批回执不守恒: expected={expected}, actual={actual}"),
        ),
    }
}

/// `run --llm` 的 JSON 载荷（typed 字段，编译期校验）
#[derive(serde::Serialize)]
struct LlmPayload<'a> {
    /// 模型最终文本
    text: &'a str,
    /// 补全轮数
    turns: usize,
    /// 派发的工具调用数
    tool_calls: usize,
    /// 因审批未通过而未执行的调用数
    denied_tool_calls: usize,
    /// 停止原因（final / max_turns / max_tool_calls / max_repeat / budget）
    stop: &'a str,
}

fn stop_label(stop: crate::llm::LlmLoopStop) -> &'static str {
    use crate::llm::LlmLoopStop as S;
    match stop {
        S::Final => "final",
        S::MaxTurns => "max_turns",
        S::MaxToolCalls => "max_tool_calls",
        S::MaxRepeatToolCalls => "max_repeat_tool_calls",
        S::Budget => "budget",
    }
}

/// `chimera run --llm "..."` 主体
pub async fn execute_llm_with_ctx(
    ctx: &AppContext,
    prompt: &str,
    json: bool,
    perm: &PermissionCtx,
) -> Result<()> {
    tracing::info!(prompt = %prompt, "LLM 工具循环单次任务");
    let outcome = llm_answer(&ctx.bus, prompt, perm).await?;

    if json {
        let payload = LlmPayload {
            text: &outcome.text,
            turns: outcome.turns,
            tool_calls: outcome.tool_calls,
            denied_tool_calls: outcome.denied_tool_calls,
            stop: stop_label(outcome.stop),
        };
        return output::print_json(&payload).map_err(Into::into);
    }

    stream_to_stdout(&outcome.text).await;
    println!("[done]");
    Ok(())
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::composition;
    use crate::permission::{PermissionCtx, PermissionGate};
    use nexus_events::NexusEvent;
    use std::time::Duration;

    /// M4-P1：run 经 execute_with_ctx 走组合根共享 bus ——
    /// QuestCreated 对外部订阅者可见（此前命令自建私有 bus，事件零可见）。
    /// 此测试先行失败（红）：execute_with_ctx 尚不存在。
    #[tokio::test]
    async fn run_events_visible_on_shared_context_bus() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        // §4.4 反模式 3：先 subscribe 再驱动命令，否则事件静默丢失
        let mut rx = ctx.bus.subscribe();
        let perm = PermissionCtx::default();
        let gate = PermissionGate::new(false);
        execute_with_ctx(&ctx, "分析依赖并给出优化建议", false, &gate, &perm, false)
            .await
            .expect("run 正常路径应成功");
        let mut saw_quest_created = false;
        // 超时轮询：命令已同步完成，事件在 broadcast 缓冲中等待接收
        for _ in 0..40 {
            match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(NexusEvent::QuestCreated { .. })) => {
                    saw_quest_created = true;
                    break;
                }
                Ok(Ok(_)) => continue, // 其他事件跳过
                _ => break,
            }
        }
        assert!(
            saw_quest_created,
            "QuestCreated 应在组合根共享 bus 上可见（命令不再自建私有 bus）"
        );
    }

    /// R3-W1：run 不再自建 QuestRuntime，运行时收归 AppContext 并幂等共享。
    #[tokio::test]
    async fn run_reuses_context_owned_quest_runtime() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        let perm = PermissionCtx::default();
        let gate = PermissionGate::new(false);
        execute_with_ctx(&ctx, "分析依赖并给出优化建议", false, &gate, &perm, false)
            .await
            .expect("run 正常路径应成功");
        let owned = ctx
            .quest_runtime()
            .expect("run 必须经 AppContext::ensure_quest_runtime 持有运行时");
        assert!(
            owned.handle_count() >= 1,
            "run 的运行时必须已启动生命周期桥"
        );
        let again = ctx.ensure_quest_runtime(
            std::sync::Arc::new(ctx.engine.clone()),
            quest_engine::QuestRuntimeConfig {
                ambient: false,
                lifecycle_bridge: true,
            },
            composition::default_quest_runtime_ports(None),
        );
        assert!(
            std::sync::Arc::ptr_eq(&owned, &again),
            "再次 ensure 必须返回 run 使用的同一运行时（无第二份实例）"
        );
    }

    /// T1-3：`--execute` 未启用时的拒绝必须明确、可测试（非静默 no-op）。
    #[test]
    fn execute_flag_returns_refusal_without_side_effects() {
        assert!(
            EXECUTE_REFUSAL_MSG.starts_with("execute_not_enabled:"),
            "拒绝文案需带稳定前缀，便于脚本 grep：{EXECUTE_REFUSAL_MSG}"
        );
        assert!(
            EXECUTE_REFUSAL_MSG.contains("sandbox"),
            "拒绝文案需指明沙箱派发链这一根因"
        );
        assert!(
            EXECUTE_REFUSAL_MSG.contains("composition root"),
            "Adr-244 后必须说明执行器已在组合根装配，避免误导为「缺执行器」"
        );
        assert!(
            EXECUTE_REFUSAL_MSG.contains("chimera exec --plan"),
            "拒绝文案需给出真实可执行路径"
        );
        assert!(
            EXECUTE_REFUSAL_MSG.contains("without --execute"),
            "拒绝文案需给出可执行的替代路径"
        );
        let err = execute_refusal();
        assert_eq!(err.exit_code_value(), 2, "NotImplemented 退出码应为 2");
        assert!(matches!(err, ChimeraCliError::NotImplemented(_)));
    }

    /// T1-3：`execute=true` 必须在任何副作用之前拒绝 —— 共享 bus 上零 Quest 事件。
    #[tokio::test]
    async fn execute_path_refuses_before_side_effects() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        // §4.4 反模式 3：先 subscribe 再驱动命令，否则事件静默丢失
        let mut rx = ctx.bus.subscribe();
        let perm = PermissionCtx::default();
        let gate = PermissionGate::new(false);
        let result = execute_with_ctx(&ctx, "执行高风险工具链", false, &gate, &perm, true).await;
        let err = result.expect_err("--execute 应被拒绝");
        let cli_err = err
            .downcast_ref::<ChimeraCliError>()
            .expect("拒绝错误应为 ChimeraCliError");
        assert_eq!(cli_err.exit_code_value(), 2);
        assert!(matches!(cli_err, ChimeraCliError::NotImplemented(_)));
        let mut saw_quest_created = false;
        for _ in 0..20 {
            match tokio::time::timeout(Duration::from_millis(10), rx.recv()).await {
                Ok(Ok(NexusEvent::QuestCreated { .. })) => {
                    saw_quest_created = true;
                    break;
                }
                Ok(Ok(_)) => continue, // 其他事件跳过
                _ => break,
            }
        }
        assert!(
            !saw_quest_created,
            "拒绝须发生在 create_quest 之前，不得产生 Quest 事件"
        );
    }

    /// T1-3：`--execute` 必须被 clap 解析进 `Commands::Run.execute`（默认 false）。
    #[test]
    fn cli_parses_run_execute_flag() {
        use clap::Parser;
        let cli = crate::cli::Cli::try_parse_from(["chimera", "run", "--execute", "hi"])
            .expect("run --execute 应解析成功");
        match cli.command {
            Some(crate::cli::Commands::Run { execute, .. }) => assert!(execute),
            _ => panic!("应解析为 Run 命令"),
        }
        let cli = crate::cli::Cli::try_parse_from(["chimera", "run", "hi"])
            .expect("run 无 flag 应解析成功");
        match cli.command {
            Some(crate::cli::Commands::Run { execute, .. }) => assert!(!execute),
            _ => panic!("应解析为 Run 命令"),
        }
    }

    /// M4-P1 兼容层回归：原签名 execute wrapper 行为不变 ——
    /// 独立调用场景（库调用方/既有测试）经组合根 ephemeral 装配，正常路径仍 Ok。
    #[tokio::test]
    async fn run_wrapper_normal_path_unchanged() {
        let config = ChimeraConfig::default();
        let perm = PermissionCtx::default();
        let gate = PermissionGate::new(false);
        execute(
            "分解需求：设计评审流程",
            &config,
            false,
            &gate,
            &perm,
            false,
        )
        .await
        .expect("wrapper 正常路径应成功");
    }

    // ============================================================
    // WP-E 方案 C:HeuristicDag 波次执行路径
    // ============================================================

    /// 构造单个 Task(测试助手)
    fn make_task(id: &str, description: &str, deps: &[&str]) -> nexus_contracts::domain::Task {
        nexus_contracts::domain::Task {
            task_id: id.to_string(),
            description: description.to_string(),
            status: nexus_contracts::task::TaskStatus::Pending,
            dependencies: deps.iter().map(|d| d.to_string()).collect(),
        }
    }

    /// 构造带 HeuristicDag 依赖模式 engine 的 AppContext
    ///
    /// WHY 替换 engine 而非改组合根:execute_quest_tool_batch 只消费
    /// `ctx.engine.config()` 与 `ctx.tool_runtime`/`ctx.bus`,engine 为
    /// pub 字段,装配自定义 QuestConfig 视图即可驱动波次分支。
    fn heuristic_ctx() -> composition::AppContext {
        let mut ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        let cfg = quest_engine::QuestConfig {
            dependency_mode: quest_engine::DependencyMode::HeuristicDag,
            ..quest_engine::QuestConfig::default()
        };
        ctx.engine = quest_engine::QuestEngine::with_config(ctx.bus.clone(), cfg);
        ctx
    }

    fn wp_quest(tasks: Vec<nexus_contracts::domain::Task>) -> Quest {
        Quest {
            quest_id: "quest-wpe".to_string(),
            title: "WP-E".to_string(),
            tasks,
            thinking_mode: nexus_contracts::domain::ThinkingMode::Standard,
            checkpoint_id: None,
            priority: 128,
        }
    }

    /// 波次执行结果序契约:两层 DAG(task-0/1 同层并行,task-2 依赖两者)
    /// 执行后 results 仍按任务列表输入序回填(与 Linear 模式一致)
    #[tokio::test]
    async fn layered_dispatch_preserves_input_order() {
        let ctx = heuristic_ctx();
        let quest = wp_quest(vec![
            make_task("task-0", "任务零", &[]),
            make_task("task-1", "任务一", &[]),
            make_task("task-2", "任务二", &["task-0", "task-1"]),
        ]);
        let outcome = execute_quest_tool_batch(&ctx, &quest)
            .await
            .expect("波次执行应成功");
        assert_eq!(outcome.results.len(), 3);
        assert!(outcome.is_conserved(), "四段守恒必须成立");
        assert_eq!(outcome.succeeded, 3, "只读工具应全部成功");
        for (i, expected) in ["任务零", "任务一", "任务二"].iter().enumerate() {
            let out = outcome.results[i]
                .as_ref()
                .unwrap_or_else(|e| panic!("第 {i} 条应成功: {e:?}"));
            assert!(
                out.content_json.contains(expected),
                "结果必须输入序回填(results[{i}] 应含 {expected}),实际: {}",
                out.content_json
            );
        }
    }

    /// 单层 DAG(全部无依赖)在 HeuristicDag 模式下退化为单批,
    /// 输出与 Linear 旧路径等价(输入序回填 + 全成功)
    #[tokio::test]
    async fn layered_single_layer_degrades_to_flat_batch() {
        let ctx = heuristic_ctx();
        let quest = wp_quest(vec![
            make_task("task-0", "甲", &[]),
            make_task("task-1", "乙", &[]),
            make_task("task-2", "丙", &[]),
        ]);
        let outcome = execute_quest_tool_batch(&ctx, &quest)
            .await
            .expect("单层退化为单批应成功");
        assert_eq!(outcome.succeeded, 3);
        for (i, expected) in ["甲", "乙", "丙"].iter().enumerate() {
            let out = outcome.results[i]
                .as_ref()
                .unwrap_or_else(|e| panic!("第 {i} 条应成功: {e:?}"));
            assert!(
                out.content_json.contains(expected),
                "单层退化为单批后结果仍必须输入序"
            );
        }
    }

    /// HeuristicDag 模式下悬空依赖 fail-fast:create_quest 入口已 validate_dag,
    /// 绕过引擎直改 tasks 的调用方必须得到显式 EngineError 而非静默行为
    #[tokio::test]
    async fn layered_dispatch_rejects_dangling_dependency() {
        let ctx = heuristic_ctx();
        let quest = wp_quest(vec![
            make_task("task-0", "正常任务", &[]),
            make_task("task-1", "悬空依赖", &["ghost"]),
        ]);
        let err = execute_quest_tool_batch(&ctx, &quest)
            .await
            .expect_err("悬空依赖必须 fail-fast");
        let cli_err = err
            .downcast_ref::<ChimeraCliError>()
            .expect("应为 ChimeraCliError");
        assert!(
            matches!(cli_err, ChimeraCliError::EngineError(_)),
            "分层失败应归因 EngineError,实际: {cli_err:?}"
        );
    }

    // ============================================================
    // R9 / W4-T1:批量并发度配置
    // ============================================================

    #[test]
    fn batch_limits_default_when_env_absent_or_empty() {
        let absent = resolve_batch_limits_from(None);
        assert_eq!(absent, BatchLimits::default(), "未设置必须与默认逐字段一致");
        let empty = resolve_batch_limits_from(Some("   "));
        assert_eq!(empty, BatchLimits::default(), "空白视为未设置");
    }

    #[test]
    fn batch_limits_accepts_valid_range_and_zero_is_serial() {
        let one = resolve_batch_limits_from(Some("1"));
        assert_eq!(one.concurrency, 1);
        let max = resolve_batch_limits_from(Some(&MAX_GATHER_FANOUT.to_string()));
        assert_eq!(max.concurrency, MAX_GATHER_FANOUT);
        let zero = resolve_batch_limits_from(Some("0"));
        assert_eq!(zero.concurrency, 0, "0 等价串行（既有口径）");
        // 两个超时不随并发度改变
        assert_eq!(
            one.per_op_timeout_ms,
            BatchLimits::default().per_op_timeout_ms
        );
        assert_eq!(one.deadline_ms, BatchLimits::default().deadline_ms);
    }

    #[test]
    fn batch_limits_falls_back_to_default_on_invalid_values() {
        let default = BatchLimits::default();
        for raw in ["-1", "abc", "1.5", "999999"] {
            let limits = resolve_batch_limits_from(Some(raw));
            assert_eq!(
                limits, default,
                "非法值 {raw} 必须回退默认 8/30s/120s（不 panic）"
            );
        }
    }
}
