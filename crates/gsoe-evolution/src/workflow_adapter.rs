//! L5 进化评估 handler —— `r2_unfreeze` 门控的 WorkflowTask 执行体
//! （x-23 Task 10，兑现 Task 8 契约「Task 10 的七类 handler」中的 gsoe 三席）
//!
//! 对应架构层: **L5 Knowledge**（gsoe-evolution）
//!
//! # 三包覆对象（评估面，非写路径）
//! - [`WorkflowKind::SpecValidate`] ← `SpecLoader::load_from_bytes`
//!   （字段校验 + 不可进化面检查，候选 spec 形式化校验）;
//! - [`WorkflowKind::CiEvaluate`] ← `CiGate::execute`
//!   （候选绑定物化 + CI 执行门，注入式 gate，生产为 `CargoCiGate`）;
//! - [`WorkflowKind::FitnessEvaluate`] ← `evaluate_population`
//!   （GRPO 轨迹适应度批量评估）。
//!
//! # 编排纪律（x-23 歧义裁决 #1：编排不越权）
//! 本模块 handler 只做**评估/校验**，绝不触碰引擎提交路径——formal gate /
//! ShadowModeCircuitBreaker 仍在 `evolve_once_guarded` /
//! `commit_for_persistence` 内裁决，DAG 编排不得借节点化绕门。
//! 评估否决（spec 校验拒绝 / CI 未通过）映射为节点 `Permanent` 失败：
//! 失败传播使运行终态 Failed，编排层据此在 step 循环**之前**中止——
//! 这正是「坏候选到不了提交门」的 DAG 表达，而非替代门。
//!
//! # feature 门（x-23 Task 10 Step 2）
//! 本模块仅在 `r2_unfreeze` 下编译与装配；默认构建零符号、零进化评估路径。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use nexus_contracts::workflow_contract::{
    BoxFuture, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowTask,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::aegis::TrajectoryOutcome;
use crate::ci_gate::{CandidateBinding, CiGate, CiGateError, CiGateResult};
use crate::policy::fitness::evaluate_population;
use crate::spec_loader::SpecLoader;
use crate::types::{FitnessReport, GrpoRollout};

/// SHA-256 hex digest（审计/产出的最小可观测载体）
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 协作取消 + 绝对 deadline 的入口回读（x-23 计划 §3.4 节点自裁纪律）
///
/// # WHY 是 `pub`（W-V8 P3）
/// 分块执行体的 trait 宿主在 L5 `repo-wiki`，而本 crate **不得**新增该依赖
/// （本波次「零新增依赖」硬约束）⇒ 分块执行体落在 L10 `chimera-cli`，其每块入口
/// 必须与本模块的取消/超时口径**同源**。若 L10 另写一份判定，两处对
/// `cancelled` / `deadline` 的解释一旦漂移，「分块与整体行为一致」这条硬门会静默失效。
pub fn check_entry(context: &WorkflowContext) -> Result<(), WorkflowError> {
    if context.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(WorkflowError::Cancelled);
    }
    if Instant::now() > context.deadline {
        return Err(WorkflowError::DeadlineExceeded);
    }
    Ok(())
}

/// 候选绑定物化错误 → L0 工作流错误信封（**集中映射**，禁止散落 `map_err` 闭包）
///
/// # WHY 两个函数而非一个
/// 物化面与执行面的兜底信封**语义不同**：物化失败是「候选 spec 本身非法」
/// （提交方缺陷 → `InvalidInput`，编排层在 step 循环前中止）；CI 执行失败是
/// 「CI 检查未通过」（候选被否决 → `Permanent`，坏候选到不了提交门）。合并成
/// 一个函数会把两者混为一谈，故按面拆两个集中入口。
///
/// # WHY 语义逐字保留
/// 本波次的强制约束是「`WorkflowError` 变体类别必须与改动前逐变体一致」；
/// 这里的分类**不**经 `ClassifiedError::retry_class()` 派生——
/// `CiGateError` 不在本次契约实现范围内（实现面为 `GsoeError` / `GsoeStateError`），
/// 且经 `RetryClass::to_workflow_message` 派发无法产出 `WorkflowError::InvalidInput`
/// 这一信封变体，会把「提交方缺陷」降格成 `Permanent`。
fn materialize_error_to_workflow(error: CiGateError) -> WorkflowError {
    match error {
        // 子进程不可达 = 执行面抖动，退避后可重试
        CiGateError::SubprocessUnavailable { reason } => {
            WorkflowError::Transient(format!("候选物化不可用: {reason}"))
        }
        other => WorkflowError::InvalidInput(format!("候选绑定失败: {other}")),
    }
}

