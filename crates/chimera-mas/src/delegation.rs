//! 委托执行 — 多子任务并行委托、上下文隔离与 Runner 注入
//!
//! 本文件定义 MAS 子系统的委托执行类型:
//! - `AgentTask`: 任务 wrapper,包装 `nexus_contracts::domain::Task` 并扩展 MAS 特有字段
//! - `TaskComplexity`: 任务复杂度枚举(Simple/Medium/Complex/VeryComplex)
//! - `TaskResult`: 任务执行结果
//! - `DelegationExecutor`: 委托执行器,并行执行多个子任务
//!
//! ## ADR-026 决策 3: AgentTask wrapper(不修改核心类型)
//!
//! `AgentTask` 包装 `nexus_contracts::domain::Task`,扩展 MAS 特有字段(complexity / estimated_tokens /
//! parent_agent_id / delegation_depth 等),**不修改 `nexus_contracts::domain::Task` 的任何字段**
//! (遵守 §3.3.1 第 4 条领域类型稳定性)。
//!
//! ## ADR-026 决策 6: TaskComplexity → ThinkingMode 映射
//!
//! - `Simple` → `ThinkingMode::Fast`(快速响应)
//! - `Medium` → `ThinkingMode::Standard`(标准深度)
//! - `Complex` / `VeryComplex` → `ThinkingMode::Deep`(深度推理)

use crate::error::{MasError, Result};
use event_bus::EventBus;
use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use nexus_events::{EventMetadata, NexusEvent, TaskPriority};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tracing::{debug, warn};

/// 任务复杂度枚举 — 用于评估任务难度并映射到 ThinkingMode
///
/// ADR-026 决策 6: 通过 `From<TaskComplexity> for nexus_contracts::domain::ThinkingMode` 映射
/// (Task 7.4 实现,本文件占位不实现 From impl 以避免循环依赖)。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum TaskComplexity {
    /// 简单任务:快速响应,如查询、格式化(→ ThinkingMode::Fast)
    Simple,
    /// 中等任务:标准深度,如单文件修改、单元测试(→ ThinkingMode::Standard)
    Medium,
    /// 复杂任务:深度推理,如多文件重构、架构设计(→ ThinkingMode::Deep)
    Complex,
    /// 极复杂任务:超深度推理,如跨系统迁移、性能调优(→ ThinkingMode::Deep)
    VeryComplex,
}

// ============================================================
// Task 7.4: TaskComplexity → ThinkingMode 映射(GREEN 阶段)
// ============================================================

/// 任务复杂度到思考模式的映射 — ADR-026 决策 6
///
/// WHY 此 impl 放在 delegation.rs 而非 meta.rs:
/// - TaskComplexity 定义在 delegation.rs,遵循"为类型实现 trait 时,impl 与类型同模块"惯例
/// - 避免在 meta.rs 中 import TaskComplexity 造成模块间耦合
/// - nexus_contracts::domain::ThinkingMode 是 L1 Core 公共类型,可在任何上层 crate 实现 From
///
/// ## 映射规则(与 ADR-026 决策 6 + spec.md 一致)
///
/// | TaskComplexity | ThinkingMode | 适用场景 |
/// |----------------|--------------|----------|
/// | Simple         | Fast         | 查询、格式化等快速响应任务 |
/// | Medium         | Standard     | 单文件修改、单元测试等常规任务 |
/// | Complex        | Deep         | 多文件重构、架构设计等深度推理任务 |
/// | VeryComplex    | Deep         | 跨系统迁移、性能调优等超深度推理任务 |
///
/// ## 设计权衡
///
/// `Complex` 与 `VeryComplex` 均映射到 `Deep`,因为 nexus_contracts::domain::ThinkingMode
/// 仅有三级(Fast/Standard/Deep,ADR-026 决策 6 不新建 Max)。
/// VeryComplex 与 Complex 的区别在 `estimated_tokens` / `acceptable_latency`
/// 等 AgentTask 字段中体现,而非 ThinkingMode。
impl From<TaskComplexity> for nexus_contracts::domain::ThinkingMode {
    fn from(complexity: TaskComplexity) -> Self {
        match complexity {
            TaskComplexity::Simple => Self::Fast,
            TaskComplexity::Medium => Self::Standard,
            TaskComplexity::Complex | TaskComplexity::VeryComplex => Self::Deep,
        }
    }
}

/// 任务质量等级 — 定义可接受的结果质量
///
/// 用于 DelegationExecutor 决定是否需要重试或专家咨询。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum QualityLevel {
    /// 草稿质量:可包含错误,用于初步探索
    Draft,
    /// 标准质量:满足基本要求,可用于生产
    Standard,
    /// 高质量:经过验证,可用于关键路径
    High,
    /// 生产质量:经过完整测试与审查
    Production,
}

/// Agent 任务 wrapper — 包装 nexus_contracts::domain::Task 并扩展 MAS 特有字段
///
/// ADR-026 决策 3: **不修改 nexus_contracts::domain::Task**,通过 wrapper 模式扩展字段。
/// `inner` 字段持有原始 Task,MAS 特有字段在 wrapper 层。
///
/// ## trait 派生
///
/// - `Clone` / `Debug`: 标准调试与复制
/// - `Serialize` / `Deserialize`: serde 序列化(JSON + MessagePack,ADR-004)
/// - `PartialEq`: 字段级相等性比较(依赖 `nexus_contracts::domain::Task: PartialEq`)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentTask {
    /// 内部包装的 nexus_contracts::domain::Task(不修改,§3.3.1 第 4 条领域类型稳定性)
    pub inner: nexus_contracts::domain::Task,
    /// 任务复杂度(用于映射 ThinkingMode + 决定委托深度)
    pub complexity: TaskComplexity,
    /// 预估 Token 消耗(用于预算分配)
    pub estimated_tokens: usize,
    /// 可接受延迟(超时将触发 MasError::TaskTimeout)
    pub acceptable_latency: Duration,
    /// 质量要求(决定是否需要重试或专家咨询)
    pub quality_requirement: QualityLevel,
    /// 任务调度优先级(§8 调度一等公民,ADR-027 决策 4)
    ///
    /// WHY 复用 `event_bus::TaskPriority`(L1)而非新建:§2.2 依赖铁律,
    /// 轻量枚举下沉 L1 供 L9 向下复用;`new()` 默认 `Medium`,可经
    /// `with_priority()` builder 覆盖。
    pub priority: TaskPriority,
    /// 委托方 Agent ID(None 表示由 RootOrchestrator 直接发起)
    pub parent_agent_id: Option<String>,
    /// 委托深度(0=RootOrchestrator 直接执行,1=MainAgent 委托,...)
    pub delegation_depth: usize,
    /// 关联的 Quest ID(可选,协调度量接线闭环)
    ///
    /// WHY 新增:`DelegationCompleted` 事件需携带 quest_id 供 quest-engine
    /// 按 Quest 归因委托开销(delegation_overhead_ms)。调用方通过
    /// `with_quest()` 设置;未设置时事件 quest_id 为 None,无法归因仅记日志。
    /// `#[serde(default)]` 保证旧序列化数据(无此字段)反序列化兼容。
    #[serde(default)]
    pub quest_id: Option<String>,
    /// 委托前经 GEA 门控激活的专家 ID 列表(E01..E08,M12 / ADR-185 D1)
    ///
    /// WHY 新增:orchestrator 委托决策点激活的 Top-K 专家须随任务传递到执行层,
    /// 任务完成后由 DelegationExecutor 按此清单回填 gea 能力画像
    /// (record_expert_outcome → confidence 加权门控,Ω-Evolve 闭环)。
    /// 空 Vec = 未接线 gea 或未激活任何专家,执行层跳过回填(零行为变化)。
    /// `#[serde(default)]` 保证旧序列化数据(无此字段)反序列化兼容。
    #[serde(default)]
    pub activated_experts: Vec<String>,
}

