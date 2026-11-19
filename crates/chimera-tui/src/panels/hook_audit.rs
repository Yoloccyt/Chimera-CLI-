//! Hook 审计计数状态段 — `render_status_bar` 追加段（W-H-TUI / ADR-327）
//!
//! 对应架构层:L10 Interface（chimera-tui）
//!
//! # 设计决策(WHY)
//! - **数据经 `HookAuditStatsProvider` trait 注入**(D-1 依赖倒置,`BenchStatsProvider`
//!   同构):chimera-tui 不知道 hooks feature（那是 chimera-cli 的 `--features hooks`
//!   门控面），只消费「pre 拒否数 / post 审计数」统计对；cli 侧零尺寸适配器实现
//!   trait（读进程级 AtomicU64），TUI 渲染线程每帧 poll——零锁、零事件变体、
//!   **不新增 PanelId**（30 变体锁定面，ADR-325 D5 最小数据流承诺）。
//! - **未注入时零渲染段**（诚实缺省）:默认构建无 hooks feature ⇒ 组合根不注入
//!   ⇒ 状态栏与未引入本段前逐位一致。
//! - 全部用户可见文案走 `t!()`（i18n 双语言键表同步，B4-I 惯例）。

use std::sync::Arc;

/// hook 审计统计快照 — 状态栏展示的自足类型(D-1 依赖倒置,`BenchStats` 先例)
///
/// WHY 自足类型:chimera-tui 不知道 hooks feature 与 nexus-hook；提供者
/// （chimera-cli 侧适配器）负责把进程级计数映射为本类型。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HookAuditStats {
    /// PreToolUse 拒否数（hook 规则非零退出码 ⇒ 该次工具调用被拒）
    pub pre_denied: u64,
    /// PostToolUse 审计触发数（调用完成后 fire-and-forget 审计）
    pub post_total: u64,
}

/// hook 审计统计提供者 — 依赖倒置注入点(D-1,`BenchStatsProvider` 同构)
///
/// 由 chimera-cli 的 hooks feature 面实现（读 `hook_audit_stats()` 进程计数）;
/// 未注入时状态栏不渲染本段（诚实缺省）。
pub trait HookAuditStatsProvider: Send + Sync + std::fmt::Debug {
    /// 采集当前 hook 审计统计快照
    fn hook_audit_stats(&self) -> HookAuditStats;
}

/// 状态栏 hook 段文本 — 追加在审批徽标之后
///
/// 格式:` | Hooks审计: {pre_denied} / {post_total}`（zh）/ ` | Hooks: …`（en）。
/// WHY 独立函数而非内联:可单测（i18n label 与数值分离断言），状态栏组装点
/// 保持 3 行以内。
#[must_use]
pub fn status_segment(stats: HookAuditStats) -> String {
    format!(
        " | {}: {} / {}",
        crate::t!("status.hooks"),
        stats.pre_denied,
        stats.post_total
    )
}

/// 状态栏 hook 段渲染判定 — 注入即渲染段，未注入零段
///
/// WHY 提取:状态栏组装点（app/render.rs）只做「有则追加」的 3 行，判定逻辑
/// （None = 零段）收在本函数可单测。
pub(crate) fn status_segment_spans(
    provider: Option<&Arc<dyn HookAuditStatsProvider>>,
    stats_reader: impl FnOnce(&dyn HookAuditStatsProvider) -> HookAuditStats,
) -> Option<String> {
    let provider = provider?;
    Some(status_segment(stats_reader(provider.as_ref())))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module idiom; E-5 targets production code
mod tests {
    use super::*;

    /// 固定值 Mock 提供者（注入面测试）
    #[derive(Debug)]
    struct MockProvider {
        pre_denied: u64,
        post_total: u64,
    }
    impl HookAuditStatsProvider for MockProvider {
        fn hook_audit_stats(&self) -> HookAuditStats {
            HookAuditStats {
                pre_denied: self.pre_denied,
                post_total: self.post_total,
            }
        }
    }

    #[test]
    fn status_segment_contains_counts() {
        // 段文本必须携带两个计数（label 走 i18n，数值断言不依赖 locale）
        let segment = status_segment(HookAuditStats {
            pre_denied: 2,
            post_total: 5,
        });
        assert!(segment.contains('2'), "pre 拒否数在段内: {segment}");
        assert!(segment.contains('5'), "post 审计数在段内: {segment}");
        assert!(segment.contains(" / "), "双计数分隔符在段内: {segment}");
    }

    #[test]
    fn zero_stats_render_zero_segment() {
        // 零计数（hooks 启用但无拒否）也要可见——「0 拒否」是有意义的审计事实
        let segment = status_segment(HookAuditStats::default());
        assert!(segment.contains('0'));
    }

    #[test]
    fn trait_object_dispatch_via_arc() {
        // trait object 经 Arc 注入形态（与状态栏消费形态一致）分派正确
        let provider: Arc<dyn HookAuditStatsProvider> =
            Arc::new(MockProvider { pre_denied: 7, post_total: 3 });
        let stats = provider.hook_audit_stats();
        assert_eq!(stats.pre_denied, 7);
        assert_eq!(stats.post_total, 3);
    }

    #[test]
    fn segment_spans_none_when_uninstalled() {
        // 未注入 ⇒ None（状态栏零段——默认构建诚实缺省）
        let none: Option<Arc<dyn HookAuditStatsProvider>> = None;
        assert!(status_segment_spans(none.as_ref(), |p| p.hook_audit_stats()).is_none());
        let some: Option<Arc<dyn HookAuditStatsProvider>> =
            Some(Arc::new(MockProvider { pre_denied: 1, post_total: 1 }));
        assert!(status_segment_spans(some.as_ref(), |p| p.hook_audit_stats()).is_some());
    }
}
