//! TUI 应用核心 — 事件循环、渲染与状态管理
//!
//! 对应架构层:L10 Interface
//! 对应创新点:无(用户交互入口)
//!
//! # 设计决策(WHY)
//! - `state` 与 `config` 独立:状态可变,配置只读,分离便于测试
//! - `render` 接收 `&mut Frame`:与 ratatui 的 draw 闭包签名对齐,
//!   支持 TestBackend 内存渲染测试(无需真实终端)
//! - `run` 用 `no_run` 标注:涉及真实终端 IO,测试不调用,仅保证编译
//! - M1 引入 `Panel` trait + `FocusManager` + `CommandPalette` + `PopupStack`:
//!   将原本硬编码在 `app.rs` 中的面板切换/渲染/输入逻辑拆分为可扩展架构,
//!   为 M2/M3/M4 的新面板与控制功能提供插拔点。
//! - M2 迁移 Parliament/Log/Help 到独立模块,并新增 Memory/Security/Health 面板。
//! - M2 清理 `TuiState.current_panel` 双来源:当前面板以 `FocusManager` 为准,
//!   `TuiApp::current_panel()` 对外暴露。
//! - M3 增加鼠标支持、可调整主面板比例、弹窗滚动与确认弹窗处理。

use crate::command_palette::CommandPalette;
use crate::config::TuiConfig;
use crate::data::{StubDataSource, TuiDataSource};
use crate::error::TuiError;
use crate::focus::FocusManager;
use crate::panels::{
    BenchPanel, BlackboardPanel, BudgetPanel, ChatPanel, ChtcPanel, ClvVectorPanel, DagVizPanel,
    DecayPanel, EventStreamPanel, ExperienceCardVizPanel, HealthPanel, HelpPanel,
    InjectionStrategyPanel, LogPanel, McpNodesPanel, MemoryPanel, MetricsDashboardPanel,
    OsaSparsePanel, OverWindowPanel, Panel, ParliamentPanel, PvlScorePanel, QuestPanel,
    ResourceMonitorPanel, ReviewQueuePanel, RouterPanel, SecurityPanel, SelfAssessmentPanel,
    SysinfoPanel, TaskManagerPanel, TimelinePanel,
};
use crate::types::{PanelId, TuiState};
use event_bus::EventBus;

// 子模块声明(Task 1.15 拆分:新增 chat_session / fps_counter / pane_manager)
pub(crate) mod chat_session;
pub(crate) mod event_loop;
pub(crate) mod fps_counter;
/// 表驱动按键派发表(执行层,M6 方向4-A):弹窗键表 / RouteTarget 执行表 /
/// 本地动作派发表从 event_loop.rs 收编至此,与 InputRouter(按键归属)分层分工
pub(crate) mod key_dispatch;
pub(crate) mod mouse;
pub mod notify;
pub(crate) mod pane_manager;
pub(crate) mod render;
pub(crate) mod state;

// 重导出新结构与常量,供子模块通过 `super::` 统一访问(Task 1.15 拆分后单一来源)
// Task 1.15.4:`Rect` / `Instant` / `VecDeque` / `CommandPaletteModel` 已下沉到
// 各自归属的子模块(pane_manager / fps_counter / chat_session),mod.rs 不再直接使用。
// 常量(FPS_DISPLAY_MAX/FPS_WINDOW_SIZE/RATIO_*)仅在 #[cfg(test)] 内联测试中使用,
// 非测试构建下 re-export 无消费者,显式 allow 避免 unused_imports 噪音。
#[allow(unused_imports)]
pub(crate) use chat_session::ChatSession;
#[allow(unused_imports)]
pub(crate) use fps_counter::{FpsCounter, FPS_DISPLAY_MAX, FPS_WINDOW_SIZE};
#[allow(unused_imports)]
pub(crate) use pane_manager::{PaneManager, RATIO_MAX, RATIO_MIN, RATIO_STEP};

/// 伴随面板宽度(字符),与引擎 Chat 模式 CHAT_CONTEXT_WIDTH 对齐(M2 增量3)
const COMPANION_WIDTH: u16 = 30;
/// IDE 三窗格模式左侧栏宽度(字符),与引擎 presets IDE_SIDEBAR_WIDTH 对齐(M3d)
const IDE_SIDEBAR_WIDTH: u16 = 20;
/// IDE 三窗格模式右侧 context 栏宽度(字符),与引擎 presets IDE_CONTEXT_WIDTH 对齐(M3d)
const IDE_CONTEXT_WIDTH: u16 = 28;

