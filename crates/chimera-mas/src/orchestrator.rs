//! RootOrchestrator 根协调器 — MAS 子系统全局任务编排入口(Task 12)
//!
//! 定义 `RootOrchestrator`,MAS 子系统的全局任务编排入口。
//! - ADR-026 决策 1: 最大委托深度 5(`MAX_AGENT_DEPTH`)
//! - ADR-026 决策 2: 复用 event-bus,不新建 AgentMessageBus
//!
//! ## 核心职责
//!
//! 1. `delegate(task)`: 根据 `task.complexity` 决定子 Agent 数量与类型,
//!    通过 `AgentFactory::create_agent` 创建子 Agent,返回 `AgentHandle` 列表
//! 2. `monitor()`: 订阅 `EventTopic::Agent`,收集 `NexusEvent::AgentHeartbeat`,
//!    更新内部心跳注册表(§4.4 反模式 3:subscribe 在 spawn 之前同步调用)
//! 3. 深度限制: `delegation_depth >= max_depth` 返回 `MaxDepthExceeded`
//!
//! ## 委托分发策略
//!
//! | TaskComplexity | 子 Agent 数量 | 说明 |
//! |----------------|--------------|------|
//! | Simple         | 1            | 快速响应,单 Agent 执行 |
//! | Medium         | 2            | 标准任务,双 Agent 并行 |
//! | Complex        | 3            | 多文件重构,三 Agent 协作 |
//! | VeryComplex    | 5            | 跨系统迁移,五 Agent 并行 |
//!
//! ## 架构合规
//!
//! - §4.4 反模式 3:`subscribe_filtered()` 在 `tokio::spawn()` 之前同步调用
//! - §6.2:`AgentTaskDelegated` 是 Normal 级,走 broadcast(非 mpsc)
//! - §4.1:`create_agent` 是 sync 方法,内部用 `publish_blocking` 发布事件
//! - `#![forbid(unsafe_code)]` 保持(chimera-mas crate 级)

use crate::agent::factory::{Agent, AgentFactory};
use crate::agent::lifecycle::LifecycleState;
use crate::agent::meta::AgentType;
use crate::delegation::{AgentTask, TaskComplexity};
use crate::error::{MasError, Result};
use crate::quadrant::QuadrantPlan;
use crate::stability::{StabilityGuard, TerminalState};
use chrono::{DateTime, Utc};
use dashmap::DashMap;
use event_bus::{EventBus, EventBusError};
use nexus_events::{EventTopic, NexusEvent};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tracing::{debug, warn};

/// 最大委托深度 — ADR-026 决策 1
///
/// RootOrchestrator=0 → MainAgent=1 → SubAgent=2 → GrandAgent=3 → ...
/// 超过此深度将触发 `MasError::MaxDepthExceeded`,防止递归爆炸。
pub const MAX_AGENT_DEPTH: usize = 5;

// ============================================================
// AgentHandle — Agent 句柄
// ============================================================

/// Agent 句柄 — 指向已创建 Agent 实例的轻量引用
///
/// 由 `RootOrchestrator::delegate()` 返回,携带子 Agent 的关键元数据,
/// 供调用方(如 `DelegationExecutor`)后续引用子 Agent。
///
/// ## 字段说明
///
/// - `agent_id`: Agent 唯一标识(用于 EventBus 通信、注册表查询)
/// - `agent_type`: Agent 层级类型(MainAgent / SubAgent / GrandAgent)
/// - `depth`: Agent 层级深度(= parent.delegation_depth + 1)
/// - `current_task_id`: 当前关联的任务 ID(委托时设置)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHandle {
    /// Agent 唯一标识
    pub agent_id: String,
    /// Agent 层级类型
    pub agent_type: AgentType,
    /// Agent 层级深度(1=MainAgent, 2=SubAgent, 3=GrandAgent, ...)
    pub depth: usize,
    /// 当前关联的任务 ID(委托时设置,Agent 空闲后置 None)
    pub current_task_id: Option<String>,
}

// ============================================================
// HeartbeatInfo — 心跳信息
// ============================================================

/// 心跳信息 — `monitor()` 收集的 Agent 心跳快照
///
/// 由 `RootOrchestrator::monitor()` 后台任务从 `NexusEvent::AgentHeartbeat`
/// 事件中提取并存储。调用方可通过 `get_heartbeat()` 查询 Agent 最新状态。
///
/// ## 字段语义
///
/// - `agent_id`: 心跳来源 Agent ID
/// - `status`: Agent 运行时状态(event_bus::AgentStatus,与 chimera_mas::AgentStatus 变体一致)
/// - `current_task`: 当前任务 ID(空闲时为 None)
/// - `token_usage`: Token 使用量
/// - `memory_usage_mb`: 内存使用量(MB)
/// - `received_at`: 收到心跳的时间戳(UTC)
#[derive(Debug, Clone)]
pub struct HeartbeatInfo {
    /// 心跳来源 Agent ID
    pub agent_id: String,
    /// Agent 运行时状态
    pub status: nexus_events::AgentStatus,
    /// 当前任务 ID(空闲时为 None)
    pub current_task: Option<String>,
    /// Token 使用量
    pub token_usage: u64,
    /// 内存使用量(MB)
    pub memory_usage_mb: u64,
    /// 收到心跳的时间戳(UTC)
    pub received_at: DateTime<Utc>,
}

// ============================================================
// RootOrchestrator — 根协调器
// ============================================================

