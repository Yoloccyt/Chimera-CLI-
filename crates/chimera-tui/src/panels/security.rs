//! TUI Security 面板 — 显示 Skeptic 否决、红队审计、ASA 干预与冻结能力
//!
//! 对应架构层:L10 Interface
//!
//! # 设计决策(WHY)
//! - 数据驱动:从 `TuiState.security_state` 读取安全事件摘要。
//! - 键盘导航:Up/Down 选择事件,Enter 打开 Detail 弹窗展示完整内容。
//! - 严重级别着色:critical=red,warning=yellow,普通默认。

use chrono::SecondsFormat;
use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};

use crate::panels::Panel;
use crate::popup::PopupKind;
use crate::types::{PanelId, TuiCommand, TuiState};

/// Security 面板
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SecurityPanel {
    /// 当前选中事件的索引
    selected: usize,
    /// 事件列表的滚动偏移
    ///
    /// WHY:当事件数量超过可见区域时,通过滚动偏移保持选中项始终可见。
    scroll_offset: usize,
}

impl SecurityPanel {
    /// 创建新的 Security 面板
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回当前可选中的事件总数
    fn event_count(state: &TuiState) -> usize {
        state.security_state.active_vetoes.len()
            + state.security_state.recent_audits.len()
            + state.security_state.recent_interventions.len()
    }

    /// 将当前选中索引限制在有效范围内
    fn clamp_selected(&mut self, state: &TuiState) {
        let count = Self::event_count(state);
        if count == 0 {
            self.selected = 0;
        } else if self.selected >= count {
            self.selected = count - 1;
        }
    }

    /// 构建所有安全事件行的统一视图
    fn build_rows(state: &TuiState, selected: usize) -> Vec<Line<'static>> {
        let mut rows = Vec::new();
        let mut current_idx = 0usize;

        for v in &state.security_state.active_vetoes {
            let is_selected = current_idx == selected;
            let prefix = if is_selected { "> " } else { "  " };
            rows.push(Line::from(vec![
                Span::raw(prefix),
                Span::styled("[VETO]", Style::default().fg(Color::Red)),
                Span::raw(format!(" {} | {}", v.quest_id, v.veto_reason)),
            ]));
            current_idx += 1;
        }

        for a in &state.security_state.recent_audits {
            let is_selected = current_idx == selected;
            let prefix = if is_selected { "> " } else { "  " };
            let color = if a.detection_rate > 0.0 {
                Color::Red
            } else {
                Color::Yellow
            };
            rows.push(Line::from(vec![
                Span::raw(prefix),
                Span::styled("[AUDIT]", Style::default().fg(color)),
                Span::raw(format!(
                    // 标签与含义一致:该数值是检测率(detection_rate),不是风险率;
                    // 原 "risk=" 标签与红/黄着色语义(有检测=告警)自相矛盾(U-1)。
                    " {} | {}={}",
                    a.vulnerability_type,
                    crate::t!("panel.security.detection"),
                    crate::render::percent_summary(a.detection_rate)
                )),
            ]));
            current_idx += 1;
        }

        for i in &state.security_state.recent_interventions {
            let is_selected = current_idx == selected;
            let prefix = if is_selected { "> " } else { "  " };
            let color = match i.action.as_str() {
                "Block" => Color::Red,
                "Warn" => Color::Yellow,
                _ => Color::Green,
            };
            rows.push(Line::from(vec![
                Span::raw(prefix),
                Span::styled("[ASA]", Style::default().fg(color)),
                Span::raw(format!(
                    " {} | {} | score={:.2}",
                    i.operation_id, i.action, i.safety_score
                )),
            ]));
            current_idx += 1;
        }

