//! 工作流 DAG 契约 — L5 领域工作流与共享 DAG 内核之间的 L0 类型边界（x-23 Task 8，关 C-05）
//!
//! 对应架构层: **L0 Contracts**（nexus-contracts；ADR-349 决策 2 的类型接缝——
//! L5 只做领域适配，通用内核下沉 nexus-compute，本契约是两侧唯一的类型接缝）
//! 对应任务: **x-23 Task 8**（L0 工作流契约与 `TaskKind::IoBound` 路由）
//!
//! # 设计约束
//! - **纯类型 + trait 声明，零运行时逻辑**：图校验（环/悬空边/重复 ID）与调度
//!   内核在共享 DAG 内核（x-23 Task 9，`nexus-compute::workflow`），本文件不实现运行时；
//! - **L0 纯度铁律**：仅 std（`future`/`pin`/`sync`/`collections`）+ serde/thiserror，
//!   零 Tokio 依赖——端口的异步面用 `Pin<Box<dyn Future>>` 表达
//!   （`spec::knowledge` 端口先例：L0 只钉形状，不引运行时）;
//! - **`RetryPolicy` 复用不新定义**（Ω6-Reuse）：`spec::harness_spec::RetryPolicy`
//!   的字段语义（max_attempts/backoff_ms/exponential）已覆盖节点重试需求，
//!   避免 L0 出现同名双真值源;
//! - **契约提交后暂时零消费者**——Task 9（共享 DAG 内核）/ Task 10（L5 handler
//!   与装配）是计划内消费者，「无消费者不得保留」的回滚条款由它们兑现。
//!
//! # 不变量
//! - [`WorkflowPort`] / [`WorkflowTask`] 均对象安全（组合根 `Arc<dyn WorkflowPort>`，
//!   x-23 Task 10），由契约测试编译断言锁定;
//! - 指标/审计字段最简形态：snapshot 只带 attempts/elapsed_ms；审计正文与向量
//!   不进契约（x-23 计划 Assumption 4：workflow audit 只存 digest/artifact ref；
//!   不承诺跨进程自动 resume，重启遗留标记为 [`WorkflowRunState::Interrupted`]）。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::event_payload::TaskPriority;

/// 节点重试策略 — 复用 L0 既有契约（Ω6-Reuse，文件头「RetryPolicy 复用」节）
pub use crate::spec::harness_spec::RetryPolicy;

/// DAG 模板标识 — 同一可复用工作流图定义的稳定 ID
///
/// 与 [`WorkflowRunId`] 区分：本标识指向「图定义」，运行标识指向「一次执行」。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DagId(String);

impl DagId {
    /// 由字符串构造（领域侧保证唯一性，契约不做格式裁决）
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 取底层字符串视图
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for DagId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 节点标识 — DAG 内单节点的稳定 ID（图内唯一性由内核校验，x-23 Task 9）
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(String);

impl NodeId {
    /// 由字符串构造
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 取底层字符串视图
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for NodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 运行标识 — 单次工作流执行的唯一凭证（提交回执 / 取消 / 快照 / 等待的关联键）
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkflowRunId(String);

impl WorkflowRunId {
    /// 由字符串构造（id 生成策略属端口实现细节，契约不裁决）
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 取底层字符串视图
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for WorkflowRunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 节点业务种类 — L5 领域 handler 清单（x-23 Task 10 的六个 handler 逐一对应）
///
/// 刻意封闭（L0 可扩展性台账默认 closed）：新增种类 = 新增变体，编译期强制
/// 装配侧评审，防止静默走默认分支造成种类语义漂移。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowKind {
    /// repo-wiki 条目摄取（单节点写路径，Task 10 `chimera wiki --ingest`）
    WikiIngest,
    /// repo-wiki 知识检索
    WikiSearch,
    /// repo-wiki 技能并行加载（Task 10 `chimera wiki --skills`）
    SkillLoad,
    /// gsoe 进化 spec 形式化校验（仅 `r2_unfreeze` 写路径）
    SpecValidate,
    /// gsoe 候选 CI 评估
    CiEvaluate,
    /// gsoe 适应度评估
    FitnessEvaluate,
}

/// 资源类别 — 节点的负载亲和，L5 适配层据此映射计算路由
///
/// 语义对偶（ADR-349 决策 1）：CPU 类走计算池阈值切割（Inline/Rayon），
/// IO 类直投 tokio 结构化并发面（nexus-compute `TaskKind::IoBound` →
/// `DispatchPlan::Async`，x-23 Task 8 关 C-05）。IO 不上 rayon 的对偶纪律
/// 由适配层映射保证。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceClass {
    /// CPU 计算密集（默认）— 经计算桥阈值表判 Inline/Rayon
    Cpu,
    /// IO 密集（网络 / 磁盘 / LLM 调用）— 任意规模直投 Async 面
    Io,
}

/// 资源预算 — 单次运行的 DAG 级有界执行约束
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceBudget {
    /// 最大并发节点数（默认 8；共享内核的并发上限依据，x-23 Task 9）
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    /// 墙钟预算（ms）；`None` = 无期限（调用方自裁）
    #[serde(default)]
    pub wall_clock_ms: Option<u64>,
}

impl Default for ResourceBudget {
    fn default() -> Self {
        Self {
            max_concurrent: default_max_concurrent(),
            wall_clock_ms: None,
        }
    }
}

fn default_max_concurrent() -> usize {
    8
}

/// 节点规格 — DAG 内单节点的声明面
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeSpec {
    /// 节点 ID（图内唯一，唯一性校验在内核）
    pub id: NodeId,
    /// 业务种类（适配层据之绑定 handler 与路由）
    pub kind: WorkflowKind,
    /// 前驱依赖：全部依赖到达 `Succeeded` 后本节点才可运行
    #[serde(default)]
    pub deps: Vec<NodeId>,
    /// 资源亲和（路由映射依据）
    pub resource: ResourceClass,
    /// 失败重试策略（默认 [`RetryPolicy::default`]）
    #[serde(default)]
    pub retry: RetryPolicy,
}

/// DAG 规格 — 有向无环工作流图的声明（结构校验在共享内核，本契约不实现）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DagSpec {
    /// DAG 模板标识
    pub dag_id: DagId,
    /// 节点清单（可空 = 空图，内核按平凡成功处理或拒绝，语义归内核裁决）
    pub nodes: Vec<NodeSpec>,
    /// DAG 级资源预算
    #[serde(default)]
    pub budget: ResourceBudget,
    /// 整体优先级（默认 `Medium`；优先级裁决语义归调度侧）
    #[serde(default = "default_priority")]
    pub priority: TaskPriority,
}

