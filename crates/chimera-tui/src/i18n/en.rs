//! 英文资源表(ADR-029,v3.1 M0 种子集)
//!
//! 对应架构层:L10 Interface
//!
//! # 说明
//! 与 `zh.rs` 一一对应,覆盖 `zh::SEED_KEYS` 全部 key。新增文案时两表必须
//! 同步添加,由 `i18n` 单测强制校验对齐。

/// 译文表的第 1 段（键域 `app.name` … `status.view_dashboard`）
///
/// WHY 分段：`pub fn lookup` 原本单函数 >600 行，破「单函数 ≤200 行」红线
///（G-48 / `scripts/fnlen_baseline.txt`）。分段表**保持原表序与分派机制不变**：
/// 每段仍是同形 `match`，由 `lookup` 依序短路尝试 ⇒ 匹配语义逐字等价。
/// （段内行数不写死在此——无门校验它，写了就是下一个漂移项。）
fn lookup_table_1(key: &str) -> Option<&'static str> {
    let v = match key {
        "app.name" => "Chimera Interactive Terminal",
        "panel.quest.title" => "Quests",
        "panel.task.title" => "Task Scheduler",
        "panel.chat.title" => "Chat",
        "panel.monitor.title" => "System Monitor",
        // PS-2 batch 2: no event carrier for coverage ratio
        "panel.metrics.coverage_unreported" => "coverage unreported (no event carrier)",
        "panel.log.title" => "Logs",
        "panel.help.title" => "Help",
        "panel.border.quest" => " Quest Tasks ",
        "panel.border.parliament" => " Parliament ",
        "panel.border.budget" => " Budget ",
        "panel.border.memory" => " Memory ",
        "panel.border.security" => " Security ",
        "panel.border.health" => " Health ",
        "panel.border.log" => " System Log ",
        "panel.border.help" => " Help ",
        "panel.border.decay" => " Decay ",
        "panel.border.eventstream" => " Event Stream ",
        "panel.border.router" => " Router Stats ",
        "panel.border.mcp" => " MCP Nodes ",
        "panel.border.chtc" => " CHTC Adapters ",
        "panel.border.timeline" => " Timeline ",
        "panel.border.osa" => " OSA Sparse ",
        "panel.border.clv" => " CLV Vector ",
        "panel.border.resources" => " Resources ",
        "panel.border.metrics" => " Metrics Dashboard ",
        "panel.border.sysinfo" => " System Info ",
        "panel.border.task" => " Task Manager ",
        "panel.border.chat" => " Chat ",
        // polish-v2.7 P1-5: 自评仪表盘面板
        "panel.border.self_assessment" => " Self Assessment ",
        // closure Stage B-10: DAG 可视化面板
        "panel.border.dag_viz" => " DAG Viz ",
        // Phase 10 §15.2b/§15.3: 经验卡片可视化 + 注入策略面板
        "panel.border.experience_card_viz" => " Card Viz ",
        "panel.border.injection_strategy" => " Injection ",
        // v2.3 §(b.6):/bench 基准面板
        "panel.border.bench" => " Bench ",
        "panel.bench.subtitle" => "Benchmark summary (criterion data first)",
        "panel.bench.awaiting" => "Awaiting bench provider (criterion pipeline not wired)",
        "panel.bench.total_benches" => "Benches registered",
        "panel.bench.slo_breaches" => "SLO breaches",
        "panel.bench.retrieval_p99" => "Retrieval P99 (ms)",
        "panel.bench.agreement" => "Judge agreement rate",
        "panel.bench.certifiable" => "Auto-grade certifiable",
        "panel.bench.slo_thresholds_total" => "SLO thresholds total",
        "panel.bench.unavailable" => "N/A (source not wired)",
        // v2.3 §(b.6)/§(b.4):审查队列面板
        "panel.border.review_queue" => " Review Queue ",
        "panel.review.subtitle" => "Adversarial review queue",
        "panel.review.certified" => "Certified",
        "panel.review.claim_pending" => "Claim (not certified)",
        "panel.review.retracted" => "Retracted",
        "panel.review.none" => "No review items",
        // v2.3 §(b.6)/§(b.2):黑板浏览面板
        "panel.border.blackboard" => " Blackboard ",
        // B4-I(F-04): pvl_score border key (was hardcoded in PanelId::title())
        "panel.border.pvl_score" => " PVL Score ",
        // B4-I(F-65): panel.name.* — 30 keys for tab bar/status bar panel names,
        // resolved at runtime via PanelId::name_key() (see zh.rs for why these
        // are not in SEED_KEYS; alignment guarded by i18n_completeness_test)
        "panel.name.quest" => "Quest Tasks",
        "panel.name.parliament" => "Parliament",
        "panel.name.budget" => "Budget",
        "panel.name.memory" => "Memory",
        "panel.name.security" => "Security",
        "panel.name.health" => "Health",
        "panel.name.log" => "System Log",
        "panel.name.help" => "Help",
        "panel.name.decay" => "Decay",
        "panel.name.eventstream" => "Event Stream",
        "panel.name.router" => "Router Stats",
        "panel.name.mcp" => "MCP Nodes",
        "panel.name.chtc" => "CHTC Adapters",
        "panel.name.timeline" => "Timeline",
        "panel.name.osa" => "OSA Sparse",
        "panel.name.clv" => "CLV Vector",
        "panel.name.resources" => "Resources",
        "panel.name.metrics" => "Metrics Dashboard",
        "panel.name.sysinfo" => "System Info",
        "panel.name.task" => "Task Manager",
        "panel.name.chat" => "Chat",
        "panel.name.self_assessment" => "Self Assessment",
        "panel.name.dag_viz" => "DAG Viz",
        "panel.name.pvl_score" => "PVL Score",
        "panel.name.overwindow" => "OverWindow",
        "panel.name.experience_card_viz" => "Card Viz",
        "panel.name.injection_strategy" => "Injection",
        "panel.name.bench" => "Bench",
        "panel.name.review_queue" => "Review Queue",
        "panel.name.blackboard" => "Blackboard",
        "panel.blackboard.subtitle" => "Blackboard collaboration state (by epistemic)",
        "panel.blackboard.none" => "No board entries",
        "panel.blackboard.filter" => "epistemic filter",
        "panel.budget.title" => "Budget",
        "panel.budget.tier" => "Current Tier",
        "panel.budget.coefficient" => "Coefficient",
        "panel.budget.consumption" => "Consumption",
        "panel.budget.remaining" => "Remaining",
        "panel.budget.utilization" => "Utilization",
        "panel.budget.status" => "Status",
        "panel.budget.alert" => "Alert",
        "panel.budget.hint" => "Budget tier controls cost coefficient and thresholds.",
        "panel.budget.stale" => "Data stale (budget metrics not updated within TTL)",
        // Concord W2(T2.5): slash command title keys (dynamic tr via
        // SlashCommandRegistry; parity guarded by i18n_completeness_test).
        "slash.session.new" => "New session",
        "slash.session.clear" => "Clear conversation history",
        "slash.session.compact" => "Compact context",
        "slash.session.resume" => "Resume past session",
        "slash.session.fork" => "Fork session",
        "slash.session.side" => "Side question",
        "slash.session.rename" => "Rename session",
        "slash.session.export" => "Export session",
        "slash.session.undo" => "Undo last message",
        "slash.session.redo" => "Redo",
        "slash.session.exit" => "Exit TUI",
        "slash.model.model" => "Switch model",
        "slash.model.mode" => "Cycle approval mode",
        "slash.model.plan" => "Enter Plan mode",
        "slash.model.permissions" => "View capability tiers",
        "slash.quest.list" => "List quests",
        "slash.quest.show" => "Quest detail",
        "slash.quest.pause" => "Pause quest",
        "slash.quest.resume" => "Resume quest",
        "slash.quest.cancel" => "Cancel quest",
        "slash.quest.checkpoint" => "Quest checkpoint",
        "slash.quest.priority" => "Adjust priority",
        "slash.quest.vote" => "Parliament vote",
        "slash.agent.list" => "List agents",
        "slash.agent.spawn" => "Spawn sub-agent",
        "slash.agent.inspect" => "Inspect agent",
        "slash.agent.cancel" => "Cancel agent",
        "slash.code.init" => "Generate project scaffold",
        "slash.code.diff" => "View Git diff",
        "slash.code.review" => "Request code review",
        "slash.code.mention" => "Mention file into context",
        "slash.code.wiki" => "RepoWiki operations",
        "slash.code.mcp" => "MCP management",
        "slash.view.dashboard" => "Switch to dashboard mode",
        "slash.view.chat" => "Switch to chat mode",
        "slash.view.theme" => "Cycle theme",
        "slash.view.layout" => "Cycle layout mode",
        "slash.view.statusline" => "Statusline config",
        "slash.view.vim" => "Toggle Vi editing",
        "slash.view.config" => "Open config panel",
        "slash.view.debug_config" => "Config layer diagnosis",
        "slash.view.locale" => "Toggle language",
        "slash.view.focus" => "Focus view",
        "slash.view.search" => "Keyword filter",
        "slash.view.filter" => "Topic filter",
        "slash.view.level" => "Level filter",
        "slash.view.panel" => "Switch panel",
        "slash.view.bench" => "Bench panel",
        "slash.system.status" => "Status overview",
        "slash.system.doctor" => "Config health check",
        "slash.system.audit" => "Audit log query",
        "slash.system.parliament" => "Parliament status",
        "slash.system.help" => "Help",
        "slash.system.feedback" => "Submit feedback",
        // Concord W2 slash surface helper keys (static t! usage)
        "slash.todo" => "Command registered, wired in a later wave (honest feedback)",
        "slash.tier.instant" => "Instant",
        "slash.tier.orchestrated" => "Orchestrated",
        "slash.tier.agent" => "Agent",
        "slash.surface.title" => " Slash Commands ",
        "slash.error.unknown" => "Unknown command",
        "slash.error.usage" => "Usage",
        "slash.error.hint" => "Type / to list commands",
        "slash.agent_template.review" => "Please review the following:",
        "slash.agent_template.init" => "Please generate an AGENTS.md for this project:",
        "slash.agent_template.side" => "Side question (outside main session):",
        "slash.agent_template.feedback" => "Feedback:",
        "status.colon_deprecated" => {
            "Note: ':' is deprecated, use '/' slash commands (removed in v2.27.0)"
        }
        "chat.composer_hint" => "Press i to type, or / for commands",
        "status.view_chat" => "Switched to chat mode (\\ for dashboard)",
        "status.view_dashboard" => "Switched to dashboard mode (\\ for chat)",
        // Prefix-key transient hint (components::prefix_hint; entries mirror
        // input::router route_gprefix/route_wprefix and resolve via tr() at render)
        "prefix.hint.g_top" => "g — jump to top",
        "prefix.hint.g_jump" => "1-9/0 — jump to panel",
        "prefix.hint.w_hl" => "h/l — focus pane left/right",
        "prefix.hint.w_jk" => "j/k — focus pane up/down",
        "prefix.hint.w_cycle" => "w — cycle focus pane",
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
        // Concord W3 T3.3:chat stream embedded cards
        "chat.plan_card.title" => "Plan: ",
        "chat.reflection_card.title" => "Failure Reflection",
        "chat.reflection_card.failed" => "Execution failed",
        "chat.reflection_card.cancelled" => "Cancelled",
        "chat.reflection_card.completed" => "Completed",
        "chat.reflection_card.hint" => "Check event log and quest details to locate the cause",
        // Concord W4 T4.1:approval mode tri-state (T4.1/ADR-074)
        "approval.mode.normal" => "Normal",
        "approval.mode.plan" => "Plan",
        "approval.mode.auto" => "Auto",
        "approval.policy.normal" => "Confirm before execution (default)",
        "approval.policy.plan" => "Read-only planning: plan only, no execution",
        "approval.policy.auto" => "Auto-execute (Critical events not exempted)",
        "status.approval_mode" => "Approval mode",
        "approval.plan_blocked" => "Plan mode: plan only, command blocked (switch to Normal/Auto to execute)",
        // Concord W4 T4.4:panel shortcut description keys (shortcuts table closure)
        "shortcut.navigate" => "Navigate",
        "shortcut.page_updown" => "Page up/down",
        "shortcut.jump_top" => "Jump to top",
        "shortcut.jump_bottom" => "Jump to bottom",
        "shortcut.follow_bottom" => "Follow bottom",
        "shortcut.refresh" => "Refresh",
        "shortcut.details" => "Details",
        "shortcut.filter" => "Filter",
        "shortcut.filter_search" => "Filter search",
        "shortcut.switch_panel" => "Switch panel",
        "shortcut.select_dimension" => "Select dimension",
        "shortcut.jump_event_stream" => "Jump to event stream",
        "shortcut.show_help" => "Show help",
        "shortcut.send" => "Send",
        "shortcut.input_message" => "Type message",
        "shortcut.exit_input" => "Exit input",
        "shortcut.scroll" => "Scroll",
        "shortcut.top_bottom" => "Top/Bottom",
        "shortcut.multi_select" => "Multi-select",
        "shortcut.select_all" => "Select all",
        "shortcut.pause" => "Pause",
        "shortcut.batch_pause" => "Batch pause",
        "shortcut.resume" => "Resume",
        "shortcut.terminate" => "Terminate",
        "shortcut.priority" => "Priority",
        "shortcut.sort" => "Sort",
        "shortcut.export" => "Export",
        // Concord W4 T4.4:event_stream prompts
        "panel.event_stream.alert_dropped" => "[ALERT] CRITICAL event dropped: {} (bypass channel full)",
        "panel.event_stream.new_events_follow" => "[{} new events] press G to follow",
        // Concord W4 T4.4:osa_sparse section title
        "panel.osa.mask_status" => "Five-dim mask status",
        // Concord W4 T4.4:pvl nine-dimension score names
        // Concord W4 T4.4:codegen log message key
        "actions.codegen.bad_key_skipped" => "default_key declaration unparsable, skipped",
        // Concord W4 T4.5:experience items copy
        "shell.todo" => "! shell passthrough not wired: secure dispatch (SecCore sandbox) pending, command not executed",
        "status.focus_applied" => "Switched to focus layout (SinglePane)",
        "status.already_chat_focus" => "Already in focused chat view",
        "status.rewind_none" => "Nothing to rewind",
        // Concord W6 T6.1:ModeBanner persistent banner (PLAN/AUTO markers locale-neutral)
        "banner.plan" => "PLAN mode · plan only, no execution · Shift+Tab cycles",
        "banner.auto" => "AUTO mode · auto-execute (Critical events not exempted) · Shift+Tab cycles",
        "panel.memory.cache_hit_rate" => "Cache Hit Rate",
        "panel.memory.evictions" => "Evictions",
        "panel.memory.context_window" => "Context Window",
        "panel.memory.compressed_ratio" => "Compressed Ratio",
        "panel.memory.cache_hits" => "Cache Hits",
        "panel.memory.cache_misses" => "Cache Misses",
        "panel.memory.tier" => "Tier",
        "panel.memory.storage" => "Storage",
        "panel.memory.hit_rate_history" => "Hit Rate History",
        "help.header" => "Help",
        "help.section.global" => "Global Shortcuts",
        "help.section.panel" => "Panel Shortcuts",
        "help.sc.next" => "Next panel",
        "help.sc.prev" => "Previous panel",
        "help.sc.jump" => "Jump to panel",
        "help.sc.command" => "Command mode",
        "help.sc.search" => "Search mode (keyword filter)",
        "help.sc.submit" => "Submit command/search",
        "help.sc.cancel" => "Cancel input / close popup",
        "help.sc.ratio_up" => "Increase main panel ratio",
        "help.sc.ratio_down" => "Decrease main panel ratio",
        "help.sc.quit" => "Quit (normal mode)",
        "help.sc.help" => "Show this help",
        "help.sc.theme" => "Switch theme",
        "help.sc.layout" => "Switch layout",
        "help.sc.gjump" => "Jump to extended/business panels",
        "help.sc.top" => "Scroll to top",
        "help.sc.bottom" => "Scroll to bottom",
        "help.sc.fkeys" => "Jump to panel (F-keys)",
        "help.sc.panel_actions" => "Panel action menu",
        // F-17/F-46(B5-U):scroll hint / command syntax / brand line
        "help.scroll_hint" => "↑/↓ scroll  g/G top/bottom",
        "help.commands.line1" => "Commands: find <k>, filter <topic>, level <severity>,",
        "help.commands.line2" => "          pause <quest>, resume <quest>,",
        "help.commands.line3" => "          vote <yes|no|abstain> <proposal>, refresh, quit",
        "help.brand" => "Chimera CLI NEXUS-OMEGA",
        // F-17(B5-U):shared six-panel footer
        "panel.footer" => "Press Tab to switch panels, ':' for commands, 'q' to quit.",
        "health.events" => "Events/sec: ",
        "health.slow_consumers" => "Slow Consumers: ",
        "health.avg_latency" => "Avg Latency: ",
        "health.active_quests" => "Active Quests: ",
        "health.paused_quests" => "Paused Quests: ",
        "health.score" => "Health Score: ",
        "chart.event_rate_history" => "Event Rate History",
        "status.mode" => "Mode",
        "status.locale" => "Lang",
        "status.view" => "View",
        "status.panel" => "Panel",
        "status.tick" => "Tick",
        "status.fps" => "FPS",
        "status.frame" => "Frame",
        "status.ratio" => "Ratio",
        // W-H-TUI(ADR-327):hook audit segment label
        "status.hooks" => "Hooks",
        "status.scheduler" => "Sched",
        "status.theme" => "Theme",
        "status.layout" => "Layout",
        "status.chat_pending" => "Chat lands in M3b",
        "status.quit_confirm" => "Quit Chimera? [←/→ toggle, Enter to confirm]",
        // PS-2(F-1):协议握手回执(ADR-082;args appended by app/state.rs)
        "status.handshake.full" => "Protocol handshake OK (Full)",
        "status.handshake.degraded" => "Protocol degraded, limited capabilities:",
        "status.handshake.refused" => "Handshake refused: version irreconcilable; orchestrated commands read-only",
        // FC-A(2026-09-06 复评):投票诚实降级(L8 治理通道未接线)
        "status.vote_unwired" => "Vote: L8 Parliament governance channel not wired (reserved), request not published",
        // B4-I(F-04): src/app status bar / popup prompt copy migration
        // ({} = single placeholder, replaced at call sites via the replacen idiom)
        "status.monitor_paused" => "Monitor sampling paused (display frozen)",
        "status.monitor_resumed" => "Monitor sampling resumed",
        "status.monitor_window" => "Monitor window: last {} points",
        "status.clv_range_autoscale" => "Autoscale (by actual value range)",
        "status.clv_range_fixed" => "Fixed [-1, 1]",
        "status.clv_range" => "CLV heatmap range: {}",
        "status.no_viz_dimension" => "{}: no switchable dimension for this panel",
        "status.no_saved_view" => "No saved view (layout auto-saves on exit)",
        "status.view_applied" => "Saved view applied",
        "status.jumped_eventstream_no_quest" => "Switched to EventStream (no Quest)",
        "status.jumped_eventstream_multi_quest" => {
            "Switched to EventStream (multiple Quests; select in Quest panel then Enter for precise jump)"
        }
        "status.filter_requires_arg" => "filter requires an argument",
        "status.invalid_topic" => "invalid topic '{}': expected quest|security|memory|health|parliament|budget|system",
        "status.level_requires_arg" => "level requires an argument",
        "status.invalid_level" => "invalid level '{}': expected info|warn|error|critical",
        "status.panel_requires_name" => "panel requires a panel name",
        "status.unknown_panel" => "unknown panel '{}'",
        "status.action_timeout" => "action orchestrator not connected; request may not have executed",
        "status.invalid_vote_cmd" => "invalid vote in confirm command: {}",
        "status.export_csv_prompt" => "Export as CSV?",
        "status.export_failed" => "Export failed: {}",
        "status.export_blocked" => "Cannot export: {}",
        // Phase 6B/T6B.5:写盘离开 UI 线程,先显"正在导出"
        "status.export_pending" => "Exporting to: {}",
        "status.export_interrupted" => "export task terminated (no receipt received)",
        // B4-I(F-65 补口):导出成功提示(单词级英文硬编码收口)
        "status.exported" => "Exported: {}",
        // B4-I:窗格技术标签(focus_pane 状态提示;zh 侧译为 无/主区/窗格)
        "status.pane.none" => "n/a",
        "status.pane.main" => "main",
        "status.pane.nth" => "pane",
        "status.request_published" => "{} request published",
        "status.publish_failed" => "failed to publish {}: {}",
        "status.event_bus_unavailable" => "event bus not available",
        "status.pause_quest" => "Pause quest",
        "status.resume_quest" => "Resume quest",
        "status.cancel_quest" => "Cancel quest",
        "status.terminate_quest" => "Terminate quest",
        "status.vote_on_proposal" => "Vote {} on proposal",
        "status.tick_interval_set" => "Tick interval set to {}ms (applies next session)",
        "status.jumped_eventstream_filtered" => "Jumped to EventStream, filter: {}",
        "status.tick_restart_hint" => "{}ms (restart required)",
        "status.panel_not_registered" => "Panel not registered: {}",
        "status.data_source_unavailable" => "data source unavailable: {}",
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
        "slash.unwired.fork" => "Fork: multi-session storage not wired (reserved)",
        "slash.unwired.undo" => "Undo: message-level undo not wired; use Esc-Esc rewind",
        "slash.unwired.redo" => "Redo: not wired (reserved)",
        // /mcp concrete hint: TUI has no MCP data link (mcp-mesh stays out of TUI deps); point to the CLI subcommand
        "slash.unwired.mcp" => {
            "MCP management: use the CLI subcommand `chimera mcp` (list / inspect / call)"
        }
        "mode.normal" => "Normal",
        "mode.insert" => "Insert",
        "mode.command" => "Command",
        "action.agent.chat" => "Chat with Agent",
        "action.quest.pause" => "Pause Quest",
        "action.overwindow.run" => "Overwindow Retrieval",
        "action.export.run" => "Export Data",
        "action.view.switch_layout" => "Switch Layout",
        "action.view.toggle_companion" => "Companion Pane",
        "action.view.cycle_companion" => "Cycle Companion",
        "action.view.focus_pane" => "Focus Pane",
        "action.panel.drill_down" => "View Details",
        "action.system.toggle_locale" => "Toggle Language",
        "action.monitor.pause_sampling" => "Pause/Resume Sampling",
        "action.monitor.time_window" => "Cycle Time Window",
        "action.viz.switch_dimension" => "Switch Dimension",
        "action.view.apply_saved" => "Apply Saved View",
        "action.config.edit" => "Edit Config",
        "action.quest.jump" => "Jump to Events",
        "chat.status.thinking" => "Thinking",
        "chat.status.tool" => "Running Tool",
        "chat.status.idle" => "Idle",
        "hint.palette" => "Ctrl+P Palette",
        "hint.help" => "? Help",
        // I-2(2026-09-06 评估):Chat 视图下面板切换键的诚实提示(不可见切换)
        "hint.panel_switch_in_chat" => {
            "Panel switching works in Dashboard view (press \\ to toggle)"
        }
        "hint.bar" => {
            " q:Quit  Tab:Next  /:Cmd  ?:Help  t:Theme  l:Layout  a:Actions  g+1-9,0:Panel "
        }
        "palette.title" => "Command Palette",
        "palette.hint" => "type to filter · ↑↓ select · Enter run · Esc close",
        // U-3 panel body closure (2026-08-06): Health resource summary
        "health.cpu" => "CPU",
        "health.ram" => "RAM",
        "health.disk" => "Disk",
        "health.net" => "Net",
        // U-3: Router panel body
        "panel.router.body_title" => "Router Stats",
        "panel.router.hot_capabilities" => "Hot Capabilities",
        "panel.router.no_hot_capabilities" => "  (no hot capabilities)",
        "panel.router.hits" => "hits",
        "panel.router.low" => "  [LOW]",
        "panel.router.latency" => "Latency",
        // U-3: Decay panel body
        "panel.decay.coefficient" => "Coefficient",
        "panel.decay.high_decay" => "  [HIGH DECAY]",
        "panel.decay.cycle_start" => "Cycle Start",
        "panel.decay.no_cycle" => "(no cycle active)",
        "panel.decay.recent_events" => "Recent Events:",
        "panel.decay.no_events" => "  (no recent decay events)",
        "panel.decay.breakers" => "Breakers",
        "panel.decay.history" => "Decay History",
        // U-3: OverWindow panel (P1 literal migration)
        "panel.overwindow.title" => " OverWindow ",
        "panel.overwindow.body_title" => "OverWindow Fallback (RAG retrieval)",
        "panel.overwindow.empty" => "No overwindow fallback triggered yet",
        "panel.overwindow.hint" => "Open the command palette (Ctrl+P), pick overwindow.run and enter a query to exercise the retrieval chain",
        "panel.overwindow.corpus" => "corpus",
        "panel.overwindow.window" => "window",
        "panel.overwindow.candidates" => "candidates",
        "panel.overwindow.discarded" => "discarded",
        "panel.overwindow.loaded" => "loaded",
        "panel.overwindow.more" => "more triggers (see EventStream)",
        // U-3 wave 2: Quest panel body
        "panel.quest.body_title" => "Quest Tasks",
        "panel.quest.no_active" => "No active quests",
        "panel.quest.mode" => "Mode",
        "panel.quest.priority" => "Priority",
        "panel.quest.no_tasks" => "    (no tasks)",
        "panel.quest.tasks_label" => "    Tasks:",
        "panel.quest.total" => "total",
        "panel.quest.done" => "done",
        "panel.quest.running" => "running",
        "panel.quest.pending" => "pending",
        "panel.quest.detail_title" => "Title:",
        "panel.quest.detail_id" => "ID:",
        "panel.quest.detail_mode" => "Mode:",
        "panel.quest.detail_checkpoint" => "Checkpoint:",
        "panel.quest.detail_tasks" => "Tasks:",
        "panel.quest.detail_task_list" => "Task list:",
        // U-3 wave 2: Parliament panel body
        "panel.parliament.body_title" => "Parliament",
        "panel.parliament.no_events" => "No recent parliament events",
        "panel.parliament.detection" => "detection",
        "panel.parliament.for" => "FOR",
        "panel.parliament.against" => "AGAINST",
        "panel.parliament.failed" => "failed",
        "panel.parliament.immune" => "Immune:",
        // PS-2 batch 1: governance posture (real event data; missing shows "no data")
        "panel.parliament.governance" => "Governance",
        "panel.parliament.no_data" => "no data (no parliament events yet)",
        "panel.parliament.coordination" => "Coord",
        "panel.parliament.gain" => "Gain",
        "panel.parliament.cap" => "Cap",
        "panel.parliament.immune_unreported" => "not reported (no paradox risk event yet)",
        // U-3 wave 2: Security panel body & details
        "panel.security.body_title" => "Security Events",
        "panel.security.no_events" => "No security events",
        "panel.security.detection" => "detection",
        "panel.security.frozen" => "Frozen Capabilities",
        // PS-2(F-6):agent failure posture
        "panel.security.agent_failures" => "Agent Failures",
        "panel.security.agent_failure_total" => "Total failures",
        // L4 wave 3 R-05:sandbox violation flag count (SecuritySync consumes SandboxViolation)
        "panel.security.sandbox_violation_flags" => "Sandbox Violation Flags",
        "status.agent_failure" => "Agent task failed:",
        "panel.security.detail_type" => "Type:",
        "panel.security.detail_quest" => "Quest:",
        "panel.security.detail_reason" => "Reason:",
        "panel.security.detail_frozen" => "Frozen capabilities:",
        "panel.security.detail_time" => "Time:",
        "panel.security.detail_vuln" => "Vulnerability:",
        "panel.security.detail_failed_total" => "Failed/Total:",
        "panel.security.detail_detection_rate" => "Detection rate:",
        "panel.security.detail_suggestion" => "Suggestion:",
        "panel.security.detail_operation" => "Operation:",
        "panel.security.detail_action" => "Action:",
        "panel.security.detail_safety" => "Safety score:",
        "panel.security.detail_block_reason" => "Block reason:",
        "panel.security.detail_veto_title" => "Skeptic Veto Detail",
        "panel.security.detail_audit_title" => "Red Team Audit Detail",
        "panel.security.detail_asa_title" => "ASA Intervention Detail",
        // U-3 wave 2: Log panel body
        "panel.log.body_title" => "System Log",
        "panel.log.no_matching" => "[INFO]  No matching events",
        "panel.log.showing" => "showing",
        "panel.log.of" => "of",
        "panel.log.events" => "events",
        "panel.log.keyword" => "keyword",
        "panel.log.topic" => "topic",
        "panel.log.level" => "level",
        "panel.quest.batch_pause" => "Batch pause",
        "panel.quest.batch_cancel" => "Batch cancel",
        "panel.quest.quests" => "quests",
        // ====================================================================
        // v3 复评批次-A US-02/US-01(2026-09-08):六面板 + 注入策略 + 任务管理
        // 生产段硬编码迁移。zh 表含双语括注的键为兼容既有集成测试英文断言
        // (默认 Zh locale),后续批次随测试基线更新一并收敛为纯中文。
        // ====================================================================
        // event_stream 面板
        "panel.event_stream.body_title" => "Event Stream",
        "panel.event_stream.no_events" => "[INFO]  No events",
        "panel.event_stream.showing" => "showing",
        "panel.event_stream.of" => "of",
        "panel.event_stream.events" => "events",
        // timeline 面板
        "panel.timeline.no_snapshots" => "No snapshots yet. Waiting for first snapshot...",
        "panel.timeline.event_summary" => "{} total, {}/s rate",
        "panel.timeline.showing_snapshots" => "... showing {} of {} snapshots",
        "panel.timeline.detail_timestamp" => "Timestamp:",
        "panel.timeline.detail_event_count" => "Event Count:",
        "panel.timeline.detail_event_rate" => "Event Rate:",
        "panel.timeline.detail_budget_util" => "Budget Utilization:",
        "panel.timeline.detail_health" => "Health Score:",
        "panel.timeline.detail_decay" => "Decay Coefficient:",
        "panel.timeline.popup_title" => "Timeline Snapshot #{}",
        // osa_sparse 面板
        "panel.osa.gauge_title" => "Sparsity",
        "panel.osa.sparsity_label" => "Sparsity:",
        "panel.osa.mask_na_routing" => "Routing: N/A | Context: N/A | Memory: N/A",
        "panel.osa.mask_na_audit" => "Audit: N/A | Budget: N/A",
        "panel.osa.recall_label" => "Recall: needle@8=",
        "panel.osa.recall_bias" => " bias=",
        "panel.osa.recall_chain" => " chain=",
        "panel.osa.no_context_files" => "No active context files. Waiting for OSA coordinator...",
        "panel.osa.showing_files" => "... showing {} of {} files",
        "panel.osa.sparsity_history" => "Sparsity History",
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
        // F-45(B5-U):dead panel.mcp.* keys (14) removed — zero production
        // consumers; the live key family is panel.mcp_nodes.* (R5 report F-45)
        // self_assessment 面板
        "panel.self_assessment.body_title" => "Harness Self Assessment (Qoder 5-Dim)",
        "panel.self_assessment.dim_comprehension" => "Comprehension",
        "panel.self_assessment.dim_execution" => "Execution",
        "panel.self_assessment.dim_verification" => "Verification",
        "panel.self_assessment.dim_delivery" => "Delivery",
        "panel.self_assessment.dim_experience" => "Experience",
        "panel.self_assessment.findings_count" => "Findings in report: {}",
        "panel.self_assessment.awaiting" => "Awaiting first HarnessReportGenerated...",
        "panel.self_assessment.stage_label" => "Memory Strategy Stage: {}",
        "panel.self_assessment.recent_findings" => "Recent Findings",
        "panel.self_assessment.no_findings" => "No findings yet.",
        // pvl_score 面板
        "panel.too_small" => "Panel area too small",
        // F-30(B5-U):panel title / awaiting hint / truncation hint
        "panel.dag.title" => "Quest Task DAG (depth-indented)",
        "panel.dag.awaiting" => "Awaiting QuestListUpdated...",
        "panel.dag.more" => "... {} more quests (see Quest panel)",
        "panel.dag.unwired" => "Spec DAG: not wired (GSOE not assembled)",
        "panel.pvl.unwired" => "Nine-dim score: not wired (PVL loop not assembled)",
        "panel.pvl.unwired_hint" => "PVL loop is never instantiated in production; its source falls back to all-1.0, so no score is shown",
        "panel.pvl.terminal_too_small" => {
            "Terminal too small for PVL Score panel (min 15 rows)"
        }
        // injection_strategy 面板
        "panel.injection.body_title" => "Injection Strategy (TencentDB)",
        "panel.injection.awaiting_provider" => "Awaiting injection snapshot provider...",
        "panel.injection.dynamic_cards" => "Dynamic cards (before user msg):",
        "panel.injection.no_dynamic_cards" => "  No dynamic cards.",
        "panel.injection.card_type_preference" => "Preference",
        "panel.injection.card_type_event" => "Event",
        "panel.injection.card_type_rule" => "Rule",
        "panel.injection.card_type_trace" => "Trace",
        "panel.injection.card_type_policy" => "Policy",
        "panel.injection.card_type_env_cognition" => "EnvCognition",
        "panel.injection.persona_summary" => "Persona summary (system prompt tail):",
        "panel.injection.cache_stats" => "Cache stats:",
        "panel.injection.cache_line" => "  Cache hit rate: {}% | Token savings: {}",
        "panel.injection.strategy_note" => {
            "  Strategy: dynamic cards refresh every turn | persona reuses cache"
        }
        // mcp_nodes 面板(批次-A US-02/US-01:告警横幅 + 详情弹窗字段 + NodeStatus
        // 枚举标签;zh 值保留 "[ALERT]"/"offline"/"No MCP nodes connected" 英文括注,
        // 兼容 mcp_nodes_panel_test 既有英文断言)
        "panel.mcp_nodes.alert_offline" => "[ALERT] Node {} offline",
        "panel.mcp_nodes.no_nodes" => "No MCP nodes connected",
        "panel.mcp_nodes.detail_title" => "Node {} Detail",
        "panel.mcp_nodes.detail_node_id" => "Node ID: {}",
        "panel.mcp_nodes.detail_status" => "Status: {}",
        "panel.mcp_nodes.detail_throughput" => "Throughput: {} msg/s",
        "panel.mcp_nodes.detail_last_seen" => "Last Seen: {}",
        "panel.mcp_nodes.detail_heartbeat_age" => "Heartbeat Age: {}s",
        "panel.mcp_nodes.detail_heartbeat_timeout" => {
            "Warning: Heartbeat timed out (>{}s threshold)"
        }
        "panel.mcp_nodes.detail_last_seen_never" => "Last Seen: (never)",
        "panel.mcp_nodes.detail_no_heartbeat" => "Warning: No heartbeat received",
        "panel.mcp_nodes.status_online" => "Online",
        "panel.mcp_nodes.status_degraded" => "Degraded",
        "panel.mcp_nodes.status_offline" => "Offline",
        // quest 面板 ThinkingMode 面板层键映射(枚举在 nexus-contracts L0,
        // 孤儿规则:不能 impl Display,task_manager 详情弹窗共用此三键)
        "panel.quest.thinking_fast" => "Fast",
        "panel.quest.thinking_standard" => "Standard",
        "panel.quest.thinking_deep" => "Deep",
        // task_manager 面板(批次-A 第 4 步:CJK 豁免棘轮,英文同批清零)
        "panel.task.title_sort" => "Task Manager [{}]",
        "panel.task.title_filter_suffix" => " (filter: {})",
        "panel.task.sort_priority" => "Priority",
        "panel.task.sort_status" => "Status",
        "panel.task.sort_created_at" => "CreatedAt",
        "panel.task.no_matching" => "No matching quests",
        "panel.task.status_summary" => "Pending:{} | Running:{} | Paused:{} | Completed:{}",
        "panel.task.selected_count" => " | Selected:{}",
        "panel.task.quadrants_label" => "Quadrants: ",
        "panel.task.quadrant_q1" => "Q1(Impl): A={} T={} WSJF={}",
        "panel.task.quadrant_q2" => "Q2(Int): A={} T={} WSJF={}",
        "panel.task.quadrant_q3" => "Q3(Ver): A={} T={} WSJF={}",
        "panel.task.quadrant_q4" => "Q4(Hard): A={} T={} WSJF={}",
        "panel.task.no_provider" => {
            "Data source not wired (set_quadrant_status_provider not registered)"
        }
        "panel.task.detail_title" => "Title:",
        "panel.task.detail_id" => "ID:",
        "panel.task.detail_priority" => "Priority:",
        "panel.task.detail_tasks" => "Tasks:",
        "panel.task.detail_mode" => "Mode:",
        "panel.task.batch_pause_confirm" => "Batch pause {} quests",
        "panel.task.batch_terminate_confirm" => "Batch terminate {} quests",
        "panel.task.batch_resume_confirm" => "Batch resume {} quests",
        // ====================================================================
        // B6-M(2026-10-04): six-panel English migration (chtc/clv_vector/
        // sysinfo/experience_card_viz/resource_monitor/metrics_dashboard);
        // EXEMPT_ENGLISH_PREFIXES entries for these files removed with it.
        // Placeholders are {} and replaced at call sites via the replacen
        // idiom (chained for multiple, see injection cache_line precedent).
        // ====================================================================
        // chtc panel (body header reuses panel.border.chtc via trim; empty
        // "(none)" reuses common.none)
        "panel.chtc.status_online" => "online",
        "panel.chtc.status_offline" => "offline",
        "panel.chtc.no_adapters" => "No CHTC adapters connected",
        "panel.chtc.awaiting_events" => "Waiting for ChtcAdapterStatus events from chtc-bridge...",
        "panel.chtc.detail_id" => "Adapter ID: {}",
        "panel.chtc.detail_type" => "Type: {}",
        "panel.chtc.detail_score" => "Compatibility Score: {}/100",
        "panel.chtc.detail_status" => "Status: {}",
        "panel.chtc.detail_score_warning" => "Warning: score below {} (compatibility risk)",
        "panel.chtc.detail_requests" => "Recent Requests:",
        "panel.chtc.requests_label" => "  Requests: ",
        "panel.chtc.detail_title" => "CHTC Adapter: {}",
        // clv_vector panel ("B{}" block ids, dim=/value= are locale-neutral
        // technical identifiers, not migrated)
        "panel.clv.l2_norm_label" => " L2 Norm: {} ",
        "panel.clv.block_means_title" => "Block Means (8 x 64-dim blocks):",
        "panel.clv.block_waiting" => "waiting...",
        "panel.clv.top_dims_title" => "Top Dimensions (by |value|):",
        "panel.clv.no_top_dims" => "No top dimensions available.",
        "panel.clv.awaiting_encoder" => "Waiting for NMC encoder...",
        "panel.clv.showing_dims" => "... showing {} of {} dimensions",
        // sysinfo panel (GB/MB/B are SI unit symbols, UTC timestamp suffix
        // locale-neutral, not migrated)
        "panel.sysinfo.line_os" => "OS: {}  |  {}  |  arch: {}",
        "panel.sysinfo.line_cpu" => "CPU: {}  |  cores: {}",
        "panel.sysinfo.line_memory" => "Memory Total: {}",
        "panel.sysinfo.line_boot" => "Boot: {}",
        "panel.sysinfo.line_process" => "Chimera: PID {}  |  RSS: {}",
        "panel.sysinfo.refresh_hint" => "Press 'r' to refresh process info",
        "panel.sysinfo.na" => "n/a",
        "panel.sysinfo.unknown" => "unknown",
        // experience_card_viz panel
        "panel.exp_card.body_title" => "Experience Card Viz (OpenMLE)",
        "panel.exp_card.awaiting_provider" => "Awaiting stats provider...",
        "panel.exp_card.stats_summary" => "Total: {} | Evaluated: {} | Unique errors: {}",
        "panel.exp_card.scores_summary" => "Best score: {} | Average score: {}",
        "panel.exp_card.method_dist_title" => "Method distribution:",
        "panel.exp_card.no_cards" => "No cards recorded yet.",
        // resource_monitor panel (per-core label "C{i}:" is locale-neutral,
        // not migrated)
        "panel.resources.cpu_title" => " CPU: {}{} ",
        "panel.resources.paused_tag" => " [PAUSED]",
        "panel.resources.ram_title" => " RAM: {}/{} GB ({}) ",
        "panel.resources.swap_title" => " Swap: {}/{} GB",
        "panel.resources.disk_title" => " Disk: R {}MB/s  W {}MB/s ",
        "panel.resources.net_title" => " Net: RX {}MB/s  TX {}MB/s ",
        // metrics_dashboard panel (cell "b{i}" category labels are
        // locale-neutral; per_op=/global=/orphan= are protocol field names
        // kept identical in both tables)
        "panel.metrics.cell_metric" => "Metric",
        "panel.metrics.cell_heatmap" => "Heatmap",
        "panel.metrics.cell_bar" => "Bar",
        "panel.metrics.cell_util" => "Util",
        "panel.metrics.cell_latency" => "Latency",
        "panel.metrics.empty_title" => " (empty) ",
        "panel.metrics.unbound" => "(unbound)",
        "panel.metrics.gqep_summary" => "GQEP Timeout: per_op={}  global={}  orphan={}  {}",
        // Common
        "common.none" => "(none)",
        _ => return None,
    };
    Some(v)
}

/// 查找英文译文;未命中返回 `None`(由 `i18n::tr` 回退到 key 本身)
///
/// WHY 与 zh 表结构一致:同 `match` 静态映射,便于逐行比对中英对齐。
///
/// WHY 逐段尝试:段序 = 原巨型 `match` 的臂序,故首个命中者仍是原首个命中者;
/// 未命中时多走几次跳转表分派(常数级,且本 crate 无在册 i18n bench,不作性能主张)。
pub fn lookup(key: &str) -> Option<&'static str> {
    lookup_table_1(key)
        .or_else(|| lookup_table_2(key))
        .or_else(|| lookup_table_3(key))
        .or_else(|| lookup_table_4(key))
}
