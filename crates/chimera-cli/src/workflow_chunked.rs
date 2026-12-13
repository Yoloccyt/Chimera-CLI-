//! L10 分块 CPU 执行体适配器 —— `FitnessEvaluate` 的 `ChunkedCpuTask` 实现
//! （W-V8 P3，ADR-370）
//!
//! 对应架构层:L10 Interface(chimera-cli 组合面)
//!
//! # WHY 落 L10 而非 L5 `gsoe-evolution`
//! `ChunkedCpuTask` 是 **repo-wiki** 的 trait（`repo-wiki/src/workflow/chunked.rs`），
//! 而 `gsoe-evolution` **没有** `repo-wiki` 依赖，且本波次**禁止新增依赖**
//! （`gsoe-evolution/Cargo.toml` 零改动）。`chimera-cli` 是 workspace 内唯一同时
//! 依赖 `repo-wiki` 与 `gsoe-evolution` 的 crate（两者均为 L5，L10→L5 向下合法），
//! 故适配器落在本层，领域逻辑仍归 L5 —— 本模块只做**块切分与块间载体**，
//! 解析 / 评估 / 汇总三步全部委托 `gsoe-evolution::workflow_adapter` 的
//! **单一真值源入口**（`parse_fitness_rollouts` / `evaluate_population` /
//! `summarize_fitness_reports`），本层**不复制**任何 digest / mean 公式。
//!
//! # 块间载体：为什么用 `WorkflowOutput.artifacts`
//! `ChunkedCpuTask::merge` 的签名只收 `Vec<WorkflowOutput>`（**没有 input、没有
//! context**），而最终 `output_digest` / `sinks.fitness` 必须由**全部** `FitnessReport`
//! 按原始顺序聚合 ⇒ 块产出必须自带报告。执行体是端口级**单实例**（`Arc<dyn
//! ChunkedCpuTask>` 跨运行 / 跨节点共享），用内部 `Mutex<Vec<..>>` 累积会让并发节点
//! 与重试互相串味；`WorkflowOutput.artifacts: Vec<String>` 是契约里**唯一**的无状态
//! 字符串通道，故块产出把本块报告 JSON 编码进 `artifacts`。
//! 块产出**永不进审计**（`run_cpu_chunked` 只把 `merge` 的返回值交给节点终态记账），
//! 且 `merge` 返回的最终 `artifacts` 恒为空 —— 与整体路径逐字一致。

use std::sync::Arc;

use gsoe_evolution::workflow_adapter::{
    check_entry, parse_fitness_rollouts, summarize_fitness_reports, GsoeWorkflowSinks,
};
use gsoe_evolution::{evaluate_population, FitnessReport};
use nexus_contracts::workflow_contract::{
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput,
};
use repo_wiki::workflow::chunked::ChunkedCpuTask;

/// `FitnessEvaluate` 的分块 CPU 执行体（`cpu_chunk_size > 0` 时的生产执行体）
///
/// # 等价性承诺（硬门，ADR-370）
/// 与整体路径（`FitnessEvaluateTask::run_cpu`）产出 ① 逐项相同的 `sinks.fitness`
/// ② 逐字相同的 `output_digest` ③ 逐项相同的 `metrics`；汇总由
/// [`summarize_fitness_reports`] 单一实现承担，浮点求和顺序与整体路径完全一致
/// （**按原始顺序拼接后一次求和**，而非「各块均值再平均」）。
pub struct FitnessEvaluateChunked {
    /// 与整体路径 handler **同一个** `Arc`（组合根装配时同源注入）
    ///
    /// WHY 必须同源：分块开启时整体路径的 `run_cpu` 不再被调用，sinks 是评估正文
    /// 回流提交方的唯一通道；若两侧各持一个实例，提交方读到的适应度报告会静默变空。
    sinks: Arc<GsoeWorkflowSinks>,
}

impl FitnessEvaluateChunked {
    /// 构造分块执行体（sinks 与整体路径 handler 同源）
    #[must_use]
    pub fn new(sinks: Arc<GsoeWorkflowSinks>) -> Self {
        Self { sinks }
    }
}

