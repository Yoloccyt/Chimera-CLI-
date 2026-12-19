//! `chimera agent <action>` — Agent 生命周期管理,真实接入 L9 chimera-mas crate
//!
//! v2.9.0-omega Task 1.10:提供多 Agent 协同子系统的 CLI 入口。
//!
//! # 子命令
//! - `agent list` — 列出所有 Agent(四象限分工 + 状态 + 当前任务)
//! - `agent spawn --quadrant <Q> --task <desc>` — 在指定象限创建 Agent
//! - `agent inspect <id>` — 输出 Agent 详情(编制 / 当前任务 / 上下文预算)
//! - `agent cancel <id>` — 取消 Agent(触发 permission prompt,除非 `--yes`)
//!
//! # 设计决策(WHY)
//! - **进程内 ephemeral orchestrator**:与 `chimera run` 一致,每次调用创建独立 RootOrchestrator。
//!   这意味着 `agent list` 在新进程中返回空列表(心跳注册表不跨进程持久化)。
//!   真实 Agent 管理请用 `chimera tui`(长生命周期 orchestrator + monitor 后台任务)。
//! - **`agent spawn` 调用 `delegate`**:RootOrchestrator 无独立 `spawn_agent` 方法,
//!   `delegate(task)` 根据任务复杂度创建 1-5 个子 Agent(Simple=1, Medium=2, Complex=3, VeryComplex=5)。
//!   CLI 默认使用 Simple 复杂度(创建 1 个 Agent),`--parallel` 启用 Medium(创建 2 个并行 Agent)。
//! - **象限验证**:`--quadrant` 接受 Q1/Q2/Q3/Q4 或完整名称,无效值返回 ConfigError。
//! - **`agent cancel` 触发 permission prompt**:取消 Agent 可能影响正在执行的任务,
//!   必须调用 `permission::confirm` 获取用户确认(除非 `--yes` / `--no-permission`)。

use std::time::Duration;

use anyhow::Result;
use chimera_mas::{AgentTask, QualityLevel, RootOrchestrator, TaskComplexity, MAX_AGENT_DEPTH};
use nexus_contracts::{Task, TaskStatus};
use serde::Serialize;

use crate::cli::AgentAction;
use crate::composition::AppContext;
use crate::config::ChimeraConfig;
use crate::error::ChimeraCliError;
use crate::output;
use crate::permission::{self, PermissionCtx};

/// 执行 agent 子命令 — 兼容层 thin wrapper（M4-P1）
///
/// 独立调用场景（库调用方/既有测试）经组合根装配 ephemeral AppContext，
/// 语义与迁移前"进程内 ephemeral orchestrator"一致。dispatch 主链直接调
/// [`execute_with_ctx`] 共享 dispatch 级 AppContext（C12 唯一装配点）。
///
/// `json` flag(Task 1.7):`true` 时各子命令输出 JSON envelope。
/// `parallel`(Task 1.10.6):`true` 时 spawn 使用 Medium 复杂度(创建 2 个并行 Agent)。
/// `perm`(Task 1.11):仅 `agent cancel` 消费,用于破坏性操作前确认。
/// `dry_run`(Task 2.2):仅 `agent cancel` 消费,`true` 时只输出预览不执行。
pub async fn execute(
    action: &AgentAction,
    config: &ChimeraConfig,
    json: bool,
    parallel: bool,
    perm: &PermissionCtx,
    dry_run: bool,
) -> Result<()> {
    let ctx = crate::composition::build(config)?;
    execute_with_ctx(&ctx, action, json, parallel, perm, dry_run).await
}

/// agent 子命令主体 — 从组合根 AppContext 取共享 bus（M4-P1）
pub async fn execute_with_ctx(
    ctx: &AppContext,
    action: &AgentAction,
    json: bool,
    parallel: bool,
    perm: &PermissionCtx,
    dry_run: bool,
) -> Result<()> {
    tracing::info!(?action, parallel, dry_run, "Agent 生命周期管理操作");

    // 共享 bus 来自组合根（与 chimera run 同源的 ephemeral 设计）：
    // 根协调器已由组合根持有并接线共享 GeaActivator，命令间共享 Agent 所有权状态。
    let orchestrator = ctx.orchestrator.as_ref();

    match action {
        AgentAction::List => list_agents(orchestrator, json).await,
        AgentAction::Spawn { quadrant, task } => {
            spawn_agent(orchestrator, ctx, quadrant, task, parallel, json).await
        }
        AgentAction::Inspect { id } => inspect_agent(orchestrator, id, json).await,
        AgentAction::Cancel { id } => cancel_agent(orchestrator, id, perm, json, dry_run).await,
    }
}