impl AgentTask {
    /// 创建新的 AgentTask wrapper(5 参数完整构造)
    ///
    /// ADR-026 决策 3: 包装 nexus_contracts::domain::Task,不修改核心类型。
    /// `parent_agent_id` 和 `delegation_depth` 使用默认值(None / 0),
    /// 如需设置请用 `with_parent()` / `with_depth()` builder 方法。
    ///
    /// ## 参数
    /// - `task`: 原始 nexus_contracts::domain::Task(不修改,§3.3.1 第 4 条领域类型稳定性)
    /// - `complexity`: 任务复杂度(用于映射 ThinkingMode + 决定委托深度)
    /// - `estimated_tokens`: 预估 Token 消耗(用于预算分配)
    /// - `acceptable_latency`: 可接受延迟(std::time::Duration,超时触发 MasError::TaskTimeout)
    /// - `quality_requirement`: 质量要求(决定是否需要重试或专家咨询)
    ///
    /// ## 复用 Task 7.4
    ///
    /// `complexity` 可通过 `From<TaskComplexity> for ThinkingMode` 转换为思考模式
    /// (Task 7.4 已实现,见本文件上方 impl 块)。
    pub fn new(
        task: nexus_contracts::domain::Task,
        complexity: TaskComplexity,
        estimated_tokens: usize,
        acceptable_latency: Duration,
        quality_requirement: QualityLevel,
    ) -> Self {
        Self {
            inner: task,
            complexity,
            estimated_tokens,
            acceptable_latency,
            quality_requirement,
            // WHY 默认 Medium:多数任务为常规优先级;Critical/High/Low 经
            // with_priority() 显式设置,保持 new() 5 参数签名不变(非破坏性)。
            priority: TaskPriority::Medium,
            // 默认值:RootOrchestrator 直接发起,深度 0,无 Quest 关联
            parent_agent_id: None,
            delegation_depth: 0,
            quest_id: None,
            // 默认空:未接线 gea 或未激活专家(执行层回填跳过)
            activated_experts: Vec::new(),
        }
    }

    /// 设置委托方 Agent ID(builder 模式)
    ///
    /// ## 参数
    /// - `parent_id`: 委托方 Agent ID
    ///
    /// ## 示例
    ///
    /// ```no_run
    /// use chimera_mas::prelude::*;
    /// use nexus_contracts::{Task, TaskStatus};
    /// use std::time::Duration;
    ///
    /// let task = Task {
    ///     task_id: "t-1".into(),
    ///     description: "示例".into(),
    ///     status: TaskStatus::Pending,
    ///     dependencies: vec![],
    /// };
    /// let agent_task = AgentTask::new(
    ///     task,
    ///     TaskComplexity::Medium,
    ///     1000,
    ///     Duration::from_secs(60),
    ///     QualityLevel::Standard,
    /// )
    /// .with_parent("main-agent-1");
    /// ```
    pub fn with_parent(mut self, parent_id: impl Into<String>) -> Self {
        self.parent_agent_id = Some(parent_id.into());
        self
    }

    /// 设置委托深度(builder 模式)
    ///
    /// ## 参数
    /// - `depth`: 委托深度(0=RootOrchestrator 直接执行,1=MainAgent 委托,...)
    pub fn with_depth(mut self, depth: usize) -> Self {
        self.delegation_depth = depth;
        self
    }

    /// 设置关联的 Quest ID(builder 模式,协调度量接线闭环)
    ///
    /// 设置后,本批委托完成时 `DelegationCompleted` 事件携带此 quest_id,
    /// quest-engine 据此将委托开销归因到对应 Quest 的协调成本样本。
    ///
    /// ## 参数
    /// - `quest_id`: 关联的 Quest ID
    pub fn with_quest(mut self, quest_id: impl Into<String>) -> Self {
        self.quest_id = Some(quest_id.into());
        self
    }

    /// 设置任务调度优先级(builder 模式)— §8 调度一等公民
    ///
    /// ## 参数
    /// - `priority`: 任务优先级(Low/Medium/High/Critical)
    ///
    /// ## 示例
    ///
    /// ```no_run
    /// use chimera_mas::prelude::*;
    /// use event_bus::TaskPriority;
    /// use nexus_contracts::{Task, TaskStatus};
    /// use std::time::Duration;
    ///
    /// let task = Task {
    ///     task_id: "t-1".into(),
    ///     description: "示例".into(),
    ///     status: TaskStatus::Pending,
    ///     dependencies: vec![],
    /// };
    /// let agent_task = AgentTask::new(
    ///     task,
    ///     TaskComplexity::Medium,
    ///     1000,
    ///     Duration::from_secs(60),
    ///     QualityLevel::Standard,
    /// )
    /// .with_priority(TaskPriority::Critical);
    /// ```
    pub fn with_priority(mut self, priority: TaskPriority) -> Self {
        self.priority = priority;
        self
    }

    /// 设置委托前 GEA 激活的专家清单(builder 模式,M12 / ADR-185 D1)
    ///
    /// 通常由 `RootOrchestrator::delegate` 在委托决策点自动盖章,调用方无需
    /// 手动设置;本 builder 供测试与高级调用方(绕过 orchestrator 直接走
    /// DelegationExecutor 的路径)显式注入。空清单 = 执行层不做 gea 回填。
    ///
    /// ## 参数
    /// - `expert_ids`: 激活专家 ID 列表(E01..E08 或自定义专家)
    pub fn with_activated_experts(mut self, expert_ids: Vec<String>) -> Self {
        self.activated_experts = expert_ids;
        self
    }
}

/// 任务执行结果 — 子任务完成后返回
///
/// 用于 DelegationExecutor 聚集多个子任务结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResult {
    /// 关联的任务 ID
    pub task_id: String,
    /// 执行是否成功
    pub success: bool,
    /// 结果摘要(成功时为输出概要,失败时为错误信息)
    pub summary: String,
    /// 实际消耗 Token 数
    pub tokens_used: usize,
    /// 实际执行时长
    pub duration: Duration,
    /// 执行 Agent ID
    pub agent_id: String,
}

