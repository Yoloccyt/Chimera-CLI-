//! 中文资源表(ADR-029,v3.1 M0 种子集)
//!
//! 对应架构层:L10 Interface
//!
//! # 说明
//! M0 阶段提供覆盖核心界面元素的种子文案(应用名/面板标题/状态栏/交互动作/
//! 会话状态)。M2 阶段将抽取全部面板 UI 文案至此表。`SEED_KEYS` 列出所有
//! 种子 key,`i18n` 测试据此校验中英表对齐(禁止半译)。

/// 种子 key 清单 — 中英表必须同时覆盖的核心文案键
///
/// WHY 集中声明:i18n 单测遍历此清单校验 zh/en 表对齐,避免新增文案时
/// 只加一种语言导致运行时半译(部分中文部分英文)。
pub const SEED_KEYS: &[&str] = &[
    "app.name",
    // 面板标题
    "panel.quest.title",
    "panel.task.title",
    "panel.chat.title",
    "panel.monitor.title",
    // PS-2 U-4:退化尺寸统一提示
    "panel.too_small",
    // F-17(B5-U):六面板共用页脚文案(原 render.rs FOOTER_TEXT 常量迁键)
    "panel.footer",
    // PS-2 批次2:GQEP 覆盖率无事件载体,如实标注未上报
    "panel.metrics.coverage_unreported",
    "panel.log.title",
    "panel.help.title",
    // 面板边框标题(M2 i18n Slice 2,带前后置空格供边框排版)
    "panel.border.quest",
    "panel.border.parliament",
    "panel.border.budget",
    "panel.border.memory",
    "panel.border.security",
    "panel.border.health",
    "panel.border.log",
    "panel.border.help",
    "panel.border.decay",
    "panel.border.eventstream",
    "panel.border.router",
    "panel.border.mcp",
    "panel.border.chtc",
    "panel.border.timeline",
    "panel.border.osa",
    "panel.border.clv",
    "panel.border.resources",
    "panel.border.metrics",
    "panel.border.sysinfo",
    "panel.border.task",
    "panel.border.chat",
    // polish-v2.7 P1-5:自评仪表盘面板
    "panel.border.self_assessment",
    // closure Stage B-10:DAG 可视化面板
    "panel.border.dag_viz",
    // Phase 10 §15.2b/§15.3:经验卡片可视化 + 注入策略面板
    "panel.border.experience_card_viz",
    "panel.border.injection_strategy",
    // v2.3 §(b.6):/bench 基准面板(复用 criterion 117/46 + 门触发率 + 检索延迟 + 一致率)
    "panel.border.bench",
    "panel.bench.subtitle",
    "panel.bench.awaiting",
    "panel.bench.total_benches",
    "panel.bench.slo_breaches",
    "panel.bench.retrieval_p99",
    "panel.bench.agreement",
    "panel.bench.certifiable",
    "panel.bench.slo_thresholds_total",
    "panel.bench.unavailable",
    // v2.3 §(b.6)/§(b.4):审查队列面板(AdversarialReview 可视化；仅 Certify 渲染为已认证)
    "panel.border.review_queue",
    "panel.review.subtitle",
    "panel.review.certified",
    "panel.review.claim_pending",
    "panel.review.retracted",
    "panel.review.none",
    // v2.3 §(b.6)/§(b.2):黑板浏览面板(MLC 协作态投影按 epistemic 过滤)
    "panel.border.blackboard",
    "panel.blackboard.subtitle",
    "panel.blackboard.none",
    "panel.blackboard.filter",
    // 面板正文标签(U-3:i18n 从 chrome 扩展到面板正文)
    "panel.budget.title",
    "panel.budget.tier",
    "panel.budget.coefficient",
    "panel.budget.consumption",
    "panel.budget.remaining",
    "panel.budget.utilization",
    "panel.budget.status",
    "panel.budget.alert",
    "panel.budget.hint",
    // Concord T1.7:预算指标陈旧提示(budget_metrics_ttl_ms 消费)
    "panel.budget.stale",
    // Concord W2:斜杠界面辅助键——仅静态 t! 使用的键入清单;经注册表/分流器
    // 动态 tr 的键(slash.tier.*/slash.agent_template.*/slash.error.*)不入清单,
    // 中英覆盖由 slash_registry::all_command_title_keys_resolve_in_both_locales 守护
    "slash.todo",
    "slash.surface.title",
    "status.colon_deprecated",
    // Concord W3:会话模式 composer 提示(Normal 态占位)
    "chat.composer_hint",
    "panel.memory.cache_hit_rate",
    "panel.memory.evictions",
    "panel.memory.context_window",
    "panel.memory.compressed_ratio",
    "panel.memory.cache_hits",
    "panel.memory.cache_misses",
    "panel.memory.tier",
    "panel.memory.storage",
    "panel.memory.hit_rate_history",
    // 帮助面板体(M2 i18n Slice 3)
    "help.header",
    "help.section.global",
    "help.section.panel",
    "help.sc.next",
    "help.sc.prev",
    "help.sc.jump",
    "help.sc.command",
    "help.sc.search",
    "help.sc.submit",
    "help.sc.cancel",
    "help.sc.ratio_up",
    "help.sc.ratio_down",
    "help.sc.quit",
    "help.sc.help",
    "help.sc.theme",
    "help.sc.layout",
    "help.sc.gjump",
    "help.sc.top",
    "help.sc.bottom",
    "help.sc.fkeys",
    "help.sc.panel_actions",
    // F-17/F-46(B5-U):Help 面板滚动提示/命令语法说明/品牌行迁键
    // (zh/en 同值的 help.brand 亦走键表,豁免棘轮移除后由扫描门守护增量)
    "help.scroll_hint",
    "help.commands.line1",
    "help.commands.line2",
    "help.commands.line3",
    "help.brand",
    // Health 面板体(M2 i18n Slice 4)+ 共享图表标题
    "health.events",
    "health.slow_consumers",
    "health.avg_latency",
    "health.active_quests",
    "health.paused_quests",
    "health.score",
    "chart.event_rate_history",
    // 状态栏
    "status.mode",
    "status.locale",
    "status.view",
    "status.panel",
    "status.tick",
    "status.fps",
    "status.frame",
    "status.ratio",
    // W-H-TUI(ADR-327):hook 审计计数段 label（注入 provider 后渲染）
    "status.hooks",
    // 调度控制面统计段 label（注入 scheduler provider 后渲染）
    "status.scheduler",
    "status.theme",
    "status.layout",
    "status.chat_pending",
    "status.quit_confirm",
    // PS-2(F-1):协议握手回执上屏(ADR-082;app/state.rs 消费)
    "status.handshake.full",
    "status.handshake.degraded",
    "status.handshake.refused",
    // FC-A:投票诚实降级
    "status.vote_unwired",
    // B1:未接线命令的具体指引
    "slash.unwired.fork",
    "slash.unwired.undo",
    "slash.unwired.redo",
    // B1 同批:/mcp 注册为 Orchestrated 但 TUI 无 MCP 数据链,补具体指引(对齐 fork/undo/redo)
    "slash.unwired.mcp",
    // 输入模式
    "mode.normal",
    "mode.insert",
    "mode.command",
    // 交互动作(与 actions 域标题对齐)
    "action.agent.chat",
    "action.quest.pause",
    "action.overwindow.run",
    "action.export.run",
    "action.view.switch_layout",
    "action.view.toggle_companion",
    "action.view.cycle_companion",
    "action.view.focus_pane",
    "action.panel.drill_down",
    "action.system.toggle_locale",
    "action.monitor.pause_sampling",
    "action.monitor.time_window",
    "action.viz.switch_dimension",
    "action.view.apply_saved",
    "action.config.edit",
    "action.quest.jump",
    // 对话会话状态
    "chat.status.thinking",
    "chat.status.tool",
    "chat.status.idle",
    // 通用提示
    "hint.palette",
    "hint.help",
    "hint.bar",
    // I-2(2026-09-06 评估):Chat 视图下面板切换键的诚实提示(不可见切换)
    "hint.panel_switch_in_chat",
    // 命令面板(M2 统一命令面板 overlay)
    "palette.title",
    "palette.hint",
    // U-3 面板正文收口:Health 系统资源摘要标签
    "health.cpu",
    "health.ram",
    "health.disk",
    "health.net",
    // U-3 面板正文收口:Router 面板
    "panel.router.body_title",
    "panel.router.hot_capabilities",
    "panel.router.no_hot_capabilities",
    "panel.router.hits",
    "panel.router.low",
    "panel.router.latency",
    // U-3 面板正文收口:Decay 面板
    "panel.decay.coefficient",
    "panel.decay.high_decay",
    "panel.decay.cycle_start",
    "panel.decay.no_cycle",
    "panel.decay.recent_events",
    "panel.decay.no_events",
    "panel.decay.breakers",
    "panel.decay.history",
    // U-3 面板正文收口:OverWindow 面板(P1 遗留字面量迁移)
    "panel.overwindow.title",
    "panel.overwindow.body_title",
    "panel.overwindow.empty",
    "panel.overwindow.hint",
    "panel.overwindow.corpus",
    "panel.overwindow.window",
    "panel.overwindow.candidates",
    "panel.overwindow.loaded",
    "panel.overwindow.discarded",
    "panel.overwindow.more",
    // F-30(B5-U):DAG 面板标题/等待提示/截断提示
    "panel.dag.title",
    "panel.dag.awaiting",
    "panel.dag.more",
    // U-3 第二波:Quest 面板正文
    "panel.quest.body_title",
    "panel.quest.no_active",
    "panel.quest.mode",
    "panel.quest.priority",
    "panel.quest.no_tasks",
    "panel.quest.tasks_label",
    "panel.quest.total",
    "panel.quest.done",
    "panel.quest.running",
    "panel.quest.pending",
    "panel.quest.detail_title",
    "panel.quest.detail_id",
    "panel.quest.detail_mode",
    "panel.quest.detail_checkpoint",
    "panel.quest.detail_tasks",
    "panel.quest.detail_task_list",
    // U-3 第二波:Parliament 面板正文
    "panel.parliament.body_title",
    "panel.parliament.no_events",
    "panel.parliament.detection",
    "panel.parliament.for",
    "panel.parliament.against",
    "panel.parliament.failed",
    "panel.parliament.immune",
    // PS-2 批次1:议会治理态势(事件快照取代 L10→L8 越层直调)
    "panel.parliament.governance",
    "panel.parliament.no_data",
    "panel.parliament.coordination",
    "panel.parliament.gain",
    "panel.parliament.cap",
    "panel.parliament.immune_unreported",
    // U-3 第二波:Security 面板正文与详情
    "panel.security.body_title",
    "panel.security.no_events",
    "panel.security.detection",
    "panel.security.frozen",
    // PS-2(F-6):子代理失败态势(security.rs 右栏 + app/state.rs 告警)
    "panel.security.agent_failures",
    "panel.security.agent_failure_total",
    // L4 第三波 R-05:沙箱违规打标计数(security.rs 右栏;SecuritySync 事件计数)
    "panel.security.sandbox_violation_flags",
    "status.agent_failure",
    "panel.security.detail_type",
    "panel.security.detail_quest",
    "panel.security.detail_reason",
    "panel.security.detail_frozen",
    "panel.security.detail_time",
    "panel.security.detail_vuln",
    "panel.security.detail_failed_total",
    "panel.security.detail_detection_rate",
    "panel.security.detail_suggestion",
    "panel.security.detail_operation",
    "panel.security.detail_action",
    "panel.security.detail_safety",
    "panel.security.detail_block_reason",
    "panel.security.detail_veto_title",
    "panel.security.detail_audit_title",
    "panel.security.detail_asa_title",
    // U-3 第二波:Log 面板正文
    "panel.log.body_title",
    "panel.log.no_matching",
    "panel.log.showing",
    "panel.log.of",
    "panel.log.events",
    "panel.log.keyword",
    "panel.log.topic",
    "panel.log.level",
    "panel.quest.batch_pause",
    "panel.quest.batch_cancel",
    "panel.quest.quests",
    // B4-I(F-04):src/app 层用户可见文案迁入(状态栏/弹窗 prompt);
    // panel.border.pvl_score 同批(pvl_score 边框改走键表)
    "panel.border.pvl_score",
    "status.monitor_paused",
    "status.monitor_resumed",
    "status.monitor_window",
    "status.clv_range_autoscale",
    "status.clv_range_fixed",
    "status.clv_range",
    "status.no_viz_dimension",
    "status.no_saved_view",
    "status.view_applied",
    "status.jumped_eventstream_no_quest",
    "status.jumped_eventstream_multi_quest",
    "status.filter_requires_arg",
    "status.invalid_topic",
    "status.level_requires_arg",
    "status.invalid_level",
    "status.panel_requires_name",
    "status.unknown_panel",
    "status.action_timeout",
    "status.invalid_vote_cmd",
    "status.export_csv_prompt",
    "status.export_failed",
    "status.export_blocked",
    // Phase 6B/T6B.5:导出转异步后的"进行中"态(终态在后续帧落状态栏)
    "status.export_pending",
    "status.export_interrupted",
    // B4-I(F-65 补口):导出成功 + 窗格技术标签(focus_pane 提示)
    "status.exported",
    "status.pane.none",
    "status.pane.main",
    "status.pane.nth",
    "status.request_published",
    "status.publish_failed",
    "status.event_bus_unavailable",
    "status.pause_quest",
    "status.resume_quest",
    "status.cancel_quest",
    "status.terminate_quest",
    "status.vote_on_proposal",
    "status.tick_interval_set",
    "status.jumped_eventstream_filtered",
    "status.tick_restart_hint",
    "status.panel_not_registered",
    "status.data_source_unavailable",
    // 前缀键瞬显(动态消费:prefix_hint_entries 返回键,渲染时才 tr())
    "prefix.hint.g_top",
    "prefix.hint.g_jump",
    "prefix.hint.w_hl",
    "prefix.hint.w_jk",
    "prefix.hint.w_cycle",
    // 通用
    "common.none",
];