/// `agent list` 的 JSON 载荷（typed）。
#[derive(Debug, Serialize)]
struct AgentSummary {
    agent_id: String,
    status: String,
    current_task: Option<String>,
    token_usage: u64,
    memory_usage_mb: u64,
}

#[derive(Debug, Serialize)]
struct AgentListPayload<'a> {
    count: usize,
    agents: &'a [AgentSummary],
}

/// `agent list` — 列出所有 Agent(SubTask 1.10.2)
///
/// 默认表格输出(`comfy-table`),`--json` 时输出 JSON 数组 envelope。
/// 进程内 ephemeral orchestrator 的心跳注册表为空,输出友好提示。
async fn list_agents(orchestrator: &RootOrchestrator, json: bool) -> Result<()> {
    let snapshots = orchestrator.agent_snapshots();
    let count = snapshots.len();

    // 一次采集，JSON 与人类可读共用同一份摘要（避免双循环）。
    let mut agents: Vec<AgentSummary> = Vec::with_capacity(count);
    for (agent_id, state) in snapshots {
        let heartbeat = orchestrator.get_heartbeat(&agent_id).await;
        agents.push(AgentSummary {
            agent_id,
            status: format!("{state:?}"),
            current_task: heartbeat.as_ref().and_then(|hb| hb.current_task.clone()),
            token_usage: heartbeat.as_ref().map_or(0, |hb| hb.token_usage),
            memory_usage_mb: heartbeat.as_ref().map_or(0, |hb| hb.memory_usage_mb),
        });
    }

    let payload = AgentListPayload {
        count,
        agents: &agents,
    };
    output::emit(json, &payload, || {
        if count == 0 {
            // 空列表友好提示(到 stderr,不污染 stdout 数据流)
            output::print_info("当前无 Agent(进程内 ephemeral orchestrator,不持久化)");
        } else {
            // 表格输出:Agent ID / 状态 / 当前任务 / Token 使用 / 内存使用
            let rows: Vec<Vec<String>> = agents
                .iter()
                .map(|a| {
                    vec![
                        a.agent_id.clone(),
                        a.status.clone(),
                        a.current_task.clone().unwrap_or_else(|| "无".into()),
                        a.token_usage.to_string(),
                        format!("{} MB", a.memory_usage_mb),
                    ]
                })
                .collect();
            output::print_table(
                &["Agent ID", "状态", "当前任务", "Token 使用", "内存使用"],
                &rows,
            );
        }
        Ok(())
    })
}

/// `agent spawn` 的 JSON 载荷（typed）。
#[derive(Debug, Serialize)]
struct SpawnedAgent<'a> {
    agent_id: &'a str,
    agent_type: String,
    depth: usize,
    current_task_id: &'a Option<String>,
}

#[derive(Debug, Serialize)]
struct AgentSpawnPayload<'a> {
    quadrant: &'a str,
    task: &'a str,
    parallel: bool,
    spawned_count: usize,
    agents: &'a [SpawnedAgent<'a>],
}