impl TaskResult {
    /// 创建成功结果
    pub fn success(
        task_id: impl Into<String>,
        agent_id: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            task_id: task_id.into(),
            success: true,
            summary: summary.into(),
            tokens_used: 0,
            duration: Duration::ZERO,
            agent_id: agent_id.into(),
        }
    }

    /// 创建失败结果
    pub fn failure(
        task_id: impl Into<String>,
        agent_id: impl Into<String>,
        error: impl Into<String>,
    ) -> Self {
        Self {
            task_id: task_id.into(),
            success: false,
            summary: error.into(),
            tokens_used: 0,
            duration: Duration::ZERO,
            agent_id: agent_id.into(),
        }
    }
}

/// 任务执行器 — 单个 AgentTask 的执行闭包类型(注入实际执行逻辑)
///
/// 解耦“并行调度/超时/事件发布”(DelegationExecutor 职责)与“任务执行”
/// (实际 Agent / LLM 调用)。闭包接收 `AgentTask`,返回 `Result<摘要, 错误>`。
///
/// WHY `Arc<dyn Fn ... + Send + Sync>`:
/// - `Send + Sync`:DelegationExecutor 可跨线程共享,闭包需线程安全
/// - `Arc`:每个 `tokio::spawn` 的子任务 `Arc::clone` 一份,廉价引用计数
/// - `BoxFuture<'static>`:spawn 的 future 需 `'static` 以脱离借用(§4.1)
pub type TaskRunner =
    Arc<dyn Fn(AgentTask) -> BoxFuture<'static, std::result::Result<String, String>> + Send + Sync>;

/// 显式 Agent 执行端口 — 生产宿主注入真实执行器，测试可注入受控实现。
pub trait AgentRunner: Send + Sync {
    /// 执行单个子任务并返回摘要或错误文本。
    fn run(&self, task: AgentTask) -> BoxFuture<'static, std::result::Result<String, String>>;
}

struct FnTaskRunner(TaskRunner);

impl AgentRunner for FnTaskRunner {
    fn run(&self, task: AgentTask) -> BoxFuture<'static, std::result::Result<String, String>> {
        (self.0)(task)
    }
}

/// 委托执行器 — 并行执行多个子任务并聚集结果
///
/// ADR-026 决策 5: 用 `tokio::time::timeout` 包装超时(零孤儿调用,§6.1 红线)。
/// §4.1 规范: 并发收集用 `FuturesUnordered`(不用 `join_all`)。
/// §6.2 红线: 子任务失败/超时发布 `AgentTaskFailed`(Critical 级,走 mpsc 双通道)。
///
/// ## 超时决策(SubTask 13.4 + 13.5)
///
/// - 子任务 `acceptable_latency > 0` → `min(acceptable_latency, default_timeout)`
///   (子任务可自定义更短超时,但不超过框架上限)
/// - 子任务 `acceptable_latency == 0` → 回退到 `default_timeout`
/// - 超时使用 `std::time::Duration`(非 `chrono::Duration`,SubTask 13.5)
///
/// ## 示例
///
/// ```no_run
/// use chimera_mas::prelude::*;
/// use event_bus::EventBus;
/// use std::time::Duration;
///
/// let bus = EventBus::new();
/// let executor = DelegationExecutor::new(bus, Duration::from_secs(60));
/// // let results = executor.execute_delegation("parent-1", sub_tasks).await?;
/// ```
pub struct DelegationExecutor {
    /// 事件总线(发布 AgentTaskCompleted / AgentTaskFailed)
    event_bus: EventBus,
    /// 默认超时(子任务 acceptable_latency 为 0 时回退使用)
    default_timeout: Duration,
    /// 任务执行端口(注入实际执行逻辑；None 表示未配置，执行时返回 RunnerNotConfigured)
    task_runner: Option<Arc<dyn AgentRunner>>,
    /// 批次最大在飞子任务数（Phase 5；默认 8，钳到 ≥1）
    max_concurrency: usize,
    /// GEA 门控激活器句柄(M12 / ADR-185 D1;None = 未接线,回填跳过)
    ///
    /// WHY Option:DelegationExecutor 可独立使用(不经 orchestrator 委托路径),
    /// 未接线时行为与接线前完全一致(零行为变化);
    /// 接线后任务完成时按 `AgentTask.activated_experts` 逐专家回填
    /// gea 能力画像(record_expert_outcome → confidence 影响后续激活)。
    gea: Option<Arc<gea_activator::GeaActivator>>,
}

impl DelegationExecutor {
    /// 创建新的委托执行器(使用默认成功 runner)
    ///
    /// 兼容旧调用方：默认 runner 总是返回 `Ok("default-{task_id}")`。
    /// 生产路径必须使用 [`Self::with_required_runner`] 注入显式 `AgentRunner`；
    /// 该默认 mock 路径仅保留一个发布周期，随后移除。
    ///
    /// ## 参数
    /// - `event_bus`: 事件总线(发布 AgentTaskCompleted / AgentTaskFailed)
    /// - `default_timeout`: 默认超时(子任务 acceptable_latency 为 0 时回退使用)
    pub fn new(event_bus: EventBus, default_timeout: Duration) -> Self {
        Self {
            event_bus,
            default_timeout,
            task_runner: Some(Arc::new(FnTaskRunner(default_task_runner()))),
            // 进程级默认上限（`CHIMERA_DELEGATION_MAX_CONCURRENT` 覆盖，启动期一次读取）；
            // `with_max_concurrency` 可对单个执行器显式收窄（本 Spec Phase 5 契约）。
            max_concurrency: delegation_max_concurrent(),
            gea: None,
        }
    }

    /// 创建未配置执行端口的委托执行器；任何执行调用返回 `RunnerNotConfigured`。
    pub fn unconfigured(event_bus: EventBus, default_timeout: Duration) -> Self {
        Self {
            event_bus,
            default_timeout,
            task_runner: None,
            max_concurrency: delegation_max_concurrent(),
            gea: None,
        }
    }

    /// 创建新的委托执行器(注入自定义 TaskRunner)
    ///
    /// ## 参数
    /// - `event_bus`: 事件总线
    /// - `default_timeout`: 默认超时
    /// - `task_runner`: 任务执行闭包(注入实际执行逻辑)
    ///
    /// ## WHY 注入模式
    ///
    /// spec 原描述 `new(event_bus, default_timeout)` 签名无法测试失败/超时场景。
    /// 通过 `with_runner` 注入闭包,测试可控制子任务的成功/失败/超时行为,
    /// 验证聚集与事件发布逻辑,无需依赖真实 Agent / LLM 调用。
    pub fn with_runner(
        event_bus: EventBus,
        default_timeout: Duration,
        task_runner: TaskRunner,
    ) -> Self {
        Self::with_required_runner(
            event_bus,
            default_timeout,
            Arc::new(FnTaskRunner(task_runner)),
        )
    }

    /// 显式注入 `AgentRunner` 端口（生产路径推荐入口）。
    pub fn with_required_runner(
        event_bus: EventBus,
        default_timeout: Duration,
        task_runner: Arc<dyn AgentRunner>,
    ) -> Self {
        Self {
            event_bus,
            default_timeout,
            task_runner: Some(task_runner),
            max_concurrency: delegation_max_concurrent(),
            gea: None,
        }
    }

    /// 设置批次最大在飞子任务数（Phase 5）— 0 视为 1。
    #[must_use]
    pub fn with_max_concurrency(mut self, max_concurrency: usize) -> Self {
        self.max_concurrency = max_concurrency.max(1);
        self
    }

