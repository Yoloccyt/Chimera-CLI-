//! 工作流 DAG 契约 — L5 领域工作流与共享 DAG 内核之间的 L0 类型边界（x-23 Task 8，关 C-05）
//!
//! 对应架构层: **L0 Contracts**（nexus-contracts；ADR-349 决策 2 的类型接缝——
//! L5 只做领域适配，通用内核下沉 nexus-compute，本契约是两侧唯一的类型接缝）
//! 对应任务: **x-23 Task 8**（L0 工作流契约与 `TaskKind::IoBound` 路由）
//!
//! # 设计约束
//! - **纯类型 + trait 声明，零运行时逻辑**：图校验（环/悬空边/重复 ID）与调度
//!   内核在共享 DAG 内核（x-23 Task 9，`nexus-compute::workflow`），本文件不实现运行时；
//! - **L0 纯度铁律**：仅 std（`future`/`pin`/`sync`/`time`/`collections`）+ serde/thiserror，
//!   零 Tokio 依赖——端口的异步面用 [`BoxFuture`] 表达（`spec::knowledge`
//!   端口 `Pin<Box<dyn Future>>` 同款形状的具名别名）;
//! - **类型形状以计划 §3.2 原文为权威**（评审修复轮 1 起逐字重建），不经语义锚点再发明;
//! - **消费者已兑现**（x-23 Task 10 台账翻转）：Task 9 共享 DAG 内核与
//!   Task 10 L5 handler + L10 装配（wiki 三命令 + evolve 评估编排）为
//!   计划内真实生产消费者；「无消费者不得保留」回滚条款已关闭。
//!
//! # 不变量
//! - [`WorkflowPort`] / [`WorkflowTask`] 均对象安全（组合根 `Arc<dyn WorkflowPort>`，
//!   x-23 Task 10），由契约测试编译断言锁定;
//! - [`WorkflowTask`] 双入口（`run_cpu` / `run_async`）默认拒绝语义：handler 只实现
//!   与其资源类别匹配的入口,另一入口默认返回 `Permanent` 拒绝——内核按
//!   `ResourceClass` 选路,选错即显式错误而非静默 panic;
//! - 指标/审计字段最简形态：`WorkflowOutput` 只回 digest/artifact ref/metrics,
//!   正文与向量不进契约（x-23 计划 Assumption 4：workflow audit 只存
//!   digest/artifact ref；不承诺跨进程自动 resume,重启遗留标记
//!   [`WorkflowRunState::Interrupted`]）。
//!
//! # LIVE 状态（x-23 Task 10 台账翻转）
//! 本契约的消费方已兑现：Task 9 共享 DAG 内核（`nexus-compute::workflow`）与
//! Task 10 L5 handler + L10 装配（`chimera wiki --ingest/--skills/<query>` 与
//! `chimera evolve` 评估编排，经组合根 `WorkflowPlane`）——「无消费者不得保留」
//! 回滚条款由上述生产流量关闭。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::event_payload::TaskPriority;

/// 端口/任务异步面统一 future 别名 — L0 零 Tokio 铁律的表达方式
///
/// `spec::knowledge` 端口以 `Pin<Box<dyn Future<Output = T> + Send + 'a>>`
/// 内联形状表达同一约束;此处按 x-23 计划 §3.2 具名为类型别名,端口与
/// 执行体两个 trait 共享同一形状。
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// DAG 模板标识 — 同一可复用工作流图定义的稳定 ID
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DagId(pub String);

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
pub struct NodeId(pub String);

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

/// 节点业务种类 — L5 领域 handler 清单（x-23 Task 10 的七个 handler 逐一对应）
///
/// 刻意封闭（L0 可扩展性台账默认 closed）：新增种类 = 新增变体，编译期强制
/// 装配侧评审，防止静默走默认分支造成种类语义漂移。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowKind {
    /// repo-wiki 条目摄取（单节点写路径，Task 10 `chimera wiki --ingest`）
    WikiIngest,
    /// repo-wiki 索引重建（写取消后的索引修复路径）
    WikiIndexRebuild,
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