/// `agent spawn --quadrant <Q> --task <desc>` — 创建 Agent(SubTask 1.10.3)
///
/// 验证象限参数后,构造 AgentTask 调用 `RootOrchestrator::delegate`。
/// `--parallel` 使用 Medium 复杂度(创建 2 个并行 Agent),否则使用 Simple(1 个)。
///
/// P1 候选③（ADR-211 Accepted 2026-10-12）：delegate 前经 [`crate::sched_claim`]
/// 向 mas-sched 申请 claim 准入（env 三态，off 默认逐位等价旧路径）；已授予的
/// claim 在 delegate 失败时撤回（`ClaimRetracted`）。
async fn spawn_agent(
    orchestrator: &RootOrchestrator,
    ctx: &AppContext,
    quadrant: &str,
    task_desc: &str,
    parallel: bool,
    json: bool,
) -> Result<()> {
    // 1. 验证并**规范化**象限参数(Q1-Q4 或完整名称)
    // WHY 不只校验：`q1` 等非规范写法如只用于校验会被丢弃到 payload，
    // 下游按字符串匹配象限时行为不一致（P3-3）。
    let quadrant = parse_quadrant(quadrant)?.name();

    // 2. 构造 AgentTask(Simple=1 agent,Medium=2 agents 并行)
    // WHY 使用 parallel 决定复杂度:parallel=true 时创建 2 个并行 Agent
    let complexity = if parallel {
        TaskComplexity::Medium
    } else {
        TaskComplexity::Simple
    };

    let task = Task {
        task_id: format!("task-{}", uuid::Uuid::now_v7()),
        description: task_desc.to_string(),
        status: TaskStatus::Pending,
        dependencies: vec![],
    };
    // P1 候选③（ADR-211）：task 被 move 进 AgentTask 前留存 ID，供 claim/retract 复用
    let task_id = task.task_id.clone();

    let agent_task = AgentTask::new(
        task,
        complexity,
        1000,                    // estimated_tokens
        Duration::from_secs(60), // acceptable_latency
        QualityLevel::Standard,  // quality_requirement
    );

    // 3. P1 候选③（ADR-211 Accepted 2026-10-12）：delegate 前 mas-sched claim 准入。
    //    off（默认）档逐位等价旧路径；apply 档被拒阻断（回归 ADR-060 错误矩阵）；
    //    est 取 acceptable_latency（60s，与 AgentTask::new 一致），恒过时长门。
    let gate = crate::sched_claim::preflight(
        crate::sched_claim::mode(),
        &ctx.sched,
        &ctx.bus,
        &task_id,
        task_desc,
        quadrant,
        60_000,
    )
    .await
    .map_err(|reason| {
        ChimeraCliError::EngineError(format!("sched claim 拒绝（apply 档）: {reason:?}"))
    })?;

    // 4. 调用 delegate 创建子 Agent（失败时撤回已授予的 claim——审计完整性，
    //    成功路径不显式 retract：ephemeral 进程退出即释放，见 ADR-211 §7.3 裁量）
    let handles = match orchestrator.delegate(agent_task).await {
        Ok(handles) => handles,
        Err(e) => {
            if gate == crate::sched_claim::ClaimGate::Granted {
                crate::sched_claim::publish_retract(
                    &ctx.bus,
                    &task_id,
                    &format!("delegate failed: {e}"),
                )
                .await;
            }
            return Err(ChimeraCliError::EngineError(format!("Agent 创建失败: {e}")).into());
        }
    };

    // 5. 输出（统一双通道入口；payload 用引用构造避免 move）
    let agents: Vec<SpawnedAgent<'_>> = handles
        .iter()
        .map(|h| SpawnedAgent {
            agent_id: &h.agent_id,
            agent_type: format!("{:?}", h.agent_type),
            depth: h.depth,
            current_task_id: &h.current_task_id,
        })
        .collect();
    let payload = AgentSpawnPayload {
        quadrant,
        task: task_desc,
        parallel,
        spawned_count: handles.len(),
        agents: &agents,
    };
    output::emit(json, &payload, || {
        output::print_success(&format!(
            "Agent 创建成功: {} 个 Agent(象限: {}, 任务: {})",
            handles.len(),
            quadrant,
            task_desc
        ));
        for h in &handles {
            println!(
                "  - Agent ID: {} (类型: {:?}, 深度: {}/{})",
                h.agent_id, h.agent_type, h.depth, MAX_AGENT_DEPTH
            );
        }
        Ok(())
    })
}

/// `agent inspect` 的 JSON 载荷（typed）。
#[derive(Debug, Serialize)]
struct AgentInspectPayload<'a> {
    agent_id: &'a str,
    status: String,
    current_task: &'a Option<String>,
    token_usage: u64,
    memory_usage_mb: u64,
    received_at: &'a str,
}