        rows
    }

    /// 根据选中项与可见行数调整滚动偏移,保证选中项始终位于可视区域内
    fn adjust_scroll(selected: usize, scroll_offset: usize, visible_rows: usize) -> usize {
        if visible_rows == 0 {
            return scroll_offset;
        }
        if selected < scroll_offset {
            selected
        } else if selected >= scroll_offset + visible_rows {
            selected.saturating_sub(visible_rows - 1)
        } else {
            scroll_offset
        }
    }

    /// 构造选中事件的详情文本
    fn detail_content(state: &TuiState, selected: usize) -> Option<(String, String)> {
        let mut offset = 0usize;

        for v in &state.security_state.active_vetoes {
            if offset == selected {
                let ts = v.timestamp.to_rfc3339_opts(SecondsFormat::Secs, true);
                let content = [
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_type"),
                        "Skeptic Veto"
                    ),
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_quest"),
                        v.quest_id
                    ),
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_reason"),
                        v.veto_reason
                    ),
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_frozen"),
                        v.frozen_capabilities.join(", ")
                    ),
                    format!("{} {}", crate::t!("panel.security.detail_time"), ts),
                ]
                .join("\n");
                return Some((
                    crate::t!("panel.security.detail_veto_title").to_string(),
                    content,
                ));
            }
            offset += 1;
        }

        for a in &state.security_state.recent_audits {
            if offset == selected {
                let ts = a.timestamp.to_rfc3339_opts(SecondsFormat::Secs, true);
                let content = [
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_type"),
                        "Red Team Audit"
                    ),
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_vuln"),
                        a.vulnerability_type
                    ),
                    format!(
                        "{} {}/{}",
                        crate::t!("panel.security.detail_failed_total"),
                        a.failed_probes,
                        a.total_probes
                    ),
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_detection_rate"),
                        crate::render::percent_detail(a.detection_rate)
                    ),
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_suggestion"),
                        a.remediation_suggestion
                    ),
                    format!("{} {}", crate::t!("panel.security.detail_time"), ts),
                ]
                .join("\n");
                return Some((
                    crate::t!("panel.security.detail_audit_title").to_string(),
                    content,
                ));
            }
            offset += 1;
        }

        for i in &state.security_state.recent_interventions {
            if offset == selected {
                let ts = i.timestamp.to_rfc3339_opts(SecondsFormat::Secs, true);
                let block_reason = i
                    .block_reason
                    .as_deref()
                    .unwrap_or(crate::t!("common.none"));
                let content = [
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_type"),
                        "ASA Intervention"
                    ),
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_operation"),
                        i.operation_id
                    ),
                    format!("{} {}", crate::t!("panel.security.detail_action"), i.action),
                    format!(
                        "{} {:.2}",
                        crate::t!("panel.security.detail_safety"),
                        i.safety_score
                    ),
                    format!(
                        "{} {}",
                        crate::t!("panel.security.detail_block_reason"),
                        block_reason
                    ),
                    format!("{} {}", crate::t!("panel.security.detail_time"), ts),
                ]
                .join("\n");
                return Some((
                    crate::t!("panel.security.detail_asa_title").to_string(),
                    content,
                ));
            }
            offset += 1;
        }

        None
    }

    /// 构建冻结能力列表文本
    fn frozen_text(state: &TuiState) -> Text<'static> {
        let mut lines = vec![
            Line::from(vec![Span::styled(
                crate::t!("panel.security.frozen"),
                Style::default().add_modifier(Modifier::BOLD),
            )]),
            Line::from("─────────────"),
        ];

        if state.security_state.frozen_capabilities.is_empty() {
            lines.push(Line::from(crate::t!("common.none")));
        } else {
            for cap in &state.security_state.frozen_capabilities {
                lines.push(Line::from(vec![
                    Span::styled("• ", Style::default().fg(Color::Red)),
                    Span::raw(cap.clone()),
                ]));
            }
        }
        Text::from(lines)
    }

    /// 子代理失败态势行(PS-2 F-6)
    ///
    /// WHY 只展示"累计数 + 最近 3 条":右栏是 30% 窄栏,完整清单在 EventStream
    /// 面板(事件流不截断、可检索);本区块解决的是"Critical 失败一闪而过、
    /// 无持久指示"——即评估报告 F-6 的真实缺口(证据修正见 `AgentFailureSync` 文档)。
    fn agent_failure_lines(state: &TuiState) -> Vec<Line<'static>> {
        let mut lines = vec![
            Line::from(vec![Span::styled(
                crate::t!("panel.security.agent_failures"),
                Style::default().add_modifier(Modifier::BOLD),
            )]),
            Line::from("─────────────"),
        ];

        if state.agent_failure_total == 0 {
            lines.push(Line::from(crate::t!("common.none")));
        } else {
            lines.push(Line::from(Span::styled(
                format!(
                    "{}: {}",
                    crate::t!("panel.security.agent_failure_total"),
                    state.agent_failure_total
                ),
                Style::default().fg(Color::Red),
            )));
            for f in state.agent_failures.iter().take(3) {
                lines.push(Line::from(vec![
                    Span::styled("• ", Style::default().fg(Color::Red)),
                    Span::raw(format!("{} → {} | {}", f.from, f.to, f.task_id)),
                ]));
            }
        }
        lines
    }

    /// SandboxViolation 打标计数行(L4 第三波 R-05)
    ///
    /// WHY 独立区块而非并入子代理失败块:两者数据源与语义不同(沙箱违规打标 vs
    /// MAS 任务失败),右栏窄栏分块渲染,各自独立置色。单行形态(标题 + 计数),
    /// 不侵入左栏事件列表,Layout 结构零改动。
    /// WHY 计数 > 0 置红:沙箱违规是 Critical 安全信号,零计数保持默认色。
    fn sandbox_violation_lines(state: &TuiState) -> Vec<Line<'static>> {
        let count = state.security_state.sandbox_violation_count;
        let count_style = if count > 0 {
            Style::default().fg(Color::Red)
        } else {
            Style::default()
        };
        vec![Line::from(vec![
            Span::styled(
                crate::t!("panel.security.sandbox_violation_flags"),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(": {count}"), count_style),
        ])]
    }
}

