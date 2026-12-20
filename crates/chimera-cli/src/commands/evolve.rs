//! `chimera evolve` — r2_unfreeze 形态的进化编排命令。
//!
//! 请求文件把候选谱系、CI 回归、checkpoint、EPTS、RTL Shadow、AEGIS、
//! 自我改进与严格 formal gate 串在同一组合根编排器中。所有阶段都由真实
//! 请求数据驱动;空输入不会合成成功证据。
//!
//! x-23 Task 10:评估编排 DAG —— 候选 spec/轨迹在 step 循环前经
//! `WorkflowPort` 提交前置评估管线（SpecValidate → CiEvaluate/FitnessEvaluate,
//! 依赖序 = 编排）。安全门语义不变：formal gate / breaker 仍在
//! `orchestrator.step()` 的 guarded 入口内裁决，DAG 只做编排——
//! 评估否决（坏候选/CI 红）使运行 Failed，编排层在提交门**之前**中止。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Result};
use gsoe_evolution::rtl_shadow::{CandidateKind, FeedbackSignal};
#[cfg(feature = "r2_unfreeze")]
use gsoe_evolution::workflow_adapter::{
    rollouts_from_trajectories, CiEvaluateInput, GsoeWorkflowHandlers,
};
use gsoe_evolution::{
    CargoCiGate, Checkpoint, EptsStatus, ExternalHarnessDescriptor, ImprovementRequirements,
    PreserveDecision, TrajectoryOutcome,
};
use nexus_contracts::workflow_contract::{
    DagId, DagSpec, ResourceClass, WorkflowKind, WorkflowSubmission,
};
use nexus_contracts::HarnessSpec;
use serde::{Deserialize, Serialize};

use crate::composition::{
    run_workflow_to_completion, workflow_node_spec, EvolutionOrchestrator, WorkflowNodeReq,
    WorkflowPlane,
};
use crate::error::ChimeraCliError;
use crate::output;

