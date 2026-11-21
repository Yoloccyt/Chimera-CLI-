//! Memory 面板集成测试 — M2
//!
//! 验证 MemoryPanel 在自定义数据下正确渲染命中率、上下文窗口、压缩率与层级。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use chimera_tui::{
    set_locale, DataSnapshot, DataSourceConfig, Locale, MemoryMetrics, PanelId, TuiApp, TuiConfig,
    TuiDataSource, TuiError,
};
use event_bus::{EventMetadata, NexusEvent};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// locale 串行化锁 — 与 i18n_chrome_test 同模式,避免 En 固定窗口被并行测试复位
static LOCALE_LOCK: Mutex<()> = Mutex::new(());

/// 测试数据源 — 返回预设 Memory 指标
#[derive(Debug)]
struct MemoryTestSource {
    snapshot: DataSnapshot,
    config: DataSourceConfig,
}

impl MemoryTestSource {
    fn new(snapshot: DataSnapshot) -> Self {
        Self {
            snapshot,
            config: DataSourceConfig::default(),
        }
    }
}

impl TuiDataSource for MemoryTestSource {
    fn snapshot(&self) -> Result<std::sync::Arc<DataSnapshot>, TuiError> {
        Ok(std::sync::Arc::new(self.snapshot.clone()))
    }

    fn config(&self) -> &DataSourceConfig {
        &self.config
    }
}

fn render_to_string(app: &mut TuiApp, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol().chars().next().unwrap_or(' '))
        .collect()
}

#[test]
fn test_memory_panel_renders_with_sample_data() {
    // C-107/M77：标题断言按 En 文本写，必须自己 pin locale（同 bin 他测遗留的
    // 全局 locale 不是输入；nextest 进程级隔离下必红，cargo test 同进程下偶然绿）。
    let _locale_guard = chimera_tui::i18n::locale_test_guard();
    set_locale(Locale::En);

    let snapshot = DataSnapshot {
        memory_metrics: MemoryMetrics {
            hit_rate_percent: 92.5,
            evictions: 3,
            context_window_size: 8192,
            compressed_ratio: 0.65,
            cache_hits: 500,
            cache_misses: 42,
            tier: "L2".into(),
        },
        budget_history: vec![70, 75, 80, 85, 90, 92],
        memory_history: vec![80, 82, 85, 88, 90, 92],
        ..Default::default()
    };

    let mut app = TuiApp::with_data_source(
        TuiConfig {
            default_view_mode: chimera_tui::ViewMode::Dashboard,
            persist_state: false,
            ..Default::default()
        },
        Box::new(MemoryTestSource::new(snapshot)),
    )
    .unwrap();
    app.update();
    app.switch_panel_to(PanelId::Memory);

    let content = render_to_string(&mut app, 80, 24);
    assert!(
        content.contains("Memory"),
        "Memory panel title should be rendered"
    );
    assert!(
        content.contains("92.5%"),
        "hit rate should be rendered, got: {}",
        content.chars().take(300).collect::<String>()
    );
    assert!(
        content.contains("8192 bytes"),
        "context window size should be rendered"
    );
    assert!(
        content.contains("65.0%") || content.contains("65%"),
        "compressed ratio should be rendered"
    );
    assert!(content.contains("L2"), "tier should be rendered");
}

#[test]
fn test_memory_panel_empty_data_renders_defaults() {
    // C-107/M77：同上——locale 自 pin。
    let _locale_guard = chimera_tui::i18n::locale_test_guard();
    set_locale(Locale::En);

    let snapshot = DataSnapshot {
        memory_metrics: MemoryMetrics::default(),
        ..Default::default()
    };

    let mut app = TuiApp::with_data_source(
        TuiConfig {
            default_view_mode: chimera_tui::ViewMode::Dashboard,
            persist_state: false,
            ..Default::default()
        },
        Box::new(MemoryTestSource::new(snapshot)),
    )
    .unwrap();
    app.update();
    app.switch_panel_to(PanelId::Memory);

    let content = render_to_string(&mut app, 80, 24);
    assert!(
        content.contains("Memory"),
        "Memory panel should render even with default data"
    );
    assert!(content.contains("L0"));
}

// ============================================================
// Phase 6 D-6 治理: 四层存储分布事件驱动化测试
// ============================================================
//
// ADR-329 W-C（2026-11-21）:CapabilityTierStatsReported 变体随其语义载体
// （CMT 四层机器,ADR-328 W2-1 整删）退役 ⇒ 面板派生逻辑收敛为恒 N/A。
// 原两测试（事件派生分布 + 无事件 N/A）合并为单一「恒 N/A」断言——
// 「无数据」即终态事实(诚实展示,消除虚假数据固化)。

#[test]
fn test_memory_panel_storage_shows_na_after_event_retirement() {
    let _locale_guard = chimera_tui::i18n::locale_test_guard();
    // i18n(U-3):面板正文标签随 locale 切换,固定 En 断言英文 "Storage:" 行
    let _guard = LOCALE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_locale(Locale::En);
    let snapshot = DataSnapshot {
        memory_metrics: MemoryMetrics::default(),
        ..Default::default()
    };

    let mut app = TuiApp::with_data_source(
        TuiConfig {
            default_view_mode: chimera_tui::ViewMode::Dashboard,
            persist_state: false,
            ..Default::default()
        },
        Box::new(MemoryTestSource::new(snapshot)),
    )
    .unwrap();
    app.update();
    app.switch_panel_to(PanelId::Memory);

    let content = render_to_string(&mut app, 80, 24);
    assert!(
        content.contains("Storage: N/A"),
        "变体退役后面板应恒显示 N/A,实际内容前 300 字符: {}",
        content.chars().take(300).collect::<String>()
    );
    set_locale(Locale::Zh);
}
