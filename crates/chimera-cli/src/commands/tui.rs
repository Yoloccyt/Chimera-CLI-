//! `chimera tui` — TUI 交互界面
//!
//! 调用 `chimera-tui` crate 启动 ratatui 终端界面。
//! 生产环境通过 EventBus 订阅实时数据，替代默认的 StubDataSource。
//!
//! # 装配说明(M9 装配收敛,同 M4 六臂先例)
//! bus 来自 dispatch 级共享装配 `AppContext`([`crate::composition::build`],C12
//! 唯一装配点),tui 臂不再自建总线——Quest 编排/经验闭环/握手/Action 编排等
//! 全部事件经共享 bus 对进程内订阅者可见(C3 Critical 旁路由 build() 保证)。
//! Quest 引擎例外地保留臂内构造(带检查点管理器,见 [`assemble_quest_stack`] WHY)。
//!
//! # v3-engine M2 切换(ADR-061)
//! 自研渲染路径默认启用,通过 `--no-v3-engine` flag 或 `CHIMERA_NO_V3_ENGINE=1`
//! 环境变量可回退到 ratatui 路径。兼容窗口已过期，当前保留（ADR-061 未修订）。
//!
//! # 超窗/RAG 链路生产接线(P1,ADR-072)
//! `execute_with_ctx` 组合根创建 `OverWindowBridge`(挂 TUI 会话总线)并注入
//! `OverWindowHandle`(桥 + 会话语料提供者)给 Action 编排器;`overwindow.run`
//! 经 `TuiActionRequested` 协议真实执行两级检索,触发时发布
//! `OverWindowFallbackTriggered` → EventSubscriber → DataPipeline → latest_events
//! → OverWindow 面板结构化展示(零管道侵入)。

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::action_orchestrator::OverWindowHandle;
use crate::composition::AppContext;
use crate::config::ChimeraConfig;
use crate::overwindow_bridge::OverWindowBridge;

/// 从环境变量构造 Quest 编排器配置(H-a:打字机节奏的用户开关)。
///
/// # 环境变量
/// - `CHIMERA_TUI_CHUNK_DELAY_MS`:每**字符**的流式延迟毫秒数;缺省 20ms,
///   设 `0` 关闭打字机节奏(即时上屏,适合长回复/自动化场景)。
///
/// # 返回
/// [`OrchestratorConfig`](crate::orchestrator::OrchestratorConfig):
/// `chunk_delay` 取自环境(非法/缺失回退 20ms),`chunk_batch_chars` 取默认批大小。
///
/// WHY 在组合根读环境而非 `Default::default()` 内:与 `commands/run.rs`
/// (`CHIMERA_RUN_CHUNK_DELAY_MS`)、`commands/chat.rs` 的既有先例一致 ——
/// 配置默认值保持纯函数语义(测试与 bench 可确定复现),环境覆盖只在进程入口发生。
fn orchestrator_config_from_env() -> crate::orchestrator::OrchestratorConfig {
    let delay_ms = std::env::var("CHIMERA_TUI_CHUNK_DELAY_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(20);
    crate::orchestrator::OrchestratorConfig {
        chunk_delay: Duration::from_millis(delay_ms),
        ..Default::default()
    }
}

/// FC-05 适配器(2026-09-06 评估):把 L2 `MlcEngine` 卡片系统统计视图映射为
/// TUI ExperienceCardViz 面板数据。
///
/// WHY 依赖倒置:trait `ExperienceCardStatsProvider` 定义在 chimera-tui(L10),
/// 实现驻留组合根(chimera-cli)——L10 不直接依赖 L2 内部结构,适配器仅做
/// 纯字段映射;`Debug` 手工实现(MlcEngine 未实现 Debug,仅打印 Arc 地址)。
#[derive(Clone)]
struct MlcCardStatsProvider(std::sync::Arc<mlc_engine::MlcEngine>);

impl std::fmt::Debug for MlcCardStatsProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "MlcCardStatsProvider({:p})",
            std::sync::Arc::as_ptr(&self.0)
        )
    }
}

impl chimera_tui::panels::ExperienceCardStatsProvider for MlcCardStatsProvider {
    fn global_stats(&self) -> chimera_tui::panels::ExperienceCardVizStats {
        let v = self.0.card_system_view();
        chimera_tui::panels::ExperienceCardVizStats {
            total_cards: v.total_cards,
            evaluated: v.evaluated,
            unique_errors: v.unique_errors,
            method_distribution: v.method_distribution,
            best_score: v.best_score,
            average_score: v.average_score,
        }
    }
}

/// 调度控制面统计适配器：把 `mas-sched` 快照映射为 TUI 状态栏自足类型。
#[derive(Debug)]
struct TuiSchedulerStatsProvider(std::sync::Arc<mas_sched::SimplePeerScheduler>);

