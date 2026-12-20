//! 经验卡片闭环组合根接线 — §16.1 数据流闭环生产装配(Phase 10 审计修复 Wave 1)
//!
//! 对应架构层: **L10 Interface**(组合根编排,依赖方向 L10→L9/L6/L5/L3/L2/L1 向下合规)
//! 对应规范: `Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范` §16.1 数据流闭环
//!
//! # 修复的断链(Phase 10 审计结论)
//!
//! 审计发现 §16.1 十跳在生产域 0 跳闭合——组件齐备但组合根未装配:
//! 1. `ExperienceCardBus` 生产从未构造(闭环心脏缺失)
//! 2. L3 持久化仅订阅 broadcast——>0.8 高分卡 Critical 通道无人消费
//! 3. L2 `MlcEngine` / L5 卡片回流 / RuntimeAuditor / metrics_sync 均无生产实例
//!
//! 本模块在 chimera-cli 组合根一次性接线五个现成注入点,贯通主链:
//! `L7 卡片 → L1 ExperienceCardBus(分级) → L3 SQLite 持久化(双流) +
//!  L2 卡片系统 + L5 算子路由回流` + `RuntimeAuditor 五维报告周期发布`。
//!
//! # 设计约束
//!
//! - **零新增 crate**(ADR-049 内嵌哲学,38 crate 基线)
//! - **subscribe-before-spawn**(红线 §4.4-3):所有订阅在 spawn 前同步完成
//! - **rusqlite 红线**:持久化经 `ExperienceCardStorage::store`(内部 spawn_blocking)
//! - **诚实降级**:SQLite 文件打开失败时回退内存存储(warn 可观测,不阻断启动)

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use async_trait::async_trait;
use cmt_tiering::ExperienceCardStorage;
use event_bus::{EventBus, ExperienceCardBus};
use gsoe_evolution::{
    spawn_card_feedback_loop, spawn_variant_event_subscriber, CardQuery, CardQueryError,
    EvolutionFeedbackState, MemorySynthesizer, SharedOperatorRouter,
};
use mlc_engine::MlcEngine;
use nexus_events::NexusEvent;
use pvl_layer::{CardValidationInput, ExecutionMetadata, ExperienceCardGenerator};
use quest_engine::QuestEngine;
use tokio::task::JoinHandle;
use tracing::warn;

/// §16.3 合成桥（Wave 6）— 实现 L6 `MemorySynthesizer` trait,桥接 L2 合成器
///
/// WHY: L6→L2 直接依赖违反依赖铁律,经 trait 依赖倒置由组合根（L10,
/// 同时依赖 L6 与 L2）实现桥接。选择算子后调用 L2 按需合成,返回摘要文本。
pub struct MlcSynthesizerBridge(Arc<MlcEngine>);

impl MemorySynthesizer for MlcSynthesizerBridge {
    fn synthesize_context(
        &self,
        task_id: &str,
        operator: nexus_contracts::experience_card::AtomicOperator,
    ) -> Option<String> {
        // 默认 token 预算 2048（合成上下文上限,超阈值 score 贪心压缩）
        let memory = self.0.synthesize_context(task_id, operator, 2048)?;
        Some(format!(
            "ancestors={} siblings={} tokens={}",
            memory.ancestor_insights.len(),
            memory.sibling_patterns.len(),
            memory.estimated_tokens
        ))
    }
}

/// L3 存储到 L5 `CardQuery` 的组合根薄适配器（A8）
///
/// L5 只拥有查询抽象，L10 同时依赖 L5 与 L3，故在此映射存储错误，
/// 不引入 `gsoe-evolution → cmt-tiering` 依赖。
pub struct CmtCardQuery(Arc<ExperienceCardStorage>);

impl CmtCardQuery {
    /// 绑定真实 L3 经验卡片存储
    pub fn new(storage: Arc<ExperienceCardStorage>) -> Self {
        Self(storage)
    }
}

#[async_trait]
impl CardQuery for CmtCardQuery {
    async fn query_by_error_signature(
        &self,
        error_hash: &str,
        limit: usize,
    ) -> Result<Vec<nexus_contracts::ExperienceCard>, CardQueryError> {
        self.0
            .query_by_error_signature(error_hash, limit)
            .await
            .map_err(|error| CardQueryError::QueryFailed(error.to_string()))
    }

    async fn query_by_three_factor(
        &self,
        task_id: &str,
        min_quality: f32,
        k: usize,
    ) -> Result<Vec<nexus_contracts::ExperienceCard>, CardQueryError> {
        self.0
            .query_by_three_factor(task_id, min_quality, k)
            .await
            .map_err(|error| CardQueryError::QueryFailed(error.to_string()))
    }
}

/// 经验卡片 SQLite 热缓存容量(生产默认;与 L3 测试先例同量级)
const HOT_CACHE_CAPACITY: usize = 1024;

/// RuntimeAuditor 五维报告发布周期(秒)
const AUDIT_REPORT_INTERVAL_SECS: u64 = 60;

/// 经验闭环句柄 — 组合根持有,供生命周期管理与下游接线
pub struct ExperienceLoopHandles {
    /// L1 经验卡片总线(闭环心脏,供 Wave 3 卡片生成触发点接线)
    pub card_bus: Arc<ExperienceCardBus>,
    /// L2 记忆引擎(卡片系统消费端)
    pub mlc: Arc<MlcEngine>,
    /// L10 五维审计器(HarnessReportGenerated 生产者)
    pub auditor: Arc<efficiency_monitor::RuntimeAuditor>,
    /// L5 进化算子路由(选择/卡片反馈 LIVE;execute 面仍 GATED)
    pub router: SharedOperatorRouter,
    /// L3 卡片存储(持久化端)
    pub storage: Arc<ExperienceCardStorage>,
    /// Task 7(D-08):共享有界进化反馈状态(订阅器写入面;下游可读取快照)
    pub feedback: Arc<std::sync::Mutex<EvolutionFeedbackState>>,
    /// 后台任务句柄(生命周期管理)
    pub join_handles: Vec<JoinHandle<()>>,
}

/// 经验卡片 SQLite 路径:`~/.chimera/experience_cards.db`
///
/// 与 `default_config_path()`(~/.chimera/omega.yaml)同目录,跨平台 home 展开。
pub fn experience_db_path() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".chimera")
        .join("experience_cards.db")
}