impl Panel for SecurityPanel {
    fn id(&self) -> PanelId {
        PanelId::Security
    }

    fn title(&self) -> Line<'static> {
        Line::from(crate::t!("panel.border.security"))
    }

    fn render(&mut self, state: &TuiState, area: Rect, buf: &mut Buffer) {
        self.clamp_selected(state);

        let block = Block::default().borders(Borders::ALL).title(self.title());
        let inner = block.inner(area);
        block.render(area, buf);

        if inner.height < 6 || inner.width < 20 {
            return;
        }

        let chunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(70), Constraint::Percentage(30)])
            .split(inner);

        // 左侧:事件列表(标题 + 可滚动行 + 页脚)
        let left_chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2), // Security Events + 分隔线
                Constraint::Min(1),    // 可滚动事件行
                Constraint::Length(2), // 空行 + FOOTER
            ])
            .split(chunks[0]);

        let header = Paragraph::new(Text::from(vec![
            Line::from(vec![Span::styled(
                crate::t!("panel.security.body_title"),
                Style::default().add_modifier(Modifier::BOLD),
            )]),
            Line::from("─────────────"),
        ]));
        header.render(left_chunks[0], buf);

        let rows = Self::build_rows(state, self.selected);
        let visible_rows = left_chunks[1].height as usize;
        self.scroll_offset = Self::adjust_scroll(self.selected, self.scroll_offset, visible_rows);

        let rows_text = if rows.is_empty() {
            Text::from(vec![Line::from(crate::t!("panel.security.no_events"))])
        } else {
            Text::from(rows)
        };
        let rows_paragraph = Paragraph::new(rows_text).scroll((self.scroll_offset as u16, 0));
        rows_paragraph.render(left_chunks[1], buf);

        let footer = Paragraph::new(Text::from(vec![
            Line::from(""),
            Line::from(crate::t!("panel.footer")),
        ]));
        footer.render(left_chunks[2], buf);

        // 右侧:冻结能力 + 子代理失败态势(PS-2 F-6)+ 沙箱违规打标(R-05)
        let mut right_lines = Self::frozen_text(state).lines;
        right_lines.push(Line::from(""));
        right_lines.extend(Self::agent_failure_lines(state));
        right_lines.push(Line::from(""));
        right_lines.extend(Self::sandbox_violation_lines(state));
        let right = Paragraph::new(Text::from(right_lines));
        right.render(chunks[1], buf);
    }

    fn focus(&mut self, focused: bool) {
        // 获得焦点时无需特殊处理;选择索引由状态维护。
        let _ = focused;
    }

    fn handle_key(&mut self, key: KeyEvent, state: &mut TuiState) -> Option<TuiCommand> {
        let count = Self::event_count(state);
        match key.code {
            KeyCode::Up => {
                if count > 0 && self.selected > 0 {
                    self.selected -= 1;
                }
                None
            }
            KeyCode::Down => {
                if count > 0 && self.selected + 1 < count {
                    self.selected += 1;
                }
                None
            }
            KeyCode::Enter => {
                if let Some((title, content)) = Self::detail_content(state, self.selected) {
                    Some(TuiCommand::OpenPopup(PopupKind::Detail {
                        title,
                        content,
                        scroll: 0,
                    }))
                } else {
                    None
                }
            }
            // WHY 无 g/G arm:InputRouter 全局截获(g→GPrefix、G→ScrollBottom),
            // 滚动经 RouteTarget::ScrollTop/ScrollBottom 等价覆盖,面板 arm 为死键。
            // WHY P3.2:`?` 已由 TuiApp 全局拦截为 Help overlay,面板不再处理。
            _ => None,
        }
    }

    fn scroll_to_top(&mut self, _state: &mut TuiState) {
        self.selected = 0;
        self.scroll_offset = 0;
    }

    fn scroll_to_bottom(&mut self, state: &mut TuiState) {
        let count = Self::event_count(state);
        self.selected = if count == 0 { 0 } else { count - 1 };
        self.scroll_offset = self.selected;
    }

    fn shortcuts(&self) -> Vec<(&'static str, &'static str)> {
        vec![
            ("↑/↓", crate::t!("shortcut.navigate")),
            ("Enter", crate::t!("shortcut.details")),
        ]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::data::{
        AsaInterventionSummary, RedTeamAuditSummary, SecurityState, SkepticVetoSummary,
    };
    use chrono::Utc;

    fn sample_state() -> TuiState {
        let mut state = TuiState::new();
        state.security_state = SecurityState {
            active_vetoes: vec![SkepticVetoSummary {
                quest_id: "q1".into(),
                veto_reason: "unsafe".into(),
                frozen_capabilities: vec!["cap1".into()],
                timestamp: Utc::now(),
            }],
            recent_audits: vec![RedTeamAuditSummary {
                vulnerability_type: "prompt_injection".into(),
                failed_probes: 2,
                total_probes: 10,
                detection_rate: 0.2,
                remediation_suggestion: "sanitize".into(),
                timestamp: Utc::now(),
            }],
            recent_interventions: vec![AsaInterventionSummary {
                operation_id: "op1".into(),
                action: "Block".into(),
                safety_score: 0.1,
                block_reason: Some("malicious".into()),
                timestamp: Utc::now(),
            }],
            frozen_capabilities: vec!["cap1".into()],
            sandbox_violation_count: 0,
        };
        state
    }

    #[test]
    fn test_security_panel_id() {
        let panel = SecurityPanel::new();
        assert_eq!(panel.id(), PanelId::Security);
    }

    #[test]
    fn test_security_panel_navigation() {
        let mut panel = SecurityPanel::new();
        let mut state = sample_state();
        assert_eq!(panel.selected, 0);

        panel.handle_key(
            KeyEvent::new(KeyCode::Down, crossterm::event::KeyModifiers::NONE),
            &mut state,
        );
        assert_eq!(panel.selected, 1);

        panel.handle_key(
            KeyEvent::new(KeyCode::Down, crossterm::event::KeyModifiers::NONE),
            &mut state,
        );
        assert_eq!(panel.selected, 2);

        panel.handle_key(
            KeyEvent::new(KeyCode::Up, crossterm::event::KeyModifiers::NONE),
            &mut state,
        );
        assert_eq!(panel.selected, 1);
    }

    #[test]
    fn test_security_panel_detail_popup() {
        // 并行竞态防护:断言含中文标题"否决",锁 Zh 防其它并行测试切 locale
        let _locale_guard = crate::i18n::locale_test_guard();
        crate::i18n::set_locale(crate::i18n::Locale::Zh);
        let mut panel = SecurityPanel::new();
        let mut state = sample_state();

        let cmd = panel.handle_key(
            KeyEvent::new(KeyCode::Enter, crossterm::event::KeyModifiers::NONE),
            &mut state,
        );
        match cmd {
            Some(TuiCommand::OpenPopup(PopupKind::Detail { title, content, .. })) => {
                assert!(title.contains("否决"));
                assert!(content.contains("q1"));
            }
            _ => panic!("expected Detail popup command, got {:?}", cmd),
        }
    }

    #[test]
    fn test_security_panel_clamps_selection_when_empty() {
        let mut panel = SecurityPanel::new();
        panel.selected = 5;
        let state = TuiState::new();
        panel.clamp_selected(&state);
        assert_eq!(panel.selected, 0);
    }

    /// 渲染面板并返回全部符号文本(WHY 200 列:右栏 30% 窄栏,
    /// 宽画布保证计数文本不被截断)
    fn render_panel_symbols(state: &TuiState) -> String {
        let area = Rect::new(0, 0, 200, 30);
        let mut buf = Buffer::empty(area);
        let mut panel = SecurityPanel::new();
        panel.render(state, area, &mut buf);
        buf.content().iter().map(|c| c.symbol()).collect()
    }

    #[test]
    fn sandbox_violation_count_shown_in_right_column() {
        // R-05:断言串经 t! 求值(与渲染同源),中英 locale 均成立;
        // 持 guard 防并行测试切换全局 locale。两侧同剥离空格,
        // 兼容英文标签的多词形态("Sandbox Violation Flags")
        let _locale_guard = crate::i18n::locale_test_guard();
        let mut state = TuiState::new();
        state.security_state.sandbox_violation_count = 2;
        let rendered = render_panel_symbols(&state);
        let label: String = crate::t!("panel.security.sandbox_violation_flags")
            .chars()
            .filter(|c| *c != ' ')
            .collect();
        let compact: String = rendered.chars().filter(|c| *c != ' ').collect();
        assert!(
            compact.contains(&format!("{label}:2")),
            "right column should show sandbox violation flag count, got: {rendered}"
        );
    }

    #[test]
    fn sandbox_violation_count_zero_shown_by_default() {
        // 零计数也如实展示(不省略区块),与 agent_failure 块零态同口径
        let _locale_guard = crate::i18n::locale_test_guard();
        let state = TuiState::new();
        let rendered = render_panel_symbols(&state);
        let label: String = crate::t!("panel.security.sandbox_violation_flags")
            .chars()
            .filter(|c| *c != ' ')
            .collect();
        let compact: String = rendered.chars().filter(|c| *c != ' ').collect();
        assert!(
            compact.contains(&format!("{label}:0")),
            "zero count should still render the block, got: {rendered}"
        );
    }
}