impl chimera_tui::panels::SchedulerStatsProvider for TuiSchedulerStatsProvider {
    fn scheduler_stats(&self) -> chimera_tui::panels::SchedulerMetrics {
        let stats = self.0.stats_snapshot();
        chimera_tui::panels::SchedulerMetrics {
            claims_granted: stats.claims_granted,
            claims_denied: stats.claims_denied,
            denied_quota_exceeded: stats.denied_quota_exceeded,
            denied_rate_limited: stats.denied_rate_limited,
            expired_reaped: stats.expired_reaped,
            handoffs_ok: stats.handoffs_ok,
            active_leases: stats.active_leases,
            total_leases: stats.total_leases,
            declared_peer_limits: stats.declared_peer_limits,
        }
    }
}

/// tui 臂 Quest 栈装配（M9 装配收敛）— 从共享 AppContext 派生会话引擎 + 控制订阅者
///
/// # 参数
/// - `ctx`：dispatch 级共享装配上下文，**bus 唯一来源**（C12 唯一装配点）
/// - `checkpoint_dir`：检查点根目录（B1：与 tui.yaml 同根 `~/.chimera/checkpoints`）
///
/// # 返回
/// `(engine, control_handle)`：
/// - `engine`：带检查点管理器的 QuestEngine（Arc 共享，编排器/经验闭环/Action 编排复用）
/// - `control_handle`：quest-engine 控制事件订阅者后台句柄（调用方负责 abort，
///   遵循 §4.4 反模式 #7 关键路径句柄管理）
///
/// WHY 不用 `ctx.engine`：组合根装配的是裸 `QuestEngine::new`（run.rs:100 同因
/// 注释——CLI 单次运行无检查点需求，且 `~/.chimera` 目录可能不存在导致
/// CheckpointManager 初始化失败风险）；而 tui 臂 B1 依赖 `save_checkpoint`。
/// 故基于 **共享 bus** 臂内构造 `with_checkpoints` 引擎：事件全经 dispatch 共享
/// 总线（装配收敛目标达成），检查点能力对外零变化。
fn assemble_quest_stack(
    ctx: &AppContext,
    checkpoint_dir: std::path::PathBuf,
) -> (Arc<quest_engine::QuestEngine>, tokio::task::JoinHandle<()>) {
    let engine = Arc::new(ctx.engine.with_checkpoint_capability(checkpoint_dir));
    let control_handle =
        quest_engine::spawn_control_subscriber(Arc::clone(&engine), ctx.bus.clone());
    (engine, control_handle)
}

/// TUI 后台任务句柄集合 —— 统一 abort，避免漏清 orphan task（§4.4 #7）。
///
/// WHY 不实现 `Drop`：清理需要先 abort 再 `pipeline.shutdown().await`，
/// `Drop` 不能 async；用显式 `abort_all()` 保持顺序可见、可测。
#[derive(Default)]
struct RuntimeHandles {
    control: Option<tokio::task::JoinHandle<()>>,
    quest: Option<tokio::task::JoinHandle<()>>,
    handshake: Option<tokio::task::JoinHandle<()>>,
    action: Option<tokio::task::JoinHandle<()>>,
}

impl RuntimeHandles {
    fn abort_all(&mut self) {
        for handle in [
            self.control.take(),
            self.quest.take(),
            self.handshake.take(),
            self.action.take(),
        ]
        .into_iter()
        .flatten()
        {
            handle.abort();
        }
    }
}

/// 执行 tui 命令 — 兼容层 thin wrapper（M9 装配收敛，同 M4 六臂先例）
///
/// 独立调用场景（库调用方）经组合根装配 ephemeral AppContext；
/// dispatch 主链直接调 [`execute_with_ctx`] 共享 dispatch 级 AppContext
/// （C12 唯一装配点）。
pub async fn execute(config: &ChimeraConfig, no_v3_engine: bool, protocol: bool) -> Result<()> {
    let ctx = crate::composition::build(config)?;
    execute_with_ctx(&ctx, config, no_v3_engine, protocol).await
}