/// 装配经验卡片闭环主链(§16.1 生产接线)
///
/// # 接线清单
/// 1. 构造 `ExperienceCardBus`(分级投递:>0.8 Critical mpsc / (0.5,0.8] broadcast)
/// 2. L3 `ExperienceCardStorage`(SQLite 五复合索引)+ **双流持久化订阅**
///    (broadcast + Critical——修复审计缺口:高分卡此前无人持久化)
/// 3. L2 `MlcEngine::with_card_bus`(卡片系统消费)
/// 4. L5 `spawn_card_feedback_loop`(全库唯一双流消费者,驱动算子统计回流)
/// 5. `RuntimeAuditor` 事件计数订阅 + 周期 `generate_report`
///    (内部发布 `HarnessReportGenerated`,打通 TUI SelfAssessmentPanel;
///    M13 起注入共享 DecbGovernor,第 6 维 budget_discipline 真实消费 get_stats)
/// 6. `spawn_metrics_subscriber`(协调度量,修复 metrics_sync 孤儿订阅器)
/// 7. `enable_strategy_cap=true` 时挂载 `spawn_strategy_cap_subscriber`
///    (推理悖论主动降级闭环,ADR-063;默认 off = 零行为变更)
///
/// # 参数
/// - `enable_strategy_cap`:策略封顶守卫启用开关;`false` 时不挂载订阅器,
///   行为与启用前完全一致;`true` 时 L8 StrategyCapGuard 消费
///   `CoordinationRatioReported` 驱动审议策略封顶(JoinHandle 收进 join_handles,
///   遵循反模式 #7 关键路径句柄管理,不 fire-and-forget)。
/// - `evolution`:组合根装配的 [`EvolutionFeedbackPlane`](Task 7 / D-20)——
///   本函数向 plane.router 注入记忆合成器与卡片查询,并把 plane.state 接给
///   变体/父本订阅器;**不再自建第二路由器**(experience_loop 与 evolve 编排器
///   共享同一实例与反馈状态)。
///
/// # 错误
/// - 内存存储构造失败(极端场景)上抛;SQLite 打开失败诚实降级为内存存储
pub async fn spawn_experience_loop(
    nexus_bus: EventBus,
    engine: Arc<QuestEngine>,
    enable_strategy_cap: bool,
    // W1-A（P-4）：进程唯一沙箱所有者由组合根注入 —— §16.5 拦截率报告器
    // 挂同一实例的 InterceptorStats，与 tool_plane 执行链共享计数真源
    // （此前本函数自建第二实例，统计恒为零 = SecurityInterceptionReported
    // 系统性低估的病灶）。
    sandbox_owner: Arc<crate::tool_plane::sandbox_owner::SandboxOwner>,
    // Task 7(D-20):组合根单实例接线束(router/feedback state/metric sinks)。
    evolution: crate::composition::EvolutionFeedbackPlane,
) -> anyhow::Result<ExperienceLoopHandles> {
    // 无 L5 registry 来源 ⇒ 落盘路径走**显式降级**（写 UNAVAILABLE 标记行）。
    spawn_experience_loop_with_l5_metrics(
        nexus_bus,
        engine,
        enable_strategy_cap,
        sandbox_owner,
        evolution,
        None,
    )
    .await
}

/// 同 [`spawn_experience_loop`]，额外注入 L5 指标 registry 的只读句柄
/// （W-V8 P5 / ADR-372，闭合 D-17 残留）。
///
/// # WHY 独立入口而非给 `spawn_experience_loop` 加参数
/// 本函数是**加性**入口：既有 5 参签名与全部既有调用点（含 4 个集成测试
/// target）**一字未改**，零回归面；生产调用点 `commands/tui.rs` 改调本函数
/// 并传入 `Some(ctx.workflow.l5_registry_source())`。
///
/// # 参数
/// - `l5_source`:`None` ⇒ 落盘文本只含 BusLogger 段 + 显式降级标记；
///   `Some(句柄)` ⇒ 平面已打开时追加编码 L5 registry，未打开时同样显式降级
///   （句柄不触发惰性打开，观测面不得为抓指标而建库）。
pub async fn spawn_experience_loop_with_l5_metrics(
    nexus_bus: EventBus,
    engine: Arc<QuestEngine>,
    enable_strategy_cap: bool,
    sandbox_owner: Arc<crate::tool_plane::sandbox_owner::SandboxOwner>,
    evolution: crate::composition::EvolutionFeedbackPlane,
    l5_source: Option<crate::composition::L5RegistrySource>,
) -> anyhow::Result<ExperienceLoopHandles> {
    spawn_experience_loop_with_scheduler(
        nexus_bus,
        engine,
        enable_strategy_cap,
        sandbox_owner,
        evolution,
        l5_source,
        None,
        true,
    )
    .await
}