    /// 接线 GEA 门控激活器(builder 模式,M12 / ADR-185 D1)
    ///
    /// 接线后,每个子任务完成时按 `AgentTask.activated_experts`(orchestrator
    /// 委托决策点盖章)逐专家调用 `GeaActivator::record_expert_outcome`,
    /// 闭合"激活 → 执行 → 反馈 → confidence 加权门控"的 Ω-Evolve 能力画像闭环。
    /// 未接线(without gea)时执行语义与接线前完全一致(additive 零行为变化)。
    ///
    /// ## 参数
    /// - `gea`: 共享激活器句柄(Arc,与 orchestrator / 组合根同一实例)
    pub fn with_gea(mut self, gea: Arc<gea_activator::GeaActivator>) -> Self {
        self.gea = Some(gea);
        self
    }

    /// 返回 GEA 激活器句柄(未接线返回 None;测试与可观测性探针用)
    pub fn gea(&self) -> Option<&Arc<gea_activator::GeaActivator>> {
        self.gea.as_ref()
    }

    /// 获取默认超时
    pub fn default_timeout(&self) -> Duration {
        self.default_timeout
    }

    /// 获取事件总线引用
    pub fn event_bus(&self) -> &EventBus {
        &self.event_bus
    }

    /// 执行委托 — 并行执行多个子任务并聚集结果
    ///
    /// ## 参数
    /// - `parent_id`: 委托方 Agent ID(用于派生子任务 agent_id + 事件 `to` 字段)
    /// - `sub_tasks`: 子任务列表
    ///
    /// ## 返回
    /// - `Ok(Vec<TaskResult>)`: 所有子任务执行结果(成功/失败均包含,超时转为失败)
    /// - `Err(MasError::DelegationFailed)`: 委托执行框架错误(spawn JoinError)
    ///
    /// ## 设计约束(§4.1 + §6.1 + §6.2 红线)
    ///
    /// - 使用 `FuturesUnordered`(不用 `join_all`,§4.1)
    /// - 每个子任务通过 `tokio::time::timeout` 包装超时(零孤儿,§6.1)
    /// - 不持锁跨 `.await`(§6.2 红线,本模块无锁,天然满足)
    /// - 子任务完成发布 `NexusEvent::AgentTaskCompleted`(Normal 级)
    /// - 子任务失败/超时发布 `NexusEvent::AgentTaskFailed`(Critical 级,走 mpsc 双通道)
    ///
    /// ## 超时决策(SubTask 13.4 + 13.5)
    ///
    /// - 子任务 `acceptable_latency > 0` → `min(acceptable_latency, default_timeout)`
    ///   (子任务可自定义更短超时,但不超过框架上限)
    /// - 子任务 `acceptable_latency == 0` → 回退到 `default_timeout`
    /// - 超时使用 `std::time::Duration`(非 `chrono::Duration`,SubTask 13.5)
    pub async fn execute_delegation(
        &self,
        parent_id: &str,
        sub_tasks: Vec<AgentTask>,
    ) -> Result<Vec<TaskResult>> {
        // M4 去重复:与 execute_batch_delegation 共用 run_delegation_batch,
        // 仅 agent_id 中缀(::sub::)与 JoinError 文案前缀参数化
        self.run_delegation_batch(parent_id, sub_tasks, "sub", "子任务")
            .await
    }

    /// 批量执行委托 — 切块后的子任务批量并行执行(Task 16 §16.9)
    ///
    /// 与 `execute_delegation` 的语义区别:
    /// - `execute_delegation`: 通用委托执行(子任务未切块,来自 RootOrchestrator::delegate)
    /// - `execute_batch_delegation`: 接收 `TaskChunker::chunk` 切块后的 chunks,
    ///   agent_id 后缀 `::batch::` 标识批量切块路径,便于审计追溯
    ///
    /// # 设计约束
    ///
    /// - **保留 `execute_delegation` 语义不变**(非破坏性扩展)
    /// - **复用 `execute_single_task`**(零代码重复,与 `BatchExecutor::execute_batch`
    ///   代码相似但解耦,后者独立实现以支持 `metadata.source` 差异化)
    /// - **零孤儿包装**: `tokio::time::timeout` + `FuturesUnordered`(§6.1 + §4.1)
    /// - **Critical 事件走 mpsc**: `AgentTaskFailed` 经 `publish_critical`(§6.2 红线)
    ///
    /// # 参数
    ///
    /// - `parent_id`: 委托方 Agent ID
    /// - `chunks`: `TaskChunker::chunk` 产生的切块子任务列表
    ///
    /// # 返回
    ///
    /// - `Ok(Vec<TaskResult>)`: 各块执行结果(成功/失败均包含,超时转为失败)
    /// - `Err(MasError::DelegationFailed)`: 委托执行框架错误(spawn JoinError)
    ///
    /// # 示例
    ///
    /// ```no_run
    /// use chimera_mas::prelude::*;
    /// use event_bus::EventBus;
    /// use std::time::Duration;
    ///
    /// # async fn example(parent_id: &str, chunks: Vec<AgentTask>) -> chimera_mas::Result<Vec<TaskResult>> {
    /// let executor = DelegationExecutor::new(EventBus::new(), Duration::from_secs(60));
    /// executor.execute_batch_delegation(parent_id, chunks).await
    /// # }
    /// ```
    pub async fn execute_batch_delegation(
        &self,
        parent_id: &str,
        chunks: Vec<AgentTask>,
    ) -> Result<Vec<TaskResult>> {
        // M4 去重复:与 execute_delegation 共用 run_delegation_batch。
        // WHY agent_id 中缀 "batch":与 ::sub:: 区分,便于审计追溯区分
        // 批量切块与普通委托;不依赖 BatchExecutor(事件 source 不同,两者解耦)。
        self.run_delegation_batch(parent_id, chunks, "batch", "批量委托")
            .await
    }