/// tui 命令主体 — 复用 dispatch 级共享装配 AppContext（M9 装配收敛）
///
/// `config`：已加载的合并配置。当前消费 `enable_strategy_cap`（经验闭环
/// 策略封顶守卫开关，§16.1 装配参数）；装配面（bus）一律来自 `ctx`。
///
/// `no_v3_engine`：来自 CLI `--no-v3-engine` flag，true 时设置
/// `CHIMERA_NO_V3_ENGINE=1` 环境变量，使 `TuiApp::render` 走 ratatui 回退路径。
///
/// `protocol`：WI-01 协议模式开关（Quest 生命周期经 AppOp/AppEvent 协议面驱动）。
///
/// # 迁移要点（M9）
/// - `bus` 一律来自 `ctx`（dispatch 级 C12 装配），tui 臂不再自建总线；
///   协议/非协议两分支及下游全部组件（EventSubscriber/编排器/经验闭环/
///   握手/Action 编排/超窗桥）共享同一 bus，事件对进程内订阅者全量可见。
/// - Quest 引擎保留臂内构造（[`assemble_quest_stack`]），检查点能力零变化。
/// - 对外行为/输出/退出码与迁移前一致。
pub async fn execute_with_ctx(
    ctx: &AppContext,
    config: &ChimeraConfig,
    no_v3_engine: bool,
    protocol: bool,
) -> Result<()> {
    apply_v3_engine_fallback_flag(no_v3_engine);

    // M9: bus 取自 dispatch 级共享装配 AppContext(C12),tui 臂不再自建总线;
    // Quest 编排器/经验闭环/Action 编排等均订阅此同一共享总线,
    // TUI ↔ 各后台组件的事件回环对进程内全部订阅者可见。
    let bus = ctx.bus.clone();
    // EventSubscriber::new 内部先同步 subscribe，再 spawn 后台转发任务，
    // 遵循 subscribe-before-spawn 规则(§4.4 反模式 #3)。
    let subscriber = chimera_tui::EventSubscriber::new(bus.clone());

    let tui_config = load_merged_tui_config();
    // B2:策展配置在 tui_config 被 move 进 TuiApp 前提取(编排器 compact 消费)
    let curation_cfg = tui_config.curation.clone();

    // WI-01 协议模式独立成函数，保持组合根主体可读且受 fn-length 棘轮约束。
    if protocol {
        return execute_protocol_tui(ctx, bus, tui_config).await;
    }

    // M4 review fix:启动 quest-engine 控制事件订阅者,
    // 消费 TUI 发布的 QuestPauseRequested/QuestResumeRequested,
    // 形成 TUI → EventBus → 上游处理 → 状态反馈的端到端路径。
    // B1(2026-09-06 复评):启用检查点管理器 —— `/quest checkpoint` 编排命令
    // 依赖 engine.save_checkpoint;目录与 tui.yaml 同根(~/.chimera/checkpoints)。
    // M9:引擎/订阅者改经 assemble_quest_stack 从共享 ctx 装配(见该函数 WHY)。
    //
    // Phase 6A/T6A.4:整块**上移到数据管道之前**——它只依赖 ctx/bus,与 TuiApp
    // 构造无关,而上移后它产出的 `engine` 就能让下面两个 SQLite 打开并行。
    // 订阅者提早启动对 §4.4 红线 3（broadcast 先 subscribe 再 spawn）只会更安全。
    let checkpoint_dir = chimera_tui::TuiConfig::default_path()
        .parent()
        .map(|p| p.join("checkpoints"))
        .unwrap_or_else(|| std::path::PathBuf::from(".chimera/checkpoints"));
    let (engine, control_handle) = assemble_quest_stack(ctx, checkpoint_dir);

    // Quest 分解管线:启动 Quest 编排器,消费 TUI 发布的 TuiChatSubmitted,经真实 L9
    // QuestEngine 分解为任务 DAG 并批聚合流式回发(H-a)。复用上方 engine(与控制订阅者
    // 共享),create_quest 内部广播的 QuestCreated 经同一 bus 同步点亮 Quest 面板。
    // 节奏与批大小经 orchestrator_config_from_env() 构造(打字机延迟可经
    // CHIMERA_TUI_CHUNK_DELAY_MS 关闭)。
    let quest_handle = crate::orchestrator::spawn_quest_orchestrator(
        bus.clone(),
        Arc::clone(&engine),
        orchestrator_config_from_env(),
    );
    let mut handles = RuntimeHandles {
        control: Some(control_handle),
        quest: Some(quest_handle),
        ..Default::default()
    };

    // Phase 6A/T6A.4:两个互不依赖的 SQLite 打开并行,而非先后各等一次。
    // - build_data_pipeline:MetricsHistory(`~/.chimera` 指标历史库,内部 spawn_blocking)
    // - spawn_experience_loop:§16.1 经验卡片闭环的 L3 双流持久化库
    // WHY join 而非串行:两段都是"打开即返回句柄"的冷启动 IO,串行代价 = t1+t2,
    // 并行 = max(t1,t2);二者共享的只有 bus/engine/tui_config,无数据依赖。
    // WHY 经验闭环失败仍降级:闭环装配是增强链路,失败经 warn 可观测,不阻断启动
    // (与 TuiBible 回退同款错误处理准则)。
    let (pipeline, experience_result) = tokio::join!(
        build_data_pipeline(subscriber, &tui_config),
        crate::experience_loop::spawn_experience_loop_with_scheduler(
            bus.clone(),
            Arc::clone(&engine),
            config.enable_strategy_cap,
            // W1-A（P-4）：进程唯一沙箱所有者 —— 拦截率报告器与命令执行链
            // 共享同一沙箱实例（SecurityInterceptionReported 不再低估）。
            crate::tool_plane::shared_sandbox_owner(),
            // Task 7(D-20):组合根唯一进化反馈接线束 —— 经验闭环与 evolve
            // 编排器共享同一 router/反馈状态,不再各自建第二实例。
            ctx.evolution_feedback_plane.clone(),
            // W-V8 P5（ADR-372）：L5 指标 registry 只读句柄 —— 既有
            // CHIMERA_METRICS_DUMP_PATH 落盘路径追加编码 L5 段（D-17 残留闭合）。
            // 句柄不触发惰性打开：wiki 平面未开时落盘写显式降级标记。
            Some(ctx.workflow.l5_registry_source()),
            Some(Arc::clone(&ctx.sched)),
            // N9：`monitoring.prometheus.enabled` 作为 metrics dump 总开关（死配置转正）。
            config.monitoring.prometheus.enabled,
        )
    );
    // WHY 下划线前缀持有:绑定存活至函数结束,保持后台任务与 Arc 句柄生命周期。
    let experience_loop_handles = match experience_result {
        Ok(handles) => Some(handles),
        Err(e) => {
            tracing::warn!(error = %e, "经验卡片闭环装配失败,降级运行(闭环不可用)");
            None
        }
    };

    // 创建 TUI 应用，使用实时数据管道而非空桩。
    let mut app =
        chimera_tui::TuiApp::with_data_source(tui_config, Box::new(Arc::clone(&pipeline)))
            .context("TUI 初始化失败")?;

    // M4:将 EventBus 注入 TUI,使控制面板可发布请求事件。
    // 保留 bus 所有权,后续仍需要克隆给上游控制订阅者。
    app = chimera_tui::TuiApp::with_event_bus(app, bus.clone());

    // §16.1 经验卡片闭环装配(Phase 10 审计修复 Wave 1):组合根接线
    // ExperienceCardBus 主链 — L3 SQLite 双流持久化(含 Critical 高分卡) +
    // L2 MlcEngine 卡片消费 + L6 算子反馈回流 + RuntimeAuditor 五维报告
    // 周期发布(打通 SelfAssessmentPanel) + 协调度量订阅器。

    // FC-05(2026-09-06 评估):经验卡片可视化面板接线 —— 组合根注入 L2
    // MlcEngine 卡片系统统计(运行期真实数据,不再恒显 "Awaiting")。
    // 闭环装配失败(handles = None)时面板维持默认未接线状态(诚实提示),
    // 与经验闭环降级策略一致,不阻断启动。
    if let Some(handles) = &experience_loop_handles {
        app.install_experience_card_provider(Arc::new(MlcCardStatsProvider(Arc::clone(
            &handles.mlc,
        ))));
    }
    app.install_scheduler_stats_provider(Arc::new(TuiSchedulerStatsProvider(Arc::clone(
        &ctx.sched,
    ))));

    // W-H-TUI（ADR-327）：hook 审计计数注入状态栏（--features hooks 门控；
    // 非 hooks 构建零代码零符号——状态栏零变化）。与 protocol 分支同源装配。
    #[cfg(feature = "hooks")]
    app.install_hook_audit_provider(std::sync::Arc::new(
        crate::tool_plane::hooked_provider::TuiHookAuditStatsProvider,
    ));

    // §16.1 L9 组件装配(Phase 10 审计修复 Wave 2):Ambient Mode 后台常驻订阅器 +
    // Quest 生命周期组件桥。R3-W1：运行时所有权归 AppContext（幂等共享）——
    // 传 TUI 带检查点能力的引擎视图（与 ctx.engine 浅共享状态，Ambient 检查点可用）。
    let card_bus = experience_loop_handles
        .as_ref()
        .map(|handles| Arc::clone(&handles.card_bus));
    let _runtime = ctx.ensure_quest_runtime(
        Arc::clone(&engine),
        quest_engine::QuestRuntimeConfig::default(),
        crate::composition::default_quest_runtime_ports(card_bus),
    );

    // Concord W10 T10.2(ADR-082):启动协议握手应答器 — 响应 TUI 启动时
    // 发布的 TuiHello,协商兼容级别并回 TuiHelloAck(SEC-4 一次性);
    // 必须在 TUI run() 前 spawn(subscribe-before-spawn,不错过启动瞬间握手)。
    handles.handshake = Some(crate::handshake::spawn_handshake_responder(bus.clone()));

    let overwindow = build_overwindow_handle(bus.clone(), Arc::clone(&pipeline))?;

    // FC-2(ADR-081):/compact 策展的结构化会话消息提供者 —— 与超窗语料闭包
    // 同源(DataPipeline 快照),但保留 ChatMessage 角色(Pinned 保护段判定依赖),
    // 供编排器 compact 分支执行 RuleCurationPolicy 并回写历史。
    let pipeline_for_compact = Arc::clone(&pipeline);
    let chat_provider: crate::action_orchestrator::ChatMessagesProvider = Arc::new(move || {
        chimera_tui::TuiDataSource::snapshot(&*pipeline_for_compact)
            // Phase 6B/T6B.2：快照字段改 `Arc<Vec<_>>`，此处按 provider 契约交出
            // owned `Vec`（冷路径：只在 `/compact` 编排命令触发时复制一次）
            .map(|snapshot| (*snapshot.chat_messages).clone())
            .unwrap_or_default()
    });

    // 写工具审批通道：接收端注入 app，发送端交下面的编排器（B1 收下不取用，B3 换档）
    let approval_gate = install_approval_gate(&mut app);

    // P0 交互链:启动 Action 编排器,消费命令面板/斜杠/面板派发的 TuiActionRequested,
    // 按 action_id 域前缀路由:quest.* 驱动同一 engine 真实执行,回发 TuiActionCompleted/Failed。
    // UI 本地态动作由 TUI 本地 dispatch_action 处理,不到达此处(误达则回 Failed)。
    handles.action = Some(crate::action_orchestrator::spawn_action_orchestrator(
        bus.clone(),
        Arc::clone(&engine),
        Some(overwindow),
        Some(chat_provider),
        // B2:/compact 策展配置随 TuiConfig 四源合并后透传编排器
        curation_cfg,
        // 写工具审批闸门：agent.chat 进 LLM 循环时，写调用逐条经它弹窗问人
        Some(approval_gate),
    ));

    // 启动 TUI 事件循环(阻塞直到用户退出)
    // WHY 先保存结果再 shutdown:即使 run() 返回 Err,也必须清理 DataPipeline
    // 后台任务,避免 orphan task(§4.4 反模式 #7)。
    let run_result = app.run().context("TUI 运行失败");

    // 中止受管的四个后台句柄（控制订阅者/编排器/握手/Action 编排）；
    // `_quest_loop`/`_ambient_handle` 未纳入 RuntimeHandles，持有至函数结束
    // （TUI 后即进程终止，属进程 teardown 语义；若未来 TUI 可重入需纳入 abort 集）。
    handles.abort_all();

    // 中止并清理数据管道后台任务。
    pipeline.shutdown().await;

    tracing::info!("TUI 已退出");
    run_result
}