/// TUI 应用 — Chimera 终端用户界面核心
///
/// 维护配置与状态,提供:
/// - 终端事件循环(键盘/鼠标事件处理)
/// - 多面板渲染(基于 ratatui 与 `Panel` trait)
/// - 状态管理(面板切换、退出、命令面板、弹窗栈)
///
/// # 线程安全
/// TuiApp 为单线程设计(终端 IO 不支持多线程),`run` 方法独占终端。
///
/// # Task 1.15 拆分后字段布局(18 → 10 字段)
/// 原 18 个字段按职责聚合到 3 个子结构体:
/// - `pane_manager: PaneManager` — 7 个窗格/布局相关字段(main_panel_ratio /
///   companion_visible / prev_panel / bound_companion / active_pane /
///   last_focused / last_area)
/// - `fps_counter: FpsCounter` — 2 个 FPS 相关字段(last_frame_time / frame_times)
/// - `chat_session: ChatSession` — 2 个会话字段(chat_session_id / palette)
///
/// WHY 聚合:单一职责 + 字段数降至 ≤10(spec 1.15.4)+ 后续扩展不膨胀 TuiApp。
pub struct TuiApp {
    /// TUI 配置(只读,构造后不变)
    config: TuiConfig,
    /// 应用状态(可变,事件循环中更新)
    state: TuiState,
    /// 数据源(抽象,支持内存桩、事件管道或测试替身)
    ///
    /// WHY `Box<dyn>`:TUI 主循环不需要知道数据来自 event-bus 还是测试桩;
    /// trait object 避免在 `TuiApp` 上引入泛型,简化 CLI 入口的实例化。
    data_source: Box<dyn TuiDataSource>,
    /// 面板集合
    ///
    /// WHY `Box<dyn Panel>`:M1 用 trait object 实现面板插件化,
    /// 新增面板只需加入此向量,无需修改事件循环。
    panels: Vec<Box<dyn Panel>>,
    /// 焦点管理器
    focus_manager: FocusManager,
    /// 命令面板(`:` 命令栏 + `/` 搜索 + 历史回溯)
    command_palette: CommandPalette,
    /// 窗格管理器 — 持有面板布局、伴随面板、活跃窗格与渲染区域等视图状态
    ///
    /// WHY 集中:7 个相关字段聚合,单一职责(窗格状态),便于后续扩展 PaneMode。
    pub(crate) pane_manager: PaneManager,
    /// FPS 计数器 — 帧时间移动平均与 FPS 计算
    ///
    /// WHY 集中:`last_frame_time` + `frame_times` 聚合,便于扩展 P95/P99 帧时间。
    pub(crate) fps_counter: FpsCounter,
    /// Chat 会话 — 持有会话标识与命令面板 overlay 状态
    ///
    /// WHY 集中:`chat_session_id` + `palette` 聚合,便于扩展多会话/命令历史。
    pub(crate) chat_session: ChatSession,
    /// 异步导出回执(Phase 6B/T6B.5)
    ///
    /// `/export` 的敏感数据扫描 + 序列化 + 写盘全部离开 UI 线程；本字段持有
    /// oneshot 接收端与目标路径,由 `step()` 在后续帧轮询并落状态栏。
    /// `None` = 无在飞导出。
    pub(crate) pending_export: Option<(
        tokio::sync::oneshot::Receiver<Result<(), String>>,
        std::path::PathBuf,
    )>,
    /// 写工具审批请求接收端（第三波 B 批，ADR-232 D6）
    ///
    /// 由组合根 `chimera-cli::commands::tui` 建通道对后经
    /// [`TuiApp::install_approval_requests`] 注入；`step()` 每帧 `try_recv` 成弹窗。
    /// `None` = 该 app 不接审批（测试与 headless 档），此时任务侧一律走拒。
    ///
    /// WHY 挂在 `TuiApp` 而非 `TuiState`：这是 tokio channel 句柄（不可序列化、
    /// 非 Clone 语义参与方），同仓先例是 `pending_export` 与
    /// `experience_card_provider` 都落在 `TuiApp`。
    pub(crate) approval_rx:
        Option<tokio::sync::mpsc::UnboundedReceiver<crate::approval_gate::ApprovalTicket>>,
    /// hook 审计计数提供者（W-H-TUI / ADR-327）
    ///
    /// 由组合根（chimera-cli，`--features hooks` 门控）经
    /// [`TuiApp::install_hook_audit_provider`] 注入；`render_status_bar` 每帧
    /// poll 渲染状态栏追加段。`None` = 未注入（默认构建无 hooks feature）⇒
    /// 状态栏零变化（诚实缺省，`BenchStatsProvider` 未接线同哲学）。
    ///
    /// WHY 挂在 `TuiApp`：进程级 AtomicU64 句柄（非 Clone 序列化参与方），
    /// 与 `pending_export`/`approval_rx` 同仓先例一致。
    hook_audit_provider: Option<std::sync::Arc<dyn crate::panels::HookAuditStatsProvider>>,
    /// 调度控制面统计提供者（组合根注入；未注入时状态栏零渲染段）
    scheduler_stats_provider: Option<std::sync::Arc<dyn crate::panels::SchedulerStatsProvider>>,
    /// 待答的写工具审批：`call_id` → 一次性回执发送端（第三波 B 批）
    ///
    /// WHY 单独一张表而不是把 sender 塞进弹窗：`PopupKind` 要能序列化，sender 不能。
    /// 完整状态是「这张表 ∪ 弹窗栈上的 Approval」，两者的差集都由 `poll_approvals`
    /// 的清扫按**拒**收口 —— 表里有而弹窗没了＝人没同意；弹窗在而表里没有＝答不出去。
    pub(crate) pending_approvals:
        std::collections::HashMap<String, tokio::sync::oneshot::Sender<bool>>,
    /// 导出目录覆盖(Phase 6B/T6B.5):`None` = `~/.chimera/exports`
    ///
    /// WHY 做成可注入字段而非读环境变量:测试需要确定性地指定落盘位置,而
    /// `env::set_var` 是进程级共享态,同一二进制的并发测试会互相污染。
    pub(crate) export_dir: Option<std::path::PathBuf>,
    /// 上一次 Chat 视图 Esc 的毫秒时间戳(Concord W4 T4.5 Esc Esc rewind)
    ///
    /// WHY 不持久化:双击窗口是瞬时交互状态,跨会话无意义。
    last_esc_ms: Option<u64>,
    /// 可选的事件总线引用,用于发布控制请求事件(M4 双向控制)
    ///
    /// WHY Option:测试与普通启动场景可能不需要 EventBus,避免强制依赖。
    event_bus: Option<EventBus>,
    /// v3-engine M3 输出状态(双缓冲 + 首帧标记;None = 未启用 v3 输出路径)
    ///
    /// WHY Option:仅在 `v3-engine` feature 开启且未通过 `CHIMERA_NO_V3_ENGINE`
    /// 禁用时惰性创建;回退路径(ratatui Terminal::draw)不持有该状态。
    v3_output: Option<crate::engine::output::V3Output>,
    /// v3-engine 渲染用内存终端(复用避免每帧重建 TestBackend/Terminal)
    ///
    /// WHY 复用:render_frame_v3 原先每帧新建 TestBackend + Terminal(整帧
    /// Cell 分配);提升为字段后仅终端尺寸变化时重建,消除每帧分配开销
    /// (评估报告 P0-1)。
    v3_term: Option<ratatui::Terminal<ratatui::backend::TestBackend>>,
    /// 终端尺寸缓存(None = 尚未读取；Resize 事件到来时更新)
    ///
    /// WHY 缓存：每帧 `crossterm::terminal::size()` 是一次 ioctl；稳态尺寸不变时
    /// 可复用。正确性由事件循环的 `Event::Resize(w,h)` 分支保证（显式更新缓存）。
    cached_term_size: Option<(u16, u16)>,
    /// 上一轮事件轮询是否无事件(静默帧判定,评估报告 P0-1 DirtyTracker 接线)
    ///
    /// WHY 跨帧状态:事件循环中 poll 超时(无键盘/鼠标事件)意味着面板内部
    /// 状态(选中/滚动)未变;配合 render 前 update 的 dirty_panels 检查,
    /// 可安全跳过主面板区域行的 compat 转换与 diff 比较,仅保留每帧必变的
    /// status_bar 行(帧率/计数)。初始 false 保证首帧全量渲染。
    frame_quiescent: bool,
    /// 最近一次全量渲染的 ratatui 帧缓冲(静默帧复用,P-1,2026-09-06 评估)
    ///
    /// WHY 缓存:静默帧的面板区域与已呈现帧逐字节相同,却仍执行全量
    /// widget 渲染 + 整帧 TestBackend 绘制(评估报告 P-1 热点);缓存上一帧
    /// 后,静默帧只重绘状态行并复用缓存,消除面板渲染开销。
    v3_cached_frame: Option<ratatui::buffer::Buffer>,
    /// 最近一次全量渲染中状态栏的实际区域(P-2 静默帧行号来源)
    ///
    /// WHY 记录而非重算:Dashboard 状态行在 h-2,Chat 视图 statusline 在
    /// h-1,SinglePane 无状态行 —— 静默帧若硬编码 h-2 会漏刷/错刷
    /// (评估报告 P-2:Chat 静默期 statusline 冻结)。由 render_status_bar
    /// 在渲染时写入,字节级同源,SinglePane 保持 None(静默帧零输出)。
    status_bar_area: Option<ratatui::layout::Rect>,
    /// 同步输出模式(P-3 AtomicFrameWriter 接线,ADR-079)
    ///
    /// WHY Option + 启动期一次探测:`probe_sync_output` 会写 DECRQM 查询并
    /// 消费终端应答,必须且只应在 raw mode 开启后、事件循环启动前执行一次;
    /// 非 TTY(测试/管道)降级 Disabled。None = 尚未探测。
    v3_sync_mode: Option<crate::engine::SyncMode>,
    /// 跨帧复用的原子帧写出器(P-3:稳态零再分配,ADR-079 设计意图)
    v3_frame_writer: Option<crate::engine::AtomicFrameWriter>,
    /// 静默帧命中缓存计数(子步骤1 seam:可测性指标)
    ///
    /// WHY 可观测:静默帧复用 `v3_cached_frame` 的次数;测试据此断言静默帧
    /// 确实走了缓存复用分支而非回退全量渲染。无 cfg:统计字段在 v3 关闭时
    /// 恒为 0,开销可忽略。
    v3_silent_hits: u64,
    /// 渲染帧总计数(子步骤1 seam:可测性指标)
    ///
    /// WHY 可观测:每进入 `render_frame_v3` 计 1;测试据此断言渲染次数不超过
    /// 事件轮询次数(帧预算节流时会小于事件数)。无 cfg:统计字段恒 0 安全。
    v3_render_count: u64,
    /// 最近一帧实际参与 diff 比较的行数(F-49 seam:可测性指标)
    ///
    /// WHY 可观测:P-2 行级跳过依赖静默帧 dirty 构造为"clear 后仅 mark 状态行";
    /// 若构造回归为全脏(R5 F-49:DirtyTracker::new 初始全脏而未 clear),
    /// diff 的 Change 集合与输出字节完全不变(内容本就相同),唯一可观测差异
    /// 就是参与比较的行数 —— 测试据此断言该值等于状态行数而非整帧高度。
    /// 无 cfg:统计字段恒 0 安全,赋值 O(h) 开销可忽略。
    v3_quiescent_dirty_rows: u16,
    /// 上一次真实渲染的时刻(PS-1 帧预算节流用)
    ///
    /// WHY `Option`:首帧必须立即渲染(`None` 视为"到期"),避免启动后黑屏到
    /// 第一个帧预算到期。节流语义见 `event_loop.rs` 的 `MIN_FRAME_MS`。
    last_render_at: Option<std::time::Instant>,
    /// ActionRegistry 缓存(B4-S F-13)— 供帮助路径快捷键自动派生共享
    ///
    /// WHY 构造期缓存:render.rs 的 help_context 注入(焦点变化时)与
    /// open_help_action(`?` 键)两条帮助路径此前各自 `ActionRegistry::
    /// with_builtin_domains()` 现场构造;渲染路径虽只在焦点变化时重建快照,
    /// 但 registry 构造含全 domain 扫描,放渲染调用链内与 F-08 反模式同源。
    /// 缓存后两条路径经同一实例调用 `shortcuts_with_registry`,与
    /// panels/mod.rs `shortcuts_with_registry` 契约文档(调用方应优先使用
    /// 本方法)同源成立。
    action_registry: crate::actions::ActionRegistry,
    /// SlashCommandRegistry 缓存(F-08)— 斜杠补全/解析/导航共享
    ///
    /// WHY 构造期缓存:render_slash_overlay 每渲染帧、slash_tab_complete /
    /// submit_slash / handle_slash_key 每次调用此前各自
    /// `with_builtin_commands()` 现场重建(内建命令逐条 register,含
    /// name/别名 HashMap 双键插入)。注册表为编译期静态表
    /// (`BUILTIN_COMMANDS`)派生的纯数据,无内部可变性,四处消费点全部
    /// 只读——构造期建一次存字段,消费点经 `&self.slash_registry` 共享。
    slash_registry: crate::actions::SlashCommandRegistry,
}

