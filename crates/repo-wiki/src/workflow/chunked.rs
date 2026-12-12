//! repo-wiki 工作流 CPU 节点分块执行体契约 —— W-V7 P5 SubTask 5.5
//!
//! 对应架构层:L5 Knowledge（repo-wiki::workflow 的执行面扩展）
//!
//! # WHY 必须由执行体显式 opt-in，适配层不得擅自切分
//! `WorkflowTask::run_cpu` 的入参是**不透明字节**：既有生产执行体把整体输入当作
//! 一个 JSON 数组解析（`gsoe-evolution` 的 `FitnessEvaluateTask` 解析
//! `Vec<GrpoRollout>`），「哪些条目属于第 N 块 / 块边界怎么切 / 块间是否有状态
//! 依赖」只有执行体自己知道。适配层若按字节偏移擅自切分，会把执行体的解析语义
//! 改坏——轻则解析失败，重则把一个完整条目劈成两半后仍然「成功」返回，静默产出
//! 错误结果。因此分块能力是**执行体显式注册**的，适配层只负责块间取消/超时裁决与
//! 计算桥路由。
//!
//! # WHY 不上提 L0
//! `WorkflowTask` 是 L0 契约（`nexus_contracts::workflow_contract`），且 L0 有
//! 「只减不增」的棘轮门；分块执行是 L5 的调度实现细节，上提会把实现策略泄漏进
//! 契约层、并让所有既有 `WorkflowTask` 实现被迫面对新方法。本层因此定义**本地**
//! trait，由 [`crate::workflow::WikiWorkflowPort::register_chunked_cpu_handler`]
//! 显式注册。
//!
//! # WHY 需要 `merge`
//! 块输出如何合成节点最终输出（`output_digest` 怎么算、artifact ref 怎么并、领域
//! 指标怎么聚合）同样只有执行体知道。适配层若臆造合并规则（例如把各块 digest 直接
//! 拼接），审计面的 `output_digest` 就会与「同一份工作单闭包跑出来的 digest」对不
//! 上——那是比「慢」更坏的静默语义漂移。

use nexus_contracts::workflow_contract::{
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput,
};

/// `cpu_chunk_size > 0` 但该 kind 未注册分块执行体时的 **fail-closed 拒绝**稳定前缀。
///
/// WHY 提常量而非内联字面量：测试与观测面按稳定前缀匹配；两处各写一份时，改写
/// 其中一处就会让「配了分块却没生效」这条告警在测试面与运行面分裂成两种归因。
///
/// WHY 必须拒绝而不是静默回退单闭包：静默回退会让「运维配了分块、实际一次都没
/// 分」在观测面上**完全不可见**——运行照常成功、指标照常为 0，没有任何信号能告诉
/// 调用方配置没生效。显式拒绝把配置错误变成一次可见的节点失败。
pub const CHUNKED_HANDLER_MISSING_PREFIX: &str = "cpu_chunk_size > 0 但该 kind 未注册分块执行体";

/// 分块执行体在第 0 块就返回 `Ok(None)`（即「一块都没有」）时的 fail-closed 文案。
///
/// WHY 不静默产出空结果：零块意味着执行体声明「无工作可做」，而节点仍会被记为
/// `Succeeded` 并带一个空 digest 落审计——把「执行体装配错了」伪装成「这次真的没
/// 活干」。显式 `Permanent` 让它无法静默通过。
pub const CHUNKED_NO_CHUNKS: &str = "chunked cpu task produced no chunks";

/// 分块 CPU 执行体 —— 显式 opt-in 的块级执行契约（L5 本地，不上提 L0）。
///
/// # 语义
/// - [`Self::kind`]：业务种类，与 `WorkflowSubmission.handlers` 同键；
/// - [`Self::run_chunk`]：执行第 `chunk_index` 块；`Ok(None)` = 已无更多块；
/// - [`Self::merge`]：把全部块输出合成为节点最终输出（见模块头「WHY 需要 merge」）。
///
/// # 对象安全
/// 三个方法均只收 `&self` 且返回具体类型，可经 `Arc<dyn ChunkedCpuTask>` 分发。
pub trait ChunkedCpuTask: Send + Sync {
    /// 业务种类（与 `WorkflowSubmission.handlers` 同键）。
    fn kind(&self) -> WorkflowKind;

    /// 执行第 `chunk_index` 块。
    ///
    /// # 参数
    /// - `input`：节点输入正文（**整体**，不由适配层切分——见模块头）；
    /// - `chunk_index`：从 0 起单调递增的块序号；
    /// - `chunk_size`：每块的工作单元上限（`WorkflowPortConfig::cpu_chunk_size`）；
    /// - `context`：L0 节点执行上下文（协作式取消旗标 + 绝对 deadline）。
    ///
    /// # 返回
    /// `Ok(Some(output))` = 本块产出；`Ok(None)` = 已无更多块（循环终止）。
    ///
    /// # 错误
    /// 任一块返回 `Err` 时适配层**立即上抛**，不再执行后续块（不吞、不继续）。
    fn run_chunk(
        &self,
        input: &[u8],
        chunk_index: usize,
        chunk_size: usize,
        context: &WorkflowContext,
    ) -> Result<Option<WorkflowOutput>, WorkflowError>;

    /// 汇总全部块输出为节点最终输出（适配层不臆造合并规则）。
    ///
    /// # 错误
    /// 合并失败按节点失败上抛。
    fn merge(&self, parts: Vec<WorkflowOutput>) -> Result<WorkflowOutput, WorkflowError>;
}