/// 资源类别 — 节点的负载亲和，L5 适配层据此映射计算路由与内核选路
///
/// 五类语义（x-23 计划 §3.2 权威）：`Cpu`/`Io` 映射计算桥
/// （`Io` → `TaskKind::IoBound` → `DispatchPlan::Async`，x-23 Task 8 关 C-05）;
/// `DbRead`/`DbWrite` 映射 repo-wiki 写线程/只读连接边界（Task 1/2 契约）;
/// `Subprocess` 标记子进程负载（CI 评估等）。IO 不上 rayon 的对偶纪律
/// 由适配层映射保证。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceClass {
    /// 数据库读（repo-wiki 只读连接池路径）
    DbRead,
    /// 数据库写（repo-wiki 写线程路径,单写者纪律）
    DbWrite,
    /// CPU 计算密集 — 经计算桥阈值表判 Inline/Rayon
    Cpu,
    /// IO 密集（网络 / 磁盘 / LLM 调用）— 直投 tokio 结构化并发面
    Io,
    /// 子进程负载（沙箱/CI 命令等）
    Subprocess,
}

/// 资源预算 — 节点级有界执行约束（x-23 计划 §3.2 权威形状）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceBudget {
    /// 条目数上限
    pub max_items: usize,
    /// 字节数上限
    pub max_bytes: usize,
    /// 时长上限
    pub max_duration: Duration,
}

/// 节点重试策略 — 失败后的退避重试配置（x-23 计划 §3.2 权威形状）
///
/// WHY 不复用 `harness_spec::RetryPolicy`:该类型的退避模型是
/// `backoff_ms + exponential` 开关,与本契约的 `initial/max` 双界
/// Duration 模型不同名不同形——复用会以旧形状冒充新语义（评审 finding I11）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryPolicy {
    /// 最大尝试次数
    pub max_attempts: u32,
    /// 首次退避时长（指数退避起点）
    pub initial_backoff: Duration,
    /// 退避上限（封顶,防雪崩间隔失控）
    pub max_backoff: Duration,
}

/// 节点规格 — DAG 内单节点的声明面（x-23 计划 §3.2 权威形状）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeSpec {
    /// 节点 ID（图内唯一,唯一性校验在内核）
    pub id: NodeId,
    /// 业务种类（handlers 键控依据 + 路由映射）
    pub kind: WorkflowKind,
    /// 前驱依赖：全部依赖到达终态成功后本节点才可运行
    pub dependencies: Vec<NodeId>,
    /// 调度优先级（L0 既有 4 档任务优先级,单一真值源）
    pub priority: TaskPriority,
    /// 资源亲和（内核选路与计算桥映射依据）
    pub resource: ResourceClass,
    /// 节点级资源预算
    pub budget: ResourceBudget,
    /// 失败重试策略
    pub retry: RetryPolicy,
    /// 节点输入的 digest（审计只存 digest,正文经 `WorkflowSubmission.inputs` 传递）
    pub input_digest: String,
}

/// DAG 规格 — 有向无环工作流图的声明（结构校验在共享内核,本契约不实现）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DagSpec {
    /// DAG 模板标识
    pub id: DagId,
    /// 节点清单（可空 = 空图,语义归内核裁决）
    pub nodes: Vec<NodeSpec>,
}

/// 运行标识 — 单次工作流执行的唯一凭证（提交回执 / 取消 / 快照的关联键）
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkflowRunId(pub String);

impl WorkflowRunId {
    /// 由字符串构造（id 生成策略属端口实现细节,契约不裁决）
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

/// 运行状态机 — 单次运行的终态/非终端态（x-23 计划 §3.4）
///
/// `Partial` = 部分成功（fail-open 语义下的可交付终态,细节归内核裁决）;
/// `Interrupted` = 宿主重启遗留——不承诺跨进程自动 resume（x-23 计划
/// Assumption 4）,恢复策略由领域层裁决。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunState {
    /// 至少一个节点已派发且未全部终态
    Running,
    /// 全部节点终态且成功
    Succeeded,
    /// 部分成功（可交付终态,由内核语义裁决）
    Partial,
    /// 失败（错误归因见节点快照 error / 端口错误面）
    Failed,
    /// 调用方主动取消
    Cancelled,
    /// 宿主重启遗留标记
    Interrupted,
}