/// 按 PanelId 构造面板实例 — 注册序驱动的面板工厂(Concord T1.4)
///
/// WHY 工厂函数:`TuiApp` 面板注册序必须与 `PanelId::REGISTERED_FOCUS_ORDER`
/// 完全一致(P5① 双源收口);以 id 为驱动构造,注册列表由单一事实源
/// 映射而来,新增面板只需在源表加 id + 本函数加分支,INV-F 不变量测试
/// 会即时捕获任何遗漏。
fn make_panel(id: PanelId) -> Box<dyn Panel> {
    match id {
        PanelId::Quest => Box::new(QuestPanel::new()),
        PanelId::Parliament => Box::new(ParliamentPanel::new()),
        PanelId::Budget => Box::new(BudgetPanel::new()),
        PanelId::Memory => Box::new(MemoryPanel::new()),
        PanelId::Security => Box::new(SecurityPanel::new()),
        PanelId::Health => Box::new(HealthPanel::new()),
        PanelId::Log => Box::new(LogPanel::new()),
        PanelId::Help => Box::new(HelpPanel::new()),
        PanelId::Decay => Box::new(DecayPanel::new()),
        PanelId::EventStream => Box::new(EventStreamPanel::new()),
        PanelId::Router => Box::new(RouterPanel::new()),
        PanelId::McpNodes => Box::new(McpNodesPanel::new()),
        PanelId::Chtc => Box::new(ChtcPanel::new()),
        // Concord T1.4:Timeline 接线(P7 历史回放面板,此前仅枚举占位未注册)
        PanelId::Timeline => Box::new(TimelinePanel::new()),
        PanelId::OsaSparse => Box::new(OsaSparsePanel::new()),
        PanelId::ClvVector => Box::new(ClvVectorPanel::new()),
        PanelId::ResourceMonitor => Box::new(ResourceMonitorPanel::new()),
        PanelId::MetricsDashboard => Box::new(MetricsDashboardPanel::new()),
        // Concord T1.4:Sysinfo 接线(系统信息面板,与 ResourceMonitor 互补)
        PanelId::Sysinfo => Box::new(SysinfoPanel::new()),
        PanelId::Chat => Box::new(ChatPanel::new()),
        PanelId::SelfAssessment => Box::new(SelfAssessmentPanel::new()),
        PanelId::DagViz => Box::new(DagVizPanel::new()),
        PanelId::PvlScore => Box::new(PvlScorePanel::new()),
        PanelId::TaskManager => Box::new(TaskManagerPanel::new()),
        PanelId::OverWindow => Box::new(OverWindowPanel::new()),
        // Phase 10 §15.2b/§15.3:经验卡片可视化 + 注入策略面板接线(trait 注入,默认未接线诚实展示)
        PanelId::ExperienceCardViz => Box::new(ExperienceCardVizPanel::new()),
        PanelId::InjectionStrategy => Box::new(InjectionStrategyPanel::new()),
        // v2.3 §(b.6):/bench 基准面板接线(未接线时诚实展示,数据经 provider 注入)
        PanelId::Bench => Box::new(BenchPanel::new()),
        // v2.3 §(b.6)/§(b.4):审查队列面板接线(仅 Certify 渲染为已认证;数据经 provider 注入)
        PanelId::ReviewQueue => Box::new(ReviewQueuePanel::new()),
        // v2.3 §(b.6)/§(b.2):黑板浏览面板接线(按 epistemic 过滤;数据经 provider 注入)
        PanelId::Blackboard => Box::new(BlackboardPanel::new()),
    }
}