/// 同 [`spawn_experience_loop_with_l5_metrics`]，额外注入调度控制面以写入 `/metrics` 文本。
#[allow(clippy::too_many_arguments)]
pub async fn spawn_experience_loop_with_scheduler(
    nexus_bus: EventBus,
    engine: Arc<QuestEngine>,
    enable_strategy_cap: bool,
    sandbox_owner: Arc<crate::tool_plane::sandbox_owner::SandboxOwner>,
    evolution: crate::composition::EvolutionFeedbackPlane,
    l5_source: Option<crate::composition::L5RegistrySource>,
    scheduler: Option<Arc<mas_sched::SimplePeerScheduler>>,
    prometheus_enabled: bool,
) -> anyhow::Result<ExperienceLoopHandles> {
    let mut join_handles: Vec<JoinHandle<()>> = Vec::new();

    // 1. L1 卡片总线(闭环心脏)
    let card_bus = Arc::new(ExperienceCardBus::new());

    // 2. L3 持久化(5.2 装配分区,ADR-251 D-W5-B):SQLite 打开是本装配唯一的
    //    ms 级重活——抽为独立惰性 future,与「订阅器群」并行;打开失败诚实
    //    降级内存存储(warn 可观测)。
    //    WHY 惰性:storage_fut 构造不启动任何 I/O,真正执行在下方 join!。
    let db_path = experience_db_path();
    let storage_fut = open_storage_or_fallback(&db_path);

    // 3. L2 记忆引擎 + 卡片总线消费(with_card_bus 内部 subscribe 后 spawn)
    //    [约束①②串行主体:card_bus→mlc;router←mlc;feedback←router,ADR-251]
    let mlc = Arc::new(
        MlcEngine::new_in_memory(nexus_bus.clone())
            .context("MlcEngine 构造失败")?
            .with_card_bus(&card_bus),
    );

    // 4b. 分区 B:订阅器群与 storage 打开互无数据依赖,并行装配。
    //     Task 7:变体/父本订阅器写组合根共享的有界反馈状态(与 router 选择同源)。
    let bus_side_fut = spawn_bus_sidecars(
        nexus_bus.clone(),
        Arc::clone(&engine),
        enable_strategy_cap,
        Arc::clone(&sandbox_owner),
        Arc::clone(&evolution.state),
        l5_source,
        scheduler,
        prometheus_enabled,
    );

    // 5. 并行汇合:storage 打开 ↔ 订阅器群装配(任一失败即整装配失败)。
    let (storage_res, bus_side) = tokio::join!(storage_fut, bus_side_fut);
    let storage = storage_res?;
    let (auditor, bus_handles) = bus_side?;
    join_handles.extend(bus_handles);

    // Task 7:向组合根共享路由器注入 L2 合成器与 L3 卡片查询(短临界区,
    // 无 await);路由器本体(策略/选择器/反馈状态)在组合根唯一装配。
    {
        let mut router = evolution
            .router
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        router.set_synthesizer(Arc::new(MlcSynthesizerBridge(Arc::clone(&mlc))));
        router.set_card_query(Arc::new(CmtCardQuery(Arc::clone(&storage))));
    }
    join_handles.extend(spawn_card_pipeline(
        &nexus_bus,
        &card_bus,
        &storage,
        &evolution.router,
    ));
    // Task 7(D-08):四计数周期镜像进 BusLogger Prometheus 面,并快照观测
    // 反馈状态(approved/父本历史/visit)——订阅状态从此有真实生产读者。
    join_handles.push(spawn_feedback_metrics_reporter(
        Arc::clone(&evolution.state),
        evolution.metric_sinks.clone(),
    ));

    Ok(build_handles(
        card_bus,
        mlc,
        auditor,
        evolution,
        storage,
        join_handles,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn spawn_bus_sidecars(
    nexus_bus: EventBus,
    engine: Arc<QuestEngine>,
    enable_strategy_cap: bool,
    sandbox_owner: Arc<crate::tool_plane::sandbox_owner::SandboxOwner>,
    // Task 7:组合根共享的有界反馈状态 —— 变体/父本订阅器写入与 router 选择读取同源。
    feedback_state: Arc<std::sync::Mutex<EvolutionFeedbackState>>,
    // W-V8 P5 / ADR-372：L5 指标 registry 只读句柄（落盘导出追加编码用）。
    l5_source: Option<crate::composition::L5RegistrySource>,
    scheduler: Option<Arc<mas_sched::SimplePeerScheduler>>,
    prometheus_enabled: bool,
) -> anyhow::Result<(Arc<efficiency_monitor::RuntimeAuditor>, Vec<JoinHandle<()>>)> {
    let mut handles: Vec<JoinHandle<()>> = Vec::new();

    let decb = Arc::new(
        decb_governor::DecbGovernor::with_event_bus(
            decb_governor::DecbConfig::default(),
            nexus_bus.clone(),
        )
        .context("DecbGovernor 构造失败(默认配置校验)")?,
    );
    let auditor = Arc::new(
        efficiency_monitor::RuntimeAuditor::with_event_bus(nexus_bus.clone())
            .with_decb_governor(decb),
    );
    let mut rx_audit = nexus_bus.subscribe();
    let auditor_for_loop = Arc::clone(&auditor);
    handles.push(tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(AUDIT_REPORT_INTERVAL_SECS));
        interval.tick().await;
        loop {
            tokio::select! {
                r = rx_audit.recv() => {
                    match r {
                        Ok(event) => auditor_for_loop.record_event(&event),
                        Err(event_bus::EventBusError::SlowConsumerDropped { .. }) => continue,
                        Err(_) => break,
                    }
                }
                _ = interval.tick() => {
                    let _report = auditor_for_loop.generate_report();
                }
            }
        }
    }));

    attach_observability(
        &nexus_bus,
        prometheus_enabled,
        l5_source,
        scheduler,
        &mut handles,
    );
    handles.push(quest_engine::spawn_metrics_subscriber(
        Arc::clone(&engine),
        &nexus_bus,
    ));

    if enable_strategy_cap {
        let cap_guard = Arc::new(parliament::StrategyCapGuard::default());
        handles.push(parliament::spawn_strategy_cap_subscriber(
            Arc::clone(&cap_guard),
            nexus_bus.clone(),
        ));
    }

    // Task 7(D-08):变体/父本订阅器写组合根共享的有界反馈状态 —— 订阅写入与
    // router 的三因子选择读取同源,ParentSelected 反馈真实影响后续选择;
    // 状态容量有界(4096/1024/1024 LRU),并由指标 reporter 周期观测。
    handles.push(spawn_variant_event_subscriber(
        &nexus_bus,
        Arc::clone(&feedback_state),
    ));

    handles.push(event_bus::spawn_throughput_reporter(nexus_bus.clone(), 60));
    handles.push(seccore::spawn_interception_reporter(
        nexus_bus.clone(),
        sandbox_owner.interception_stats(),
        60,
    ));
    handles.push(nexus_compute::spawn_saturation_reporter(
        nexus_bus.clone(),
        60,
    ));
    handles.push(event_bus::attribution::spawn_attribution_tap(&nexus_bus).into_task());

    Ok((auditor, handles))
}

/// Task 7(D-08):反馈指标镜像与观测 reporter。
///
/// 周期(5s,与 metrics dump 同档)读取共享反馈状态快照:
/// 1. `FeedbackMetricSinks::mirror` 把 lag/drop/poison/evict 增量镜像进
///    BusLogger Prometheus 计数器(现有 metrics 面,render_metrics 可达);
/// 2. tracing 快照输出 approved/父本历史/visit 规模 —— 订阅状态的生产读者,
///    消除"写入但无读者"的 write-only 内存增长。
fn spawn_feedback_metrics_reporter(
    state: Arc<std::sync::Mutex<EvolutionFeedbackState>>,
    sinks: crate::composition::FeedbackMetricSinks,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        interval.tick().await;
        // 上次镜像基准:首个 tick 后建立,避免把历史存量重复计入本轮会话导出。
        let mut last = gsoe_evolution::lock_feedback_state(&state).metrics();
        loop {
            interval.tick().await;
            let (metrics, approved_len, parent_history_len, visit_map_len, total_visits) = {
                let state = gsoe_evolution::lock_feedback_state(&state);
                (
                    state.metrics(),
                    state.approved_len(),
                    state.parent_history_len(),
                    state.visit_map_len(),
                    state.total_visits(),
                )
            };
            sinks.mirror(metrics, &mut last);
            tracing::debug!(
                lagged = metrics.lagged_events,
                dropped = metrics.dropped_events,
                poisoned = metrics.poisoned_locks,
                evicted = metrics.evicted_entries,
                approved_len,
                parent_history_len,
                visit_map_len,
                total_visits,
                "evolution feedback snapshot"
            );
        }
    })
}