/// RootOrchestrator — MAS 子系统全局任务编排入口
///
/// 持有 `AgentFactory`(创建 Agent) + `EventBus`(发布/订阅事件) +
/// 心跳注册表(`Arc<Mutex<HashMap>>`,monitor 后台任务写入)。
///
/// ## 线程安全
///
/// - `AgentFactory`: 内部 `DashMap` 并发安全,`&self` 方法可跨线程共享
/// - `EventBus`: `Clone`(Arc-based,廉价),`&self` 方法可跨线程共享
/// - `heartbeats`: `Arc<Mutex<HashMap>>`,`monitor()` 后台任务通过 `Arc::clone` 写入,
///   主线程通过 `heartbeat_count()` / `get_heartbeat()` 读取
///
/// ## 示例
///
/// ```no_run
/// use chimera_mas::prelude::*;
/// use chimera_mas::MAX_AGENT_DEPTH;
/// use event_bus::EventBus;
/// use nexus_contracts::{Task, TaskStatus};
/// use std::time::Duration;
///
/// # async fn run() -> chimera_mas::Result<()> {
/// let bus = EventBus::new();
/// let orchestrator = RootOrchestrator::new(bus.clone());
/// assert_eq!(orchestrator.max_depth(), MAX_AGENT_DEPTH);
///
/// let task = Task {
///     task_id: "t-1".into(),
///     description: "示例任务".into(),
///     status: TaskStatus::Pending,
///     dependencies: vec![],
/// };
/// let agent_task = AgentTask::new(
///     task,
///     TaskComplexity::Simple,
///     1000,
///     Duration::from_secs(60),
///     QualityLevel::Standard,
/// );
/// let handles = orchestrator.delegate(agent_task).await?;
/// assert_eq!(handles.len(), 1);
/// # Ok(())
/// # }
/// ```
pub struct RootOrchestrator {
    /// 最大委托深度(默认 `MAX_AGENT_DEPTH=5`)
    max_depth: usize,
    /// Agent 工厂(创建子 Agent + 发布 AgentTaskDelegated 事件)
    factory: AgentFactory,
    /// 由本协调器创建并持有的真实 Agent 实例（不再创建后丢弃）。
    agents: Arc<DashMap<String, Agent>>,
    /// 事件总线(monitor 订阅 AgentHeartbeat)
    event_bus: EventBus,
    /// 心跳注册表(monitor 后台任务写入,短锁同步清理)
    heartbeats: Arc<std::sync::Mutex<HashMap<String, HeartbeatInfo>>>,
    /// monitor 后台任务取消信号。
    monitor_shutdown: Arc<tokio::sync::watch::Sender<bool>>,
    /// monitor 退出完成信号。
    monitor_stopped: Arc<tokio::sync::watch::Sender<bool>>,
    /// 是否曾启动 monitor（shutdown_and_wait 前置判断）。
    monitor_started: Arc<AtomicBool>,
    /// 稳定性守护器(零孤儿终态保证 + 故障隔离,Task 19 §19.10)
    ///
    /// WHY Arc 包装:monitor() 后台任务需要共享 StabilityGuard,
    /// 后台任务在 spawn 时 Arc::clone,处理 AgentTaskCompleted/Failed 时
    /// 调用 record_terminal() 注册终态,调用 ensure_terminal_state() 校验。
    stability_guard: Arc<StabilityGuard>,
    /// GEA 门控激活器(M12 / ADR-185 D1;None = 未接线,行为与接线前完全一致)
    ///
    /// WHY Arc 包装:与组合根 / DelegationExecutor 共享同一激活器实例
    /// (激活 → 执行 → 反馈 → confidence 加权门控的闭环要求单一注册表状态);
    /// GeaActivator 本身非 Clone(RwLock 字段),共享只能经 Arc。
    /// 接线时 delegate() 在委托决策点做门控激活并把 Top-K 专家盖章进
    /// AgentTask.activated_experts,供执行层回填能力画像。
    gea: Option<Arc<gea_activator::GeaActivator>>,
}

impl RootOrchestrator {
    /// 创建根协调器,使用默认最大深度(`MAX_AGENT_DEPTH=5`)
    ///
    /// ## 参数
    /// - `event_bus`: 事件总线(AgentFactory 用它创建 AgentContext + 发布事件,
    ///   monitor 用它订阅 AgentHeartbeat)
    pub fn new(event_bus: EventBus) -> Self {
        Self::with_max_depth(event_bus, MAX_AGENT_DEPTH)
    }

    /// 创建根协调器,自定义最大深度
    ///
    /// ## 参数
    /// - `event_bus`: 事件总线
    /// - `max_depth`: 最大委托深度(传入 0 会被钳制为 1,避免所有委托立即失败)
    pub fn with_max_depth(event_bus: EventBus, max_depth: usize) -> Self {
        // WHY max_depth.max(1): 避免传入 0 导致所有委托立即失败(max_depth=0 时
        // delegation_depth=0 >= 0 恒成立,delegate 永远返回 MaxDepthExceeded)
        let clamped_depth = max_depth.max(1);
        let factory = AgentFactory::new(event_bus.clone());
        let (monitor_shutdown, _) = tokio::sync::watch::channel(false);
        let (monitor_stopped, _) = tokio::sync::watch::channel(false);
        Self {
            max_depth: clamped_depth,
            factory,
            agents: Arc::new(DashMap::new()),
            event_bus,
            heartbeats: Arc::new(std::sync::Mutex::new(HashMap::new())),
            monitor_shutdown: Arc::new(monitor_shutdown),
            monitor_stopped: Arc::new(monitor_stopped),
            monitor_started: Arc::new(AtomicBool::new(false)),
            stability_guard: Arc::new(StabilityGuard::new()),
            // M12:默认未接线——RootOrchestrator::new 行为与接线前完全一致
            gea: None,
        }
    }