impl TuiApp {
    /// 创建 TUI 应用实例,使用默认桩数据源(生产环境应改用 `with_data_source`)。
    pub fn new(config: TuiConfig) -> Result<Self, TuiError> {
        Self::with_data_source(config, Box::new(StubDataSource::new()))
    }

    /// 使用指定数据源创建 TUI 应用
    ///
    /// 生产环境通常传入 `DataPipeline`，测试可传入自定义桩实现。
    ///
    /// # 错误
    /// - `ConfigError`:配置校验失败
    pub fn with_data_source(
        config: TuiConfig,
        data_source: Box<dyn TuiDataSource>,
    ) -> Result<Self, TuiError> {
        config.validate()?;
        // Concord T1.4(P5① 收口):面板注册序派生自 PanelId::REGISTERED_FOCUS_ORDER
        // 单一事实源;29 面板全部注册(FC-05 下线 InjectionStrategy;v2.3 §(b.6) 新增 Bench/ReviewQueue/Blackboard)。
        // FocusManager 遍历序 == PanelId::next/prev 静态环,由 INV-F 不变量测试守护。
        let panels: Vec<Box<dyn Panel>> = PanelId::REGISTERED_FOCUS_ORDER
            .iter()
            .copied()
            .map(make_panel)
            .collect();
        let panel_ids: Vec<PanelId> = panels.iter().map(|p| p.id()).collect();
        let focus_manager = FocusManager::new(panel_ids);
        let state = if config.persist_state && config.state_file_path.exists() {
            // 持久化状态存在时以状态文件为准(用户运行时选择优先)
            TuiState::load_from_file(&config.state_file_path)
        } else {
            // Concord W3 T3.2:无持久化状态时用配置默认视图模式初始化
            // (TuiConfig::default 取 Chat 第一默认,ADR-076;遗留测试可显式置 Dashboard)
            let mut s = TuiState::new();
            s.view_mode = config.default_view_mode;
            s
        };

        // Task 1.15.4:先取出 main_panel_ratio,避免 config 在结构体字面量中被 move 后再使用
        let main_panel_ratio = config.main_panel_ratio;
        let mut app = Self {
            config,
            state,
            data_source,
            panels,
            focus_manager,
            command_palette: CommandPalette::new(),
            // Task 1.15.4:7 个窗格字段聚合到 PaneManager(比例从 config 初始化)
            pane_manager: PaneManager::new(main_panel_ratio),
            // Task 1.15.4:2 个 FPS 字段聚合到 FpsCounter(以当前时间为起点)
            fps_counter: FpsCounter::new(),
            // Task 1.15.4:chat_session_id + palette 聚合到 ChatSession
            // M3b:会话 id 用 uuid v7(时间有序),整个 TuiApp 生命周期复用
            chat_session: ChatSession::new(),
            // Concord W4 T4.5:Esc Esc 双击检测初始无记录
            last_esc_ms: None,
            event_bus: None,
            v3_output: None,
            v3_term: None,
            cached_term_size: None,
            frame_quiescent: false,
            v3_cached_frame: None,
            status_bar_area: None,
            v3_sync_mode: None,
            v3_frame_writer: None,
            v3_silent_hits: 0,
            v3_render_count: 0,
            v3_quiescent_dirty_rows: 0,
            last_render_at: None,
            // B4-S(F-13):帮助路径共享的 registry(构造期一次,渲染路径零重建)
            action_registry: crate::actions::ActionRegistry::with_builtin_domains(),
            // F-08:斜杠注册表构造期一次,四处消费点(补全/提交/导航/渲染)零重建
            slash_registry: crate::actions::SlashCommandRegistry::with_builtin_commands(),
            // Phase 6B/T6B.5:导出改异步后,构造期无在飞任务、无目录覆盖
            pending_export: None,
            approval_rx: None,
            hook_audit_provider: None,
            scheduler_stats_provider: None,
            pending_approvals: Default::default(),
            export_dir: None,
        };
        // F-37:主题强调色装配期注入 —— 面板层仅持 &TuiState 不可达 TuiApp 主题
        // (见 Panel::set_accent),切主题时亦经此广播(cycle_theme_action)。
        app.broadcast_accent();
        Ok(app)
    }