/// WI-01 协议模式：协议数据源、控制/编排器与运行期清理自成生命周期。
async fn execute_protocol_tui(
    ctx: &AppContext,
    bus: event_bus::EventBus,
    tui_config: chimera_tui::TuiConfig,
) -> Result<()> {
    tracing::info!("TUI 协议模式: Quest 生命周期经 AppOp/AppEvent 协议面驱动");
    let mut protocol_ds = chimera_tui::ProtocolDataSource::new(
        chimera_tui::DataSourceConfig::from_tui_config(&tui_config),
    );
    protocol_ds
        .start_session("tui-protocol", "run-1")
        .await
        .context("协议会话启动失败")?;
    let mut app = chimera_tui::TuiApp::with_data_source(tui_config, Box::new(protocol_ds))
        .context("TUI 初始化失败")?;
    app = chimera_tui::TuiApp::with_event_bus(app, bus.clone());
    app.install_bench_provider(std::sync::Arc::new(
        crate::bench_provider::StaticBenchProvider,
    ));
    app.install_scheduler_stats_provider(Arc::new(TuiSchedulerStatsProvider(Arc::clone(
        &ctx.sched,
    ))));
    #[cfg(feature = "hooks")]
    app.install_hook_audit_provider(std::sync::Arc::new(
        crate::tool_plane::hooked_provider::TuiHookAuditStatsProvider,
    ));

    // 复用组合根共享引擎视图（浅 Clone 共享 Quest 注册表与 EventBus），不再新建空状态源。
    let engine = Arc::new(ctx.engine.clone());
    let _runtime = ctx.ensure_quest_runtime(
        Arc::clone(&engine),
        quest_engine::QuestRuntimeConfig::default(),
        crate::composition::default_quest_runtime_ports(None),
    );
    let mut handles = RuntimeHandles {
        control: Some(quest_engine::spawn_control_subscriber(
            Arc::clone(&engine),
            bus.clone(),
        )),
        quest: Some(crate::orchestrator::spawn_quest_orchestrator(
            bus.clone(),
            Arc::clone(&engine),
            orchestrator_config_from_env(),
        )),
        ..Default::default()
    };
    let run_result = app.run().context("TUI 协议模式运行失败");
    handles.abort_all();
    tracing::info!("TUI 协议模式退出");
    run_result
}