/// 译文表的第 1 段（键域 `app.name` … `status.view_dashboard`）
///
/// WHY 分段：`pub fn lookup` 原本单函数 >600 行，破「单函数 ≤200 行」红线
///（G-48 / `scripts/fnlen_baseline.txt`）。分段表**保持原表序与分派机制不变**：
/// 每段仍是同形 `match`，由 `lookup` 依序短路尝试 ⇒ 匹配语义逐字等价。
/// （段内行数不写死在此——无门校验它，写了就是下一个漂移项。）
fn lookup_table_1(key: &str) -> Option<&'static str> {
    let v = match key {
        "app.name" => "Chimera 交互式终端",
        "panel.quest.title" => "任务",
        "panel.task.title" => "任务调度",
        "panel.chat.title" => "对话",
        "panel.monitor.title" => "系统监控",
        "panel.metrics.coverage_unreported" => "覆盖率未上报(无事件载体)",
        "panel.log.title" => "日志",
        "panel.help.title" => "帮助",
        "panel.border.quest" => " 任务 ",
        "panel.border.parliament" => " 议会 ",
        "panel.border.budget" => " 预算 ",
        "panel.border.memory" => " 内存 ",
        "panel.border.security" => " 安全 ",
        "panel.border.health" => " 健康 ",
        "panel.border.log" => " 系统日志 ",
        "panel.border.help" => " 帮助 ",
        "panel.border.decay" => " 衰减 ",
        "panel.border.eventstream" => " 事件流 ",
        "panel.border.router" => " 路由统计 ",
        "panel.border.mcp" => " MCP 节点 (MCP Nodes) ",
        "panel.border.chtc" => " CHTC 适配器 ",
        "panel.border.timeline" => " 时间线 ",
        "panel.border.osa" => " OSA 稀疏 ",
        "panel.border.clv" => " CLV 向量 ",
        "panel.border.resources" => " 资源 ",
        "panel.border.metrics" => " 指标仪表盘 ",
        "panel.border.sysinfo" => " 系统信息 ",
        "panel.border.task" => " 任务管理 ",
        "panel.border.chat" => " 对话 ",
        // polish-v2.7 P1-5:自评仪表盘面板
        "panel.border.self_assessment" => " 自我评估 ",
        // closure Stage B-10:DAG 可视化面板
        "panel.border.dag_viz" => " DAG 可视化 ",
        // Phase 10 §15.2b/§15.3:经验卡片可视化 + 注入策略面板
        "panel.border.experience_card_viz" => " 经验卡片 ",
        "panel.border.injection_strategy" => " 注入策略 ",
        "panel.border.bench" => " 基准 ",
        "panel.bench.subtitle" => "基准摘要（criterion 数据先行）",
        "panel.bench.awaiting" => "等待基准数据源接入（criterion 管道未接线）",
        "panel.bench.total_benches" => "已登记基准数",
        "panel.bench.slo_breaches" => "SLO 违约数",
        "panel.bench.retrieval_p99" => "检索 P99（毫秒）",
        "panel.bench.agreement" => "裁判一致率",
        "panel.bench.certifiable" => "自动化结果可认证",
        "panel.bench.slo_thresholds_total" => "SLO 阈值总数",
        "panel.bench.unavailable" => "N/A（数据源未接线）",
        "panel.border.review_queue" => " 审查队列 ",
        "panel.review.subtitle" => "对抗审查队列",
        "panel.review.certified" => "已认证",
        "panel.review.claim_pending" => "认领（未认证）",
        "panel.review.retracted" => "已撤回（未认证）",
        "panel.review.none" => "无审查项",
        "panel.border.blackboard" => " 黑板 ",
        // B4-I(F-04):pvl_score 边框键补齐(原 PanelId::title() 硬编码英文,未入键表)
        "panel.border.pvl_score" => " PVL 评分 ",
        // B4-I(F-65):panel.name.* 30 键 — tab 栏/状态栏面板名动态查表
        // (PanelId::name_key() 匹配返回键名,值与 panel.border.* 文案对齐、去边框空格;
        //  键经运行时变量传入 t!(),无静态调用点,故不入 SEED_KEYS,
        //  zh/en 对齐由 i18n_completeness_test 的专项守护断言承担)
        "panel.name.quest" => "任务",
        "panel.name.parliament" => "议会",
        "panel.name.budget" => "预算",
        "panel.name.memory" => "内存",
        "panel.name.security" => "安全",
        "panel.name.health" => "健康",
        "panel.name.log" => "系统日志",
        "panel.name.help" => "帮助",
        "panel.name.decay" => "衰减",
        "panel.name.eventstream" => "事件流",
        "panel.name.router" => "路由统计",
        "panel.name.mcp" => "MCP 节点 (MCP Nodes)",
        "panel.name.chtc" => "CHTC 适配器",
        "panel.name.timeline" => "时间线",
        "panel.name.osa" => "OSA 稀疏",
        "panel.name.clv" => "CLV 向量",
        "panel.name.resources" => "资源",
        "panel.name.metrics" => "指标仪表盘",
        "panel.name.sysinfo" => "系统信息",
        "panel.name.task" => "任务管理",
        "panel.name.chat" => "对话",
        "panel.name.self_assessment" => "自我评估",
        "panel.name.dag_viz" => "DAG 可视化",
        "panel.name.pvl_score" => "PVL 评分",
        "panel.name.overwindow" => "超窗兜底",
        "panel.name.experience_card_viz" => "经验卡片",
        "panel.name.injection_strategy" => "注入策略",
        "panel.name.bench" => "基准",
        "panel.name.review_queue" => "审查队列",
        "panel.name.blackboard" => "黑板",
        "panel.blackboard.subtitle" => "黑板协作态（按认识类型）",
        "panel.blackboard.none" => "无黑板条目",
        "panel.blackboard.filter" => "认识类型过滤",
        "panel.budget.title" => "预算",
        "panel.budget.tier" => "当前档位",
        "panel.budget.coefficient" => "系数",
        "panel.budget.consumption" => "消耗",
        "panel.budget.remaining" => "剩余",
        "panel.budget.utilization" => "利用率",
        "panel.budget.status" => "状态",
        "panel.budget.alert" => "告警",
        "panel.budget.hint" => "预算档位控制成本系数与阈值。",
        "panel.budget.stale" => "数据过期（预算指标超期未更新）",
        // Concord W2(T2.5):斜杠命令标题键(经 SlashCommandRegistry 动态 tr,
        // 不进 SEED_KEYS;中英覆盖由 i18n_completeness_test 专项断言守护)。
        "slash.session.new" => "新建会话",
        "slash.session.clear" => "清空对话历史",
        "slash.session.compact" => "压缩上下文",
        "slash.session.resume" => "恢复历史会话",
        "slash.session.fork" => "分叉会话",
        "slash.session.side" => "旁路问答",
        "slash.session.rename" => "重命名会话",
        "slash.session.export" => "导出会话",
        "slash.session.undo" => "撤销上条消息",
        "slash.session.redo" => "重做",
        "slash.session.exit" => "退出 TUI",
        "slash.model.model" => "切换模型",
        "slash.model.mode" => "审批模式循环",
        "slash.model.plan" => "进入 Plan 模式",
        "slash.model.permissions" => "查看能力档位",
        "slash.quest.list" => "Quest 列表",
        "slash.quest.show" => "Quest 详情",
        "slash.quest.pause" => "暂停 Quest",
        "slash.quest.resume" => "恢复 Quest",
        "slash.quest.cancel" => "取消 Quest",
        "slash.quest.checkpoint" => "Quest 检查点",
        "slash.quest.priority" => "调整优先级",
        "slash.quest.vote" => "议会投票",
        "slash.agent.list" => "Agent 列表",
        "slash.agent.spawn" => "拉起子 Agent",
        "slash.agent.inspect" => "查看 Agent 状态",
        "slash.agent.cancel" => "取消 Agent",
        "slash.code.init" => "生成项目说明脚手架",
        "slash.code.diff" => "查看 Git 差异",
        "slash.code.review" => "请求代码评审",
        "slash.code.mention" => "引用文件入上下文",
        "slash.code.wiki" => "RepoWiki 操作",
        "slash.code.mcp" => "MCP 管理",
        "slash.view.dashboard" => "切到仪表盘模式",
        "slash.view.chat" => "切到会话模式",
        "slash.view.theme" => "切换主题",
        "slash.view.layout" => "切换布局模式",
        "slash.view.statusline" => "状态栏配置",
        "slash.view.vim" => "Vi 编辑模式开关",
        "slash.view.config" => "打开配置面板",
        "slash.view.debug_config" => "配置分层诊断",
        "slash.view.locale" => "切换语言",
        "slash.view.focus" => "聚焦视图",
        "slash.view.search" => "关键字过滤",
        "slash.view.filter" => "主题过滤",
        "slash.view.level" => "级别过滤",
        "slash.view.panel" => "切换面板",
        "slash.view.bench" => "基准面板",
        "slash.system.status" => "状态总览",
        "slash.system.doctor" => "配置健康自检",
        "slash.system.audit" => "审计日志查询",
        "slash.system.parliament" => "议会状态",
        "slash.system.help" => "帮助",
        "slash.system.feedback" => "提交反馈",
        // Concord W2 斜杠界面辅助键(静态 t! 使用,进 SEED_KEYS)
        "slash.todo" => "命令已登记,后续波次接线(诚实反馈)",
        "slash.tier.instant" => "即时",
        "slash.tier.orchestrated" => "编排",
        "slash.tier.agent" => "Agent",
        "slash.surface.title" => " 斜杠命令 ",
        "slash.error.unknown" => "未知命令",
        "slash.error.usage" => "用法",
        "slash.error.hint" => "输入 / 查看命令列表",
        "slash.agent_template.review" => "请评审以下内容：",
        "slash.agent_template.init" => "请为本项目生成 AGENTS.md 说明：",
        "slash.agent_template.side" => "旁路问答（不进主会话）：",
        "slash.agent_template.feedback" => "反馈内容：",
        "status.colon_deprecated" => "提示：':' 已弃用,请改用 '/' 斜杠命令(v2.27.0 移除)",
        "chat.composer_hint" => "按 i 开始输入,或按 / 打开命令",
        "status.view_chat" => "已切换到会话模式(\\ 切回仪表盘)",
        "status.view_dashboard" => "已切换到仪表盘模式(\\ 切回会话)",
        // 前缀键瞬显(components::prefix_hint;条目与 input::router 的
        // route_gprefix/route_wprefix 同源,呈现时才经 tr() 解析)
        "prefix.hint.g_top" => "g — 跳到顶部",
        "prefix.hint.g_jump" => "1-9/0 — 跳转到对应面板",
        "prefix.hint.w_hl" => "h/l — 左/右切换焦点窗格",
        "prefix.hint.w_jk" => "j/k — 上/下切换焦点窗格",
        "prefix.hint.w_cycle" => "w — 循环切换焦点窗格",
        _ => return None,
    };
    Some(v)
}