    /// 覆盖导出目录(Phase 6B/T6B.5)
    ///
    /// WHY 公开:导出路径此前只能落在 `~/.chimera/exports`,测试无法断言落盘结果
    /// 而不污染真实用户目录;本 setter 同时给用户自定义位置的能力。
    pub fn set_export_dir(&mut self, dir: std::path::PathBuf) {
        self.export_dir = Some(dir);
    }

    /// 将主题强调色广播到全部面板(F-37)
    ///
    /// WHY 广播:主题色归 `TuiApp`(config.colors.resolve),面板层仅持
    /// `&TuiState`;`Panel::set_accent` 默认 no-op,仅消费 accent 的面板
    /// (现 MetricsDashboard 选中格)覆盖生效,其余面板零改动。
    /// 调用点:装配期(`with_data_source`)与 `cycle_theme_action` 切主题后。
    fn broadcast_accent(&mut self) {
        let accent = self.theme_accent();
        for panel in &mut self.panels {
            panel.set_accent(accent);
        }
    }

    /// 将 EventBus 绑定到已有 TUI 应用
    ///
    /// WHY M4:CLI 在创建 TUI 后注入生产 EventBus,使 TUI 获得双向控制能力。
    pub fn with_event_bus(mut app: Self, bus: EventBus) -> Self {
        app.event_bus = Some(bus);
        app
    }