/// v3-engine M2(ADR-061):CLI flag 优先,设置 env var 让 TuiApp 在渲染时
/// 通过 `v3_engine_disabled_by_env()` 检测到回退意图。WHY env var 而非直接
/// 传参:TuiApp 已封装好双路径分发,env var 是最小侵入式回退通道,且支持
/// 不修改 CLI 时通过环境变量回退(CI/运维场景友好)。
fn apply_v3_engine_fallback_flag(no_v3_engine: bool) {
    if no_v3_engine {
        std::env::set_var("CHIMERA_NO_V3_ENGINE", "1");
        tracing::info!("v3-engine 已通过 --no-v3-engine flag 禁用,回退到 ratatui 路径");
    } else {
        tracing::info!("启动 TUI 交互界面(v3-engine 默认启用)");
    }
}

/// 加载 TUI 专用持久化配置(~/.chimera/tui.yaml)并叠加 TuiBible 四源合并。
///
/// WHY 必须在 DataPipeline 构造前加载: `DataSourceConfig::from_tui_config`
/// 需读取 tui_config.tick_interval_ms(P1 tick 配置修复,ADR-072;原实现用
/// DataSourceConfig::default() 导致该配置生产断线)。
/// (theme/colors/main_panel_ratio/tick_interval_ms),覆盖默认值;
/// 文件不存在时 load_from_file 静默返回默认配置(首次启动场景)。
///
/// Concord T1.5(P4① 接线):TuiBible 四源 Figment 合并(默认→
/// ~/.chimera/tui_bible.yaml→CHIMERA_BIBLE_* 环境变量→CLI),在 TuiConfig
/// 持久化加载之后、DataPipeline/TuiApp 构造之前应用,使下游全部消费
/// 合并后的配置。WHY 损坏文件回退默认而非阻断启动:TuiBible 是体验增强
/// 配置,不应成为启动单点故障;回退经 warn 日志可观测(错误处理准则)。
fn load_merged_tui_config() -> chimera_tui::TuiConfig {
    let tui_config = {
        let tui_path = chimera_tui::TuiConfig::default_path();
        match chimera_tui::TuiConfig::load_from_file(&tui_path) {
            Ok(persisted) => {
                tracing::debug!(
                    path = %tui_path.display(),
                    "Loaded persisted TuiConfig"
                );
                persisted
            }
            Err(e) => {
                tracing::warn!(
                    path = %tui_path.display(),
                    error = %e,
                    "Failed to load TuiConfig, using defaults"
                );
                chimera_tui::TuiConfig::default()
            }
        }
    };
    let mut cfg = tui_config;
    match chimera_tui::TuiBible::load() {
        Ok(bible) => {
            cfg.apply_bible_overrides(&bible);
            tracing::info!(
                theme = ?bible.theme,
                key_bindings = bible.key_bindings.len(),
                "TuiBible 四源合并完成并已应用到 TuiConfig"
            );
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "TuiBible 加载失败(文件损坏或环境变量非法),回退默认配置"
            );
        }
    }
    cfg
}