    /// 委托批次执行内核(M4 去重复:execute_delegation / execute_batch_delegation 共用)
    ///
    /// 两个公开入口此前主体高度重复(仅 agent_id 后缀与日志文案差异),
    /// 抽为私有内核后公开 API 签名与行为完全不变(零破坏)。
    ///
    /// # 流程(与原两方法逐行等价)
    /// 1. 空列表早退(避免无意义 spawn 与零样本事件)
    /// 2. 批次 wall-clock 计时 + quest_id 归因(协调度量接线闭环)
    /// 3. 每任务 tokio::spawn + FuturesUnordered 流式收集(§4.1)
    /// 4. 汇聚完成后发布 DelegationCompleted 观测事件
    ///
    /// # 参数
    /// - `agent_id_infix`:agent_id 中缀("sub" 普通委托 / "batch" 切块批量),
    ///   拼为 `{parent_id}::{infix}::{task_id}`,供审计追溯区分来源
    /// - `err_label`:JoinError 日志/错误文案前缀(保持与原两方法一致)
    ///
    /// # 取消语义核对(ADR-333 D4)
    ///
    /// 自管超时的取消路径无孤儿/资源泄漏:timeout 触发即 drop runner future,
    /// 但 spawn 任务本身仍以「超时失败」TaskResult 收尾——JoinHandle 必经
    /// `FuturesUnordered` 收集循环,不存在 detached task;Semaphore 许可
    /// `_permit` 随 `execute_single_task` 返回按作用域释放(成功/失败/超时
    /// 三条终态路径全覆盖)。调用方整体取消(丢弃本 future)时,在飞 spawn
    /// 任务因各自持有独立有效超时而必然终止(≤ 4× default_timeout),
    /// 事件照常发布,与 §6.1「零孤儿」口径一致。
    async fn run_delegation_batch(
        &self,
        parent_id: &str,
        tasks: Vec<AgentTask>,
        agent_id_infix: &str,
        err_label: &str,
    ) -> Result<Vec<TaskResult>> {
        let runner = self
            .task_runner
            .as_ref()
            .ok_or(MasError::RunnerNotConfigured)?;
        // 空任务列表直接返回空 Vec(避免无意义的 spawn 与零样本事件)
        if tasks.is_empty() {
            return Ok(Vec::new());
        }

        // 协调度量接线闭环:批次 wall-clock 计时起点。
        // WHY wall-clock 而非各子任务 duration 求和:子任务并行执行,
        // 求和会重复计费;wall-clock 才是委托对 Quest 生命周期的真实开销。
        let batch_start = std::time::Instant::now();
        // 取首个携带 quest_id 的子任务作为批次归因(同批子任务属同一 Quest)
        let quest_id = tasks.iter().find_map(|t| t.quest_id.clone());
        let sub_task_count = tasks.len() as u32;

        // 并行 spawn 每个子任务,用 FuturesUnordered 收集结果
        // WHY FuturesUnordered:§4.1 规范,优于 join_all,支持流式结果收集
        //
        // R11 W5a(ADR-295 D8):数据面扇出上限——原实现「任务数即并发数」,
        // fanout 64 的批次 = 64 路同时执行,与 mas-sched 控制面配额互不贯通。
        // 上限语义澄清(ADR-295 D8):数据面执行扇出 ≠ 控制面认领配额
        // (mas-sched max_concurrent=4 管的是 claim/lease 准入),不强行贯通;
        // 默认 8 对齐 PlanRunner DEFAULT_CONCURRENCY / tool BatchLimits 家族。
        // 许可在 spawn 的任务体内获取(而非 spawn 前):spawn 循环保持廉价,
        // 排队任务只持闭包不占执行槽;任务完成即释放,后续任务顶上。
        //
        // Phase 5:每个 poll 单元携带 task_id/agent_id —— JoinError 也能合成一条
        // 失败结果,不丢弃批次内其余已完成结果。
        let max_concurrent = self.max_concurrency;
        let permits = Arc::new(Semaphore::new(max_concurrent));
        debug!(
            fanout = sub_task_count,
            max_concurrent, "委托批次数据面并发上限(ADR-295 D8)"
        );
        let mut futures = FuturesUnordered::new();

        for task in tasks {
            let runner = Arc::clone(runner);
            let bus = self.event_bus.clone();
            let gea = self.gea.clone();
            let timeout = effective_timeout(&task, self.default_timeout);
            let task_id = task.inner.task_id.clone();
            let agent_id = format!("{parent_id}::{agent_id_infix}::{task_id}");
            let parent_id_owned = parent_id.to_string();
            let batch_permits = Arc::clone(&permits);
            let join_agent_id = agent_id.clone();

            let handle = tokio::spawn(async move {
                // 许可在任务体内获取:超限任务在此排队,不占执行槽
                let _permit = batch_permits.acquire_owned().await;
                execute_single_task(task, runner, bus, gea, timeout, agent_id, parent_id_owned)
                    .await
            });
            futures.push(async move {
                let join_result = handle.await;
                (task_id, join_agent_id, join_result)
            });
        }

        // 流式收集所有子任务结果（单个 JoinError 不丢弃其余已完成结果）。
        let mut results = Vec::with_capacity(futures.len());
        while let Some((task_id, agent_id, join_result)) = futures.next().await {
            match join_result {
                Ok(task_result) => results.push(task_result),
                Err(join_err) => {
                    warn!(error = %join_err, task_id = %task_id, "{err_label}子任务 JoinHandle 异常");
                    results.push(TaskResult::failure(
                        task_id,
                        agent_id,
                        format!("{err_label} spawn 异常: {join_err}"),
                    ));
                }
            }
        }

        // 协调度量接线闭环:汇聚完成后发布 DelegationCompleted 观测事件
        self.publish_delegation_completed(
            parent_id,
            quest_id,
            batch_start,
            sub_task_count,
            &results,
        )
        .await;

        Ok(results)
    }

    /// 发布 DelegationCompleted 观测事件(协调度量接线闭环)
    ///
    /// WHY Normal 级 + 失败不传播:这是只读开销观测事件,丢失仅影响单次
    /// 度量样本(quest-engine 侧 delegation_overhead_ms 保持 None),
    /// 不影响委托结果返回。发布失败仅记 warn 日志。
    async fn publish_delegation_completed(
        &self,
        parent_id: &str,
        quest_id: Option<String>,
        batch_start: std::time::Instant,
        sub_task_count: u32,
        results: &[TaskResult],
    ) {
        let total_overhead_ms = batch_start.elapsed().as_secs_f64() * 1000.0;
        let success_count = results.iter().filter(|r| r.success).count() as u32;
        let event = NexusEvent::DelegationCompleted {
            metadata: EventMetadata::new("chimera-mas:DelegationExecutor"),
            parent_id: parent_id.to_string(),
            quest_id,
            total_overhead_ms,
            sub_task_count,
            success_count,
        };
        if let Err(e) = self.event_bus.publish(event).await {
            warn!(error = %e, "发布 DelegationCompleted 事件失败,委托结果不受影响");
        }
    }
}

// ============================================================
// 手动 trait 实现(TaskRunner 含 dyn Fn,不支持 derive)
// ============================================================

impl std::fmt::Debug for DelegationExecutor {
    /// 手动实现 Debug — EventBus 未派生 Debug,用 subscriber_count 替代
    /// (参考 RootOrchestrator / AgentContext 的 Debug 实现模式)
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelegationExecutor")
            .field("default_timeout", &self.default_timeout)
            .field("subscriber_count", &self.event_bus.subscriber_count())
            .field("task_runner_configured", &self.task_runner.is_some())
            .field("gea_wired", &self.gea.is_some())
            .finish()
    }
}

impl Default for DelegationExecutor {
    /// 默认构造 — EventBus::default() + 60s 超时 + 默认 runner
    fn default() -> Self {
        Self::new(EventBus::default(), Duration::from_secs(60))
    }
}

// ============================================================
// 辅助函数
// ============================================================