// ============================================================
// PS-2(F-6):子代理失败态势区块测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod ps2_agent_failure_tests {
    use super::*;

    fn render_panel(state: &TuiState) -> String {
        // WHY 200 列:右栏仅占 30%,100 列画布下右栏约 30 列,长 id 会被截断
        // (实测 "task-7" 被截为 "ta"),故用足够宽的画布让完整文本可见。
        let area = Rect::new(0, 0, 200, 30);
        let mut buf = Buffer::empty(area);
        let mut panel = SecurityPanel::new();
        panel.render(state, area, &mut buf);
        buf.content().iter().map(|c| c.symbol()).collect()
    }

    #[test]
    fn agent_failure_block_shows_total_and_latest() {
        let mut state = TuiState::new();
        state.agent_failure_total = 3;
        state.agent_failures = vec![crate::types::AgentFailureSummary {
            from: "agent-a".into(),
            to: "orchestrator".into(),
            task_id: "task-7".into(),
            error: "boom".into(),
            retry_count: 2,
        }];

        let rendered = render_panel(&state);
        // "3" 与 "task-7" 均为语言无关内容(计数与 id 原样渲染)
        assert!(
            rendered.contains('3'),
            "should show total count, got: {rendered}"
        );
        assert!(
            rendered.contains("task-7"),
            "should show latest failed task_id, got: {rendered}"
        );
        assert!(
            rendered.contains("agent-a"),
            "should show failing agent, got: {rendered}"
        );
    }

    #[test]
    fn agent_failure_block_absent_when_no_failures() {
        let state = TuiState::new();
        let rendered = render_panel(&state);
        assert!(
            !rendered.contains("task-"),
            "no failure rows expected when total is zero, got: {rendered}"
        );
    }
}