/// 构建数据管道：将事件聚合为 TUI 可消费的统一快照。
///
/// tick 间隔来自持久化 TuiConfig(修复 F-4:SetTickInterval 持久化后
/// 下次启动经 from_tui_config 生效;运行时改值见 event_loop 提示语义)。
/// Concord T1.6(P4②):接入指标历史持久化层——打开失败(磁盘/权限)时
/// 降级为无持久化管道并 warn,不阻断启动(错误处理准则)。
async fn build_data_pipeline(
    subscriber: chimera_tui::EventSubscriber,
    tui_config: &chimera_tui::TuiConfig,
) -> Arc<chimera_tui::DataPipeline> {
    match chimera_tui::MetricsHistory::open_default().await {
        Ok(history) => {
            tracing::debug!(
                path = %history.db_path().display(),
                "MetricsHistory 已接线到 DataPipeline(慢同步 1s + 回填 30s)"
            );
            Arc::new(chimera_tui::DataPipeline::new_with_history(
                subscriber,
                chimera_tui::DataSourceConfig::from_tui_config(tui_config),
                Arc::new(history),
            ))
        }
        Err(e) => {
            tracing::warn!(
                error = %e,
                "MetricsHistory 打开失败,降级为无持久化管道(趋势图无跨重启回填)"
            );
            Arc::new(chimera_tui::DataPipeline::new(
                subscriber,
                chimera_tui::DataSourceConfig::from_tui_config(tui_config),
            ))
        }
    }
}