/// 节点状态机 — 单节点的调度终态集合（x-23 计划 §3.4）
///
/// `Ready` = 依赖全部就绪等待派发;`RetryWait` = 失败后退避等待下一次尝试。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowNodeState {
    /// 等待依赖（尚有前驱未成功）
    Pending,
    /// 依赖就绪,等待派发
    Ready,
    /// 已派发在执行
    Running,
    /// 失败后退避等待重试
    RetryWait,
    /// 执行成功
    Succeeded,
    /// 重试耗尽仍失败（错误摘要见 [`WorkflowNodeSnapshot::error`]）
    Failed,
    /// 因前驱失败而不再调度（fail-fast 传播终态）
    Skipped,
    /// 运行被取消（调用方取消或宿主关闭路径）
    Cancelled,
}

/// 节点快照 — 单节点运行期观测面（审计/遥测的最简载体）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowNodeSnapshot {
    /// 节点 ID
    pub node_id: NodeId,
    /// 节点终态/非终端态
    pub state: WorkflowNodeState,
    /// 已消耗尝试次数
    pub attempts: u32,
    /// 节点级错误摘要（纯文本,审计不回放结构化错误体）
    #[serde(default)]
    pub error: Option<String>,
}

/// 运行快照 — 单次运行的整体观测面（`WorkflowPort::snapshot` 回执）
///
/// 时间戳为 RFC 3339 字符串（`Option`,进行中无 finished_at）——
/// 契约不引 chrono 字段类型,时间格式化归端口实现（Serialize 边界裁决）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowSnapshot {
    /// 运行标识
    pub run_id: WorkflowRunId,
    /// 运行状态
    pub state: WorkflowRunState,
    /// 节点快照清单
    pub nodes: Vec<WorkflowNodeSnapshot>,
    /// 受理时刻（RFC 3339;未知为 None）
    pub started_at: Option<String>,
    /// 终局时刻（RFC 3339;未终局为 None）
    pub finished_at: Option<String>,
}

/// 节点执行上下文 — `WorkflowTask` 双入口的共享入参（x-23 计划 §3.2 权威形状）
///
/// `cancelled` 为内核→节点的共享取消旗标（内核置位,任务观测,poll 间协作式取消）;
/// `deadline` 为绝对时刻,任务自裁超时。故意不进 serde 面（Instant/AtomicBool
/// 无线型,Serialize 边界裁决）——本上下文只在单次执行的进程内传递。
#[derive(Debug, Clone)]
pub struct WorkflowContext {
    /// 协作式取消旗标（内核置位;任务在长循环中须回读）
    pub cancelled: Arc<AtomicBool>,
    /// 绝对截止时刻（任务超时自裁依据）
    pub deadline: Instant,
    /// 当前尝试序号（从 1 起;重试时递增）
    pub attempt: u32,
}

/// 节点执行产出 — `WorkflowTask` 双入口的共享出参（x-23 计划 §3.2 权威形状）
///
/// 审计只存 digest 与 artifact 引用,正文与向量不进契约（x-23 计划 Assumption 4）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowOutput {
    /// 产出内容的 digest
    pub output_digest: String,
    /// 产物引用清单（artifact ref,非正文）
    pub artifacts: Vec<String>,
    /// 领域指标键值对
    pub metrics: Vec<(String, f64)>,
}

/// 节点错误 — 工作流域错误的统一信封（thiserror 库层标准,§4.1）
///
/// 重试分类即错误分类（x-23 计划 §3.2 权威）:`Transient` 可按
/// [`RetryPolicy`] 退避重试;`Permanent` 立即终态;`DependencyFailed` 为
/// 前驱失败的传播形态（fail-fast 语义）。
#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
pub enum WorkflowError {
    /// 输入非法（形状/内容,附原因）
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// 运行被取消
    #[error("workflow cancelled")]
    Cancelled,
    /// 突破绝对截止时刻
    #[error("workflow deadline exceeded")]
    DeadlineExceeded,
    /// 瞬态失败（网络抖动/锁竞争等,可按 RetryPolicy 退避重试）
    #[error("transient failure: {0}")]
    Transient(String),
    /// 永久失败（语义错误/校验拒绝等,重试无意义）
    #[error("permanent failure: {0}")]
    Permanent(String),
    /// 前驱依赖失败传播（附来源节点/原因）
    #[error("dependency failed: {0}")]
    DependencyFailed(String),
}

