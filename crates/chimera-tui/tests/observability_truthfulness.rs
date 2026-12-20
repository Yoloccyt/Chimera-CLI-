use chimera_tui::i18n::{self, Locale};
use chimera_tui::panels::{MetricsDashboardPanel, Panel, PvlScorePanel};
use chimera_tui::types::TuiState;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

fn compact_text(buffer: &Buffer) -> String {
    buffer_text(buffer)
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect()
}

fn buffer_text(buffer: &Buffer) -> String {
    let mut text = String::new();
    for y in buffer.area.top()..buffer.area.bottom() {
        for x in buffer.area.left()..buffer.area.right() {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    text
}

#[test]
fn pvl_panel_stays_explicitly_unwired_without_fake_full_score() {
    let _locale = i18n::locale_test_guard();
    i18n::set_locale(Locale::Zh);
    let area = Rect::new(0, 0, 80, 20);
    let mut buffer = Buffer::empty(area);
    PvlScorePanel::new().render(&TuiState::new(), area, &mut buffer);
    let text = compact_text(&buffer);
    assert!(text.contains("未接线"), "actual: {text}");
    assert!(!text.contains("1.00"), "不得展示假满分: {text}");
}

#[test]
fn gqep_coverage_stays_unreported_without_denominator() {
    let _locale = i18n::locale_test_guard();
    i18n::set_locale(Locale::Zh);
    let area = Rect::new(0, 0, 100, 30);
    let mut buffer = Buffer::empty(area);
    MetricsDashboardPanel::new().render(&TuiState::new(), area, &mut buffer);
    let text = compact_text(&buffer);
    assert!(text.contains("未上报"), "actual: {text}");
}