/// CI 执行面错误 → L0 工作流错误信封（**集中映射**，禁止散落 `map_err` 闭包）
///
/// `SubprocessUnavailable`（cargo 不可达/路径错误）判 `Transient`；其余（超时、
/// 候选非法、绑定不匹配、输出超限、不变量检查异常）判 `Permanent`——它们是
/// **裁决结果**，重试只会重放同一必然失败的判定。
fn ci_execute_error_to_workflow(error: CiGateError) -> WorkflowError {
    match error {
        CiGateError::SubprocessUnavailable { reason } => {
            WorkflowError::Transient(format!("CI 执行面不可用: {reason}"))
        }
        other => WorkflowError::Permanent(format!("CI 执行失败: {other}")),
    }
}

/// GSOE 评估结果汇 —— 提交方注入，评估正文经本通道回流
///
/// WHY 存在: 契约 `WorkflowOutput` 只回 digest/metrics；CI 裁决详情与
/// 适应度报告由提交方汇总观测（tracing/审计），经本结构进程内回流。
#[derive(Debug, Default)]
pub struct GsoeWorkflowSinks {
    /// CiEvaluate 的 CI 裁决（passed + failures）
    ci: Mutex<Option<CiGateResult>>,
    /// FitnessEvaluate 的适应度报告列表
    fitness: Mutex<Vec<FitnessReport>>,
}