/// 节点执行体 — 领域 handler 实现的单位（对象安全,x-23 Task 10 的七类 handler）
///
/// 双入口默认拒绝语义（x-23 计划 §3.2 权威）：handler 只实现与其资源类别
/// 匹配的入口（`ResourceClass::Cpu` → `run_cpu`,`Io`/`DbRead`/`DbWrite`/
/// `Subprocess` → `run_async`）;未提供实现的入口默认返回 `Permanent` 拒绝——
/// 内核按 `NodeSpec.resource` 选路,选错即显式错误而非静默落入错误执行面。
///
/// 默认实现内的异步面用 [`std::future::ready`] 表达（与 `async {}` 块语义
/// 等价的立即就绪 future;L0 纯度门禁 `async` 关键字,评审批准的等价改写）。
pub trait WorkflowTask: Send + Sync {
    /// 业务种类（`WorkflowSubmission.handlers` 的键控依据）
    fn kind(&self) -> WorkflowKind;

    /// CPU 入口 — 同步执行;默认拒绝（handler 未提供本入口实现）
    fn run_cpu(
        &self,
        _input: &[u8],
        _context: &WorkflowContext,
    ) -> Result<WorkflowOutput, WorkflowError> {
        Err(WorkflowError::Permanent(
            "task is not CPU-executable".into(),
        ))
    }

    /// 异步入口 — 内核 drop future 实现取消;默认拒绝（handler 未提供本入口实现）
    fn run_async<'a>(
        &'a self,
        _input: &'a [u8],
        _context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(std::future::ready(Err(WorkflowError::Permanent(
            "task is not async-executable".into(),
        ))))
    }
}

/// 工作流提交 — `WorkflowPort::submit` 的入参（x-23 计划 §3.2 权威形状）
///
/// 双键控：`inputs` 以 [`NodeId`] 键控节点输入正文（审计只留
/// [`NodeSpec::input_digest`],正文走本通道）;`handlers` 以 [`WorkflowKind`]
/// 键控执行体（一个 handler 实例可服务多个同 kind 节点）。
#[derive(Clone)]
pub struct WorkflowSubmission {
    /// DAG 声明
    pub spec: DagSpec,
    /// 节点输入正文（NodeId 键控;缺键节点由内核按空输入或拒绝裁决,语义归内核）
    pub inputs: HashMap<NodeId, Vec<u8>>,
    /// 执行体注册表（WorkflowKind 键控,Arc 只读共享所有权）
    pub handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>>,
}

impl std::fmt::Debug for WorkflowSubmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkflowSubmission")
            .field("spec", &self.spec)
            .field("inputs_len", &self.inputs.len())
            .field("handlers_len", &self.handlers.len())
            .finish()
    }
}

/// 工作流端口 — L5 领域工作流对共享 DAG 内核的提交/控制面（对象安全）
///
/// 组合根以 `Arc<dyn WorkflowPort>` 注入（x-23 Task 10）;实现由 L5 适配层
/// 持有（有界 RunRegistry:cancel/snapshot,x-23 Task 9 Step 5）。
/// 三方法全部返回 [`BoxFuture`]——L0 不引任何运行时,取消 = drop future。
pub trait WorkflowPort: Send + Sync {
    /// 提交 DAG 执行 — 受理成功即返回运行标识（执行异步推进）
    fn submit<'a>(
        &'a self,
        submission: WorkflowSubmission,
    ) -> BoxFuture<'a, Result<WorkflowRunId, WorkflowError>>;
    /// 请求取消运行（幂等;未知运行返回错误面）
    fn cancel<'a>(&'a self, run_id: WorkflowRunId) -> BoxFuture<'a, Result<(), WorkflowError>>;
    /// 读取运行快照（观测/审计入口）
    fn snapshot<'a>(
        &'a self,
        run_id: WorkflowRunId,
    ) -> BoxFuture<'a, Result<WorkflowSnapshot, WorkflowError>>;
}