/// 建写工具审批通道对：接收端注入 app，返回发送端交编排器（第三波 B 批）。
///
/// WHY 抽成函数而非内联在 `execute_with_ctx`：后者是组合根装配序列，物理行数本就贴着
/// §6.1 的 200 行红线走，把通道对与它的三条 WHY 内联进去即越线（本批实测 195 → 205）；
/// 与同文件 `build_overwindow_handle` 的既有处置一致——装配步骤
/// 各自成函数，调用处一眼可读。
///
/// WHY 必须在 `app.run()` 之前调用：若晚于帧循环启动，任务侧发来的请求在本帧取不到，
/// 而通道另一端尚未建立 ⇒ 任务读到 `Disconnected`，按 fail-closed 走拒——那会把
/// "还没来得及问人"误记成"人不同意"，是本能力最不可接受的假阴性。
fn install_approval_gate(
    app: &mut chimera_tui::TuiApp,
) -> chimera_tui::approval_gate::ApprovalGate {
    let (gate, rx) = tokio::sync::mpsc::unbounded_channel();
    app.install_approval_requests(rx);
    gate
}

/// P1(ADR-072):构造超窗兜底桥并返回注入 Action 编排器所需的 [`OverWindowHandle`]。
///
/// 桥挂 TUI 会话总线——触发时发布 OverWindowFallbackTriggered,经 subscriber
/// → pipeline 进入 latest_events,由 OverWindow 面板结构化展示(闭环断点 F-3 修复)。
/// WHY 会话级桥而非全局共享总线:保持 TUI 会话隔离(总线共享见 ADR-072 结论,
/// 避免大爆炸式改造);桥的 provider 闭包由 overwindow_bridge 内部组装。
fn build_overwindow_handle(
    bus: event_bus::EventBus,
    pipeline: Arc<chimera_tui::DataPipeline>,
) -> Result<OverWindowHandle> {
    let bridge = Arc::new(OverWindowBridge::new(bus).context("OverWindowBridge 初始化失败")?);
    // 会话语料提供者 = Chat 消息 + Quest 标题(pipeline 快照派生;空语料时
    // overwindow.run 由编排器明确失败,不空跑)。
    let pipeline_for_corpus = Arc::clone(&pipeline);
    Ok(OverWindowHandle::new(
        Arc::clone(&bridge),
        Arc::new(move || {
            chimera_tui::TuiDataSource::snapshot(&*pipeline_for_corpus)
                .ok()
                .map(|snapshot| {
                    let mut corpus = String::new();
                    // Phase 6B/T6B.2：字段是 `Arc<Vec<_>>`，`for` 位不做 deref  coercion，
                    // 显式 iter()（语义不变：仍按入栈顺序遍历整段历史）
                    for msg in snapshot.chat_messages.iter() {
                        corpus.push_str(&msg.content);
                        corpus.push('\n');
                    }
                    for quest in &snapshot.quest_list {
                        corpus.push_str(&quest.title);
                        corpus.push('\n');
                    }
                    corpus
                })
                .unwrap_or_default()
        }),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::composition;
    use nexus_contracts::{MultimodalInput, UserIntent};
    use nexus_events::NexusEvent;
    use uuid::Uuid;

    /// 构造最小 UserIntent(与 run.rs 测试同形,仅驱动引擎发布事件)
    fn test_intent(text: &str) -> UserIntent {
        UserIntent {
            intent_id: format!("intent-{}", Uuid::now_v7()),
            raw_text: text.to_string(),
            multimodal_inputs: vec![MultimodalInput::Text(text.to_string())],
            risk_level: 0,
        }
    }

    /// M9 装配收敛:tui 臂 Quest 栈事件经 dispatch 共享 ctx.bus 对外部订阅者可见
    /// (M4 先例 run_events_visible_on_shared_context_bus 的 tui 臂版本)。
    /// 迁移前 tui 臂自建私有总线,QuestCreated 等事件对进程内订阅者零可见;
    /// 迁移后 engine 经 [`assemble_quest_stack`] 挂在共享 bus 上,事件流全量可见。
    /// 此测试先行失败(红):assemble_quest_stack 尚不存在。
    #[tokio::test]
    async fn tui_events_visible_on_shared_context_bus() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        // §4.4 反模式 3:先 subscribe 再驱动 tui 臂装配,否则事件静默丢失
        let mut rx = ctx.bus.subscribe();
        let tmp = tempfile::tempdir().expect("临时检查点目录应可创建");
        let (engine, control_handle) = assemble_quest_stack(&ctx, tmp.path().to_path_buf());
        engine
            .create_quest(test_intent("评审增量验证:分解并总结"))
            .await
            .expect("Quest 分解应成功");
        let mut saw_quest_created = false;
        // 超时轮询:事件已进 broadcast 缓冲,等待接收即可
        for _ in 0..40 {
            match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(NexusEvent::QuestCreated { .. })) => {
                    saw_quest_created = true;
                    break;
                }
                Ok(Ok(_)) => continue, // 其他事件跳过
                _ => break,
            }
        }
        control_handle.abort();
        assert!(
            saw_quest_created,
            "QuestCreated 应在组合根共享 bus 上可见(tui 臂不再自建私有 bus,M9)"
        );
    }

    /// M9 零变化回归:B1(2026-09-06 复评)要求 tui 臂引擎保留检查点能力——
    /// `/quest checkpoint` 编排命令依赖 `engine.save_checkpoint`。
    /// 若误用组合根裸 engine(`QuestEngine::new`,无 CheckpointManager),
    /// save_checkpoint 将以 "checkpoints disabled" 失败;本测试锁死迁移前后
    /// 均为 with_checkpoints 构造的行为等价性。同时断言 CheckpointSaved(Critical 级)
    /// 同经共享 bus 可见,验证检查点事件流也不落私有总线。
    /// 此测试先行失败(红):assemble_quest_stack 尚不存在。
    #[tokio::test]
    async fn tui_quest_stack_preserves_checkpoint_capability() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        let mut rx = ctx.bus.subscribe();
        let tmp = tempfile::tempdir().expect("临时检查点目录应可创建");
        let (engine, control_handle) = assemble_quest_stack(&ctx, tmp.path().to_path_buf());
        let quest = engine
            .create_quest(test_intent("检查点能力零变化回归"))
            .await
            .expect("Quest 分解应成功");
        let checkpoint = engine
            .save_checkpoint(&quest.quest_id)
            .await
            .expect("检查点保存应成功(B1 能力须在迁移后保留)");
        let mut saw_checkpoint_saved = false;
        for _ in 0..40 {
            match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(NexusEvent::CheckpointSaved { .. })) => {
                    saw_checkpoint_saved = true;
                    break;
                }
                Ok(Ok(_)) => continue,
                _ => break,
            }
        }
        control_handle.abort();
        assert!(!checkpoint.checkpoint_id.is_empty());
        assert!(
            saw_checkpoint_saved,
            "CheckpointSaved 应在组合根共享 bus 上可见(检查点事件流不落私有总线)"
        );
    }

    /// R3-W1：TUI 派生检查点引擎视图与 AppContext 共享同一运行时（不另起第二份）。
    #[tokio::test]
    async fn tui_runtime_is_owned_by_app_context_and_shared() {
        let ctx = composition::build(&ChimeraConfig::default()).expect("装配应成功");
        let tmp = tempfile::tempdir().expect("临时检查点目录应可创建");
        let (engine, control_handle) = assemble_quest_stack(&ctx, tmp.path().to_path_buf());
        let first = ctx.ensure_quest_runtime(
            Arc::clone(&engine),
            quest_engine::QuestRuntimeConfig::default(),
            composition::default_quest_runtime_ports(None),
        );
        let second = ctx.ensure_quest_runtime(
            Arc::new(ctx.engine.clone()),
            quest_engine::QuestRuntimeConfig::default(),
            composition::default_quest_runtime_ports(None),
        );
        assert!(
            Arc::ptr_eq(&first, &second),
            "TUI 检查点视图与组合根引擎视图共享同一状态，不得启动第二份运行时"
        );
        assert!(first.handle_count() >= 1);
        control_handle.abort();
    }

    /// M9 源码守卫:tui.rs **生产代码段**(#[cfg(test)] 模块之前、剥除行注释后)
    /// 不得再出现自建总线装配点 —— 将"收敛后生产代码自建总线清零"的验收口径
    /// 固化为可持续回归的测试(扫描器先例:chimera-tui event_coverage_drift_test)。
    /// WHY 剥注释:注释里的历史提及不算装配点;WHY 截断 #[cfg(test)]:
    /// 测试代码自身会引用被禁字面量做断言,须排除在扫描面之外。
    /// WHY concat! 拼接被禁字面量:使对本文件的朴素 grep 零命中,
    /// 与"生产代码自建总线清零"的验收口径完全一致。
    #[test]
    fn tui_production_code_has_no_private_event_bus() {
        let forbidden = concat!("EventBus", "::new()");
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands/tui.rs");
        let text = std::fs::read_to_string(&path).expect("tui.rs 应可读");
        let production = text
            .split("#[cfg(test)]")
            .next()
            .expect("应存在 #[cfg(test)] 测试模块分隔");
        let code_only: String = production
            .lines()
            .map(|line| match line.find("//") {
                Some(i) => &line[..i],
                None => line,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !code_only.contains(forbidden),
            "tui 臂生产代码不得自建 EventBus(M9 装配收敛:bus 一律来自 dispatch 共享 AppContext)"
        );
    }
}