/// 译文表的第 2 段（键域 `chat.plan_card.title` … `status.data_source_unavailable`）
///
/// WHY 分段：`pub fn lookup` 原本单函数 >600 行，破「单函数 ≤200 行」红线
///（G-48 / `scripts/fnlen_baseline.txt`）。分段表**保持原表序与分派机制不变**：
/// 每段仍是同形 `match`，由 `lookup` 依序短路尝试 ⇒ 匹配语义逐字等价。
/// （段内行数不写死在此——无门校验它，写了就是下一个漂移项。）
fn lookup_table_2(key: &str) -> Option<&'static str> {
    let v = match key {
        // Concord W3 T3.3:会话流内嵌卡片
        "chat.plan_card.title" => "计划：",
        "chat.reflection_card.title" => "失败复盘",
        "chat.reflection_card.failed" => "执行失败",
        "chat.reflection_card.cancelled" => "已取消",
        "chat.reflection_card.completed" => "已完成",
        "chat.reflection_card.hint" => "可检查事件日志与 Quest 详情定位原因",
        // Concord W4 T4.1:审批模式三态(T4.1/ADR-074)
        "approval.mode.normal" => "普通",
        "approval.mode.plan" => "规划",
        "approval.mode.auto" => "自动",
        "approval.policy.normal" => "执行前确认(默认)",
        "approval.policy.plan" => "只读规划:仅规划不执行",
        "approval.policy.auto" => "自动执行(Critical 事件不豁免)",
        "status.approval_mode" => "审批模式",
        "approval.plan_blocked" => "Plan 模式:仅规划不执行,已拦截该命令(切回 Normal/Auto 可执行)",
        // Concord W4 T4.4:面板快捷键描述键(shortcuts 表收口)
        "shortcut.navigate" => "导航",
        "shortcut.page_updown" => "翻页",
        "shortcut.jump_top" => "跳顶",
        "shortcut.jump_bottom" => "跳底",
        "shortcut.follow_bottom" => "贴底",
        "shortcut.refresh" => "刷新",
        "shortcut.details" => "详情",
        "shortcut.filter" => "过滤",
        "shortcut.filter_search" => "过滤搜索",
        "shortcut.switch_panel" => "切换面板",
        "shortcut.select_dimension" => "选择维度",
        "shortcut.jump_event_stream" => "跳转事件流",
        "shortcut.show_help" => "显示帮助",
        "shortcut.send" => "发送",
        "shortcut.input_message" => "输入消息",
        "shortcut.exit_input" => "退出输入",
        "shortcut.scroll" => "滚动",
        "shortcut.top_bottom" => "跳顶/贴底",
        "shortcut.multi_select" => "多选",
        "shortcut.select_all" => "全选",
        "shortcut.pause" => "暂停",
        "shortcut.batch_pause" => "批量暂停",
        "shortcut.resume" => "恢复",
        "shortcut.terminate" => "终止",
        "shortcut.priority" => "优先级",
        "shortcut.sort" => "排序",
        "shortcut.export" => "导出",
        // Concord W4 T4.4:event_stream 提示语
        "panel.event_stream.alert_dropped" => "[ALERT] CRITICAL 事件丢弃: {} (旁路通道容量满)",
        "panel.event_stream.new_events_follow" => "[新事件 {} 条] 按 G 跟随",
        // Concord W4 T4.4:osa_sparse 分区标题
        "panel.osa.mask_status" => "五维掩码状态",
        // Concord W4 T4.4:pvl 九维评分维度名
        // Concord W4 T4.4:codegen 日志消息键
        "actions.codegen.bad_key_skipped" => "default_key 声明无法解析,已跳过",
        // Concord W4 T4.5:体验四项文案
        "shell.todo" => "! shell 直通未接线:安全派发管道(SecCore 沙箱)待后续波次,命令未执行",
        "status.focus_applied" => "已切换到专注布局(SinglePane)",
        "status.already_chat_focus" => "已处于会话聚焦视图",
        "status.rewind_none" => "无可回退操作",
        // Concord W6 T6.1:ModeBanner 常驻横幅(PLAN/AUTO 标识语言中立,便于跨 locale 断言)
        "banner.plan" => "PLAN 模式 · 仅规划不执行 · Shift+Tab 循环",
        "banner.auto" => "AUTO 模式 · 自动执行(Critical 事件不豁免) · Shift+Tab 循环",
        "panel.memory.cache_hit_rate" => "缓存命中率",
        "panel.memory.evictions" => "逐出",
        "panel.memory.context_window" => "上下文窗口",
        "panel.memory.compressed_ratio" => "压缩率",
        "panel.memory.cache_hits" => "缓存命中",
        "panel.memory.cache_misses" => "缓存未命中",
        "panel.memory.tier" => "层级",
        "panel.memory.storage" => "存储",
        "panel.memory.hit_rate_history" => "命中率历史",
        "help.header" => "帮助",
        "help.section.global" => "全局快捷键",
        "help.section.panel" => "面板快捷键",
        "help.sc.next" => "下一个面板",
        "help.sc.prev" => "上一个面板",
        "help.sc.jump" => "跳转到面板",
        "help.sc.command" => "命令模式",
        "help.sc.search" => "搜索模式(关键字过滤)",
        "help.sc.submit" => "提交命令/搜索",
        "help.sc.cancel" => "取消输入 / 关闭弹窗",
        "help.sc.ratio_up" => "增大主面板比例",
        "help.sc.ratio_down" => "减小主面板比例",
        "help.sc.quit" => "退出(普通模式)",
        "help.sc.help" => "显示本帮助",
        "help.sc.theme" => "切换主题",
        "help.sc.layout" => "切换布局",
        "help.sc.gjump" => "跳转到扩展/业务面板",
        "help.sc.top" => "滚动到顶部",
        "help.sc.bottom" => "滚动到底部",
        "help.sc.fkeys" => "跳转到面板(F 键)",
        "help.sc.panel_actions" => "面板动作菜单",
        // F-17/F-46(B5-U):滚动提示/命令语法说明/品牌行
        // (命令名 find/filter/... 为 slash 命令协议面,不译)
        "help.scroll_hint" => "↑/↓ 滚动  g/G 跳顶/跳底",
        "help.commands.line1" => "命令: find <k>, filter <topic>, level <severity>,",
        "help.commands.line2" => "          pause <quest>, resume <quest>,",
        "help.commands.line3" => "          vote <yes|no|abstain> <proposal>, refresh, quit",
        "help.brand" => "Chimera CLI NEXUS-OMEGA",
        // F-17(B5-U):六面板共用页脚
        "panel.footer" => "按 Tab 切换面板,':' 输入命令,'q' 退出。",
        "health.events" => "事件/秒: ",
        "health.slow_consumers" => "慢消费者: ",
        "health.avg_latency" => "平均延迟: ",
        "health.active_quests" => "活跃 Quest: ",
        "health.paused_quests" => "已暂停 Quest: ",
        "health.score" => "健康评分: ",
        "chart.event_rate_history" => "事件速率历史",
        "status.mode" => "模式",
        "status.locale" => "语言",
        "status.view" => "视图",
        "status.panel" => "面板",
        "status.tick" => "节拍",
        "status.fps" => "帧率",
        "status.frame" => "帧数",
        "status.ratio" => "占比",
        // W-H-TUI(ADR-327):hook 审计计数段 label
        "status.hooks" => "Hooks拒/审",
        "status.scheduler" => "调度",
        "status.theme" => "主题",
        "status.layout" => "布局",
        // PS-2(F-1):协议握手回执(参数由 app/state.rs 拼接,见 tr 惯例)
        "status.handshake.full" => "协议握手成功(Full)",
        "status.handshake.degraded" => "协议降级,部分能力受限:",
        "status.handshake.refused" => "协议握手被拒绝:版本不可调和,orchestrated 命令只读",
        "status.chat_pending" => "Chat 将于 M3b 接入",
        "status.quit_confirm" => "确认退出 Chimera? [←/→ 切换,Enter 确认]",
        // FC-A(2026-09-06 复评):投票诚实降级(L8 治理通道未接线)
        "status.vote_unwired" => "投票: L8 Parliament 治理通道未接线(预留),请求未发布",
        // B4-I(F-04):src/app 层状态栏/弹窗文案迁移(原硬编码散落 event_loop/
        // key_dispatch/state,{} 为单占位符,消费点按 task_manager 的 replacen 范式替换)
        "status.monitor_paused" => "监控采样已暂停(显示冻结)",
        "status.monitor_resumed" => "监控采样已恢复",
        "status.monitor_window" => "监控时间窗: 最近 {} 点",
        "status.clv_range_autoscale" => "自适应(按实际值域)",
        "status.clv_range_fixed" => "固定 [-1, 1]",
        "status.clv_range" => "CLV 热图值域: {}",
        "status.no_viz_dimension" => "{}: 当前面板暂无可切换维度",
        "status.no_saved_view" => "无已保存的视图(退出时自动保存布局)",
        "status.view_applied" => "已应用保存的视图",
        "status.jumped_eventstream_no_quest" => "已切换事件流(当前无 Quest)",
        "status.jumped_eventstream_multi_quest" => {
            "已切换事件流(多 Quest;Quest 面板选中后 Enter 可精确跳转)"
        }
        "status.filter_requires_arg" => "filter 需要参数",
        "status.invalid_topic" => {
            "无效 topic '{}': 可选 quest|security|memory|health|parliament|budget|system"
        }
        "status.level_requires_arg" => "level 需要参数",
        "status.invalid_level" => "无效 level '{}': 可选 info|warn|error|critical",
        "status.panel_requires_name" => "panel 需要面板名",
        "status.unknown_panel" => "未知面板 '{}'",
        "status.action_timeout" => "动作编排器未接线;请求可能未执行",
        "status.invalid_vote_cmd" => "确认命令中的投票值无效: {}",
        "status.export_csv_prompt" => "导出为 CSV?",
        "status.export_failed" => "导出失败: {}",
        "status.export_blocked" => "无法导出: {}",
        // Phase 6B/T6B.5:写盘离开 UI 线程,先显"正在导出"
        "status.export_pending" => "正在导出: {}",
        "status.export_interrupted" => "导出任务已终止(未收到回执)",
        // B4-I(F-65 补口):导出成功提示(单词级英文硬编码收口)
        "status.exported" => "已导出: {}",
        // B4-I:窗格技术标签(focus_pane 状态提示)
        "status.pane.none" => "无",
        "status.pane.main" => "主区",
        "status.pane.nth" => "窗格",
        "status.request_published" => "{} 请求已发布",
        "status.publish_failed" => "发布 {} 失败: {}",
        "status.event_bus_unavailable" => "事件总线不可用",
        "status.pause_quest" => "暂停 Quest",
        "status.resume_quest" => "恢复 Quest",
        "status.cancel_quest" => "取消 Quest",
        "status.terminate_quest" => "终止 Quest",
        "status.vote_on_proposal" => "对提案投票: {}",
        "status.tick_interval_set" => "Tick 间隔已设为 {}ms (下次会话生效)",
        "status.jumped_eventstream_filtered" => "已跳转事件流, 过滤: {}",
        "status.tick_restart_hint" => "{}ms (重启生效)",
        "status.panel_not_registered" => "面板未注册: {}",
        "status.data_source_unavailable" => "数据源不可用: {}",
        _ => return None,
    };
    Some(v)
}