    /// 返回最大委托深度
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// 接线 GEA 门控激活器(builder 模式,M12 / ADR-185 D1)
    ///
    /// 接线后 `delegate()` 在委托决策点做门控激活(gea `ExpertActivated`
    /// 事件经共享总线广播),并把 Top-K 激活专家盖章进任务的
    /// `activated_experts` 字段,供 DelegationExecutor 完成后回填能力画像。
    /// 激活失败仅记 warn 日志,不阻断委托(优雅降级,委托主流程零影响)。
    ///
    /// ## 参数
    /// - `gea`: 共享激活器句柄(Arc,须已注册 MAS 专家编制,见
    ///   `gea_bridge::register_mas_experts` / `gea_bridge::build_mas_activator`)
    pub fn with_gea(mut self, gea: Arc<gea_activator::GeaActivator>) -> Self {
        self.gea = Some(gea);
        self
    }

    /// 返回 GEA 激活器句柄(未接线返回 None;测试与可观测性探针用)
    pub fn gea(&self) -> Option<&gea_activator::GeaActivator> {
        self.gea.as_deref()
    }

    /// 返回事件总线引用(供外部订阅事件或检查订阅者数)
    pub fn event_bus(&self) -> &EventBus {
        &self.event_bus
    }

    /// 返回 Agent 工厂引用(供外部直接创建 Agent)
    pub fn factory(&self) -> &AgentFactory {
        &self.factory
    }

    /// 请求停止 monitor 后台订阅任务；幂等。
    pub fn shutdown_monitor(&self) {
        self.monitor_shutdown.send_replace(true);
    }

    /// 统一关闭：停止 monitor 并销毁所有持有 Agent。
    pub fn shutdown(&self) {
        self.shutdown_monitor();
        let agents: Vec<String> = self
            .agents
            .iter()
            .map(|entry| entry.key().clone())
            .collect();
        for agent_id in agents {
            let _ = self.destroy_agent(&agent_id);
        }
        self.clear_heartbeats();
    }

    /// 停止 monitor 并等待其退出（带超时）；未启动 monitor 时立即完成。
    pub async fn shutdown_and_wait(&self, timeout: std::time::Duration) -> bool {
        self.shutdown();
        if !self.monitor_started.load(Ordering::Relaxed) {
            return true;
        }
        let mut rx = self.monitor_stopped.subscribe();
        if *rx.borrow() {
            return true;
        }
        let wait = async {
            let _ = rx.wait_for(|stopped| *stopped).await;
        };
        tokio::time::timeout(timeout, wait).await.is_ok()
    }

    fn clear_heartbeats(&self) {
        let mut heartbeats = self.heartbeats.lock().unwrap_or_else(|p| p.into_inner());
        heartbeats.clear();
    }

    fn remove_heartbeat(&self, agent_id: &str) {
        let mut heartbeats = self.heartbeats.lock().unwrap_or_else(|p| p.into_inner());
        heartbeats.remove(agent_id);
    }

    /// 返回当前由协调器持有的 Agent 数量（诊断/测试用）。
    pub fn agent_count(&self) -> usize {
        self.agents.len()
    }

