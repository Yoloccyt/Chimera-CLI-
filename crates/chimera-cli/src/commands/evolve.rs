//! `chimera evolve` — r2_unfreeze 形态的进化编排命令。
//!
//! 请求文件把候选谱系、CI 回归、checkpoint、EPTS、RTL Shadow、AEGIS、
//! 自我改进与严格 formal gate 串在同一组合根编排器中。所有阶段都由真实
//! 请求数据驱动;空输入不会合成成功证据。

use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Result};
use gsoe_evolution::rtl_shadow::{CandidateKind, FeedbackSignal};
use gsoe_evolution::{
    CargoCiGate, Checkpoint, EptsStatus, ExternalHarnessDescriptor, ImprovementRequirements,
    PreserveDecision, TrajectoryOutcome,
};
use nexus_contracts::HarnessSpec;
use serde::{Deserialize, Serialize};

use crate::composition::EvolutionOrchestrator;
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
pub async fn execute(
    orchestrator: &mut EvolutionOrchestrator,
    request_path: &Path,
    json: bool,
) -> Result<()> {
    // D-07: 首个异步点先 hydrate 持久化(load 快照 + drain outbox 重放),
    // 保证后续同步读取(显著性 streak/checkpoint)看到的是跨进程延续态。
    // flush 在干净状态下仅 hydrate、不落盘。
    orchestrator.flush_persistence().await?;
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

    let operator_result = if let Some(operator) = &request.operator {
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
        Some(format!("{:?}:{:.3}", result.operator, result.score))
    } else {
        None
    };

    let workspace_root = request
        .workspace_root
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let ci_gate = CargoCiGate::new();

    let improvement_iterations = if let Some(improvement) = &request.self_improvement {
        ensure!(
            improvement.min_score.is_finite() && (0.0..=1.0).contains(&improvement.min_score),
            "self_improvement.min_score 必须为 [0,1] 有限数"
        );
        let requirements = ImprovementRequirements::new(
            improvement.target_repo_kind.clone(),
            improvement.min_score,
            improvement.max_iterations,
        );
        Some(
            orchestrator
                .run_self_improvement(&requirements, &ci_gate, &workspace_root)
                .await
                .iterations,
        )
    } else {
        None
    };

    // D-19:AEGIS 接受的候选带物化 CI 证据;登记后仅设 A/B 候选,不自动 promote。
    // 汇总字段语义同步更名(accepted ≠ active,旧名把"候选登记"误报为"已激活")。
    let aegis_candidate_registered = if let Some(spec) = request.base_spec.clone().or_else(|| {
        request
            .descriptor
            .as_ref()
            .and_then(|descriptor| gsoe_evolution::MetaAgentAdapter::adapt(descriptor).ok())
    }) {
        let verdict = orchestrator
            .run_aegis(
                &request.trajectories,
                spec.clone(),
                &ci_gate,
                &workspace_root,
            )
            .await?;
        if let Some(candidate) = verdict.accepted {
            orchestrator.register_aegis_candidate(&spec, candidate)?;
            1
        } else {
            0
        }
    } else {
        0
    };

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
    if json {
        output::print_json(&summary)?;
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