#[derive(Debug, Default, Deserialize)]
struct EvolutionRequest {
    #[serde(default)]
    steps: u32,
    #[serde(default)]
    descriptor: Option<ExternalHarnessDescriptor>,
    #[serde(default)]
    base_spec: Option<HarnessSpec>,
    #[serde(default)]
    trajectories: Vec<TrajectoryOutcome>,
    #[serde(default)]
    ci_results: Vec<bool>,
    #[serde(default)]
    checkpoint: Option<CheckpointRequest>,
    #[serde(default)]
    epts: Option<EptsRequest>,
    #[serde(default)]
    rtl_feedback: Vec<RtlFeedbackRequest>,
    #[serde(default)]
    operator: Option<OperatorRequest>,
    #[serde(default)]
    self_improvement: Option<ImprovementRequest>,
    #[serde(default)]
    workspace_root: Option<PathBuf>,
    /// x-23 Task 10:DAG 评估管线开关——`true` 时在 step 循环前对候选 spec
    /// 执行完整 CI 门（`CargoCiGate`，cargo test + clippy + INV-9，Subprocess
    /// 节点）。默认关：现有请求零行为变化（CI 评估仍只经 AEGIS 路径）。
    #[serde(default)]
    ci_evaluate: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct CheckpointRequest {
    task_type: String,
    score: f64,
    metadata: String,
}

#[derive(Debug, Deserialize)]
struct EptsRequest {
    trajectories: Vec<(String, String, String)>,
    #[serde(default = "default_per_template")]
    per_template: usize,
}

fn default_per_template() -> usize {
    2
}

#[derive(Debug, Deserialize)]
struct RtlFeedbackRequest {
    task_type: String,
    phase: String,
    candidate: String,
    signal: String,
}

#[derive(Debug, Deserialize)]
struct OperatorRequest {
    task_id: String,
    task_type: String,
    requirements: String,
    code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ImprovementRequest {
    target_repo_kind: String,
    min_score: f64,
    max_iterations: u32,
}

#[derive(Debug, Serialize)]
struct EvolutionSummary {
    registered_version: Option<u32>,
    ci_veto_after: Option<bool>,
    checkpoint_decision: Option<String>,
    epts_paused: Option<bool>,
    rtl_rows: usize,
    operator_result: Option<String>,
    aegis_candidate_registered: usize,
    improvement_iterations: Option<u32>,
    steps_completed: u32,
    /// D-07: 已持久化快照修订号(None = 未注入 store); evolve 跨进程
    /// 延续性的可观测证据(两次 evolve 调用 revision 单调递增)。
    state_revision: Option<u64>,
}

/// 执行进化请求;任何严格门拒绝都原样上抛,不降级为成功。
///
/// `workflow`：组合根惰性装配的 L5 工作流平面——评估编排 DAG 经其提交
/// （x-23 Task 10）；提交门（guarded step）不经 DAG，安全语义不变。
pub async fn execute(
    orchestrator: &mut EvolutionOrchestrator,
    workflow: &WorkflowPlane,
    request_path: &Path,
    json: bool,
) -> Result<()> {
    // D-07: 首个异步点先 hydrate 持久化(load 快照 + drain outbox 重放),
    // 保证后续同步读取(显著性 streak/checkpoint)看到的是跨进程延续态。
    // flush 在干净状态下仅 hydrate、不落盘。
    orchestrator.flush_persistence().await?;
    let request = load_evolution_request(request_path).await?;

    let registered_version = request
        .descriptor
        .as_ref()
        .map(|descriptor| orchestrator.register_descriptor(descriptor.clone()))
        .transpose()?;
    // D-07: 谱系登记即时落盘(事件已先发;此处保证状态持久,详见 persist_now)。
    orchestrator.flush_persistence().await?;

    let mut ci_veto_after = None;
    for passed in &request.ci_results {
        ci_veto_after = Some(if *passed {
            orchestrator.record_ci_pass();
            false
        } else {
            orchestrator.record_ci_regression()
        });
    }

    // D-14:NaN/∞ checkpoint 分数由 preserver 显式拒绝,错误原样上抛不降级。
    let checkpoint_decision = if let Some(checkpoint) = &request.checkpoint {
        let decision = orchestrator
            .preserve_checkpoint(Checkpoint::new(
                checkpoint.task_type.clone(),
                checkpoint.score,
                checkpoint.metadata.clone(),
            ))
            .map_err(|e| ChimeraCliError::EngineError(format!("checkpoint 评估失败: {e}")))?;
        Some(describe_preserve_decision(decision))
    } else {
        None
    };

    let epts_paused = if let Some(epts) = &request.epts {
        let trajectories: Vec<(&str, &str, &str)> = epts
            .trajectories
            .iter()
            .map(|(task, phase, outcome)| (task.as_str(), phase.as_str(), outcome.as_str()))
            .collect();
        let (_, status) = orchestrator.run_epts(&trajectories, epts.per_template);
        Some(describe_epts_status(status))
    } else {
        None
    };

    for feedback in &request.rtl_feedback {
        orchestrator.record_rtl_feedback(
            gsoe_evolution::rtl_shadow::ContextSignature::new(
                feedback.task_type.clone(),
                feedback.phase.clone(),
            ),
            parse_candidate_kind(&feedback.candidate)?,
            parse_feedback_signal(&feedback.signal)?,
        );
    }
    let rtl_rows = orchestrator.rtl_shadow_rows().len();

    let operator_result = run_operator_stage(orchestrator, request.operator.as_ref()).await?;

    let workspace_root = request
        .workspace_root
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let ci_gate = CargoCiGate::new();

    let improvement_iterations = run_improvement_stage(
        orchestrator,
        request.self_improvement.as_ref(),
        &ci_gate,
        &workspace_root,
    )
    .await?;

    // D-19:AEGIS 接受的候选带物化 CI 证据;登记后仅设 A/B 候选,不自动 promote。
    // 汇总字段语义同步更名(accepted ≠ active,旧名把"候选登记"误报为"已激活")。
    // 候选 spec 来源提升为共享变量:x-23 Task 10 评估编排 DAG 复用同一来源
    // （AEGIS 与 DAG 前置评估必须针对同一候选,不得两处各自适配出不同 spec）。
    let candidate_spec = request.base_spec.clone().or_else(|| {
        request
            .descriptor
            .as_ref()
            .and_then(|descriptor| gsoe_evolution::MetaAgentAdapter::adapt(descriptor).ok())
    });
    let aegis_candidate_registered = run_aegis_stage(
        orchestrator,
        &request.trajectories,
        candidate_spec.as_ref(),
        &ci_gate,
        &workspace_root,
    )
    .await?;

    // x-23 Task 10:前置评估编排 DAG（SpecValidate → CiEvaluate/FitnessEvaluate）。
    // 编排不越权:本阶段只做评估,提交门仍在下方 step 循环的 guarded 入口内;
    // 评估否决使运行 Failed,命令在此中止——坏候选到不了提交门。
    run_evaluation_dag(
        workflow,
        candidate_spec.as_ref(),
        &request.trajectories,
        request.ci_evaluate.unwrap_or(false),
        &workspace_root,
    )
    .await?;

    let mut steps_completed = 0;
    for _ in 0..request.steps {
        orchestrator.step().await?;
        steps_completed += 1;
    }

    // D-07: 收尾落盘(ci/checkpoint/rtl/aegis 注册等脏状态一次保存)。
    orchestrator.flush_persistence().await?;
    let state_revision = orchestrator.state_revision().await?;

    let summary = EvolutionSummary {
        registered_version,
        ci_veto_after,
        checkpoint_decision,
        epts_paused,
        rtl_rows,
        operator_result,
        aegis_candidate_registered,
        improvement_iterations,
        steps_completed,
        state_revision,
    };
    print_evolution_summary(&summary, json)
}

/// 读取并解析进化请求（阻塞文件 IO 走 `spawn_blocking`），并校验 steps 上限。
async fn load_evolution_request(request_path: &Path) -> Result<EvolutionRequest> {
    let path = request_path.to_path_buf();
    let raw = tokio::task::spawn_blocking(move || std::fs::read_to_string(path))
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("读取进化请求任务失败: {e}")))
        .and_then(|result| {
            result.map_err(|e| ChimeraCliError::EngineError(format!("读取进化请求失败: {e}")))
        })?;
    let request: EvolutionRequest = serde_json::from_str(&raw)
        .map_err(|e| ChimeraCliError::EngineError(format!("进化请求 JSON 解析失败: {e}")))?;
    ensure!(request.steps <= 10_000, "steps 超过 10000 上限");
    Ok(request)
}