    /// 接线经验卡片统计提供者(FC-05,2026-09-06 评估)— 运行期替换面板实例
    ///
    /// WHY 运行期替换而非构造期注入:`ExperienceCardVizPanel` 遵循 D-1 trait
    /// 注入(与 SelfAssessment 先例一致),但其数据源(L2 MlcEngine 卡片系统)
    /// 在 chimera-cli 组合根经 `spawn_experience_loop` **异步装配后才就绪**;
    /// 保持 `::new()` 默认桩(未接线时面板诚实展示等待提示),接线失败(闭环
    /// 降级)时面板维持默认态,不阻断 TUI 启动。
    ///
    /// # 参数
    /// - `provider`:经验卡片统计提供者(chimera-cli 组合根构造)
    pub fn install_experience_card_provider(
        &mut self,
        provider: std::sync::Arc<dyn crate::panels::ExperienceCardStatsProvider>,
    ) {
        if let Some(idx) = self.panel_index(crate::types::PanelId::ExperienceCardViz) {
            self.panels[idx] = Box::new(crate::panels::ExperienceCardVizPanel::with_provider(
                provider,
            ));
        }
    }

    /// 注入写工具审批请求接收端（第三波 B 批，ADR-232 D6）
    ///
    /// 组合根建通道对后调用：发送端交编排器（任务侧），接收端留在本 app，
    /// 由 `step()` 每帧轮询成弹窗（`poll_approvals`，B2 落）。
    ///
    /// WHY setter 而非构造参数：`with_data_source` 的签名被测试与三条装配路径共用，
    /// 而对端通道要在 app 建好之后、起编排器之前才成形——与
    /// `install_experience_card_provider` 同一先例（注入式，不加构造 arity）。
    /// 重复调用**替换**旧接收端：让最后一个注入者持有回路，避免两条通道并存时
    /// 弹窗来自 A 而应答流向 B（那会把待批任务永久挂住）。
    pub fn install_approval_requests(
        &mut self,
        rx: tokio::sync::mpsc::UnboundedReceiver<crate::approval_gate::ApprovalTicket>,
    ) {
        self.approval_rx = Some(rx);
    }