fn default_priority() -> TaskPriority {
    TaskPriority::Medium
}

/// 运行状态机 — 单次运行的终端/非终端态（x-23 计划 §3.4 运行时 DAG 状态机契约面）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunState {
    /// 已受理未启动
    Pending,
    /// 至少一个节点已派发且未全部终态
    Running,
    /// 全部节点终态且成功
    Succeeded,
    /// 至少一个节点失败且重试耗尽（错误详情见 snapshot.error）
    Failed,
    /// 调用方主动取消
    Cancelled,
    /// 宿主重启遗留 — 不承诺跨进程自动 resume（x-23 计划 Assumption 4），
    /// 恢复/重跑策略由领域层裁决
    Interrupted,
}

/// 节点状态机 — 单节点的调度终态集合
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowNodeState {
    /// 等待依赖就绪
    Pending,
    /// 已派发在执行
    Running,
    /// 执行成功
    Succeeded,
    /// 重试耗尽仍失败（错误详情见 [`WorkflowNodeSnapshot::error`]）
    Failed,
    /// 运行被取消（调用方取消或宿主关闭路径）
    Cancelled,
    /// 因前驱失败而不再调度（fail-fast 传播终态）
    Skipped,
}

/// 节点错误 — 工作流域错误的统一信封（thiserror 库层标准，§4.1）
///
/// 变体保持纯数据（ID/String 载荷），serde 可往返——snapshot 内嵌错误
/// 随快照一并序列化，审计侧只读 digest 不回放正文（x-23 计划 Assumption 4）。
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum WorkflowError {
    /// DAG/提交形状非法（环、悬空边、重复 ID、tasks 与 nodes 长度不等）
    #[error("invalid dag: {0}")]
    InvalidDag(String),
    /// 错误路径引用了不存在的节点
    #[error("unknown node: {0}")]
    UnknownNode(NodeId),
    /// 运行标识未注册（已结束被回收或从不存在）
    #[error("unknown run: {0}")]
    UnknownRun(WorkflowRunId),
    /// 节点失败且重试耗尽（附节点原始错误摘要）
    #[error("node {0} failed: {1}")]
    NodeFailed(NodeId, String),
    /// 运行被取消
    #[error("run cancelled: {0}")]
    Cancelled(WorkflowRunId),
    /// 资源预算突破（并发/墙钟，附突破说明）
    #[error("budget exceeded: {0}")]
    BudgetExceeded(String),
    /// 端口实现内部错误（不可归因于 DAG 语义的兜底面）
    #[error("workflow port internal error: {0}")]
    Internal(String),
}

/// 节点快照 — 单节点运行期观测面（审计/遥测的最简载体）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowNodeSnapshot {
    /// 节点 ID
    pub node_id: NodeId,
    /// 节点终态/非终端态
    pub state: WorkflowNodeState,
    /// 已消耗尝试次数（从 1 起，含最终失败那次）
    pub attempts: u32,
    /// 节点级错误（仅 `Failed` 态填充）
    #[serde(default)]
    pub error: Option<WorkflowError>,
}

/// 运行快照 — 单次运行的整体观测面（`WorkflowPort::snapshot` 回执）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowSnapshot {
    /// 运行标识
    pub run_id: WorkflowRunId,
    /// 来源 DAG 模板标识
    pub dag_id: DagId,
    /// 运行状态
    pub state: WorkflowRunState,
    /// 节点快照清单
    pub nodes: Vec<WorkflowNodeSnapshot>,
    /// 自受理起累计墙钟（ms）
    pub elapsed_ms: u64,
    /// 运行级错误（仅 `Failed`/`Cancelled` 语义需要时填充）
    #[serde(default)]
    pub error: Option<WorkflowError>,
}