/// 可选 operator 阶段：经编排器 `run_operator` 执行并格式化为 `operator:score` 摘要。
async fn run_operator_stage(
    orchestrator: &EvolutionOrchestrator,
    operator: Option<&OperatorRequest>,
) -> Result<Option<String>> {
    let Some(operator) = operator else {
        return Ok(None);
    };
    let result = orchestrator
        .run_operator(gsoe_evolution::OperatorContext {
            task_id: operator.task_id.clone(),
            task_type: operator.task_type.clone(),
            parent_card: None,
            error_signature: None,
            requirements: operator.requirements.clone(),
            code: operator.code.clone(),
            card_query: None,
        })
        .await?;
    Ok(Some(format!("{:?}:{:.3}", result.operator, result.score)))
}

/// 可选自改进阶段：校验 `min_score` 后经编排器 `run_self_improvement` 执行。
async fn run_improvement_stage(
    orchestrator: &mut EvolutionOrchestrator,
    improvement: Option<&ImprovementRequest>,
    ci_gate: &CargoCiGate,
    workspace_root: &Path,
) -> Result<Option<u32>> {
    let Some(improvement) = improvement else {
        return Ok(None);
    };
    ensure!(
        improvement.min_score.is_finite() && (0.0..=1.0).contains(&improvement.min_score),
        "self_improvement.min_score 必须为 [0,1] 有限数"
    );
    let requirements = ImprovementRequirements::new(
        improvement.target_repo_kind.clone(),
        improvement.min_score,
        improvement.max_iterations,
    );
    Ok(Some(
        orchestrator
            .run_self_improvement(&requirements, ci_gate, workspace_root)
            .await
            .iterations,
    ))
}

/// AEGIS 阶段：运行裁决，`accepted` 候选经编排器登记（仅设候选，不自动 promote）。
async fn run_aegis_stage(
    orchestrator: &mut EvolutionOrchestrator,
    trajectories: &[TrajectoryOutcome],
    candidate_spec: Option<&HarnessSpec>,
    ci_gate: &CargoCiGate,
    workspace_root: &Path,
) -> Result<usize> {
    let Some(spec) = candidate_spec else {
        return Ok(0);
    };
    let verdict = orchestrator
        .run_aegis(trajectories, spec.clone(), ci_gate, workspace_root)
        .await?;
    if let Some(candidate) = verdict.accepted {
        orchestrator.register_aegis_candidate(spec, candidate)?;
        Ok(1)
    } else {
        Ok(0)
    }
}