    /// WI(/bench 一期)：安装基准统计提供者（chimera-cli build.rs 静态计数 provider）。
    ///
    /// 与 `install_experience_card_provider` 同构（运行期按面板索引替换为带提供者实例）；
    /// 未安装时 `BenchPanel` 维持 awaiting 诚实态。`PanelId::Bench` 已在面板集内，不新增面板。
    pub fn install_bench_provider(
        &mut self,
        provider: std::sync::Arc<dyn crate::panels::BenchStatsProvider>,
    ) {
        if let Some(idx) = self.panel_index(crate::types::PanelId::Bench) {
            self.panels[idx] = Box::new(crate::panels::BenchPanel::with_provider(provider));
        }
    }

    /// W-H-TUI(ADR-327)：安装 hook 审计计数提供者（状态栏追加段数据源）。
    ///
    /// 与 [`Self::install_bench_provider`] 同构（setter 注入，不加构造 arity，
    /// 重复调用替换）；未安装时 `render_status_bar` 零渲染段——默认构建无
    /// `hooks` feature ⇒ 组合根不注入 ⇒ 状态栏与未引入本段前逐位一致。
    /// `render_status_bar` 每帧 poll（Relaxed load，零锁），静默帧复用路径
    /// 同步重绘（event_loop 的 status_bar 字节级重绘保证）。
    pub fn install_hook_audit_provider(
        &mut self,
        provider: std::sync::Arc<dyn crate::panels::HookAuditStatsProvider>,
    ) {
        self.hook_audit_provider = Some(provider);
    }

    /// 安装调度控制面统计提供者（状态栏追加调度段；未注入时零渲染段）。
    pub fn install_scheduler_stats_provider(
        &mut self,
        provider: std::sync::Arc<dyn crate::panels::SchedulerStatsProvider>,
    ) {
        self.scheduler_stats_provider = Some(provider);
    }

    /// 返回配置引用
    pub fn config(&self) -> &TuiConfig {
        &self.config
    }

    /// 返回状态引用
    pub fn state(&self) -> &TuiState {
        &self.state
    }

    /// 返回状态可变引用(测试与外部控制用)
    pub fn state_mut(&mut self) -> &mut TuiState {
        &mut self.state
    }

    /// 返回当前主面板比例(会话级,不持久化)
    ///
    /// Task 1.15.4:委托到 `pane_manager.main_panel_ratio`,保持外部 API 不变。
    pub fn main_panel_ratio(&self) -> f32 {
        self.pane_manager.main_panel_ratio
    }

    /// 返回当前焦点面板
    ///
    /// WHY M1 清理项 #2:`FocusManager` 是当前面板的唯一来源,
    /// 避免与 `TuiState.current_panel` 双来源不一致。
    pub fn current_panel(&self) -> PanelId {
        self.focus_manager.focused()
    }

    /// 返回生产焦点环的面板顺序(注册序)
    ///
    /// WHY 公开(Concord T1.2):双源一致性不变量测试需将 FocusManager 遍历序
    /// 与 `PanelId::next/prev` 静态表对照,暴露/防止 P5① 焦点双源漂移。
    pub fn panel_focus_order(&self) -> &[PanelId] {
        self.focus_manager.panels()
    }

    /// v2.9.0-omega Task 2.6:判断窄视口下是否应折叠伴随面板(响应式布局)
    ///
    /// 委托到 `PaneManager::should_collapse_companion`,集成测试与 CLI 入口
    /// 经此公开方法访问,避免暴露 `pane_manager` 字段(`pub(crate)`)。
    pub fn should_collapse_companion(&self, terminal_width: u16) -> bool {
        self.pane_manager
            .should_collapse_companion(terminal_width, self.config.responsive_collapse_threshold)
    }

    /// 返回静默帧命中缓存计数(PS-1 测试 seam:可测性指标)
    ///
    /// WHY 可观测:验证静默帧确实复用了 `v3_cached_frame` 而非回退全量渲染。
    /// WHY `test` 门控:本访问器仅被 in-crate 测试消费,发布构建中不存在,
    /// 从根源消除 dead_code(而非 `#[allow]` 掩盖)。
    #[cfg(all(test, feature = "v3-engine"))]
    pub(crate) fn silent_hit_count(&self) -> u64 {
        self.v3_silent_hits
    }