/// `agent inspect <id>` — 输出 Agent 详情(SubTask 1.10.4)
///
/// 输出编制 / 当前任务 / 上下文预算 / 历史决策(当前实现:心跳信息)。
/// 不存在时返回 EngineError(退出码 3)。
async fn inspect_agent(orchestrator: &RootOrchestrator, agent_id: &str, json: bool) -> Result<()> {
    let Some(state) = orchestrator.agent_state(agent_id) else {
        return Err(ChimeraCliError::EngineError(format!("Agent 不存在: {agent_id}")).into());
    };
    let heartbeat = orchestrator.get_heartbeat(agent_id).await;
    let received_at = heartbeat
        .as_ref()
        .map(|hb| hb.received_at.to_rfc3339())
        .unwrap_or_default();
    let current_task = heartbeat.as_ref().and_then(|hb| hb.current_task.clone());
    let token_usage = heartbeat.as_ref().map_or(0, |hb| hb.token_usage);
    let memory_usage_mb = heartbeat.as_ref().map_or(0, |hb| hb.memory_usage_mb);
    let payload = AgentInspectPayload {
        agent_id,
        status: format!("{state:?}"),
        current_task: &current_task,
        token_usage,
        memory_usage_mb,
        received_at: &received_at,
    };
    output::emit(json, &payload, || {
        // 人类可读:逐行打印 Agent 字段
        println!("Agent ID: {agent_id}");
        println!("状态: {state:?}");
        println!(
            "当前任务: {}",
            current_task.clone().unwrap_or_else(|| "无".into())
        );
        println!("Token 使用: {token_usage}");
        println!("内存使用: {memory_usage_mb} MB");
        println!(
            "心跳时间: {}",
            if received_at.is_empty() {
                "无"
            } else {
                &received_at
            }
        );
        Ok(())
    })
}

/// `agent cancel` 的 JSON 载荷（typed，字段名编译期校验）。
#[derive(Debug, Serialize)]
struct AgentCancelPayload<'a> {
    agent_id: &'a str,
    cancelled: bool,
    requested_by: &'static str,
}

/// `agent cancel <id>` — 取消 Agent(SubTask 1.10.5)
///
/// 触发 permission prompt(除非 `--yes` / `--no-permission`)。
/// 将持有 Agent 状态置为 Terminated 并保留在快照中，供取消后查询。
async fn cancel_agent(
    orchestrator: &RootOrchestrator,
    agent_id: &str,
    perm: &PermissionCtx,
    json: bool,
    dry_run: bool,
) -> Result<()> {
    // Task 1.11.4:破坏性操作前调用 confirm
    let confirmed =
        permission::confirm(perm, "取消 Agent", &format!("Agent ID: {agent_id}")).await?;
    if !confirmed {
        return Err(
            ChimeraCliError::PermissionDenied(format!("用户拒绝取消 Agent {agent_id}")).into(),
        );
    }

    // Task 2.2:dry-run 模式只输出预览,不实际执行
    // WHY 在 permission 之后:确保预览前仍经过权限确认,避免绕过安全检查
    if dry_run {
        eprintln!("[dry-run] 将取消 Agent {agent_id},不执行");
        return Ok(());
    }

    orchestrator
        .cancel_agent(agent_id)
        .map_err(|e| ChimeraCliError::EngineError(format!("取消失败: {e}")))?;
    let payload = AgentCancelPayload {
        agent_id,
        cancelled: true,
        requested_by: "chimera-cli",
    };
    output::emit(json, &payload, || {
        output::print_success(&format!("Agent {agent_id} 已取消"));
        Ok(())
    })
}