/// 计算子任务的有效超时(P3-10: 考虑 TaskComplexity)
///
/// ## 复杂度映射规则
///
/// - `Simple` → `default_timeout / 2`
/// - `Medium` → `default_timeout`
/// - `Complex` → `default_timeout * 2`
/// - `VeryComplex` → `default_timeout * 4`
///
/// 最终值仍受 `acceptable_latency` 上限约束(> 0 时取 min)。
/// `acceptable_latency == 0` 表示未设置自定义超时,直接使用复杂度基值。
///
/// ## 示例
///
/// | 复杂度 | default_timeout | acceptable_latency | 结果 |
/// |--------|----------------|-------------------|------|
/// | Simple | 60s | 0 | 30s |
/// | Complex | 60s | 0 | 120s |
/// | Simple | 60s | 10s | 10s(受 acceptable_latency 约束) |
/// | VeryComplex | 60s | 500s | 240s(受 4× 上限约束) |
/// 委托批次默认数据面并发上限(ADR-295 D8,R11 W5a)
///
/// WHY 8:对齐执行面并发默认家族(gqep PlanRunner `DEFAULT_CONCURRENCY` /
/// tool `BatchLimits` 均 8);WHY 不贯通 mas-sched `max_concurrent=4`:
/// 那是**控制面认领配额**(claim/lease 准入),本值是**数据面执行扇出**,
/// 语义分层,强行同值会把两层治理耦合(ADR-295 D8 语义澄清)。
pub const DEFAULT_MAX_CONCURRENT_DELEGATION: usize = 8;

/// 解析委托并发上限(纯函数,可单测;`env` 为 None/非法/0 ⇒ 回默认)
fn resolve_delegation_limit(env: Option<&str>) -> usize {
    env.and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_MAX_CONCURRENT_DELEGATION)
}

/// 生效并发上限(启动期一次读取;`CHIMERA_DELEGATION_MAX_CONCURRENT` 覆盖)
///
/// WHY OnceLock:禁热路径运行时开关红线(mlc `hnsw_tier_enabled_by_env`
/// /hcw `W4_DISABLED` 同款)。
fn delegation_max_concurrent() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        resolve_delegation_limit(
            std::env::var("CHIMERA_DELEGATION_MAX_CONCURRENT")
                .ok()
                .as_deref(),
        )
    })
}

fn effective_timeout(task: &AgentTask, default_timeout: Duration) -> Duration {
    // 步骤 1:根据 TaskComplexity 计算基值超时
    let base = match task.complexity {
        TaskComplexity::Simple => default_timeout / 2,
        TaskComplexity::Medium => default_timeout,
        TaskComplexity::Complex => default_timeout * 2,
        TaskComplexity::VeryComplex => default_timeout * 4,
    };
    // 步骤 2:acceptable_latency 作为上限约束
    if task.acceptable_latency > Duration::ZERO {
        base.min(task.acceptable_latency)
    } else {
        base
    }
}

/// 默认任务 runner — 总是返回成功(用于 `new()` 构造)
///
/// 返回固定摘要 `"default-{task_id}"`,不执行实际逻辑。
/// 生产场景应通过 `with_runner` 注入真实执行逻辑。
fn default_task_runner() -> TaskRunner {
    Arc::new(|task: AgentTask| {
        Box::pin(async move { Ok(format!("default-{}", task.inner.task_id)) })
    })
}