/// 输出进化汇总（`--json` 走 JSON envelope，否则人类可读摘要）。
fn print_evolution_summary(summary: &EvolutionSummary, json: bool) -> Result<()> {
    if json {
        output::print_json(summary)?;
    } else {
        output::print_info(&format!(
            "进化编排完成: spec={registered_version:?}, ci_veto={ci_veto_after:?}, checkpoint={checkpoint_decision:?}, epts_paused={epts_paused:?}, rtl_rows={rtl_rows}, operator={operator_result:?}, aegis_candidate_registered={aegis_candidate_registered}, improvement_iterations={improvement_iterations:?}, steps={steps_completed}, state_revision={state_revision:?}",
            registered_version = summary.registered_version,
            ci_veto_after = summary.ci_veto_after,
            checkpoint_decision = summary.checkpoint_decision,
            epts_paused = summary.epts_paused,
            rtl_rows = summary.rtl_rows,
            operator_result = summary.operator_result,
            aegis_candidate_registered = summary.aegis_candidate_registered,
            improvement_iterations = summary.improvement_iterations,
            steps_completed = summary.steps_completed,
            state_revision = summary.state_revision,
        ));
    }
    Ok(())
}

/// x-23 Task 10:前置评估编排 DAG —— 坏候选在 step 循环（提交门）前被阻断
///
/// 节点布局（依赖序 = 编排）：
/// - `spec-validate`（SpecValidate/Cpu/High）：候选 spec TOML 全量校验，
///   有候选 spec 时恒在（编排的根）;
/// - `fitness-evaluate`（FitnessEvaluate/Cpu/Medium）：轨迹适应度批量评估，
///   依赖 spec-validate（评估对象须先通过形式校验）;
/// - `ci-evaluate`（CiEvaluate/Subprocess/Medium）：完整 CI 门
///   （`CargoCiGate`，仅 `ci_evaluate: true` 显式开启），依赖 spec-validate。
///
/// 无适用节点时不提交 DAG（空图审计噪声零增量）。评估否决 = 运行 Failed，
/// 错误面含 run_id/失败节点/审计位置（经 run_workflow_to_completion），
/// 编排层在提交门之前中止——**formal gate / breaker 检查次数与位置不变**
/// （仍在 guarded step 内，DAG 前后各一次都未减少）。
async fn run_evaluation_dag(
    workflow: &WorkflowPlane,
    candidate_spec: Option<&HarnessSpec>,
    trajectories: &[TrajectoryOutcome],
    ci_evaluate: bool,
    workspace_root: &Path,
) -> Result<()> {
    let mut nodes = Vec::new();
    let mut inputs = HashMap::new();
    let mut validate_node: Option<nexus_contracts::workflow_contract::NodeId> = None;
    let mut spec_for_ci: Option<HarnessSpec> = None;
    if let Some(spec) = candidate_spec {
        // JSON 结构化传输(与 SpecValidate handler 口径一致):
        // L0 auxiliary 为原始字符串,toml 再序列化会压扁子表结构
        let input = serde_json::to_vec(spec)
            .map_err(|e| ChimeraCliError::EngineError(format!("候选 spec 编码失败: {e}")))?;
        let node = workflow_node_spec(
            &WorkflowNodeReq {
                id: "spec-validate".into(),
                kind: WorkflowKind::SpecValidate,
                dependencies: Vec::new(),
                resource: ResourceClass::Cpu,
                max_duration: Duration::from_secs(30),
                max_attempts: 1,
                priority: nexus_contracts::TaskPriority::High,
            },
            &input,
        );
        validate_node = Some(node.id.clone());
        inputs.insert(node.id.clone(), input);
        spec_for_ci = Some(spec.clone());
        nodes.push(node);
    }
    if !trajectories.is_empty() {
        let rollouts = rollouts_from_trajectories(trajectories);
        let input = serde_json::to_vec(&rollouts)
            .map_err(|e| ChimeraCliError::EngineError(format!("适应度轨迹编码失败: {e}")))?;
        let deps: Vec<_> = validate_node.iter().cloned().collect();
        let node = workflow_node_spec(
            &WorkflowNodeReq {
                id: "fitness-evaluate".into(),
                kind: WorkflowKind::FitnessEvaluate,
                dependencies: deps,
                resource: ResourceClass::Cpu,
                max_duration: Duration::from_secs(30),
                max_attempts: 1,
                priority: nexus_contracts::TaskPriority::Medium,
            },
            &input,
        );
        inputs.insert(node.id.clone(), input);
        nodes.push(node);
    }
    if ci_evaluate {
        let Some(spec) = spec_for_ci else {
            // 无候选 spec 时 CI 评估无对象——显式拒绝而非静默跳过
            return Err(ChimeraCliError::EngineError(
                "ci_evaluate 要求请求携带 base_spec 或 descriptor(候选 spec)".into(),
            )
            .into());
        };
        let input = serde_json::to_vec(&CiEvaluateInput {
            spec,
            workspace_root: workspace_root.to_path_buf(),
        })
        .map_err(|e| ChimeraCliError::EngineError(format!("CI 评估输入编码失败: {e}")))?;
        let deps: Vec<_> = validate_node.iter().cloned().collect();
        let node = workflow_node_spec(
            &WorkflowNodeReq {
                id: "ci-evaluate".into(),
                kind: WorkflowKind::CiEvaluate,
                dependencies: deps,
                resource: ResourceClass::Subprocess,
                max_duration: Duration::from_secs(900),
                max_attempts: 1,
                priority: nexus_contracts::TaskPriority::Medium,
            },
            &input,
        );
        inputs.insert(node.id.clone(), input);
        nodes.push(node);
    }
    if nodes.is_empty() {
        return Ok(());
    }
    // WHY 取平面持有的 sinks（W-V8 P3）：分块执行体在端口打开时一次性注册，
    // 且必须与整体路径 handler 写**同一个** sinks —— 否则 `cpu_chunk_size > 0` 时
    // 下方 `fitness_reports()` 会静默变空（分块路径写进了另一个实例）。
    let sinks = workflow.gsoe_sinks();
    // 生产 CI gate：cargo test + clippy + INV-9（与 AEGIS 同一实现族）
    let handlers =
        GsoeWorkflowHandlers::new(Arc::new(CargoCiGate::new())).into_registry(Arc::clone(&sinks));
    let submission = WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("evolve-evaluation"),
            nodes,
        },
        inputs,
        handlers,
    };
    run_workflow_to_completion(workflow, submission)
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("进化评估编排失败: {e}")))?;
    // 评估观测面:正文经 sinks 回流后记录结构化日志（审计行已由端口落盘）
    if let Some(ci) = sinks.ci_result() {
        tracing::info!(
            passed = ci.passed,
            failures = ci.failures.len(),
            "进化评估编排: CI 裁决"
        );
    }
    let reports = sinks.fitness_reports();
    if !reports.is_empty() {
        let mean = reports
            .iter()
            .map(|report| report.fitness_score as f64)
            .sum::<f64>()
            / reports.len() as f64;
        tracing::info!(
            rollouts = reports.len(),
            mean_fitness = mean,
            "进化评估编排: 适应度"
        );
    }
    Ok(())
}