/// 解析象限参数(SubTask 1.10.3 辅助函数)
///
/// 接受 Q1/Q2/Q3/Q4 或 Implementation/Integration/Verification/Hardening。
/// 无效值返回 ConfigError(退出码 1)。
fn parse_quadrant(quadrant: &str) -> Result<chimera_mas::Quadrant> {
    let q = match quadrant.to_lowercase().as_str() {
        "q1" | "implementation" => chimera_mas::Quadrant::Implementation,
        "q2" | "integration" => chimera_mas::Quadrant::Integration,
        "q3" | "verification" => chimera_mas::Quadrant::Verification,
        "q4" | "hardening" => chimera_mas::Quadrant::Hardening,
        _ => {
            return Err(ChimeraCliError::ConfigError(format!(
                "无效象限: {quadrant}(有效值: Q1/Q2/Q3/Q4 或 Implementation/Integration/Verification/Hardening)"
            ))
            .into());
        }
    };
    Ok(q)
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::composition;
    use nexus_events::NexusEvent;

    /// M4-P1：agent 子命令经 execute_with_ctx 使用组合根共享 bus ——
    /// spawn 经 RootOrchestrator 发布的 AgentTaskDelegated 在共享 bus 上可见
    /// （此前命令自建私有 bus，事件零可见）。
    /// 此测试先行失败（红）：execute_with_ctx 尚不存在。
    #[tokio::test]
    async fn agent_spawn_events_visible_on_shared_context_bus() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        // §4.4 反模式 3：先 subscribe 再驱动命令，否则事件静默丢失
        let mut rx = ctx.bus.subscribe();
        let perm = PermissionCtx {
            yes: true,
            no_permission: false,
        };
        let action = AgentAction::Spawn {
            quadrant: "Q1".into(),
            task: "实现模块 X 的核心逻辑".into(),
        };
        execute_with_ctx(&ctx, &action, true, false, &perm, false)
            .await
            .expect("agent spawn 应成功");
        let mut saw_delegated = false;
        for _ in 0..40 {
            match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(NexusEvent::AgentTaskDelegated { .. })) => {
                    saw_delegated = true;
                    break;
                }
                Ok(Ok(_)) => continue,
                _ => break,
            }
        }
        assert!(
            saw_delegated,
            "AgentTaskDelegated 应在组合根共享 bus 上可见（orchestrator 不再绑私有 bus）"
        );
    }

    /// M4-P1：agent list 经共享上下文成功（回归）。
    #[tokio::test]
    async fn agent_list_on_shared_context() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        let perm = PermissionCtx::default();
        execute_with_ctx(&ctx, &AgentAction::List, true, false, &perm, false)
            .await
            .expect("agent list 应成功");
    }

    #[tokio::test]
    async fn agent_commands_read_and_cancel_shared_orchestrator_state() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        let perm = PermissionCtx {
            yes: true,
            no_permission: false,
        };
        execute_with_ctx(
            &ctx,
            &AgentAction::Spawn {
                quadrant: "Q1".into(),
                task: "共享状态".into(),
            },
            true,
            false,
            &perm,
            false,
        )
        .await
        .expect("agent spawn 应成功");
        let snapshots = ctx.orchestrator.agent_snapshots();
        assert_eq!(snapshots.len(), 1, "组合根应持有创建的 Agent");
        let agent_id = snapshots[0].0.clone();

        execute_with_ctx(
            &ctx,
            &AgentAction::Inspect {
                id: agent_id.clone(),
            },
            true,
            false,
            &perm,
            false,
        )
        .await
        .expect("inspect 应读取真实快照");
        execute_with_ctx(&ctx, &AgentAction::List, true, false, &perm, false)
            .await
            .expect("list 应读取真实快照");

        execute_with_ctx(
            &ctx,
            &AgentAction::Cancel {
                id: agent_id.clone(),
            },
            true,
            false,
            &perm,
            false,
        )
        .await
        .expect("cancel 应成功");
        assert_eq!(
            ctx.orchestrator.agent_state(&agent_id),
            Some(chimera_mas::LifecycleState::Terminated),
            "取消后状态应可查询"
        );
        execute_with_ctx(
            &ctx,
            &AgentAction::Inspect { id: agent_id },
            true,
            false,
            &perm,
            false,
        )
        .await
        .expect("取消后 inspect 仍应可查询");
    }

    /// M4-P1 兼容层回归：原签名 execute wrapper 行为不变。
    #[tokio::test]
    async fn agent_wrapper_normal_path_unchanged() {
        let config = ChimeraConfig::default();
        let perm = PermissionCtx::default();
        execute(&AgentAction::List, &config, true, false, &perm, false)
            .await
            .expect("wrapper 正常路径应成功");
    }

    /// P3-3：象限参数必须被**规范化**后再输出（`q1` 与 `Implementation` 同义）。
    #[test]
    fn quadrant_names_are_canonical() {
        assert_eq!(
            parse_quadrant("q1").expect("q1 应合法").name(),
            "Implementation"
        );
        assert_eq!(
            parse_quadrant("Implementation")
                .expect("完整名称应合法")
                .name(),
            "Implementation"
        );
        assert!(parse_quadrant("q9").is_err(), "非法象限必须报错");
    }
}