impl GsoeWorkflowSinks {
    /// 取 CI 裁决快照
    pub fn ci_result(&self) -> Option<CiGateResult> {
        self.ci
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 取适应度报告快照
    pub fn fitness_reports(&self) -> Vec<FitnessReport> {
        self.fitness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// GSOE 进化评估 handler 三元组
pub struct GsoeWorkflowHandlers {
    ci_gate: Arc<dyn CiGate>,
}

impl GsoeWorkflowHandlers {
    /// 构造三元组（CI gate 注入式：生产 `CargoCiGate`，测试 `MockCiGate`）
    pub fn new(ci_gate: Arc<dyn CiGate>) -> Self {
        Self { ci_gate }
    }

    /// 注册为提交表（WorkflowKind 键控；与 wiki 分区合并后整表提交）
    pub fn into_registry(
        self,
        sinks: Arc<GsoeWorkflowSinks>,
    ) -> HashMap<WorkflowKind, Arc<dyn WorkflowTask>> {
        let mut map: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
        map.insert(WorkflowKind::SpecValidate, Arc::new(SpecValidateTask));
        map.insert(
            WorkflowKind::CiEvaluate,
            Arc::new(CiEvaluateTask {
                ci_gate: Arc::clone(&self.ci_gate),
                sinks: Arc::clone(&sinks),
            }),
        );
        map.insert(
            WorkflowKind::FitnessEvaluate,
            Arc::new(FitnessEvaluateTask { sinks }),
        );
        map
    }
}

/// 轨迹摘要 → GRPO 评估输入的域内映射（奖励语义：成功 +1.0 / 失败 -1.0）
///
/// `TrajectoryOutcome` 无动作序列（AEGIS 摘要面），actions 置空——
/// 适应度规则的 confidence 项退化为 1.0（动作数 0），score 由奖励决定。
#[must_use]
pub fn rollouts_from_trajectories(trajectories: &[TrajectoryOutcome]) -> Vec<GrpoRollout> {
    trajectories
        .iter()
        .map(|outcome| {
            GrpoRollout::new(
                outcome.trajectory_id.clone(),
                Vec::new(),
                if outcome.success { 1.0 } else { -1.0 },
            )
        })
        .collect()
}

/// SpecValidate —— 候选 spec 形式化校验（`r2_unfreeze` 编排前置门）
///
/// 输入 = JSON 序列化的 `HarnessSpec`（WHY 非 TOML 再序列化: L0
/// `HarnessSpec.auxiliary` 为原始字符串字段,`toml::to_string` 往返会把
/// `[auxiliary]` 子表压成内联字符串,再解析时子表结构丢失——JSON 传输
/// 保持结构逐字段无损）。校验口径与 `SpecLoader::load_from_str` 相同:
/// L5 `strict_check_auxiliary`（acceptance_gates 严格门）先裁决,
/// L0 `HarnessSpec::validate()`（不可进化面/引用完整性）兜底。
/// 校验拒绝 = 节点 `InvalidInput` 失败（编排层在 step 循环前中止）。
struct SpecValidateTask;

impl WorkflowTask for SpecValidateTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::SpecValidate
    }

    /// 候选 spec 全量校验 —— **本 kind 刻意不注册分块执行体（不可切分）**
    ///
    /// # WHY 不可切分
    /// 输入是**单个** `HarnessSpec` 对象（下方 `serde_json::from_slice`），不是可按
    /// 条目切分的数组：`strict_check_auxiliary` 与 `HarnessSpec::validate()` 都是
    /// **整体语义**校验（引用完整性 / 不可进化面），把一个对象劈成两半只会让校验
    /// 失去意义（半截 JSON 解析必失败，或更糟——解析「成功」却校验了错误的对象）。
    ///
    /// # WHY 不注册分块执行体是预期行为，而非缺口
    /// 若未来 `cpu_chunk_size > 0` 且 `WorkflowKind::SpecValidate` 未注册分块执行体
    /// （`ChunkedCpuTask`，属 L5 `repo-wiki`），`repo-wiki` 的 `driver.rs` 分派面会
    /// **fail-closed** 返回 `Permanent`（稳定前缀 `CHUNKED_HANDLER_MISSING_PREFIX`）——这是**预期行为**：
    /// 静默回退单闭包会让「配了分块却没生效」在观测面上完全不可见。运维侧若要让
    /// evolve 评估 DAG 在分块开启时继续跑通，必须先把 `cpu_chunk_size` 保持为 `0`
    /// （默认值），本波次**不**为该 kind 伪造一个「单块」执行体来绕过这条告警。
    fn run_cpu(
        &self,
        input: &[u8],
        context: &WorkflowContext,
    ) -> Result<WorkflowOutput, WorkflowError> {
        check_entry(context)?;
        let spec: nexus_contracts::HarnessSpec =
            serde_json::from_slice(input).map_err(|error| {
                WorkflowError::InvalidInput(format!("候选 spec 输入解析失败: {error}"))
            })?;
        // 与 SpecLoader::load_from_str 同一校验序: L5 严格门 → L0 validate
        SpecLoader::strict_check_auxiliary(&spec)
            .map_err(|error| WorkflowError::InvalidInput(format!("候选 spec 校验拒绝: {error}")))?;
        spec.validate()
            .map_err(|error| WorkflowError::InvalidInput(format!("候选 spec 校验拒绝: {error}")))?;
        Ok(WorkflowOutput {
            output_digest: sha256_hex(input),
            artifacts: vec![spec.meta.name.clone()],
            metrics: vec![("spec_bytes".to_string(), input.len() as f64)],
        })
    }
}

/// CiEvaluate 节点输入（JSON）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiEvaluateInput {
    /// 候选 spec（结构化传输,绑定物化时经 `canonical_spec` 规范化——
    /// 物化/摘要/复核三处同源 `toml::to_string`,自一致无损）
    pub spec: nexus_contracts::HarnessSpec,
    /// 接受检查的工作树根目录（绑定物化指纹采集点）
    pub workspace_root: PathBuf,
}

/// CiEvaluate —— 候选 CI 评估（`Subprocess` 资源类，注入式 `CiGate`）
///
/// 物化隔离候选绑定 → `CiGate::execute`。CI 未通过映射为节点 `Permanent`
/// 失败（失败传播阻断编排进入 step 循环——坏候选到不了提交门）。
struct CiEvaluateTask {
    ci_gate: Arc<dyn CiGate>,
    sinks: Arc<GsoeWorkflowSinks>,
}