/// 译文表的第 3 段（键域 `slash.unwired.fork` … `panel.osa.sparsity_history`）
///
/// WHY 分段：`pub fn lookup` 原本单函数 >600 行，破「单函数 ≤200 行」红线
///（G-48 / `scripts/fnlen_baseline.txt`）。分段表**保持原表序与分派机制不变**：
/// 每段仍是同形 `match`，由 `lookup` 依序短路尝试 ⇒ 匹配语义逐字等价。
/// （段内行数不写死在此——无门校验它，写了就是下一个漂移项。）
fn lookup_table_3(key: &str) -> Option<&'static str> {
    let v = match key {
        // B1(2026-09-06 复评):未接线命令的具体指引
        "slash.unwired.fork" => "分叉:多会话存储未接线(预留)",
        "slash.unwired.undo" => "撤销:消息级撤销未接线,可用 Esc-Esc 回退",
        "slash.unwired.redo" => "重做:未接线(预留)",
        // /mcp 具体指引:TUI 无 MCP 数据链(mcp-mesh 不入 TUI 依赖),指路 CLI 子命令
        "slash.unwired.mcp" => "MCP 管理:请用 CLI 子命令 chimera mcp(list / inspect / call)",
        "mode.normal" => "普通",
        "mode.insert" => "输入",
        "mode.command" => "命令",
        "action.agent.chat" => "与 Agent 对话",
        "action.quest.pause" => "暂停 Quest",
        "action.overwindow.run" => "超窗检索",
        "action.export.run" => "导出数据",
        "action.view.switch_layout" => "切换布局",
        "action.view.toggle_companion" => "伴随面板",
        "action.view.cycle_companion" => "循环伴随面板",
        "action.view.focus_pane" => "切换窗格焦点",
        "action.panel.drill_down" => "查看详情",
        "action.system.toggle_locale" => "切换中英",
        "action.monitor.pause_sampling" => "暂停/恢复采样",
        "action.monitor.time_window" => "切换时间窗",
        "action.viz.switch_dimension" => "切换维度",
        "action.view.apply_saved" => "应用保存的视图",
        "action.config.edit" => "编辑配置",
        "action.quest.jump" => "跳转事件流",
        "chat.status.thinking" => "思考中",
        "chat.status.tool" => "工具执行中",
        "chat.status.idle" => "空闲",
        "hint.palette" => "Ctrl+P 命令面板",
        "hint.help" => "? 帮助",
        // I-2(2026-09-06 评估):Chat 视图下面板切换键的诚实提示(不可见切换)
        "hint.panel_switch_in_chat" => "面板切换在仪表盘视图生效(按 \\ 切换视图)",
        "hint.bar" => " q:退出  Tab:下个  /:命令  ?:帮助  t:主题  l:布局  a:动作  g+1-9,0:面板 ",
        "palette.title" => "命令面板",
        "palette.hint" => "输入过滤 · ↑↓ 选择 · Enter 执行 · Esc 关闭",
        // U-3 面板正文收口(2026-08-06):Health 系统资源摘要
        "health.cpu" => "CPU",
        "health.ram" => "内存",
        "health.disk" => "磁盘",
        "health.net" => "网络",
        // U-3:Router 面板正文
        "panel.router.body_title" => "路由统计",
        "panel.router.hot_capabilities" => "热门能力",
        "panel.router.no_hot_capabilities" => "  (暂无热门能力)",
        "panel.router.hits" => "次命中",
        "panel.router.low" => "  [低]",
        "panel.router.latency" => "延迟",
        // U-3:Decay 面板正文
        "panel.decay.coefficient" => "系数",
        "panel.decay.high_decay" => "  [高衰减]",
        "panel.decay.cycle_start" => "周期开始",
        "panel.decay.no_cycle" => "(暂无活跃周期)",
        "panel.decay.recent_events" => "最近事件:",
        "panel.decay.no_events" => "  (暂无最近衰减事件)",
        "panel.decay.breakers" => "熔断",
        "panel.decay.history" => "衰减历史",
        // U-3:OverWindow 面板(P1 遗留字面量迁移)
        "panel.overwindow.title" => " 超窗兜底 ",
        "panel.overwindow.body_title" => "超窗兜底(RAG 检索)",
        "panel.overwindow.empty" => "尚未触发超窗兜底",
        "panel.overwindow.hint" => "经命令面板(Ctrl+P)选择 overwindow.run 并输入检索词触发检索链",
        "panel.overwindow.corpus" => "语料",
        "panel.overwindow.window" => "窗口",
        "panel.overwindow.candidates" => "候选",
        "panel.overwindow.loaded" => "装窗",
        "panel.overwindow.discarded" => "丢弃",
        "panel.overwindow.more" => "条触发(见 EventStream)",
        // U-3 第二波:Quest 面板正文
        "panel.quest.body_title" => "任务列表",
        "panel.quest.no_active" => "暂无进行中的任务",
        "panel.quest.mode" => "模式",
        "panel.quest.priority" => "优先级",
        "panel.quest.no_tasks" => "    (暂无任务)",
        "panel.quest.tasks_label" => "    任务:",
        "panel.quest.total" => "总",
        "panel.quest.done" => "完成",
        "panel.quest.running" => "执行中",
        "panel.quest.pending" => "待处理",
        "panel.quest.detail_title" => "标题:",
        "panel.quest.detail_id" => "ID:",
        "panel.quest.detail_mode" => "模式:",
        "panel.quest.detail_checkpoint" => "检查点:",
        "panel.quest.detail_tasks" => "任务数:",
        "panel.quest.detail_task_list" => "任务列表:",
        // U-3 第二波:Parliament 面板正文
        "panel.parliament.body_title" => "议会",
        "panel.parliament.no_events" => "暂无近期议会事件",
        "panel.parliament.detection" => "检测率",
        "panel.parliament.for" => "赞成",
        "panel.parliament.against" => "反对",
        "panel.parliament.failed" => "失败",
        "panel.parliament.immune" => "免疫:",
        // PS-2 批次1:治理态势(真实事件数据;缺项显示"无数据",不伪造零值)
        "panel.parliament.governance" => "治理态势",
        "panel.parliament.no_data" => "无数据(未收到议会事件)",
        "panel.parliament.coordination" => "协调",
        "panel.parliament.gain" => "增益",
        "panel.parliament.cap" => "封顶",
        "panel.parliament.immune_unreported" => "未上报(尚未收到悖论风险事件)",
        // U-3 第二波:Security 面板正文与详情
        "panel.security.body_title" => "安全事件",
        "panel.security.no_events" => "暂无安全事件",
        "panel.security.detection" => "检测率",
        "panel.security.frozen" => "冻结能力",
        // PS-2(F-6):子代理失败态势
        "panel.security.agent_failures" => "子代理失败",
        "panel.security.agent_failure_total" => "累计失败",
        // L4 第三波 R-05:沙箱违规打标计数(SecuritySync 消费 SandboxViolation)
        "panel.security.sandbox_violation_flags" => "安全违规打标",
        "status.agent_failure" => "子代理任务失败:",
        "panel.security.detail_type" => "类型:",
        "panel.security.detail_quest" => "任务:",
        "panel.security.detail_reason" => "原因:",
        "panel.security.detail_frozen" => "冻结能力:",
        "panel.security.detail_time" => "时间:",
        "panel.security.detail_vuln" => "漏洞:",
        "panel.security.detail_failed_total" => "失败/总数:",
        "panel.security.detail_detection_rate" => "检测率:",
        "panel.security.detail_suggestion" => "建议:",
        "panel.security.detail_operation" => "操作:",
        "panel.security.detail_action" => "动作:",
        "panel.security.detail_safety" => "安全评分:",
        "panel.security.detail_block_reason" => "阻断原因:",
        "panel.security.detail_veto_title" => "否决详情",
        "panel.security.detail_audit_title" => "红队审计详情",
        "panel.security.detail_asa_title" => "ASA 干预详情",
        // U-3 第二波:Log 面板正文
        "panel.log.body_title" => "系统日志",
        "panel.log.no_matching" => "[INFO]  暂无匹配事件",
        "panel.log.showing" => "显示",
        "panel.log.of" => "/",
        "panel.log.events" => "条事件",
        "panel.log.keyword" => "关键字",
        "panel.log.topic" => "主题",
        "panel.log.level" => "级别",
        "panel.quest.batch_pause" => "批量暂停",
        "panel.quest.batch_cancel" => "批量取消",
        "panel.quest.quests" => "个任务",
        // ====================================================================
        // v3 复评批次-A US-02/US-01(2026-09-08):六面板 + 注入策略 + 任务管理
        // 生产段硬编码迁移。含英文括注的键为兼容既有集成测试英文断言
        // (默认 Zh locale,tests/ 断言串不可改),后续批次随测试基线更新收敛。
        // ====================================================================
        // event_stream 面板
        "panel.event_stream.body_title" => "事件流",
        "panel.event_stream.no_events" => "[INFO]  暂无事件 (No events)",
        "panel.event_stream.showing" => "显示",
        "panel.event_stream.of" => "/",
        "panel.event_stream.events" => "条事件",
        // timeline 面板
        "panel.timeline.no_snapshots" => "暂无快照 (No snapshots yet...)",
        "panel.timeline.event_summary" => "共 {} 事件, {}/s 速率",
        "panel.timeline.showing_snapshots" => "... 显示 {} / {} 快照",
        "panel.timeline.detail_timestamp" => "时间戳:",
        "panel.timeline.detail_event_count" => "事件数:",
        "panel.timeline.detail_event_rate" => "事件速率:",
        "panel.timeline.detail_budget_util" => "预算利用率:",
        "panel.timeline.detail_health" => "健康评分:",
        "panel.timeline.detail_decay" => "衰减系数:",
        "panel.timeline.popup_title" => "时间线快照 (Timeline Snapshot) #{}",
        // osa_sparse 面板
        "panel.osa.gauge_title" => "稀疏度",
        "panel.osa.sparsity_label" => "稀疏度:",
        "panel.osa.mask_na_routing" => "路由: N/A | 上下文: N/A | 记忆: N/A",
        "panel.osa.mask_na_audit" => "审计: N/A | 预算: N/A",
        "panel.osa.recall_label" => "召回: needle@8=",
        "panel.osa.recall_bias" => " 偏置=",
        "panel.osa.recall_chain" => " 链路=",
        "panel.osa.no_context_files" => "暂无活跃上下文文件",
        "panel.osa.showing_files" => "... 显示 {} / {} 文件",
        "panel.osa.sparsity_history" => "稀疏度历史",
        _ => return None,
    };
    Some(v)
}