/// 节点执行上下文 — `WorkflowTask::run` 的入参（单次尝试的可见世界）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowContext {
    /// 所属运行
    pub run_id: WorkflowRunId,
    /// 本节点
    pub node_id: NodeId,
    /// 当前尝试序号（从 1 起；重试时递增）
    pub attempt: u32,
    /// 节点输入载荷（领域编码字节，契约不解释内容）
    pub input: Vec<u8>,
}

/// 节点执行产出 — `WorkflowTask::run` 的出参
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowOutput {
    /// 节点产出载荷（领域编码字节，契约不解释内容；审计只存 digest/ref）
    pub payload: Vec<u8>,
}

/// 节点执行体 — 领域 handler 实现的单位（对象安全，x-23 Task 10 的六类 handler）
///
/// 异步面用 `Pin<Box<dyn Future>>` 表达（L0 零 Tokio 铁律；`spec::knowledge`
/// 端口同款形状）：共享内核（Task 9）以 drop-future 实现取消，不引运行时类型。
pub trait WorkflowTask: Send + Sync {
    /// 业务种类（适配层校验与 DAG 节点声明一致）
    fn kind(&self) -> WorkflowKind;
    /// 资源亲和（路由映射依据）
    fn resource_class(&self) -> ResourceClass;
    /// 执行本节点的一次尝试
    fn run<'a>(
        &'a self,
        ctx: WorkflowContext,
    ) -> Pin<Box<dyn Future<Output = Result<WorkflowOutput, WorkflowError>> + Send + 'a>>;
}

/// 工作流提交 — `WorkflowPort::submit` 的入参（DAG 声明 + 节点执行体）
///
/// # 形状不变量
/// `tasks` 与 `dag.nodes` **按下标一一对应**（第 i 个执行体跑第 i 个节点）。
/// 长度不等由受理端口以 [`WorkflowError::InvalidDag`] 拒绝
/// （[`WorkflowSubmission::shape_error`] 为各端口实现共享的判定入口）。
#[derive(Clone)]
pub struct WorkflowSubmission {
    /// DAG 声明
    pub dag: DagSpec,
    /// 节点执行体清单（与 `dag.nodes` 等长，下标对齐）
    pub tasks: Vec<Arc<dyn WorkflowTask>>,
}

impl WorkflowSubmission {
    /// 构造提交（形状校验在受理侧，构造不设限）
    #[must_use]
    pub fn new(dag: DagSpec, tasks: Vec<Arc<dyn WorkflowTask>>) -> Self {
        Self { dag, tasks }
    }

    /// 形状校验 — tasks 与 nodes 长度对齐判定；`None` = 形状合法
    ///
    /// 仅受理「执行体清单与节点清单可对齐」这一前置，不做图结构校验
    /// （环/悬空边归共享内核，x-23 Task 9）。
    #[must_use]
    pub fn shape_error(&self) -> Option<WorkflowError> {
        if self.tasks.len() == self.dag.nodes.len() {
            None
        } else {
            Some(WorkflowError::InvalidDag(format!(
                "tasks/nodes 长度不等: {} tasks vs {} nodes",
                self.tasks.len(),
                self.dag.nodes.len()
            )))
        }
    }
}

impl std::fmt::Debug for WorkflowSubmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkflowSubmission")
            .field("dag", &self.dag)
            .field("tasks_len", &self.tasks.len())
            .finish()
    }
}

/// 工作流端口 — L5 领域工作流对共享 DAG 内核的提交/控制面（对象安全）
///
/// 组合根以 `Arc<dyn WorkflowPort>` 注入（x-23 Task 10）；实现由 L5 适配层
/// 持有（有界 RunRegistry：cancel/snapshot，x-23 Task 9 Step 5）。
/// 方法全同步返回或返回 boxed future——L0 不引任何运行时。
pub trait WorkflowPort: Send + Sync {
    /// 提交 DAG 执行 — 受理成功即返回运行标识（执行异步推进）；
    /// 形状非法返回 [`WorkflowError::InvalidDag`]
    fn submit(&self, submission: WorkflowSubmission) -> Result<WorkflowRunId, WorkflowError>;
    /// 请求取消运行（幂等；未知运行返回 [`WorkflowError::UnknownRun`]）
    fn cancel(&self, run_id: WorkflowRunId) -> Result<(), WorkflowError>;
    /// 读取运行快照（观测/审计入口）
    fn snapshot(&self, run_id: WorkflowRunId) -> Result<WorkflowSnapshot, WorkflowError>;
    /// 等待运行到达终态并回执最终快照（取消安全：future 被 drop 即脱钩）
    fn wait<'a>(
        &'a self,
        run_id: WorkflowRunId,
    ) -> Pin<Box<dyn Future<Output = Result<WorkflowSnapshot, WorkflowError>> + Send + 'a>>;
}