    /// 返回所有持有 Agent 的 `(agent_id, state)` 快照，按 ID 稳定排序。
    pub fn agent_snapshots(&self) -> Vec<(String, LifecycleState)> {
        let mut snapshots: Vec<_> = self
            .agents
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().state()))
            .collect();
        snapshots.sort_by(|a, b| a.0.cmp(&b.0));
        snapshots
    }

    /// 查询持有 Agent 的生命周期状态。
    pub fn agent_state(&self, agent_id: &str) -> Option<LifecycleState> {
        self.agents.get(agent_id).map(|agent| agent.state())
    }

    /// 启动持有 Agent：Idle → Running。
    pub fn start_agent(&self, agent_id: &str) -> Result<()> {
        let mut agent = self
            .agents
            .get_mut(agent_id)
            .ok_or_else(|| MasError::AgentNotFound {
                agent_id: agent_id.to_string(),
            })?;
        agent.start()
    }

    /// 标记持有 Agent 完成：Running → Completed。
    pub fn complete_agent(&self, agent_id: &str) -> Result<()> {
        let mut agent = self
            .agents
            .get_mut(agent_id)
            .ok_or_else(|| MasError::AgentNotFound {
                agent_id: agent_id.to_string(),
            })?;
        agent.complete()
    }

    /// 标记持有 Agent 失败：Running → Failed。
    pub fn fail_agent(&self, agent_id: &str) -> Result<()> {
        let mut agent = self
            .agents
            .get_mut(agent_id)
            .ok_or_else(|| MasError::AgentNotFound {
                agent_id: agent_id.to_string(),
            })?;
        agent.fail()
    }

    /// 取消持有 Agent：状态置为 Terminated 但保留在持有表中，供取消后查询。
    /// 资源回收由 `destroy_agent` 或 `drain_terminal_agents` 显式完成。
    pub fn cancel_agent(&self, agent_id: &str) -> Result<()> {
        let mut agent = self
            .agents
            .get_mut(agent_id)
            .ok_or_else(|| MasError::AgentNotFound {
                agent_id: agent_id.to_string(),
            })?;
        agent.destroy()?;
        drop(agent);
        self.remove_heartbeat(agent_id);
        Ok(())
    }

    /// 主动销毁一个持有 Agent（幂等终态）。
    pub fn destroy_agent(&self, agent_id: &str) -> Result<()> {
        {
            let mut agent =
                self.agents
                    .get_mut(agent_id)
                    .ok_or_else(|| MasError::AgentNotFound {
                        agent_id: agent_id.to_string(),
                    })?;
            agent.destroy()?;
        }
        self.agents.remove(agent_id);
        self.factory.unregister(agent_id);
        self.remove_heartbeat(agent_id);
        Ok(())
    }

    /// 清理所有终态 Agent，返回清理数量。
    pub fn drain_terminal_agents(&self) -> usize {
        let terminal_ids: Vec<String> = self
            .agents
            .iter()
            .filter(|entry| entry.value().state().is_terminal())
            .map(|entry| entry.key().clone())
            .collect();
        for agent_id in &terminal_ids {
            self.agents.remove(agent_id);
            self.factory.unregister(agent_id);
            self.remove_heartbeat(agent_id);
        }
        terminal_ids.len()
    }

    /// 返回稳定性守护器引用(供外部校验零孤儿终态 / 故障隔离,Task 19 §19.10)
    ///
    /// ## 使用场景
    ///
    /// - 外部调用方主动校验任务终态:`orchestrator.stability_guard().ensure_terminal_state(task_id)`
    /// - 查询隔离子树:`orchestrator.stability_guard().is_isolated(subtree_id)`
    /// - 注册终态(通常由 monitor 后台任务自动处理,外部一般不需要手动调用)
    pub fn stability_guard(&self) -> &StabilityGuard {
        &self.stability_guard
    }

    /// 校验任务终态已注册(零孤儿校验,§6.1 红线 + Task 19 §19.10)
    ///
    /// ## 参数
    /// - `task_id`: 任务 ID
    ///
    /// ## 返回
    /// - `Ok(())`: 任务终态已注册(Completed 或 Failed)
    /// - `Err(MasError::Internal)`: 任务未注册终态(孤儿任务)
    ///
    /// ## 使用场景
    ///
    /// - Quest 收尾时校验所有子任务终态已注册
    /// - 测试中验证零孤儿不变量
    pub fn check_terminal_state(&self, task_id: &str) -> Result<()> {
        self.stability_guard.ensure_terminal_state(task_id)
    }

    /// 委托任务 — 根据 `task.complexity` 创建子 Agent 并返回句柄列表
    ///
    /// ## 分发策略(spec SubTask 12.2)
    ///
    /// | complexity | 子 Agent 数量 |
    /// |------------|--------------|
    /// | Simple     | 1            |
    /// | Medium     | 2            |
    /// | Complex    | 3            |
    /// | VeryComplex| 5            |
    ///
    /// ## 深度限制(spec SubTask 12.4)
    ///
    /// 若 `task.delegation_depth >= self.max_depth`,返回 `MaxDepthExceeded`。
    /// 子 Agent 的 `depth = task.delegation_depth + 1`。
    ///
    /// ## 事件发布
    ///
    /// `AgentFactory::create_agent` 内部用 `publish_blocking` 发布
    /// `NexusEvent::AgentTaskDelegated`(Normal 级,broadcast)。
    /// 订阅者需在调用 `delegate` 之前 `bus.subscribe()`(§4.4 反模式 3)。
    ///
    /// ## 错误
    /// - `MasError::MaxDepthExceeded`: `delegation_depth >= max_depth`
    /// - `MasError::AgentAlreadyExists`: agent_id 重复(不应发生,delegate 生成唯一 ID)
    /// - `MasError::AgentCreationFailed`: AgentContext 初始化或事件发布失败
    pub async fn delegate(&self, mut task: AgentTask) -> Result<Vec<AgentHandle>> {
        // 1. 深度检查(spec SubTask 12.4)
        self.check_depth(task.delegation_depth)?;

        // M12 / ADR-185 D1:委托前 GEA 门控激活(仅接线时;未接线整块跳过,
        // 行为与接线前完全一致)。激活的 Top-K 专家盖章进任务
        // (activated_experts),随执行结果由 DelegationExecutor 回填 gea
        // 能力画像;ExpertActivated 事件经共享总线广播(gea 内部发布)。
        // 激活失败仅记 warn,委托主流程零影响(优雅降级)。
        if let Some(gea) = &self.gea {
            let profile = crate::gea_bridge::task_profile_from_agent_task(&task);
            match gea.activate(&profile).await {
                Ok(result) => {
                    task.activated_experts =
                        result.activated.iter().map(|id| id.to_string()).collect();
                    debug!(
                        task_id = %task.inner.task_id,
                        activated = ?task.activated_experts,
                        top_gate_value = result.top_gate_value,
                        "GEA 门控激活完成,Top-K 专家已盖章进任务"
                    );
                }
                Err(e) => {
                    warn!(
                        task_id = %task.inner.task_id,
                        error = %e,
                        "GEA 门控激活失败,委托继续(降级为未激活清单)"
                    );
                }
            }
        }

        // 2. 根据 complexity 决定子 Agent 数量
        let count = sub_agent_count(task.complexity);

        // 3. 子 Agent depth = parent.delegation_depth + 1
        let child_depth = task.delegation_depth + 1;

        // 4. 创建子 Agent,收集 AgentHandle
        let task_id = task.inner.task_id.clone();
        let mut handles = Vec::with_capacity(count);
        for index in 0..count {
            let agent_type = pick_agent_type(&task, child_depth, index);
            // WHY agent_id 格式 `{task_id}-sub-{index}`:保证同任务内子 Agent ID 唯一,
            // 且可从 handle.agent_id 反推所属任务(便于调试与日志关联)
            let agent_id = format!("{task_id}-sub-{index}");
            // create_agent 是 sync 方法,内部用 publish_blocking 发布事件(§4.4 反模式 8)
            let agent = self.factory.create_agent(agent_type.clone(), &agent_id)?;
            self.agents.insert(agent_id.clone(), agent);
            handles.push(AgentHandle {
                agent_id,
                agent_type,
                depth: child_depth,
                current_task_id: Some(task_id.clone()),
            });
        }

        debug!(
            task_id = %task_id,
            complexity = ?task.complexity,
            child_count = count,
            child_depth = child_depth,
            "delegate 成功创建子 Agent"
        );

        Ok(handles)
    }

    /// 象限感知的孙层编排 (§3.3 / §5.4 / ADR-027 决策 1-3)
    ///
    /// 由子代理专家(SubAgent, depth 2)调用, 按任务复杂度激活四象限中的
    /// `≤ 4` 个, 为每个激活象限创建一个 `GrandAgent`(depth 3), 象限经
    /// `task_scope` 尾缀 `#Q1..#Q4` 编码, 强制 INV-3(扇出≤4) 与 INV-4(象限唯一)。
    ///
    /// ## 与 `delegate()` 的区别
    ///
    /// `delegate()` 按 `sub_agent_count` 创建同质子 Agent(主层/子层, 扇出无象限约束);
    /// 本方法在**孙层**按四象限稳定分工创建孙代理, 每个归属唯一象限, 扇出
    /// 恒 `≤ MAX_QUADRANT_FANOUT`。两者职责解耦, `delegate()` 语义保持不变。
    ///
    /// ## 参数
    /// - `sub_agent_id`: 发起编排的子代理专家 ID(作为孙代理 parent_id)
    /// - `task`: 待分工任务; 其 `complexity` 决定激活哪些象限(§3.4),
    ///   `delegation_depth` 为发起子代理的深度
    ///
    /// ## 返回
    /// - `Ok(Vec<AgentHandle>)`: 每个激活象限一个 `GrandAgent` 句柄(≤4),
    ///   句柄顺序遵循 Q1→Q2→Q3→Q4 稳定序
    /// - `Err(MasError::MaxDepthExceeded)`: `delegation_depth >= max_depth`(与 `delegate()` 一致)
    /// - `Err(MasError::AgentAlreadyExists)`: 同一 sub_agent_id 重复编排同象限
    ///
    /// ## 深度语义
    ///
    /// 与 `delegate()` 一致: 校验发起方深度 `check_depth(task.delegation_depth)`,
    /// 孙代理 `depth = task.delegation_depth + 1`。
    pub fn delegate_quadrants(
        &self,
        sub_agent_id: &str,
        task: &AgentTask,
    ) -> Result<Vec<AgentHandle>> {
        // 1. 深度校验(与 delegate 同语义: 发起方深度须 < max_depth)
        self.check_depth(task.delegation_depth)?;
        let grand_depth = task.delegation_depth + 1;

        // 2. 按复杂度构造象限分工计划(自动满足 INV-3/INV-4)
        let plan = QuadrantPlan::from_complexity(task.inner.task_id.clone(), task.complexity);

        // 3. 逐象限创建 GrandAgent, 象限编码进 task_scope
        let mut handles = Vec::with_capacity(plan.fanout());
        for (quadrant, scoped_scope) in plan.scoped_assignments() {
            let agent_type = AgentType::GrandAgent {
                parent_id: sub_agent_id.to_string(),
                task_scope: scoped_scope,
            };
            // WHY agent_id 含象限标签: 保证同一子代理下各象限孙代理 ID 唯一(天然满足 INV-4),
            // 且可从 agent_id 反推所属象限(便于调试与审计)。
            let agent_id = format!("{sub_agent_id}::{}", quadrant.tag().trim_start_matches('#'));
            let agent = self.factory.create_agent(agent_type.clone(), &agent_id)?;
            self.agents.insert(agent_id.clone(), agent);
            handles.push(AgentHandle {
                agent_id,
                agent_type,
                depth: grand_depth,
                current_task_id: Some(task.inner.task_id.clone()),
            });
        }

        debug!(
            sub_agent_id = %sub_agent_id,
            task_id = %task.inner.task_id,
            complexity = ?task.complexity,
            quadrant_count = plan.fanout(),
            grand_depth = grand_depth,
            "delegate_quadrants 成功创建象限孙代理"
        );

        Ok(handles)
    }

    /// 监控 Agent 心跳 — 订阅 `EventTopic::Agent` 并收集 `AgentHeartbeat` 事件
    ///
    /// ## 实现细节(§4.4 反模式 3)
    ///
    /// `subscribe_filtered()` 必须在 `tokio::spawn()` **之前同步调用**,
    /// 确保不错过后续发布的心跳事件。spawn 后立即返回 `JoinHandle`,
    /// 后台任务持续运行直到通道关闭或被 abort。
    ///
    /// ## 心跳收集
    ///
    /// 后台任务从 `FilteredSubscriber::recv()` 接收事件:
    /// - `NexusEvent::AgentHeartbeat`: 提取字段,更新 `heartbeats` 注册表(同 agent_id 覆盖)
    /// - `NexusEvent::AgentTaskCompleted`: 注册终态 Completed 到 `stability_guard`,
    ///   并调用 `ensure_terminal_state()` 校验(零孤儿,Task 19 §19.10)
    /// - `NexusEvent::AgentTaskFailed`: 注册终态 Failed 到 `stability_guard`,
    ///   并调用 `ensure_terminal_state()` 校验(零孤儿,Task 19 §19.10)
    /// - 其他 Agent 主题事件(如 AgentTaskDelegated): 忽略,不记入注册表
    /// - 通道错误(ChannelClosed/SlowConsumerDropped): 记录 warn 日志,终止收集
    ///
    /// ## StabilityGuard 集成(Task 19 §19.10)
    ///
    /// 后台任务在处理 AgentTaskCompleted/Failed 时:
    /// 1. 调用 `record_terminal(task_id, state)` 注册终态
    /// 2. 调用 `ensure_terminal_state(task_id)` 校验注册成功(应返回 Ok)
    /// 3. 校验失败(不应发生)记 warn 日志,标记孤儿任务
    ///
    /// ## 返回
    /// - `Ok(JoinHandle)`: 后台任务已 spawn,调用方可 abort 或 await
    /// - `Err`: 不会返回(subscribe_filtered 不返回错误)
    pub async fn monitor(&self) -> Result<tokio::task::JoinHandle<()>> {
        // §4.4 反模式 3: subscribe 必须在 spawn 之前同步调用(两通道均在 spawn 前订阅)
        let mut rx = self
            .event_bus
            .subscribe_filtered(HashSet::from([EventTopic::Agent]));
        // P1-3 修复:AgentTaskFailed 是 Critical 级事件(severity()==Critical + publish_critical
        // 双通道投递),broadcast Lagged 时仅靠广播可能丢失,导致零孤儿终态注册缺失。
        // 增加 mpsc 旁路订阅,双通道 select! 合并(参照 quest-engine ambient_mode.rs 双通道模式)。
        let mut critical_rx = self.event_bus.subscribe_critical_events();
        let heartbeats = self.heartbeats.clone();
        // WHY Arc::clone 而非 clone:StabilityGuard 内部 DashMap 已并发安全,
        // Arc::clone 共享同一实例,后台任务注册终态后主线程可立即通过
        // `stability_guard()` 访问器查询(零拷贝,无锁一致)
        let stability_guard = self.stability_guard.clone();
        let mut shutdown_rx = self.monitor_shutdown.subscribe();
        let monitor_stopped = self.monitor_stopped.clone();
        self.monitor_started.store(true, Ordering::Relaxed);

        let handle = tokio::spawn(async move {
            if *shutdown_rx.borrow() {
                monitor_stopped.send_replace(true);
                return;
            }
            loop {
                let event = tokio::select! {
                    changed = shutdown_rx.changed() => {
                        match changed {
                            Ok(()) if *shutdown_rx.borrow() => break,
                            Err(_) => break,
                            _ => continue,
                        }
                    }
                    broadcast = rx.recv() => match broadcast {
                        Ok(e) => Some(e),
                        // P1-3:SlowConsumerDropped 是 broadcast 背压信号,不应终止——
                        // AgentTaskFailed 等 Critical 终态事件仍可经 mpsc 旁路送达。
                        // 若沿用旧行为(Err→break),恰好会在 Critical 事件最可能丢失时退出,修复失效。
                        Err(EventBusError::SlowConsumerDropped { .. }) => {
                            warn!("monitor broadcast 订阅 Lagged,跳过本轮(Critical 事件由 mpsc 旁路保障)");
                            continue;
                        }
                        Err(e) => {
                            warn!(error = %e, "monitor 心跳订阅通道关闭,终止收集循环");
                            break;
                        }
                    },
                    critical = critical_rx.recv() => match critical {
                        Some(e) => Some(e),
                        None => {
                            warn!("monitor Critical 旁路通道关闭,终止收集循环");
                            break;
                        }
                    },
                };
                let Some(event) = event else { break };
                match event {
                    NexusEvent::AgentHeartbeat {
                        from,
                        status,
                        current_task,
                        token_usage,
                        memory_usage_mb,
                        ..
                    } => {
                        let info = HeartbeatInfo {
                            agent_id: from.clone(),
                            status,
                            current_task,
                            token_usage,
                            memory_usage_mb,
                            received_at: Utc::now(),
                        };
                        let mut guard = heartbeats.lock().unwrap_or_else(|p| p.into_inner());
                        // 同 agent_id 覆盖(保留最新心跳状态)
                        guard.insert(from.clone(), info);
                        drop(guard);
                        debug!(agent_id = %from, "monitor 收到 AgentHeartbeat");
                    }
                    NexusEvent::AgentTaskCompleted { task_id, .. } => {
                        // Task 19 §19.10: 零孤儿终态注册 + 校验
                        stability_guard.record_terminal(task_id.clone(), TerminalState::Completed);
                        // 校验注册成功(应返回 Ok,失败则记 warn 标记孤儿)
                        if let Err(e) = stability_guard.ensure_terminal_state(&task_id) {
                            warn!(task_id = %task_id, error = %e, "零孤儿校验失败:AgentTaskCompleted 注册后仍报孤儿(不应发生)");
                        }
                        heartbeats
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .retain(|_, info| {
                                info.current_task.as_deref() != Some(task_id.as_str())
                            });
                        debug!(task_id = %task_id, "monitor 收到 AgentTaskCompleted,已注册终态");
                    }
                    NexusEvent::AgentTaskFailed { task_id, .. } => {
                        // Task 19 §19.10: 零孤儿终态注册 + 校验
                        // P1-3:双通道订阅(广播 + mpsc 旁路)均可送达 AgentTaskFailed——
                        // broadcast Lagged 时 mpsc 旁路兜底,终态注册不丢失(零孤儿红线)。
                        stability_guard.record_terminal(task_id.clone(), TerminalState::Failed);
                        if let Err(e) = stability_guard.ensure_terminal_state(&task_id) {
                            warn!(task_id = %task_id, error = %e, "零孤儿校验失败:AgentTaskFailed 注册后仍报孤儿(不应发生)");
                        }
                        heartbeats
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .retain(|_, info| {
                                info.current_task.as_deref() != Some(task_id.as_str())
                            });
                        debug!(task_id = %task_id, "monitor 收到 AgentTaskFailed,已注册终态");
                    }
                    _ => {
                        // 广播侧:非 AgentHeartbeat/AgentTaskCompleted/AgentTaskFailed 的
                        // Agent 主题事件已由 FilteredSubscriber 过滤,此处跳过;
                        // Critical 旁路侧:SkepticVeto/BudgetExceeded 等非 Agent 终态事件,忽略。
                        continue;
                    }
                }
            }
            monitor_stopped.send_replace(true);
        });

        Ok(handle)
    }

    /// 检查委托深度是否超限
    ///
    /// ## 语义
    ///
    /// `current_depth >= max_depth` 返回 `MaxDepthExceeded`,
    /// 否则返回 `Ok(())`。
    ///
    /// ## 使用场景
    ///
    /// - `delegate()` 内部调用:检查 `task.delegation_depth`
    /// - 外部调用:预检查某深度是否可委托
    pub fn check_depth(&self, current_depth: usize) -> Result<()> {
        if current_depth >= self.max_depth {
            Err(MasError::MaxDepthExceeded {
                current_depth,
                max_depth: self.max_depth,
            })
        } else {
            Ok(())
        }
    }

    /// 返回当前已收集的心跳数量
    ///
    /// 供测试与监控指标使用。
    pub async fn heartbeat_count(&self) -> usize {
        let guard = self.heartbeats.lock().unwrap_or_else(|p| p.into_inner());
        guard.len()
    }

    /// 查询指定 Agent 的最新心跳信息
    ///
    /// ## 参数
    /// - `agent_id`: Agent ID
    ///
    /// ## 返回
    /// - `Some(HeartbeatInfo)`: 存在心跳记录
    /// - `None`: 未收到该 Agent 的心跳
    pub async fn get_heartbeat(&self, agent_id: &str) -> Option<HeartbeatInfo> {
        let guard = self.heartbeats.lock().unwrap_or_else(|p| p.into_inner());
        guard.get(agent_id).cloned()
    }
}