impl ChunkedCpuTask for FitnessEvaluateChunked {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::FitnessEvaluate
    }

    /// 执行第 `chunk_index` 块
    ///
    /// # 块边界
    /// `start = chunk_index * chunk_size`，`end = min(start + chunk_size, len)`；
    /// 第 `chunk_index > 0` 且 `start >= len` ⇒ `Ok(None)`（循环终止信号）。
    ///
    /// # WHY 第 0 块恒产出（即使输入是空数组）
    /// 整体路径对空 rollouts 走 `reports.is_empty()` 分支并**成功**返回（mean = 0.0、
    /// digest = `sha256("")`、`rollouts = 0`）。若第 0 块返回 `Ok(None)`，driver 会判
    /// `Permanent(CHUNKED_NO_CHUNKS)` ⇒ 分块与整体行为不等价，直接违反等价性硬门。
    /// 故第 0 块恒产出（可为**空段**），终止信号只从第 1 块起给出。
    ///
    /// # WHY 每块重新解析全量输入（不做缓存）
    /// 执行体是端口级单实例且 `&self` 不可变；跨块缓存需要按输入摘要键控的共享可变
    /// 状态，在并发节点 / 重试场景下会把上一次运行的输入带进这一次运行。解析成本与
    /// 评估同阶且随块数线性放大，收益不抵串味风险。
    ///
    /// # 错误
    /// - 取消 / 超时 ⇒ 透传 [`check_entry`] 的 `Cancelled` / `DeadlineExceeded`；
    /// - 输入非法 ⇒ 与整体路径**逐字同款**的 `InvalidInput`（同一解析入口）；
    /// - `chunk_size == 0` ⇒ `InvalidInput`（driver 恒传 `> 0`；不拒会让 `start` 恒为
    ///   `0`、每块都产出 ⇒ 无限循环）。
    fn run_chunk(
        &self,
        input: &[u8],
        chunk_index: usize,
        chunk_size: usize,
        context: &WorkflowContext,
    ) -> Result<Option<WorkflowOutput>, WorkflowError> {
        check_entry(context)?;
        if chunk_size == 0 {
            return Err(WorkflowError::InvalidInput(
                "cpu_chunk_size 必须 > 0（0 会让每块都从同一位置开始 ⇒ 无限循环）".to_string(),
            ));
        }
        let rollouts = parse_fitness_rollouts(input)?;
        // 溢出（chunk_index * chunk_size 超出 usize）视同越界：终止而不是 panic
        let Some(start) = chunk_index.checked_mul(chunk_size) else {
            return Ok(None);
        };
        if chunk_index > 0 && start >= rollouts.len() {
            return Ok(None);
        }
        let segment = if start >= rollouts.len() {
            &rollouts[0..0]
        } else {
            &rollouts[start..start.saturating_add(chunk_size).min(rollouts.len())]
        };
        let reports = evaluate_population(segment);
        Ok(Some(chunk_part(&reports)?))
    }

    /// 按块序拼接报告 → 汇总（与整体路径同一实现）→ 写 `sinks.fitness`
    ///
    /// # WHY 按 `parts` 顺序拼接
    /// driver 逐块 push，`parts` 序即块序 ⇒ 拼接结果与原始 rollouts 顺序逐项一致；
    /// `summarize_fitness_reports` 的 digest（`"{:.6}"` join）与 mean（按序 f64 求和）
    /// 因此与整体路径逐字相同。
    ///
    /// # 错误
    /// 块载体解码失败 ⇒ `Permanent`（重试只会重放同一必然失败的合并）。
    fn merge(&self, parts: Vec<WorkflowOutput>) -> Result<WorkflowOutput, WorkflowError> {
        let mut reports: Vec<FitnessReport> = Vec::new();
        for part in &parts {
            for artifact in &part.artifacts {
                let chunk: Vec<FitnessReport> =
                    serde_json::from_str(artifact).map_err(|error| {
                        WorkflowError::Permanent(format!("分块适应度报告解码失败: {error}"))
                    })?;
                reports.extend(chunk);
            }
        }
        Ok(summarize_fitness_reports(reports, &self.sinks))
    }
}

/// 把本块报告编码成块产出（`artifacts` 承载正文，见模块头「块间载体」）
///
/// # WHY 块级 `output_digest` 仍算一个 SHA-256
/// 块产出不进审计，但给一个内容摘要能让「块间取消 / 块内报错」时的诊断有据可查；
/// 它**不参与**最终 `output_digest`（后者只由 `merge` 统一计算）。
fn chunk_part(reports: &[FitnessReport]) -> Result<WorkflowOutput, WorkflowError> {
    let payload = serde_json::to_string(reports)
        .map_err(|error| WorkflowError::Permanent(format!("分块适应度报告编码失败: {error}")))?;
    Ok(WorkflowOutput {
        output_digest: repo_wiki::workflow::handler::sha256_hex(payload.as_bytes()),
        artifacts: vec![payload],
        metrics: vec![("chunk_reports".to_string(), reports.len() as f64)],
    })
}