fn describe_preserve_decision(decision: PreserveDecision) -> String {
    match decision {
        PreserveDecision::KeepAsBest => "KeepAsBest".into(),
        PreserveDecision::ReplaceBest => "ReplaceBest".into(),
        PreserveDecision::KeepOldBest => "KeepOldBest".into(),
    }
}

fn describe_epts_status(status: EptsStatus) -> bool {
    status.is_paused()
}

fn parse_candidate_kind(raw: &str) -> Result<CandidateKind> {
    match raw {
        "route-preference" => Ok(CandidateKind::RoutePreference),
        "compress-threshold" => Ok(CandidateKind::CompressThreshold),
        "approval-autonomy" => Ok(CandidateKind::ApprovalAutonomy),
        _ => bail!("未知 RTL candidate: {raw}"),
    }
}

fn parse_feedback_signal(raw: &str) -> Result<FeedbackSignal> {
    match raw {
        "test-passed" => Ok(FeedbackSignal::TestPassed),
        "build-succeeded" => Ok(FeedbackSignal::BuildSucceeded),
        "excessive-tool-calls" => Ok(FeedbackSignal::ExcessiveToolCalls),
        "user-correction" => Ok(FeedbackSignal::UserCorrection),
        "tool-failed" => Ok(FeedbackSignal::ToolFailed),
        _ => bail!("未知 RTL signal: {raw}"),
    }
}