impl std::fmt::Debug for RootOrchestrator {
    /// 手动实现 Debug,避免 `AgentFactory` 未派生 Debug 导致 derive 失败
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RootOrchestrator")
            .field("max_depth", &self.max_depth)
            .field("factory", &self.factory)
            .field("subscriber_count", &self.event_bus.subscriber_count())
            .field("gea_wired", &self.gea.is_some())
            .finish_non_exhaustive()
    }
}

// ============================================================
// 内部辅助函数
// ============================================================

/// 根据 `TaskComplexity` 返回子 Agent 数量
///
/// ## 分发策略(spec SubTask 12.2)
///
/// | complexity   | 数量 | 说明 |
/// |--------------|------|------|
/// | Simple       | 1    | 快速响应,单 Agent 执行 |
/// | Medium       | 2    | 标准任务,双 Agent 并行 |
/// | Complex      | 3    | 多文件重构,三 Agent 协作 |
/// | VeryComplex  | 5    | 跨系统迁移,五 Agent 并行 |
fn sub_agent_count(complexity: TaskComplexity) -> usize {
    match complexity {
        TaskComplexity::Simple => 1,
        TaskComplexity::Medium => 2,
        TaskComplexity::Complex => 3,
        TaskComplexity::VeryComplex => 5,
    }
}