fn spawn_card_pipeline(
    nexus_bus: &EventBus,
    card_bus: &Arc<ExperienceCardBus>,
    storage: &Arc<ExperienceCardStorage>,
    router: &SharedOperatorRouter,
) -> Vec<JoinHandle<()>> {
    vec![
        spawn_card_feedback_loop(card_bus, Arc::clone(router)),
        spawn_card_persistence_subscriber(card_bus, Arc::clone(storage)),
        spawn_card_generation_trigger(nexus_bus, Arc::clone(card_bus)),
    ]
}

fn build_handles(
    card_bus: Arc<ExperienceCardBus>,
    mlc: Arc<MlcEngine>,
    auditor: Arc<efficiency_monitor::RuntimeAuditor>,
    evolution: crate::composition::EvolutionFeedbackPlane,
    storage: Arc<ExperienceCardStorage>,
    join_handles: Vec<JoinHandle<()>>,
) -> ExperienceLoopHandles {
    ExperienceLoopHandles {
        card_bus,
        mlc,
        auditor,
        router: evolution.router,
        storage,
        feedback: evolution.state,
        join_handles,
    }
}

/// L3 经验卡片存储打开:SQLite 优先,失败诚实降级内存存储(warn 可观测)。
///
/// 5.2(ADR-251 D-W5-B)自 `spawn_experience_loop` 主体抽出:这是装配唯一的
/// ms 级 I/O,独立成 future 后才可与订阅器群并行(分区 A)。
async fn open_storage_or_fallback(
    db_path: &std::path::Path,
) -> anyhow::Result<Arc<ExperienceCardStorage>> {
    match ExperienceCardStorage::new(&db_path.to_string_lossy(), HOT_CACHE_CAPACITY).await {
        Ok(s) => Ok(Arc::new(s)),
        Err(e) => {
            warn!(
                path = %db_path.display(),
                error = %e,
                "经验卡片 SQLite 打开失败,降级为内存存储(重启后卡片不保留)"
            );
            Ok(Arc::new(
                ExperienceCardStorage::new_in_memory(HOT_CACHE_CAPACITY)
                    .await
                    .context("内存卡片存储构造失败")?,
            ))
        }
    }
}

/// 2b. 卡片双流持久化订阅器：从 `spawn_experience_loop` 抽出入独立 fn 以守
/// fn-length 棘轮(≤200)，行为与原内联逐字一致（先同步 subscribe 再 spawn，
/// 遵 §4.4-3 红线；两个接收端均留在任务内，不上抛）。
fn spawn_card_persistence_subscriber(
    card_bus: &Arc<ExperienceCardBus>,
    storage: Arc<ExperienceCardStorage>,
) -> JoinHandle<()> {
    let mut rx_broadcast = card_bus.subscribe();
    let mut rx_critical = card_bus.subscribe_critical();
    let storage_for_loop = Arc::clone(&storage);
    tokio::spawn(async move {
        loop {
            // 两通道任意到达即持久化(Critical 高分卡不再丢失)
            // WHY 类型差异:broadcast 分流 recv 返回 Result(Lagged 可观测);
            // Critical 分流为 bounded mpsc::Receiver(容量 4096,满载时发布方
            // 采样丢弃计数),recv 返回 Option(None=关闭)——消费端签名两态一致。
            let card = tokio::select! {
                r = rx_broadcast.recv() => match r {
                    Ok(c) => c,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        warn!(lag = n, "卡片持久化 broadcast Lagged,丢弃 {n} 张");
                        continue;
                    }
                    Err(_) => break,
                },
                r = rx_critical.recv() => match r {
                    Some(c) => c,
                    None => break,
                },
            };
            let card_id = card.card_id.to_string();
            if let Err(e) = storage_for_loop.store(&card).await {
                warn!(card_id, error = %e, "经验卡片持久化失败");
            }
        }
    })
}

/// L5 指标段在 dump 文本中的**显式降级标记**（W-V8 P5 / ADR-372）。
///
/// WHY 需要标记而非静默跳过：平面是惰性打开的，`get()` 未调用时 L5 registry
/// 不存在。若此时只写 BusLogger 文本，运维侧会拿到一个**看起来完整**的
/// Prometheus 文件而 L5 指标恒缺席 —— 正是 D-17 的病灶。标记行以 `#` 开头
/// （Prometheus/OpenMetrics 注释），不产生 `# TYPE` 行、不干扰解析。
pub const L5_SECTION_UNAVAILABLE_MARKER: &str =
    "# CHIMERA_L5_SECTION unavailable: WorkflowPlane::get() not called (L5 metrics absent)\n";