/// 执行单个子任务 — 包含超时包装 + 事件发布(SubTask 13.4 + 13.6)
///
/// 此函数被 `tokio::spawn` 调用,需满足 `Send + 'static`。
/// 所有参数均为 owned 类型(无借用),确保 spawn 后独立执行。
///
/// ## 执行流程
///
/// 1. 记录开始时间 + clone task_id(task 将被 runner 消费)
/// 2. `tokio::time::timeout(timeout, runner(task))` 包装执行(零孤儿,§6.1)
/// 3. 根据结果构造 `TaskResult` + 发布对应事件:
///    - `Ok(Ok(summary))` → 成功 + 发布 `AgentTaskCompleted`(Normal 级,broadcast)
///    - `Ok(Err(error))` → 失败 + 发布 `AgentTaskFailed`(Critical 级,mpsc 双通道)
///    - `Err(_elapsed)` → 超时 + 发布 `AgentTaskFailed`(Critical 级,mpsc 双通道)
///
/// ## 事件字段约定
///
/// - `from`: 执行子任务的 agent_id(`{parent_id}::sub::{task_id}`)
/// - `to`: 委托方 parent_id
/// - `metadata.source`: `"chimera-mas:DelegationExecutor"`
///
/// ## GEA 能力画像回填(M12 / ADR-185 D1)
///
/// 接线 gea 且任务携带 `activated_experts` 时,任务终态(成功/失败/超时)后
/// 按激活清单逐专家 `record_expert_outcome`(延迟取任务实际耗时)——
/// gea 侧 confidence 加权门控影响后续激活,闭合 Ω-Evolve 闭环。
async fn execute_single_task(
    task: AgentTask,
    runner: Arc<dyn AgentRunner>,
    bus: EventBus,
    gea: Option<Arc<gea_activator::GeaActivator>>,
    timeout: Duration,
    agent_id: String,
    parent_id: String,
) -> TaskResult {
    // 在 task 被 runner 消费前,先 clone 出 task_id 用于事件发布与结果构造
    let task_id = task.inner.task_id.clone();
    // 同步克隆激活清单(orchestrator 委托决策点盖章),供终态后回填 gea
    let activated_experts = task.activated_experts.clone();
    let start = std::time::Instant::now();

    // tokio::time::timeout 包装执行(零孤儿调用,§6.1 红线)
    // WHY tokio::time::timeout 而非 gqep_executor(ADR-333 D4 / A4 负面裁决,
    // 第三波 V3 注释的代码级落实):委托归因有 gqep 无法表达的不变量——
    // 1. per-call 值归因:需回传 per-task TaskResult(summary/success/duration)
    //    供 GEA 回填 + 结果组装;gather_cancellable 是 stats-only(丢值),
    //    gather_collected 无调用方取消,均不构成归因等价;
    // 2. per-task 超时多样性:effective_timeout 按 TaskComplexity 四档缩放
    //    再经 acceptable_latency 钳制,同批异限时 gqep 单一
    //    config.default_timeout_ms 均匀单操作超时无法表达;
    // 3. 失败继续 vs 放弃同路径:本处单任务超时转失败结果、批次继续;
    //    gqep 取消语义是「放弃同路径」(在飞 drop + backlog 记 not_started),
    //    方向相反,误迁会把可归因的失败吞成统计口径;
    // 4. spawn 层 + JoinError 合成:JoinError 须合成失败结果不丢批次(Phase 5),
    //    gqep 收现成 future 无 spawn 层;per-task from/to 路由的
    //    AgentTaskCompleted/AgentTaskFailed(Critical mpsc)事件面亦不可由
    //    GatherCompleted/OrphanCallDetected 替代。
    // 故选择自管超时(SubTask 13.4 决策)
    let outcome = tokio::time::timeout(timeout, runner.run(task)).await;

    let duration = start.elapsed();

    let result = match outcome {
        // runner 在超时内完成且成功
        Ok(Ok(summary)) => {
            debug!(task_id = %task_id, duration = ?duration, "子任务执行成功");
            let event = NexusEvent::AgentTaskCompleted {
                metadata: EventMetadata::new("chimera-mas:DelegationExecutor"),
                from: agent_id.clone(),
                to: parent_id,
                task_id: task_id.clone(),
                result_summary: summary.clone(),
            };
            // Normal 级事件走 broadcast(非 Critical,用 publish 而非 publish_critical)
            let _ = bus.publish(event).await;
            TaskResult {
                task_id,
                success: true,
                summary,
                tokens_used: 0,
                duration,
                agent_id,
            }
        }
        // runner 在超时内完成但返回错误
        Ok(Err(error)) => {
            warn!(task_id = %task_id, error = %error, "子任务执行失败");
            let event = NexusEvent::AgentTaskFailed {
                metadata: EventMetadata::new("chimera-mas:DelegationExecutor"),
                from: agent_id.clone(),
                to: parent_id,
                task_id: task_id.clone(),
                error: error.clone(),
                retry_count: 0,
            };
            // §6.2 红线:Critical 级事件走 mpsc 双通道(publish_critical)
            let _ = bus.publish_critical(event).await;
            TaskResult {
                task_id,
                success: false,
                summary: error,
                tokens_used: 0,
                duration,
                agent_id,
            }
        }
        // runner 超时未完成
        Err(_elapsed) => {
            warn!(task_id = %task_id, timeout = ?timeout, "子任务执行超时");
            let error_msg = format!("任务超时(限时 {timeout:?})");
            let event = NexusEvent::AgentTaskFailed {
                metadata: EventMetadata::new("chimera-mas:DelegationExecutor"),
                from: agent_id.clone(),
                to: parent_id,
                task_id: task_id.clone(),
                error: error_msg.clone(),
                retry_count: 0,
            };
            // 超时也发布 AgentTaskFailed(Critical 级,走 mpsc 双通道)
            let _ = bus.publish_critical(event).await;
            TaskResult {
                task_id,
                success: false,
                summary: error_msg,
                tokens_used: 0,
                duration,
                agent_id,
            }
        }
    };

    // M12 / ADR-185 D1:GEA 能力画像闭环回填(接线且激活清单非空时)。
    // 成功/失败/超时三态都回填——失败反馈同样降低 confidence(Ω-Evolve)。
    // gea 对未注册专家静默忽略,自定义/未知 ID 不会报错。
    if let Some(gea) = &gea {
        if !activated_experts.is_empty() {
            let latency_ms = duration.as_secs_f32() * 1000.0;
            for expert_id in &activated_experts {
                gea.record_expert_outcome(
                    &gea_activator::ExpertId::new(expert_id.as_str()),
                    result.success,
                    latency_ms,
                );
            }
            debug!(
                task_id = %result.task_id,
                success = result.success,
                experts = ?activated_experts,
                "GEA 能力画像已按激活清单回填"
            );
        }
    }

    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_contracts::{Task, TaskStatus};

    fn make_test_task(complexity: TaskComplexity, latency: Duration) -> AgentTask {
        let inner = Task {
            task_id: "t-1".into(),
            description: "test".into(),
            status: TaskStatus::Pending,
            dependencies: vec![],
        };
        AgentTask::new(inner, complexity, 100, latency, QualityLevel::Standard)
    }

    // ============================================================
    // P3-10: TaskComplexity 超时映射测试
    // ============================================================

    #[test]
    fn test_effective_timeout_simple() {
        // AC10-2: Simple → 1/2 default_timeout
        let task = make_test_task(TaskComplexity::Simple, Duration::ZERO);
        let timeout = effective_timeout(&task, Duration::from_secs(60));
        assert_eq!(timeout, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn test_required_runner_port_drives_delegation() {
        struct CustomRunner;
        impl AgentRunner for CustomRunner {
            fn run(
                &self,
                task: AgentTask,
            ) -> BoxFuture<'static, std::result::Result<String, String>> {
                Box::pin(async move { Ok(format!("custom-{}", task.inner.task_id)) })
            }
        }

        let executor = DelegationExecutor::with_required_runner(
            EventBus::new(),
            Duration::from_secs(10),
            Arc::new(CustomRunner),
        );
        let task = make_test_task(TaskComplexity::Simple, Duration::ZERO);
        let results = executor
            .execute_delegation("parent-runner", vec![task])
            .await
            .expect("委托执行应成功");
        assert_eq!(results.len(), 1);
        assert!(results[0].success);
        assert_eq!(results[0].summary, "custom-t-1");
    }

    #[test]
    fn test_effective_timeout_medium() {
        // Medium → default_timeout
        let task = make_test_task(TaskComplexity::Medium, Duration::ZERO);
        let timeout = effective_timeout(&task, Duration::from_secs(60));
        assert_eq!(timeout, Duration::from_secs(60));
    }

    #[test]
    fn test_effective_timeout_complex() {
        // AC10-3: Complex → 2× default_timeout
        let task = make_test_task(TaskComplexity::Complex, Duration::ZERO);
        let timeout = effective_timeout(&task, Duration::from_secs(60));
        assert_eq!(timeout, Duration::from_secs(120));
    }

    #[test]
    fn test_effective_timeout_very_complex() {
        // AC10-4: VeryComplex → 4× default_timeout
        let task = make_test_task(TaskComplexity::VeryComplex, Duration::ZERO);
        let timeout = effective_timeout(&task, Duration::from_secs(60));
        assert_eq!(timeout, Duration::from_secs(240));
    }

    #[test]
    fn test_effective_timeout_acceptable_latency_as_upper_bound() {
        // AC10-5: acceptable_latency 仍作为上限约束
        // Simple(30s) + acceptable_latency=10s → 10s
        let task = make_test_task(TaskComplexity::Simple, Duration::from_secs(10));
        let timeout = effective_timeout(&task, Duration::from_secs(60));
        assert_eq!(timeout, Duration::from_secs(10));

        // VeryComplex(240s) + acceptable_latency=500s → 240s(受 4× 上限约束)
        let task = make_test_task(TaskComplexity::VeryComplex, Duration::from_secs(500));
        let timeout = effective_timeout(&task, Duration::from_secs(60));
        assert_eq!(timeout, Duration::from_secs(240));
    }

    #[test]
    fn test_effective_timeout_acceptable_latency_greater_than_complexity_base() {
        // acceptable_latency 大于复杂度基值时,取复杂度基值
        let task = make_test_task(TaskComplexity::Simple, Duration::from_secs(60));
        let timeout = effective_timeout(&task, Duration::from_secs(30));
        // Simple(15s) + acceptable_latency(60s) → 15s
        assert_eq!(timeout, Duration::from_secs(15));
    }

    // ============================================================
    // M12 / ADR-185 D1:GEA 能力画像回填
    // ============================================================

    /// 构造接线 gea 的 executor + 注册 E01-E08 的激活器(测试装配)
    fn wired_gea_executor() -> (DelegationExecutor, Arc<gea_activator::GeaActivator>) {
        let gea = crate::gea_bridge::build_mas_activator(
            crate::gea_bridge::mas_gea_config(),
            EventBus::new(),
        )
        .expect("装配应成功");
        let executor = DelegationExecutor::new(EventBus::new(), Duration::from_secs(60))
            .with_gea(Arc::clone(&gea));
        (executor, gea)
    }

    #[tokio::test]
    async fn test_execute_delegation_records_gea_outcome_on_success() {
        // 接线 gea:任务携激活清单执行成功 → 专家成功率被回填(0.5 中性 → 1.0)
        let (executor, gea) = wired_gea_executor();
        let task = make_test_task(TaskComplexity::Simple, Duration::ZERO)
            .with_activated_experts(vec!["E03".to_string()]);
        let results = executor
            .execute_delegation("p-1", vec![task])
            .await
            .expect("委托执行应成功");
        assert!(results[0].success);
        let rate = gea
            .expert_success_rate(&gea_activator::ExpertId::new("E03"))
            .expect("E03 应已回填");
        assert!(
            (rate - 1.0).abs() < 1e-6,
            "成功后成功率应为 1.0, got {rate}"
        );
    }

    #[tokio::test]
    async fn test_execute_delegation_records_gea_outcome_on_failure() {
        // 失败同样回填(confidence 下降通道,Ω-Evolve 需要负反馈)
        let gea = crate::gea_bridge::build_mas_activator(
            crate::gea_bridge::mas_gea_config(),
            EventBus::new(),
        )
        .expect("装配应成功");
        let runner: TaskRunner =
            Arc::new(|_task: AgentTask| Box::pin(async { Err("注入失败".to_string()) }));
        let executor =
            DelegationExecutor::with_runner(EventBus::new(), Duration::from_secs(60), runner)
                .with_gea(Arc::clone(&gea));
        let task = make_test_task(TaskComplexity::Simple, Duration::ZERO)
            .with_activated_experts(vec!["E03".to_string()]);
        let results = executor
            .execute_delegation("p-1", vec![task])
            .await
            .expect("委托执行框架应成功(失败在结果层)");
        assert!(!results[0].success);
        let rate = gea
            .expert_success_rate(&gea_activator::ExpertId::new("E03"))
            .expect("E03 应已回填");
        assert!(
            (rate - 0.0).abs() < 1e-6,
            "失败后成功率应为 0.0, got {rate}"
        );
    }

    #[tokio::test]
    async fn test_execute_delegation_records_gea_outcome_on_timeout() {
        // ADR-333 D4:超时是归因第三态——同样按激活清单回填 GEA 失败反馈
        // (Ω-Evolve 负通道,confidence 下降)。该 per-call 超时归因正是 A4 负面
        // 裁决保留自管超时的理由之一:stats-only 的 gather_cancellable 丢值,
        // 无法承载 per-task 超时结果(见 execute_single_task 的 WHY 注释)。
        let gea = crate::gea_bridge::build_mas_activator(
            crate::gea_bridge::mas_gea_config(),
            EventBus::new(),
        )
        .expect("装配应成功");
        // 慢 runner:睡 5s > Simple 有效超时(默认 100ms / 2 = 50ms)
        let runner: TaskRunner = Arc::new(|_task: AgentTask| {
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok("should-not-reach".to_string())
            })
        });
        let executor =
            DelegationExecutor::with_runner(EventBus::new(), Duration::from_millis(100), runner)
                .with_gea(Arc::clone(&gea));
        let task = make_test_task(TaskComplexity::Simple, Duration::ZERO)
            .with_activated_experts(vec!["E03".to_string()]);
        let results = executor
            .execute_delegation("p-1", vec![task])
            .await
            .expect("委托执行框架应成功(超时在结果层)");
        assert!(!results[0].success, "超时应标记失败");
        assert!(
            results[0].summary.contains("超时"),
            "失败摘要应注明超时, got {}",
            results[0].summary
        );
        let rate = gea
            .expert_success_rate(&gea_activator::ExpertId::new("E03"))
            .expect("E03 应按超时态回填");
        assert!(
            (rate - 0.0).abs() < 1e-6,
            "超时后成功率应为 0.0, got {rate}"
        );
    }

    #[tokio::test]
    async fn test_execute_delegation_without_gea_keeps_semantics() {
        // 未接线:携激活清单也不 panic、不回填(零行为变化)
        let executor = DelegationExecutor::new(EventBus::new(), Duration::from_secs(60));
        assert!(executor.gea().is_none());
        let task = make_test_task(TaskComplexity::Simple, Duration::ZERO)
            .with_activated_experts(vec!["E03".to_string()]);
        let results = executor
            .execute_delegation("p-1", vec![task])
            .await
            .expect("未接线 gea 执行语义不变");
        assert!(results[0].success);
    }

    #[test]
    fn test_executor_debug_shows_gea_wired_flag() {
        let plain = DelegationExecutor::new(EventBus::new(), Duration::from_secs(60));
        assert!(format!("{plain:?}").contains("gea_wired: false"));
    }

    // ============================================================
    // R11 W5a(ADR-295 D8):数据面扇出并发上限
    // ============================================================

    /// 解析纯函数:None/非法/0 ⇒ 默认 8;合法值生效
    #[test]
    fn test_resolve_delegation_limit() {
        assert_eq!(resolve_delegation_limit(None), 8);
        assert_eq!(resolve_delegation_limit(Some("not-a-number")), 8);
        assert_eq!(resolve_delegation_limit(Some("0")), 8);
        assert_eq!(resolve_delegation_limit(Some("16")), 16);
        assert_eq!(resolve_delegation_limit(Some("1")), 1);
    }

    /// 行为契约:fanout 16 的批次在飞峰值 ≤ 上限 8 且上限内真并行
    /// (判据口径与 toolplan_capability_table 一致:在飞峰值,不用墙钟)
    #[tokio::test]
    async fn delegation_batch_respects_data_plane_concurrency_cap() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let inf = Arc::clone(&in_flight);
        let pk = Arc::clone(&peak);
        let runner: TaskRunner = Arc::new(move |task: AgentTask| {
            let inf = Arc::clone(&inf);
            let pk = Arc::clone(&pk);
            Box::pin(async move {
                let now = inf.fetch_add(1, Ordering::SeqCst) + 1;
                pk.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(20)).await;
                inf.fetch_sub(1, Ordering::SeqCst);
                Ok(format!("done-{}", task.inner.task_id))
            })
        });
        let executor =
            DelegationExecutor::with_runner(EventBus::new(), Duration::from_secs(10), runner);
        let tasks: Vec<AgentTask> = (0..16)
            .map(|i| {
                let inner = Task {
                    task_id: format!("t-{i}"),
                    description: "cap-test".into(),
                    status: TaskStatus::Pending,
                    dependencies: vec![],
                };
                AgentTask::new(
                    inner,
                    TaskComplexity::Simple,
                    100,
                    Duration::ZERO,
                    QualityLevel::Standard,
                )
            })
            .collect();
        let results = executor
            .execute_delegation("cap-test", tasks)
            .await
            .expect("批量必须完成");
        assert_eq!(results.len(), 16, "上限不得丢任务");
        assert!(
            peak.load(Ordering::SeqCst) <= 8,
            "数据面并发不得超过上限 8(实测 {})",
            peak.load(Ordering::SeqCst)
        );
        assert!(
            peak.load(Ordering::SeqCst) > 1,
            "上限内必须真并行(峰值 {})",
            peak.load(Ordering::SeqCst)
        );
    }
}