/// 译文表的第 4 段（键域 `panel.self_assessment.body_title` … `common.none`）
///
/// WHY 分段：`pub fn lookup` 原本单函数 >600 行，破「单函数 ≤200 行」红线
///（G-48 / `scripts/fnlen_baseline.txt`）。分段表**保持原表序与分派机制不变**：
/// 每段仍是同形 `match`，由 `lookup` 依序短路尝试 ⇒ 匹配语义逐字等价。
/// （段内行数不写死在此——无门校验它，写了就是下一个漂移项。）
fn lookup_table_4(key: &str) -> Option<&'static str> {
    let v = match key {
        // F-45(B5-U):原 panel.mcp.* 死键 14 条已删除(生产零消费,在用键族为
        // panel.mcp_nodes.*;死键残留会误导改错表,见 R5 报告 F-45)
        // self_assessment 面板
        "panel.self_assessment.body_title" => "Harness 自我评估 (Qoder 五维)",
        "panel.self_assessment.dim_comprehension" => "理解力",
        "panel.self_assessment.dim_execution" => "执行力",
        "panel.self_assessment.dim_verification" => "验证力",
        "panel.self_assessment.dim_delivery" => "交付力",
        "panel.self_assessment.dim_experience" => "经验沉淀",
        "panel.self_assessment.findings_count" => "报告内发现: {}",
        "panel.self_assessment.awaiting" => "等待首份 Harness 评估报告...",
        "panel.self_assessment.stage_label" => "记忆策略阶段 Memory Strategy Stage: {}",
        "panel.self_assessment.recent_findings" => "最近发现",
        "panel.self_assessment.no_findings" => "暂无发现",
        // pvl_score 面板
        "panel.too_small" => "面板区域过小",
        // F-30(B5-U):面板标题/等待提示/截断提示迁键(原 :97/:114/:156 硬编码)
        "panel.dag.title" => "Quest 任务 DAG(按深度缩进)",
        "panel.dag.awaiting" => "等待 QuestListUpdated...",
        "panel.dag.more" => "... 另有 {} 个 Quest(见 Quest 面板)",
        "panel.dag.unwired" => "谱系 DAG:未接线(GSOE 未装配)",
        "panel.pvl.unwired" => "九维评分:未接线(PVL 循环未装配)",
        "panel.pvl.unwired_hint" => "生产装配面未实例化 PVL 循环,原数据源恒回退全 1.0,故不展示评分",
        "panel.pvl.terminal_too_small" => {
            "终端过小 (Terminal too small for PVL Score panel, min 15 rows)"
        }
        // injection_strategy 面板
        "panel.injection.body_title" => "注入策略 (TencentDB)",
        "panel.injection.awaiting_provider" => {
            "等待注入快照提供者 (Awaiting injection snapshot provider...)"
        }
        "panel.injection.dynamic_cards" => "动态卡片 (用户消息前):",
        "panel.injection.no_dynamic_cards" => "  暂无动态卡片 (No dynamic cards.)",
        "panel.injection.card_type_preference" => "偏好 (Preference)",
        "panel.injection.card_type_event" => "事件 (Event)",
        "panel.injection.card_type_rule" => "规则 (Rule)",
        "panel.injection.card_type_trace" => "轨迹 (Trace)",
        "panel.injection.card_type_policy" => "策略 (Policy)",
        "panel.injection.card_type_env_cognition" => "环境认知 (EnvCognition)",
        "panel.injection.persona_summary" => "人格摘要 (系统提示尾部):",
        "panel.injection.cache_stats" => "缓存统计:",
        "panel.injection.cache_line" => {
            "  缓存命中率 Cache hit rate: {}% | Token 节省 Token savings: {}"
        }
        "panel.injection.strategy_note" => "  策略: 动态卡片每轮刷新 | 人格摘要复用缓存",
        // mcp_nodes 面板(批次-A:告警与空态保留 "[ALERT]"/"offline"/英文括注,
        // 兼容 mcp_nodes_panel_test 既有英文断言;详情字段括注便于运维对照)
        "panel.mcp_nodes.alert_offline" => "[ALERT] 节点 {} 离线 (offline)",
        "panel.mcp_nodes.no_nodes" => "暂无 MCP 节点接入 (No MCP nodes connected)",
        "panel.mcp_nodes.detail_title" => "节点 {} 详情 (Node Detail)",
        "panel.mcp_nodes.detail_node_id" => "节点 ID (Node ID): {}",
        "panel.mcp_nodes.detail_status" => "状态 (Status): {}",
        "panel.mcp_nodes.detail_throughput" => "吞吐量 (Throughput): {} msg/s",
        "panel.mcp_nodes.detail_last_seen" => "最后心跳 (Last Seen): {}",
        "panel.mcp_nodes.detail_heartbeat_age" => "心跳年龄 (Heartbeat Age): {}s",
        "panel.mcp_nodes.detail_heartbeat_timeout" => {
            "警告 (Warning): 心跳已超时 (Heartbeat timed out) (>{}s 阈值)"
        }
        "panel.mcp_nodes.detail_last_seen_never" => "最后心跳 (Last Seen): (never)",
        "panel.mcp_nodes.detail_no_heartbeat" => {
            "警告 (Warning): 未收到心跳 (No heartbeat received)"
        }
        "panel.mcp_nodes.status_online" => "在线 (Online)",
        "panel.mcp_nodes.status_degraded" => "降级 (Degraded)",
        "panel.mcp_nodes.status_offline" => "离线 (Offline)",
        // quest 面板 ThinkingMode 面板层键映射(枚举在 nexus-contracts L0,
        // 孤儿规则:不能 impl Display;英文括注兼容 integration 测试 "Deep" 断言)
        "panel.quest.thinking_fast" => "快速 (Fast)",
        "panel.quest.thinking_standard" => "标准 (Standard)",
        "panel.quest.thinking_deep" => "深度 (Deep)",
        // task_manager 面板(批次-A 第 4 步:CJK 豁免棘轮,英文同批清零)
        "panel.task.title_sort" => "任务管理 [{}]",
        "panel.task.title_filter_suffix" => " (过滤: {})",
        "panel.task.sort_priority" => "优先级",
        "panel.task.sort_status" => "状态",
        "panel.task.sort_created_at" => "创建时间",
        "panel.task.no_matching" => "暂无匹配任务",
        "panel.task.status_summary" => "待处理:{} | 执行中:{} | 已暂停:{} | 已完成:{}",
        "panel.task.selected_count" => " | 已选中:{}",
        "panel.task.quadrants_label" => "四象限: ",
        "panel.task.quadrant_q1" => "Q1(实现): A={} T={} WSJF={}",
        "panel.task.quadrant_q2" => "Q2(集成): A={} T={} WSJF={}",
        "panel.task.quadrant_q3" => "Q3(验证): A={} T={} WSJF={}",
        "panel.task.quadrant_q4" => "Q4(加固): A={} T={} WSJF={}",
        "panel.task.no_provider" => "数据源未接入(set_quadrant_status_provider 未注册)",
        "panel.task.detail_title" => "标题:",
        "panel.task.detail_id" => "ID:",
        "panel.task.detail_priority" => "优先级:",
        "panel.task.detail_tasks" => "任务数:",
        "panel.task.detail_mode" => "模式:",
        "panel.task.batch_pause_confirm" => "批量暂停 (Batch pause) {} 个任务",
        "panel.task.batch_terminate_confirm" => "批量终止 (Batch terminate) {} 个任务",
        "panel.task.batch_resume_confirm" => "批量恢复 (Batch resume) {} 个任务",
        // ====================================================================
        // B6-M(2026-10-04):六面板(chtc/clv_vector/sysinfo/experience_card_viz/
        // resource_monitor/metrics_dashboard)正文英文全量迁移,EXEMPT_ENGLISH_
        // PREFIXES 对应六条随迁移除(只减不增)。占位符均为 {},消费点按
        // replacen 范式替换(多占位符链式,见 injection_strategy cache_line 先例)。
        // ====================================================================
        // chtc 面板(正文表头复用 panel.border.chtc 经 trim 消除双源;空态
        // "(none)" 复用 common.none)
        "panel.chtc.status_online" => "在线",
        "panel.chtc.status_offline" => "离线",
        "panel.chtc.no_adapters" => "未接入任何 CHTC 适配器",
        "panel.chtc.awaiting_events" => "等待 chtc-bridge 的 ChtcAdapterStatus 事件...",
        "panel.chtc.detail_id" => "适配器 ID: {}",
        "panel.chtc.detail_type" => "类型: {}",
        "panel.chtc.detail_score" => "兼容性评分: {}/100",
        "panel.chtc.detail_status" => "状态: {}",
        "panel.chtc.detail_score_warning" => "警告: 评分低于 {}(存在兼容性风险)",
        "panel.chtc.detail_requests" => "最近请求:",
        "panel.chtc.requests_label" => "  请求: ",
        "panel.chtc.detail_title" => "CHTC 适配器: {}",
        // clv_vector 面板(块标号 "B{}"、dim=/value= 为语言无关技术标识,不迁)
        "panel.clv.l2_norm_label" => " L2 范数: {} ",
        "panel.clv.block_means_title" => "块均值(8 × 64 维分块):",
        "panel.clv.block_waiting" => "等待数据...",
        "panel.clv.top_dims_title" => "Top 维度(按 |值|):",
        "panel.clv.no_top_dims" => "暂无 Top 维度数据。",
        "panel.clv.awaiting_encoder" => "等待 NMC 编码器数据...",
        "panel.clv.showing_dims" => "... 显示 {} / {} 个维度",
        // sysinfo 面板(GB/MB/B 为国际单位符号、UTC 时间戳后缀语言无关,不迁)
        "panel.sysinfo.line_os" => "系统: {}  |  {}  |  架构: {}",
        "panel.sysinfo.line_cpu" => "CPU: {}  |  核心数: {}",
        "panel.sysinfo.line_memory" => "内存总量: {}",
        "panel.sysinfo.line_boot" => "启动时间: {}",
        "panel.sysinfo.line_process" => "Chimera 进程: PID {}  |  常驻内存: {}",
        "panel.sysinfo.refresh_hint" => "按 'r' 刷新进程信息",
        "panel.sysinfo.na" => "无",
        "panel.sysinfo.unknown" => "未知",
        // experience_card_viz 面板
        "panel.exp_card.body_title" => "经验卡片可视化(OpenMLE)",
        "panel.exp_card.awaiting_provider" => "等待统计提供者接入...",
        "panel.exp_card.stats_summary" => "总卡片: {} | 已评估: {} | 唯一错误: {}",
        "panel.exp_card.scores_summary" => "最佳分: {} | 平均分: {}",
        "panel.exp_card.method_dist_title" => "方法分布:",
        "panel.exp_card.no_cards" => "暂无卡片记录。",
        // resource_monitor 面板(每核标签 "C{i}:" 为语言无关技术标识,不迁)
        "panel.resources.cpu_title" => " CPU: {}{} ",
        "panel.resources.paused_tag" => " [已暂停]",
        "panel.resources.ram_title" => " 内存: {}/{} GB ({}) ",
        "panel.resources.swap_title" => " 交换分区: {}/{} GB",
        "panel.resources.disk_title" => " 磁盘: 读 {}MB/s  写 {}MB/s ",
        "panel.resources.net_title" => " 网络: 收 {}MB/s  发 {}MB/s ",
        // metrics_dashboard 面板(cell 标题 b{i} 类目标签为语言无关技术标识,不迁;
        // gqep_summary 的 per_op=/global=/orphan= 为协议字段名,两表同形保留)
        "panel.metrics.cell_metric" => "指标",
        "panel.metrics.cell_heatmap" => "热力图",
        "panel.metrics.cell_bar" => "柱状图",
        "panel.metrics.cell_util" => "利用率",
        "panel.metrics.cell_latency" => "延迟",
        "panel.metrics.empty_title" => " (空) ",
        "panel.metrics.unbound" => "(未绑定)",
        "panel.metrics.gqep_summary" => "GQEP 超时: per_op={}  global={}  orphan={}  {}",
        // 通用
        "common.none" => "(无)",
        _ => return None,
    };
    Some(v)
}

/// 查找中文译文;未命中返回 `None`(由 `i18n::tr` 回退到 key 本身)
///
/// WHY `match` 而非 HashMap:编译期常量表,`match` 零运行时初始化开销且
/// 无需 `once_cell`/`phf` 依赖;分支数 < 500 时编译器可高效跳转表优化。
///
/// WHY 逐段尝试:段序 = 原巨型 `match` 的臂序,故首个命中者仍是原首个命中者;
/// 未命中时多走几次跳转表分派(常数级,且本 crate 无在册 i18n bench,不作性能主张)。
pub fn lookup(key: &str) -> Option<&'static str> {
    lookup_table_1(key)
        .or_else(|| lookup_table_2(key))
        .or_else(|| lookup_table_3(key))
        .or_else(|| lookup_table_4(key))
}