impl WorkflowTask for CiEvaluateTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::CiEvaluate
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let parsed: CiEvaluateInput = serde_json::from_slice(input).map_err(|error| {
                WorkflowError::InvalidInput(format!("CiEvaluate 输入解析失败: {error}"))
            })?;
            let spec = parsed.spec;
            let binding = CandidateBinding::materialize(&spec, &parsed.workspace_root)
                .await
                .map_err(materialize_error_to_workflow)?;
            let result = self
                .ci_gate
                .execute(&spec, &binding)
                .await
                .map_err(ci_execute_error_to_workflow)?;
            if !result.passed || !result.failures.is_empty() {
                let reasons = result
                    .failures
                    .iter()
                    .map(|failure| format!("{}: {}", failure.kind.as_str(), failure.message))
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(WorkflowError::Permanent(format!(
                    "CI 评估未通过({} 项失败): {reasons}",
                    result.failures.len()
                )));
            }
            let digest = sha256_hex(
                format!(
                    "{}:{}",
                    binding.spec_digest().as_str(),
                    result.regression_streak
                )
                .as_bytes(),
            );
            let metrics = vec![("failures".to_string(), result.failures.len() as f64)];
            *self
                .sinks
                .ci
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(result);
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: Vec::new(),
                metrics,
            })
        })
    }
}

/// 解析 `FitnessEvaluate` 节点输入（整体路径与分块路径**共用的唯一解析入口**）
///
/// # WHY 是 `pub`（W-V8 P3）
/// `ChunkedCpuTask` 属 L5 `repo-wiki`，本 crate **不得**新增该依赖 ⇒ 分块执行体落在
/// L10 `chimera-cli`。L10 若自己写一份解析，错误信封（`InvalidInput` + 文案）就会与
/// 整体路径分叉——同一份坏输入在 `cpu_chunk_size = 0` 与 `> 0` 下报出两种错误，
/// 那是比「慢」更坏的静默语义漂移。
///
/// # 错误
/// 输入不是 `Vec<GrpoRollout>` 的 JSON ⇒ [`WorkflowError::InvalidInput`]（与整体路径逐字同款）。
pub fn parse_fitness_rollouts(input: &[u8]) -> Result<Vec<GrpoRollout>, WorkflowError> {
    serde_json::from_slice(input).map_err(|error| {
        WorkflowError::InvalidInput(format!("FitnessEvaluate 输入解析失败: {error}"))
    })
}

/// 汇总适应度报告 → 节点输出（整体路径与分块 `merge` **共用的唯一汇总入口**）
///
/// # WHY 必须单一真值源
/// 等价性硬门要求分块与整体产出 ① 逐项相同的 `sinks.fitness` ② 逐字相同的
/// `output_digest` ③ 逐项相同的 `metrics`。其中 `output_digest` 是各 `fitness_score`
/// 的 `"{:.6}"` 以 `,` join 后的 SHA-256，`mean_fitness` 是**按报告顺序**的 f64 求和
/// ——若 L10 按块各自求均值再平均，浮点求和顺序改变 ⇒ 均值与 digest 都会漂移。
/// 把汇总收进本函数后，两条路径调用的是同一段代码，等价性由结构保证而非靠对拍运气。
///
/// # 副作用
/// 覆写 `sinks.fitness`（与整体路径同款**赋值**而非追加）；锁内只存 `Vec`，无 await。
pub fn summarize_fitness_reports(
    reports: Vec<FitnessReport>,
    sinks: &GsoeWorkflowSinks,
) -> WorkflowOutput {
    let mean_fitness = if reports.is_empty() {
        0.0
    } else {
        reports
            .iter()
            .map(|report| report.fitness_score as f64)
            .sum::<f64>()
            / reports.len() as f64
    };
    let digest = sha256_hex(
        reports
            .iter()
            .map(|report| format!("{:.6}", report.fitness_score))
            .collect::<Vec<_>>()
            .join(",")
            .as_bytes(),
    );
    let count = reports.len() as f64;
    // 锁内只存 Vec（短临界区，锁内无 await——§4.4 持锁纪律）
    *sinks
        .fitness
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = reports;
    WorkflowOutput {
        output_digest: digest,
        artifacts: Vec::new(),
        metrics: vec![
            ("rollouts".to_string(), count),
            ("mean_fitness".to_string(), mean_fitness),
        ],
    }
}