/// 根据子 Agent 深度选择 `AgentType`
///
/// ## 深度→类型映射
///
/// | child_depth | AgentType     | 说明 |
/// |-------------|---------------|------|
/// | 1           | MainAgent     | RootOrchestrator 直接委托 |
/// | 2           | SubAgent      | MainAgent 委托 |
/// | 3+          | GrandAgent    | SubAgent 进一步委托(层级类型上限) |
///
/// WHY depth>=3 用 GrandAgent:`AgentType` 仅 4 种层级类型
/// (Root/Main/Sub/Grand),depth>=3 无更深层级类型,统一用 GrandAgent。
/// 实际深度由 `AgentHandle.depth` 字段精确记录,不依赖 AgentType。
fn pick_agent_type(task: &AgentTask, child_depth: usize, index: usize) -> AgentType {
    // parent_id:优先用 task.parent_agent_id,无则用 "root"(RootOrchestrator 直接委托)
    let parent_id = task
        .parent_agent_id
        .clone()
        .unwrap_or_else(|| "root".to_string());
    let task_scope = task.inner.task_id.clone();
    match child_depth {
        1 => AgentType::MainAgent {
            // WHY domain 用 index:AgentFactory::create_agent 无法从 task 推导领域,
            // 用 index 区分同任务的不同子 Agent(如 "domain-0" / "domain-1")
            domain: format!("domain-{index}"),
        },
        2 => AgentType::SubAgent {
            parent_id,
            task_scope,
        },
        _ => AgentType::GrandAgent {
            parent_id,
            task_scope,
        },
    }
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_sub_agent_count_simple() {
        assert_eq!(sub_agent_count(TaskComplexity::Simple), 1);
    }

    #[test]
    fn test_sub_agent_count_medium() {
        assert_eq!(sub_agent_count(TaskComplexity::Medium), 2);
    }

    #[test]
    fn test_sub_agent_count_complex() {
        assert_eq!(sub_agent_count(TaskComplexity::Complex), 3);
    }

    #[test]
    fn test_sub_agent_count_very_complex() {
        assert_eq!(sub_agent_count(TaskComplexity::VeryComplex), 5);
    }

    #[test]
    fn test_max_agent_depth_constant() {
        assert_eq!(MAX_AGENT_DEPTH, 5);
    }

    // ============================================================
    // M12 / ADR-185 D1:GEA 门控激活接线
    // ============================================================

    /// 构造接线 gea 的 orchestrator(共享总线,事件可断言)
    fn wired_orchestrator(bus: &EventBus) -> RootOrchestrator {
        let gea = crate::gea_bridge::build_mas_activator(
            crate::gea_bridge::mas_gea_config(),
            bus.clone(),
        )
        .expect("装配应成功");
        RootOrchestrator::new(bus.clone()).with_gea(gea)
    }

    fn make_delegate_task(task_id: &str, complexity: TaskComplexity) -> AgentTask {
        AgentTask::new(
            nexus_contracts::domain::Task {
                task_id: task_id.into(),
                description: "GEA 接线测试".into(),
                status: nexus_contracts::task::TaskStatus::Pending,
                dependencies: vec![],
            },
            complexity,
            1000,
            std::time::Duration::from_secs(60),
            crate::delegation::QualityLevel::Standard,
        )
    }

    #[tokio::test]
    async fn test_delegate_publishes_expert_activated_when_gea_wired() {
        // 集成断言 ①:接线 gea 后,委托路径在共享总线产生 ExpertActivated
        let bus = EventBus::new();
        // §4.4 反模式 3:subscribe 必须在 spawn/调用之前同步调用
        let mut rx = bus.subscribe();
        let orchestrator = wired_orchestrator(&bus);
        assert!(orchestrator.gea().is_some());

        let handles = orchestrator
            .delegate(make_delegate_task("t-gea-1", TaskComplexity::VeryComplex))
            .await
            .expect("委托应成功");
        assert_eq!(handles.len(), 5, "VeryComplex → 5 子 Agent(行为不变)");

        // gea 内部发布顺序:ExpertActivated 在 ActivationThresholdAdjusted 之前
        let event = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv())
            .await
            .expect("应收到事件")
            .expect("recv 失败");
        assert_eq!(
            event.type_name(),
            "ExpertActivated",
            "委托路径应产生 ExpertActivated,实际 {}",
            event.type_name()
        );
    }

    #[tokio::test]
    async fn test_delegate_without_gea_keeps_semantics() {
        // 未接线:委托行为与接线前完全一致(零行为变化红线)
        let bus = EventBus::new();
        let orchestrator = RootOrchestrator::new(bus);
        assert!(orchestrator.gea().is_none());
        let handles = orchestrator
            .delegate(make_delegate_task("t-no-gea", TaskComplexity::Simple))
            .await
            .expect("未接线委托语义不变");
        assert_eq!(handles.len(), 1);
    }

    #[tokio::test]
    async fn test_agent_lifecycle_and_drain_terminal() {
        let orchestrator = RootOrchestrator::new(EventBus::new());
        let handles = orchestrator
            .delegate(make_delegate_task("t-lifecycle", TaskComplexity::Simple))
            .await
            .unwrap();
        let agent_id = handles[0].agent_id.clone();
        orchestrator.start_agent(&agent_id).unwrap();
        assert_eq!(
            orchestrator.agent_state(&agent_id),
            Some(LifecycleState::Running)
        );
        orchestrator.complete_agent(&agent_id).unwrap();
        assert!(orchestrator.agent_state(&agent_id).unwrap().is_terminal());
        assert_eq!(
            orchestrator.agent_snapshots(),
            vec![(agent_id.clone(), LifecycleState::Completed)]
        );
        assert_eq!(orchestrator.drain_terminal_agents(), 1);
        assert_eq!(orchestrator.agent_count(), 0);
    }

    #[tokio::test]
    async fn test_shutdown_stops_monitor_and_clears_agents() {
        let orchestrator = RootOrchestrator::new(EventBus::new());
        let handle = orchestrator.monitor().await.unwrap();
        let _handles = orchestrator
            .delegate(make_delegate_task("t-shutdown", TaskComplexity::Simple))
            .await
            .unwrap();
        assert_eq!(orchestrator.agent_count(), 1);

        orchestrator.shutdown();

        assert_eq!(orchestrator.agent_count(), 0);
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(1), handle).await;
        assert!(stopped.is_ok(), "shutdown 应停止 monitor 任务");
    }

    #[tokio::test]
    async fn test_shutdown_before_monitor_stops_immediately() {
        let orchestrator = RootOrchestrator::new(EventBus::new());
        orchestrator.shutdown_monitor();
        let handle = orchestrator.monitor().await.unwrap();
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(1), handle).await;
        assert!(stopped.is_ok(), "启动前已请求关闭时 monitor 不应挂起等待");
    }

    #[tokio::test]
    async fn test_shutdown_monitor_stops_loop() {
        let orchestrator = RootOrchestrator::new(EventBus::new());
        let handle = orchestrator.monitor().await.unwrap();
        orchestrator.shutdown_monitor();
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(1), handle).await;
        assert!(stopped.is_ok(), "shutdown_monitor 应终止后台订阅循环");
    }

    #[tokio::test]
    async fn test_destroy_agent_cleans_registry_and_allows_recreate() {
        let bus = EventBus::new();
        let orchestrator = RootOrchestrator::new(bus);
        let handles = orchestrator
            .delegate(make_delegate_task("t-cleanup", TaskComplexity::Simple))
            .await
            .unwrap();
        let agent_id = handles[0].agent_id.clone();
        assert_eq!(orchestrator.agent_count(), 1);
        assert!(orchestrator.agent_state(&agent_id).is_some());

        orchestrator.destroy_agent(&agent_id).unwrap();
        assert_eq!(orchestrator.agent_count(), 0);
        assert!(orchestrator.agent_state(&agent_id).is_none());
        assert!(
            orchestrator
                .factory()
                .create_agent(handles[0].agent_type.clone(), &agent_id)
                .is_ok(),
            "销毁后应释放工厂注册项，允许复用 ID"
        );
    }
}