    /// 返回渲染帧总计数(PS-1 测试 seam:可测性指标)
    ///
    /// WHY 可观测:验证帧预算节流生效(渲染次数应 ≤ 事件轮询次数)。
    /// WHY `test` 门控:同 `silent_hit_count`,仅测试消费。
    #[cfg(all(test, feature = "v3-engine"))]
    pub(crate) fn render_count(&self) -> u64 {
        self.v3_render_count
    }

    /// 返回最近一帧实际参与 diff 比较的行数(F-49 测试 seam:可测性指标)
    ///
    /// WHY 可观测:验证 P-2 行级跳过真生效(静默帧该值 = 状态行数);
    /// 全脏回归时 = 整帧高度,输出与 Change 均无差异,唯有此值可检。
    /// WHY `test` 门控:同 `silent_hit_count`,仅测试消费。
    #[cfg(all(test, feature = "v3-engine"))]
    pub(crate) fn quiescent_dirty_rows(&self) -> u16 {
        self.v3_quiescent_dirty_rows
    }

    /// 返回当前缓存帧引用(PS-1 测试 seam:静默帧字节等价性测试用)
    ///
    /// WHY 可观测:测试可读取缓存帧与全量帧逐 cell 比对,守护"静默 ≡ 已呈现"不变量。
    /// WHY `test` 门控:同上,仅测试消费。
    #[cfg(all(test, feature = "v3-engine"))]
    pub(crate) fn v3_cached_frame(&self) -> Option<&ratatui::buffer::Buffer> {
        self.v3_cached_frame.as_ref()
    }

    /// 设置静默帧判定状态(PS-1 测试 seam:注入"无事件轮询"模拟)
    ///
    /// WHY 可注入:测试需模拟"无事件"轮询以触发静默帧路径。
    /// WHY `test` 门控:同上,仅测试消费。
    #[cfg(all(test, feature = "v3-engine"))]
    pub(crate) fn set_frame_quiescent(&mut self, v: bool) {
        self.frame_quiescent = v;
    }
}

#[cfg(test)]
mod tests;

/// PS-1 v3 渲染路径不变量测试(零拷贝 / 静默帧 / 帧预算)
///
/// WHY 独立文件:`render_frame_v3` 系列 seam 为 `pub(crate)`,集成测试不可见,
/// 必须挂在 in-crate 模块下;与 `tests.rs`(核心行为)按主题分离,避免单文件膨胀。
/// WHY 同时门控 `v3-engine`:被测对象(`render_frame_v3_to` 等)仅在该 feature 下存在。
#[cfg(all(test, feature = "v3-engine"))]
mod v3_render_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
mod approval_wiring_tests {
    use super::*;
    use crate::approval_gate::{ApprovalRequest, ApprovalTicket};
    use crate::types::ViewMode;

    /// 构造一条待批请求（内容无关，只有 `call_id` 参与断言）
    fn ticket(call_id: &str) -> ApprovalTicket {
        (
            ApprovalRequest {
                call_id: call_id.to_string(),
                tool: "fs.write".to_string(),
                args_preview: "{}".to_string(),
            },
            tokio::sync::oneshot::channel::<bool>().0,
        )
    }

    fn app() -> TuiApp {
        TuiApp::new(TuiConfig {
            default_view_mode: ViewMode::Dashboard,
            persist_state: false,
            ..Default::default()
        })
        .expect("默认配置应可建 app")
    }

    /// B1 骨架断言：默认不接审批；注入后在位；二次注入**替换**而非并存。
    ///
    /// WHY 测"替换"：两条接收端并存时，弹窗会来自 A 而应答流向 B，待批任务被永久
    /// 挂住（比"没接审批"更糟——它看起来在问人）。用两个 sender 的 send 结果区分
    /// 谁还活着，不依赖任何内部表示。
    #[test]
    fn install_approval_requests_is_singular_and_replaces_previous() {
        let mut app = app();
        assert!(
            app.approval_rx.is_none(),
            "未注入时不得持有审批回路（测试与 headless 档一律走拒）"
        );

        let (tx_a, rx_a) = tokio::sync::mpsc::unbounded_channel::<ApprovalTicket>();
        app.install_approval_requests(rx_a);
        assert!(app.approval_rx.is_some(), "注入后接收端应在位");

        let (tx_b, rx_b) = tokio::sync::mpsc::unbounded_channel::<ApprovalTicket>();
        app.install_approval_requests(rx_b);

        assert!(tx_b.send(ticket("call-b")).is_ok(), "后注入者必须持有回路");
        assert!(
            tx_a.send(ticket("call-a")).is_err(),
            "前一个接收端应随替换被丢弃——两条并存会把待批任务挂死"
        );
    }
}