/// FitnessEvaluate —— 轨迹适应度批量评估（`Cpu` 资源类，纯计算）
///
/// 输入 = GRPO 轨迹 JSON 数组；`evaluate_population` 逐轨迹产出
/// `FitnessReport`（fitness_score ∈ [0,1] + confidence + evidence）。
struct FitnessEvaluateTask {
    sinks: Arc<GsoeWorkflowSinks>,
}

impl WorkflowTask for FitnessEvaluateTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::FitnessEvaluate
    }

    fn run_cpu(
        &self,
        input: &[u8],
        context: &WorkflowContext,
    ) -> Result<WorkflowOutput, WorkflowError> {
        check_entry(context)?;
        let rollouts = parse_fitness_rollouts(input)?;
        let reports = evaluate_population(&rollouts);
        Ok(summarize_fitness_reports(reports, &self.sinks))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_contracts::workflow_contract::WorkflowContext;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    fn context() -> WorkflowContext {
        WorkflowContext {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Instant::now() + Duration::from_secs(30),
            attempt: 1,
        }
    }

    fn valid_spec() -> nexus_contracts::HarnessSpec {
        let descriptor = crate::ExternalHarnessDescriptor {
            source: "workflow-adapter-test".into(),
            name: "adapter-spec".into(),
            version: 1,
            steps: vec![crate::ExternalStep {
                name: "execute".into(),
                actors: vec!["worker".into()],
                guard: None,
            }],
            invariants: Vec::new(),
        };
        crate::MetaAgentAdapter::adapt(&descriptor).expect("适配应成功")
    }

    #[test]
    fn spec_validate_accepts_valid_candidate() {
        let task = SpecValidateTask;
        assert_eq!(task.kind(), WorkflowKind::SpecValidate);
        let input = serde_json::to_vec(&valid_spec()).expect("spec 序列化应成功");
        let output = task
            .run_cpu(&input, &context())
            .expect("合法 spec 应通过校验");
        assert!(!output.output_digest.is_empty());
        assert_eq!(output.artifacts, vec!["adapter-spec".to_string()]);
    }

    #[test]
    fn spec_validate_rejects_garbage_input() {
        let task = SpecValidateTask;
        let error = task
            .run_cpu(b"not a spec at all", &context())
            .expect_err("垃圾输入必须被拒绝");
        assert!(matches!(error, WorkflowError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn ci_evaluate_runs_injected_gate() {
        let sinks = Arc::new(GsoeWorkflowSinks::default());
        let mut registry =
            GsoeWorkflowHandlers::new(Arc::new(crate::MockCiGate::with_passing_result()))
                .into_registry(Arc::clone(&sinks));
        let task = registry
            .remove(&WorkflowKind::CiEvaluate)
            .expect("ci handler");

        let tmp = tempfile::tempdir().expect("临时目录");
        let input = serde_json::to_vec(&CiEvaluateInput {
            spec: valid_spec(),
            workspace_root: tmp.path().to_path_buf(),
        })
        .expect("序列化输入");
        task.run_async(&input, &context())
            .await
            .expect("MockCiGate 通过档应成功");
        let verdict = sinks.ci_result().expect("CI 裁决应经 sink 回流");
        assert!(verdict.passed);
    }

    #[test]
    fn fitness_evaluate_scores_population() {
        let sinks = Arc::new(GsoeWorkflowSinks::default());
        let registry =
            GsoeWorkflowHandlers::new(Arc::new(crate::MockCiGate::with_passing_result()))
                .into_registry(Arc::clone(&sinks));
        let task = registry
            .get(&WorkflowKind::FitnessEvaluate)
            .expect("fitness handler");

        let trajectories = vec![
            TrajectoryOutcome::succeeded("t-1", 120),
            TrajectoryOutcome::failed("t-2", "timeout", "pvl-layer", 300),
        ];
        let rollouts = rollouts_from_trajectories(&trajectories);
        assert_eq!(rollouts.len(), 2);
        assert_eq!(rollouts[0].reward, 1.0);
        assert_eq!(rollouts[1].reward, -1.0);

        let input = serde_json::to_vec(&rollouts).expect("序列化轨迹");
        let output = task.run_cpu(&input, &context()).expect("评估应成功");
        assert_eq!(output.metrics[0], ("rollouts".to_string(), 2.0));
        // 成功 1.0 → fitness 1.0;失败 -1.0 → fitness 0.0;均值 0.5
        assert!((output.metrics[1].1 - 0.5).abs() < 1e-9);
        let reports = sinks.fitness_reports();
        assert_eq!(reports.len(), 2);
    }

    #[test]
    fn rollouts_mapping_empty_is_empty() {
        assert!(rollouts_from_trajectories(&[]).is_empty());
    }

    /// 新旧映射对照表：`CiGateError → WorkflowError` 集中化后必须逐变体等价。
    ///
    /// WHY 保留旧闭包副本：期望值是「我以为的旧行为」，副本是「真正的旧行为」；
    /// 两者对拍才能证明把散落 `map_err` 收敛成集中入口时没有夹带语义变更。
    #[test]
    fn centralized_ci_gate_error_map_matches_legacy() {
        /// 样本行：变体标签 + 构造器（`CiGateError` 不派生 `Clone`，故用 `fn()` 构造器）。
        type Maker = (&'static str, fn() -> CiGateError);

        fn legacy_materialize(error: CiGateError) -> WorkflowError {
            match error {
                CiGateError::SubprocessUnavailable { reason } => {
                    WorkflowError::Transient(format!("候选物化不可用: {reason}"))
                }
                other => WorkflowError::InvalidInput(format!("候选绑定失败: {other}")),
            }
        }
        fn legacy_execute(error: CiGateError) -> WorkflowError {
            match error {
                CiGateError::SubprocessUnavailable { reason } => {
                    WorkflowError::Transient(format!("CI 执行面不可用: {reason}"))
                }
                other => WorkflowError::Permanent(format!("CI 执行失败: {other}")),
            }
        }
        fn tag(error: &WorkflowError) -> &'static str {
            match error {
                WorkflowError::InvalidInput(_) => "InvalidInput",
                WorkflowError::Cancelled => "Cancelled",
                WorkflowError::DeadlineExceeded => "DeadlineExceeded",
                WorkflowError::Transient(_) => "Transient",
                WorkflowError::Permanent(_) => "Permanent",
                WorkflowError::DependencyFailed(_) => "DependencyFailed",
            }
        }

        let makers: Vec<Maker> = vec![
            ("SubprocessUnavailable", || {
                CiGateError::SubprocessUnavailable {
                    reason: "cargo not found".into(),
                }
            }),
            ("SubprocessTimeout", || CiGateError::SubprocessTimeout {
                timeout_secs: 600,
            }),
            ("InvalidCandidate", || CiGateError::InvalidCandidate {
                reason: "bad spec".into(),
            }),
            ("CandidateBindingMismatch", || {
                CiGateError::CandidateBindingMismatch {
                    reason: "digest drift".into(),
                }
            }),
            ("OutputLimitExceeded", || CiGateError::OutputLimitExceeded {
                stream: "stdout",
                limit: 1024,
            }),
            ("InvariantCheckFailed", || {
                CiGateError::InvariantCheckFailed {
                    reason: "inv9 panic".into(),
                }
            }),
        ];

        assert_eq!(makers.len(), 6, "CiGateError 样本表行数漂移");
        for (label, make) in makers {
            let old_materialize = legacy_materialize(make());
            let new_materialize = materialize_error_to_workflow(make());
            assert_eq!(
                tag(&new_materialize),
                tag(&old_materialize),
                "物化面 {label}: 集中映射改变了变体类别"
            );
            assert_eq!(
                new_materialize, old_materialize,
                "物化面 {label}: 集中映射改变了 payload"
            );

            let old_execute = legacy_execute(make());
            let new_execute = ci_execute_error_to_workflow(make());
            assert_eq!(
                tag(&new_execute),
                tag(&old_execute),
                "执行面 {label}: 集中映射改变了变体类别"
            );
            assert_eq!(
                new_execute, old_execute,
                "执行面 {label}: 集中映射改变了 payload"
            );
        }
    }
}