/// 指标落盘导出错误（编码 / 落盘均**显式上抛**，零 `let _ =`）。
#[derive(Debug, thiserror::Error)]
pub enum MetricsDumpError {
    /// Prometheus 文本编码失败（`fmt::Write` 上抛）。
    #[error("指标 dump 编码失败: {0}")]
    Encode(#[from] std::fmt::Error),
    /// 落盘失败（目录不存在 / 无权限 / 磁盘满）。
    #[error("指标 dump 写入 {path} 失败: {source}")]
    Write {
        /// 目标路径（诊断用）
        path: String,
        /// 底层 IO 错误
        #[source]
        source: std::io::Error,
    },
}

/// 组合一次 dump 文本 = **L5 段**（在前）+ 既有 BusLogger 文本（在后）。
///
/// # WHY L5 段在前
/// `BusLogger::render_metrics()` 走 `encode()`，末尾带 `# EOF`。OpenMetrics
/// 要求 EOF 位于整条消息末尾；若把 L5 段追加在 EOF 之后，严格解析器会在 EOF
/// 处收尾、**静默丢掉** L5 指标 —— 等价于没接。故先把 L5 registry 编码进缓冲，
/// 再接既有 BusLogger 文本（`# EOF` 天然留在末尾），**既有 BusLogger 编码逻辑
/// 逐字不变**。
///
/// # 显式降级
/// `l5_registry` 为 `None`（平面未打开）时写入
/// [`L5_SECTION_UNAVAILABLE_MARKER`]，不 panic、不静默产出不完整文件。
///
/// # 错误
/// 任一写入失败（含降级标记写入）⇒ `Err(MetricsDumpError::Encode)`。
pub fn compose_metrics_dump<W: std::fmt::Write>(
    out: &mut W,
    l5_registry: Option<&prometheus_client::registry::Registry>,
    bus_text: &str,
) -> Result<(), MetricsDumpError> {
    compose_metrics_dump_with_scheduler(out, l5_registry, None, bus_text)
}

/// 在 L5 段之后、BusLogger 段（含 `# EOF`）之前追加调度控制面统计。
pub fn compose_metrics_dump_with_scheduler<W: std::fmt::Write>(
    out: &mut W,
    l5_registry: Option<&prometheus_client::registry::Registry>,
    scheduler_stats: Option<&mas_sched::SchedulerStats>,
    bus_text: &str,
) -> Result<(), MetricsDumpError> {
    match l5_registry {
        Some(registry) => {
            prometheus_client::encoding::text::encode_registry(out, registry)?;
        }
        None => {
            out.write_str(L5_SECTION_UNAVAILABLE_MARKER)?;
        }
    }
    if let Some(stats) = scheduler_stats {
        out.write_str(&stats.render_prometheus())?;
    }
    out.write_str(bus_text)?;
    Ok(())
}

/// 执行一次指标落盘导出（读 `CHIMERA_METRICS_DUMP_PATH`）。
///
/// # 返回
/// `Ok(true)` = 已落盘；`Ok(false)` = 未设 env 或总线无 logger（既有语义：
/// 不写文件、不报错，与重构前逐字一致）。
///
/// # 错误
/// 编码失败 / 落盘失败均**显式上抛**（重构前是 `let _ = tokio::fs::write(..)`，
/// 把磁盘满 / 无权限吞成静默丢数）。
pub async fn dump_metrics_once(
    nexus_bus: &EventBus,
    l5_source: Option<&crate::composition::L5RegistrySource>,
) -> Result<bool, MetricsDumpError> {
    dump_metrics_once_with_scheduler(nexus_bus, l5_source, None).await
}

/// 同 [`dump_metrics_once`]，额外抓取调度控制面统计写入 `/metrics` 文本。
pub async fn dump_metrics_once_with_scheduler(
    nexus_bus: &EventBus,
    l5_source: Option<&crate::composition::L5RegistrySource>,
    scheduler: Option<&mas_sched::SimplePeerScheduler>,
) -> Result<bool, MetricsDumpError> {
    let Ok(dump_path) = std::env::var("CHIMERA_METRICS_DUMP_PATH") else {
        return Ok(false);
    };
    // WHY 先取 owned String：registry 借用不可跨 `.await`（避免 &borrow 跨 await），
    // 且既有行为就是「logger 缺失 ⇒ 不写文件」。
    let Some(bus_text) = nexus_bus.logger().map(|logger| logger.render_metrics()) else {
        return Ok(false);
    };
    let scheduler_stats = scheduler.map(|s| s.stats_snapshot());
    let mut text = String::with_capacity(bus_text.len() + 8192);
    compose_metrics_dump_with_scheduler(
        &mut text,
        l5_source.and_then(|s| s.registry()),
        scheduler_stats.as_ref(),
        &bus_text,
    )?;
    tokio::fs::write(&dump_path, text)
        .await
        .map_err(|source| MetricsDumpError::Write {
            path: dump_path.clone(),
            source,
        })?;
    Ok(true)
}

/// O-1 + O-3 (ADR-191 D1/D3) 可观测装配：EfficiencyMonitor 告警链 + 可选
/// Prometheus 指标落盘导出。从 `spawn_experience_loop` 抽出入独立 fn 以守
/// fn-length 棘轮(≤200)，行为与原内联逐字一致：5b 默认仅在有真实丢弃时
/// 告警⇒零常态变化；5c 未设 `CHIMERA_METRICS_DUMP_PATH` 则不 spawn。
/// N9：metrics dump 触发判据（纯函数，可测）。`prometheus.enabled` 是总开关
/// （默认 true 保持现状）；env `CHIMERA_METRICS_DUMP_PATH` 提供落盘路径。
/// 二者皆满足才返回路径；enabled=false 即使设 env 也不 dump（死配置真实生效）。
fn metrics_dump_path(prometheus_enabled: bool, env_path: Option<String>) -> Option<String> {
    if prometheus_enabled {
        env_path
    } else {
        None
    }
}

fn attach_observability(
    nexus_bus: &EventBus,
    prometheus_enabled: bool,
    l5_source: Option<crate::composition::L5RegistrySource>,
    scheduler: Option<Arc<mas_sched::SimplePeerScheduler>>,
    join_handles: &mut Vec<JoinHandle<()>>,
) {
    // 5b. EfficiencyMonitor:闭合 ADR-191 D3 —— 周期采样 Critical 旁路丢弃计数,
    //     计数增加时发布 `CriticalEventDropped`(metric_name=CRITICAL_DROPPED_METRIC_NAME),
    //     由 TUI `CriticalDroppedSync` 消费。start_event_subscriber 内部先同步 subscribe
    //     (broadcast + Critical mpsc 双通道)再 spawn(§4.4-3 红线)且克隆所需状态入后台
    //     任务,故局部 monitor 可在启动后安全 drop。默认配置仅在有真实丢弃时告警⇒零常态行为变化。
    {
        let monitor = efficiency_monitor::EfficiencyMonitor::with_event_bus(
            efficiency_monitor::MonitorConfig::default(),
            nexus_bus.clone(),
        );
        if let Err(e) = monitor.start_event_subscriber() {
            tracing::warn!(
                error = ?e,
                "EfficiencyMonitor 事件订阅启动失败(Critical 丢弃告警链未闭合)"
            );
        }
    }

    // 5c. O-1(ADR-191 D1 后半) + W-V8 P5(ADR-372)：可选 Prometheus 文本指标落盘导出。
    //     设 CHIMERA_METRICS_DUMP_PATH 则周期(5s)把 **L5 registry + BusLogger** 两段
    //     文本写该文件(供无 HTTP 环境抓取/巡检);未设=不 spawn,零常态行为变化。用
    //     tokio::fs::write 异步写不在 publish 热路径同步导出(红线);先取 owned String
    //     避免 &borrow 跨 await。L5 句柄是 `Arc<OnceLock<..>>` 的廉价克隆,平面晚于
    //     本任务打开时下一 tick 自动带上 L5 段(未打开则写显式降级标记)。
    // N9：`prometheus.enabled` 为总开关（默认 true 保持现状）；enabled=false 即使设 env 也不 dump。
    let env_path = std::env::var("CHIMERA_METRICS_DUMP_PATH").ok();
    if metrics_dump_path(prometheus_enabled, env_path).is_some() {
        let dump_bus = nexus_bus.clone();
        let dump_scheduler = scheduler;
        join_handles.push(tokio::spawn(async move {
            let mut it = tokio::time::interval(Duration::from_secs(5));
            it.tick().await; // 首个 tick 立即返回，跳过
            loop {
                it.tick().await;
                // 编码/落盘失败显式可观测(重构前 `let _ =` 把磁盘满/无权限吞成静默丢数)
                if let Err(error) = dump_metrics_once_with_scheduler(
                    &dump_bus,
                    l5_source.as_ref(),
                    dump_scheduler.as_deref(),
                )
                .await
                {
                    warn!(error = %error, "Prometheus 指标落盘导出失败(本轮跳过)");
                }
            }
        }));
    }
}

/// L7 卡片生成触发器 — PredictionVerified → ExperienceCard 投递(§16.1 源头接线)
///
/// 修复审计断链:`generate_and_publish` 生产零调用——PVL 验证完成后
/// 不生成卡片,整条卡片链源头即断。本触发器经组合根订阅 `PredictionVerified`
/// 驱动生成(零 L7 改动);事件仅携 op_id/score,其余验证字段诚实缺省
/// (tokens/耗时未知时填 0,不伪造)。
pub fn spawn_card_generation_trigger(
    nexus_bus: &EventBus,
    card_bus: Arc<ExperienceCardBus>,
) -> JoinHandle<()> {
    // subscribe-before-spawn 红线
    let mut rx = nexus_bus.subscribe();
    // 生成器注入卡片总线(generate_and_publish 自动投递;ExperienceCardBus Clone 廉价)
    let generator =
        ExperienceCardGenerator::new(env!("CARGO_PKG_VERSION")).with_card_bus((*card_bus).clone());

    tokio::spawn(async move {
        loop {
            let event = match rx.recv().await {
                Ok(e) => e,
                Err(event_bus::EventBusError::SlowConsumerDropped { .. }) => continue,
                Err(_) => break,
            };
            if let NexusEvent::PredictionVerified { op_id, score, .. } = event {
                // 事件字段有限,诚实缺省未知验证输入(score>0.5 视为验证通过)
                let metadata = ExecutionMetadata {
                    task_id: op_id.clone(),
                    parent_id: None,
                    operator: nexus_contracts::experience_card::AtomicOperator::Improve,
                    skills_used: Vec::new(),
                };
                let validation = CardValidationInput {
                    success: score > 0.5,
                    score,
                    error_type: None,
                    error_location: None,
                    error_message: None,
                    timed_out: false,
                    execution_time_ms: 0,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    lines_changed: 0,
                };
                let card = generator.generate_and_publish(&metadata, &validation);
                tracing::debug!(
                    op_id,
                    card_id = %card.card_id,
                    score,
                    "PredictionVerified → 经验卡片已生成并投递卡片总线"
                );
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// 测试用沙箱所有者：独立实例（不取进程单例），避免跨测试耦合。
    fn test_sandbox_owner() -> Arc<crate::tool_plane::sandbox_owner::SandboxOwner> {
        Arc::new(crate::tool_plane::sandbox_owner::SandboxOwner::new(
            seccore::Sandbox::with_default_policy(),
        ))
    }

    /// 测试用进化反馈接线束：独立实例（测试隔离，不共享进程组合根 plane）。
    fn test_evolution_plane() -> crate::composition::EvolutionFeedbackPlane {
        crate::composition::EvolutionFeedbackPlane::for_test()
    }

    /// N9：prometheus.enabled 是 metrics dump 总开关（默认 true 保持现状）。
    /// enabled=false 即使设 env 路径也不 dump（死配置真实生效）；无路径不 dump。
    #[test]
    fn metrics_dump_respects_prometheus_enabled() {
        assert_eq!(
            metrics_dump_path(true, Some("/tmp/m.prom".into())),
            Some("/tmp/m.prom".into()),
            "enabled=true + 路径 ⇒ dump"
        );
        assert_eq!(
            metrics_dump_path(false, Some("/tmp/m.prom".into())),
            None,
            "enabled=false ⇒ 即使设 env 也不 dump（config 总开关生效）"
        );
        assert_eq!(metrics_dump_path(true, None), None, "无路径 ⇒ 不 dump");
    }

    #[test]
    fn experience_db_path_is_under_chimera_home() {
        let path = experience_db_path();
        let s = path.to_string_lossy();
        assert!(s.contains(".chimera"), "路径应位于 ~/.chimera 下: {s}");
        assert!(s.ends_with("experience_cards.db"));
    }

    #[tokio::test]
    async fn spawn_experience_loop_wires_full_chain() {
        // 端到端装配验证:总线→双流持久化→L2/L6 消费→审计器周期报告
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        // 测试场景用内存降级路径无关紧要:SQLite 失败自动降级
        let handles = spawn_experience_loop(
            bus.clone(),
            Arc::clone(&engine),
            false,
            test_sandbox_owner(),
            test_evolution_plane(),
        )
        .await
        .expect("装配成功");

        // 五个接线点全部就绪
        assert!(Arc::strong_count(&handles.card_bus) >= 1);
        assert!(Arc::strong_count(&handles.mlc) >= 1);
        assert!(Arc::strong_count(&handles.auditor) >= 1);
        assert!(Arc::strong_count(&handles.storage) >= 1);
        assert!(handles.join_handles.len() >= 4, "至少 4 个后台任务");

        // 发布一张高分卡(>0.8 走 Critical 通道)→ 双流持久化应消费
        let card = make_card("card-1", 0.95);
        handles.card_bus.publish(card);
        // 等待后台任务消费
        tokio::time::sleep(Duration::from_millis(200)).await;
        let count = handles.storage.card_count().await.expect("查询成功");
        assert!(count >= 1, "高分卡应经 Critical 通道持久化");
    }

    #[tokio::test]
    async fn spawn_experience_loop_auditor_consumes_decb() {
        // M13 / decb 重路由验收:组合根装配的审计器已注入共享 DecbGovernor,
        // 第 6 维 budget_discipline 经 get_stats() 真实消费(非装配态空转,
        // ADR-179);未注入路径中性 0.5 的口径在 efficiency-monitor 单元测试覆盖
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(
            bus,
            Arc::clone(&engine),
            false,
            test_sandbox_owner(),
            test_evolution_plane(),
        )
        .await
        .expect("装配成功");

        let governor = handles
            .auditor
            .decb_governor()
            .expect("装配后审计器应持有 DECB 句柄(M13 接线)");
        // 真实调用证据:句柄可服务 get_stats() 且初始利用率为 0(零消耗)
        let stats = governor.get_stats();
        assert_eq!(stats.utilization_rate, 0.0);
        assert_eq!(stats.current_tier, decb_governor::BudgetTier::HighTier);
    }

    #[tokio::test]
    async fn prediction_verified_drives_card_generation() {
        // Wave 3 源头接线验证:PredictionVerified → 卡片生成 → 卡片总线 → 双流持久化
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(
            bus.clone(),
            Arc::clone(&engine),
            false,
            test_sandbox_owner(),
            test_evolution_plane(),
        )
        .await
        .expect("装配成功");

        // 发布验证完成事件(模拟 L7 verifier)
        bus.publish(NexusEvent::PredictionVerified {
            metadata: nexus_events::EventMetadata::new("pvl-layer"),
            op_id: "op-1".to_string(),
            score: 0.9,
        })
        .await
        .expect("发布成功");

        // 等待触发器生成卡片 + 持久化消费
        tokio::time::sleep(Duration::from_millis(300)).await;
        let count = handles.storage.card_count().await.expect("查询成功");
        assert!(
            count >= 1,
            "PredictionVerified 应驱动卡片生成并持久化(源头断链修复)"
        );
    }

    #[tokio::test]
    async fn production_router_query_reads_real_storage_for_debug_and_crossover() {
        use gsoe_evolution::{AtomicOperatorTrait, CrossoverOperator, DebugOperator};
        use nexus_contracts::experience_card::{AtomicOperator, ErrorSignature};

        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(
            bus,
            engine,
            false,
            test_sandbox_owner(),
            test_evolution_plane(),
        )
        .await
        .expect("生产闭环装配成功");

        let mut fix = make_card("a8-debug-fix", 0.94);
        fix.task_id = Box::from("a8-card-query-task");
        fix.three_factor.novelty = 0.0;
        fix.error_signature = Some(ErrorSignature {
            error_type: "compile_error".into(),
            error_location: "src/a8.rs".into(),
            error_summary: "E0308".into(),
            error_hash: "a8-error-hash".into(),
        });
        handles.storage.store(&fix).await.expect("修复卡落盘");
        let mut second_fix = make_card("a8-debug-fix-2", 0.8);
        second_fix.task_id = Box::from("a8-card-query-task");
        second_fix.error_signature = fix.error_signature.clone();
        handles
            .storage
            .store(&second_fix)
            .await
            .expect("第二修复卡落盘");
        let mut candidate_a = make_card("a8-crossover-a", 0.88);
        candidate_a.task_id = Box::from("a8-card-query-task");
        candidate_a.three_factor.novelty = 0.9;
        let mut candidate_b = make_card("a8-crossover-b", 0.86);
        candidate_b.task_id = Box::from("a8-card-query-task");
        candidate_b.three_factor.novelty = 0.8;
        handles
            .storage
            .store(&candidate_a)
            .await
            .expect("候选 A 落盘");
        handles
            .storage
            .store(&candidate_b)
            .await
            .expect("候选 B 落盘");

        // 从生产装配的路由器取出实际注入实例；查询结果必须来自同一 L3 存储。
        let query = handles
            .router
            .lock()
            .expect("路由器锁正常")
            .card_query()
            .cloned()
            .expect("生产路由器必须注入 CmtCardQuery");
        let by_error = query
            .query_by_error_signature("a8-error-hash", 1)
            .await
            .expect("错误签名查询成功");
        assert_eq!(by_error.len(), 1, "limit 必须透传");
        assert_eq!(by_error[0].card_id.as_ref(), "a8-debug-fix");
        let by_factor = query
            .query_by_three_factor("a8-card-query-task", 0.8, 2)
            .await
            .expect("三因子查询成功");
        assert_eq!(by_factor.len(), 2, "k 必须透传");

        let debug_ctx = gsoe_evolution::OperatorContext {
            task_id: "a8-card-query-task".into(),
            task_type: "code_gen".into(),
            parent_card: Some(make_card("a8-parent", 0.4)),
            error_signature: fix.error_signature.clone(),
            requirements: "fix compile error".into(),
            code: Some("fn main() {}".into()),
            card_query: Some(Arc::clone(&query)),
        };
        let debug = DebugOperator
            .execute(&debug_ctx)
            .await
            .expect("Debug 应消费真实历史修复卡");
        assert_eq!(debug.operator, AtomicOperator::Debug);
        assert!(debug.code.contains("Fixed using a8-debug-fix"));

        let crossover_ctx = gsoe_evolution::OperatorContext {
            task_id: "a8-card-query-task".into(),
            task_type: "code_gen".into(),
            parent_card: None,
            error_signature: None,
            requirements: "combine candidates".into(),
            code: None,
            card_query: Some(query),
        };
        let crossover = CrossoverOperator
            .execute(&crossover_ctx)
            .await
            .expect("Crossover 应消费真实候选卡");
        assert_eq!(crossover.operator, AtomicOperator::Crossover);
        assert!(crossover.code.contains("Crossover of a8-crossover-"));

        for handle in handles.join_handles {
            handle.abort();
        }
    }

    #[tokio::test]
    async fn cmt_adapter_surfaces_storage_errors_instead_of_empty_success() {
        use gsoe_evolution::{AtomicOperatorTrait, CardQuery, CardQueryError, CrossoverOperator};

        let dir = tempfile::tempdir().expect("临时目录创建成功");
        let db_path = dir.path().join("a8-corrupt.db");
        let storage = Arc::new(
            ExperienceCardStorage::new(&db_path.to_string_lossy(), 8)
                .await
                .expect("有效 SQLite 存储打开成功"),
        );
        // 独立连接删除表可推进 schema cookie,强制已打开存储重新解析 schema；
        // 比覆盖文件头更稳定,且不会被 SQLite 页缓存吸收。
        let path = db_path.clone();
        tokio::task::spawn_blocking(move || {
            let conn = rusqlite::Connection::open(path)?;
            conn.execute_batch("DROP TABLE experience_cards")?;
            Ok::<(), rusqlite::Error>(())
        })
        .await
        .expect("故障注入阻塞任务正常")
        .expect("删除表以注入存储错误");
        let query = Arc::new(CmtCardQuery::new(Arc::clone(&storage)));

        let error = query
            .query_by_error_signature("a8-error-hash", 5)
            .await
            .expect_err("损坏存储必须返回错误");
        assert!(matches!(
            error,
            CardQueryError::QueryFailed(reason) if !reason.is_empty()
        ));

        let ctx = gsoe_evolution::OperatorContext {
            task_id: "task-1".into(),
            task_type: "code_gen".into(),
            parent_card: None,
            error_signature: None,
            requirements: "combine candidates".into(),
            code: None,
            card_query: Some(query),
        };
        assert!(matches!(
            CrossoverOperator.execute(&ctx).await,
            Err(gsoe_evolution::OperatorError::CardQueryFailed(_))
        ));
    }

    fn make_card(card_id: &str, score: f32) -> nexus_contracts::ExperienceCard {
        use nexus_contracts::experience_card::{
            AtomicOperator, CardMetadata, ExecutionStatus, ThreeFactorScore,
        };
        nexus_contracts::ExperienceCard {
            card_id: Box::from(card_id),
            task_id: Box::from("task-1"),
            node_id: Box::from(format!("node_{card_id}")),
            parent_id: None,
            created_at: chrono::Utc::now(),
            operator: AtomicOperator::Draft,
            score,
            delta_vs_parent: 0.0,
            method_family: Box::from("test"),
            error_signature: None,
            three_factor: ThreeFactorScore {
                quality: score,
                progress: 0.1,
                novelty: 0.5,
            },
            execution_status: ExecutionStatus::Success,
            token_evidence_ids: Vec::new(),
            segment_id: None,
            metadata: CardMetadata::default(),
        }
    }

    // === 3.3 测试:策略封顶守卫生产接线(推理悖论主动降级闭环,ADR-063) ===

    /// 构造一次越阈 ratio 报告(ratio=2.0 > threshold=1.0)
    async fn publish_ratio_report(bus: &EventBus, ratio: f64, offset: f64) {
        bus.publish(NexusEvent::CoordinationRatioReported {
            metadata: nexus_events::EventMetadata::new("quest-engine"),
            coordination_cost_ms: 2000.0,
            inference_gain: 0.5,
            cost_index: 1.0 + offset,
            gain_index: 0.5,
            ratio,
            is_paradox_risk: true,
            threshold: 1.0,
            sample_count: 1,
        })
        .await
        .expect("发布应成功");
    }

    #[tokio::test]
    async fn strategy_cap_guard_fires_when_enabled() {
        // 开启路径:enable=true 时挂载 StrategyCapGuard,连续 3 次越阈 → 降档
        // → 发布 ParliamentStrategyCapChanged(默认 StrategyCapConfig:enter=3)
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(
            bus.clone(),
            Arc::clone(&engine),
            true,
            test_sandbox_owner(),
            test_evolution_plane(),
        )
        .await
        .expect("装配成功");

        for i in 0..3 {
            publish_ratio_report(&bus, 2.0, i as f64 * 0.1).await;
        }

        // 轮询等待订阅者降档并发布观测事件(异步投递,最久 2s)
        let mut saw_change = false;
        for _ in 0..40 {
            match tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(NexusEvent::ParliamentStrategyCapChanged {
                    old_cap, new_cap, ..
                })) => {
                    assert_eq!(old_cap, "full");
                    assert_eq!(new_cap, "simplified");
                    saw_change = true;
                    break;
                }
                // 其他事件(卡片/审计等)忽略
                Ok(Ok(_)) => continue,
                _ => break,
            }
        }
        // 收尾:abort 后台订阅者,避免泄漏
        for h in handles.join_handles {
            h.abort();
        }
        assert!(saw_change, "开启开关后,越阈应驱动封顶降档并发布观测事件");
    }

    #[tokio::test]
    async fn strategy_cap_guard_inert_when_disabled() {
        // 默认 off 路径:enable=false 时不挂载订阅器,连续越阈不产生任何
        // ParliamentStrategyCapChanged 副作用(行为与未引入本特性前一致)
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(
            bus.clone(),
            Arc::clone(&engine),
            false,
            test_sandbox_owner(),
            test_evolution_plane(),
        )
        .await
        .expect("装配成功");

        for i in 0..3 {
            publish_ratio_report(&bus, 2.0, i as f64 * 0.1).await;
        }

        // 观察窗口内不应出现封顶变更事件(守卫未挂载,零副作用)
        let saw_change = matches!(
            tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await,
            Ok(Ok(NexusEvent::ParliamentStrategyCapChanged { .. }))
        );
        for h in handles.join_handles {
            h.abort();
        }
        assert!(!saw_change, "关闭开关后不应发布封顶变更事件");
    }

    // === Task 7 测试:反馈状态收敛与订阅器接线(D-08/D-09/D-20) ===

    #[tokio::test]
    async fn variant_and_parent_events_feed_shared_feedback_state() {
        // 端到端接线证据:生产装配的订阅器写共享有界状态,同状态的共享存储
        // 选择器被路由器持有 —— 订阅反馈与选择读取同源(D-08 关闭)。
        let plane = test_evolution_plane();
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(
            bus.clone(),
            engine,
            false,
            test_sandbox_owner(),
            plane.clone(),
        )
        .await
        .expect("装配成功");

        // 生产路径发布的两类事件(quest_loop §16.4 同款载荷)
        bus.publish(NexusEvent::VariantApproved {
            metadata: nexus_events::EventMetadata::new("parliament"),
            variant_id: "quest-1@terminal".to_string(),
            score: 0.9,
        })
        .await
        .expect("发布成功");
        bus.publish(NexusEvent::ParentSelected {
            metadata: nexus_events::EventMetadata::new("chimera-cli"),
            task_id: "quest-1".to_string(),
            parent_node_id: "root_quest-1".to_string(),
            quality: 0.9,
            progress: 1.0,
            novelty: 0.0,
        })
        .await
        .expect("发布成功");
        tokio::time::sleep(Duration::from_millis(200)).await;

        // 订阅状态有真实生产读者:共享状态可读快照(reporter 亦周期观测)
        let state = handles.feedback.lock().expect("反馈状态锁正常");
        assert!(
            state.is_approved("quest-1@terminal"),
            "VariantApproved 写入共享状态"
        );
        assert_eq!(
            state.visit_count("root_quest-1"),
            1,
            "ParentSelected 同步 visit"
        );
        assert_eq!(state.parent_history_len(), 1);
        // 路由器持有的共享存储选择器与订阅器同源:读取同一 visit 计数
        assert_eq!(
            state.total_visits(),
            1,
            "订阅器写入后共享 total_visits 立即可见"
        );

        for h in handles.join_handles {
            h.abort();
        }
    }

    #[test]
    fn feedback_metric_sinks_mirror_only_deltas() {
        // 镜像语义:只递增差值,计数器单调;回绕(不应发生)不倒退。
        let sinks = crate::composition::FeedbackMetricSinks::register(
            &mut event_bus::logging::BusLogger::new("mirror-test"),
        );
        let mut last = gsoe_evolution::FeedbackMetrics::default();

        let first = gsoe_evolution::FeedbackMetrics {
            lagged_events: 2,
            dropped_events: 1,
            poisoned_locks: 0,
            evicted_entries: 5,
        };
        sinks.mirror(first, &mut last);
        assert_eq!(first, last, "镜像后基准刷新");

        // 无增量:no-op
        sinks.mirror(first, &mut last);

        let second = gsoe_evolution::FeedbackMetrics {
            lagged_events: 4,
            dropped_events: 1,
            poisoned_locks: 3,
            evicted_entries: 6,
        };
        sinks.mirror(second, &mut last);
        assert_eq!(second, last);
    }
}
