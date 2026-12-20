//! Hook 审计 — 有界执行记录（P3-T3，v4.0 WI-24）
//!
//! 对应架构层: L9 Quest（nexus-hook，ADR-146）
//!
//! 审计缓冲默认上限 4096 条；满时淘汰最旧并累计 `dropped` 计数，可接 session-store。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// 单条审计记录
#[derive(Debug, Clone, PartialEq)]
pub struct HookAuditEntry {
    /// 事件
    pub event: crate::lifecycle::LifecycleEvent,
    /// 命令
    pub command: String,
    /// 退出码（None = 超时熔断）
    pub exit_code: Option<i32>,
    /// 耗时
    pub duration_ms: u64,
    /// 是否中断（非零退出码 + 可中断事件 → 拒否）
    pub interrupted: bool,
    /// 是否被沙箱拒绝（未执行）
    pub sandbox_denied: bool,
}

/// 审计缓冲硬上限，防止长跑进程无界增长。
const MAX_AUDIT_ENTRIES: usize = 4096;

/// Hook 审计 — 有界记录（线程安全）
#[derive(Debug, Default)]
pub struct HookAudit {
    /// 审计条目
    entries: std::sync::Mutex<VecDeque<HookAuditEntry>>,
    /// 满容量淘汰计数
    dropped: AtomicUsize,
}

impl HookAudit {
    /// 新建审计
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加条目（有界：超过上限时淘汰最旧并累计 dropped）
    pub fn push(&self, entry: HookAuditEntry) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        if entries.len() >= MAX_AUDIT_ENTRIES {
            entries.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        entries.push_back(entry);
    }

    /// 条目数（诊断）
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// 空判定
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 因容量上限被淘汰的条目数。
    #[must_use]
    pub fn dropped(&self) -> usize {
        self.dropped.load(Ordering::Relaxed)
    }

    /// 快照（审计导出/接 session-store）
    #[must_use]
    pub fn snapshot(&self) -> Vec<HookAuditEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// 中断次数（诊断）
    #[must_use]
    pub fn interrupted_count(&self) -> usize {
        self.snapshot().iter().filter(|e| e.interrupted).count()
    }

    /// 沙箱拒绝次数（诊断）
    #[must_use]
    pub fn sandbox_denied_count(&self) -> usize {
        self.snapshot().iter().filter(|e| e.sandbox_denied).count()
    }

    /// 平均耗时（ms;空审计返回 0）
    #[must_use]
    pub fn avg_duration_ms(&self) -> f64 {
        let snap = self.snapshot();
        if snap.is_empty() {
            return 0.0;
        }
        snap.iter().map(|e| e.duration_ms).sum::<u64>() as f64 / snap.len() as f64
    }
}

/// 审计汇出接口 — 全量审计接持久化层（session-store 注入点,P3-T3 补）
///
/// 组合根装配 session-store 适配器（append-only 落盘）;默认 [`NoopAuditSink`]
/// 保持纯内存审计（空载 = 现状,回退路径安全）。
pub trait AuditSink: Send + Sync {
    /// 汇出一条审计记录（幂等;失败由实现侧记录,不阻塞主流程）
    fn push_audit(&self, entry: &HookAuditEntry);
}

/// 无操作汇出 — 默认（纯内存审计）
#[derive(Debug, Default)]
pub struct NoopAuditSink;

impl AuditSink for NoopAuditSink {
    fn push_audit(&self, _entry: &HookAuditEntry) {}
}

/// 结构化日志审计汇出 — `with_config` 生产便捷构造的默认落点。
#[derive(Debug, Default)]
pub struct TracingAuditSink;

impl AuditSink for TracingAuditSink {
    fn push_audit(&self, entry: &HookAuditEntry) {
        tracing::info!(
            event = ?entry.event,
            command = %entry.command,
            exit_code = ?entry.exit_code,
            duration_ms = entry.duration_ms,
            interrupted = entry.interrupted,
            sandbox_denied = entry.sandbox_denied,
            "hook audit"
        );
    }
}

/// 审计条目构造辅助（executor 内部使用）
pub(crate) fn make_entry(
    event: crate::lifecycle::LifecycleEvent,
    command: &str,
    exit_code: Option<i32>,
    elapsed: Duration,
    interrupted: bool,
    sandbox_denied: bool,
) -> HookAuditEntry {
    HookAuditEntry {
        event,
        command: command.to_string(),
        exit_code,
        duration_ms: elapsed.as_millis() as u64,
        interrupted,
        sandbox_denied,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::lifecycle::LifecycleEvent;

    /// 审计 append-only — 顺序保留 + 计数
    #[test]
    fn audit_append_only() {
        let a = HookAudit::new();
        assert!(a.is_empty());
        a.push(make_entry(
            LifecycleEvent::PreToolUse,
            "git stash",
            Some(0),
            Duration::from_millis(10),
            false,
            false,
        ));
        a.push(make_entry(
            LifecycleEvent::PostToolUse,
            "notify",
            Some(1),
            Duration::from_millis(5),
            true,
            false,
        ));
        a.push(make_entry(
            LifecycleEvent::Error,
            "echo err",
            None,
            Duration::from_millis(100),
            false,
            true,
        ));
        assert_eq!(a.len(), 3);
        assert_eq!(a.interrupted_count(), 1);
        assert_eq!(a.sandbox_denied_count(), 1);
        assert!((a.avg_duration_ms() - (10.0 + 5.0 + 100.0) / 3.0).abs() < 1e-9);
        // 快照顺序 = 追加序
        let snap = a.snapshot();
        assert_eq!(snap[0].command, "git stash");
        assert_eq!(snap[2].exit_code, None, "超时熔断 exit_code=None");
    }

    /// 空审计 — 计数/均值零值安全
    #[test]
    fn empty_audit_zero_safe() {
        let a = HookAudit::new();
        assert_eq!(a.avg_duration_ms(), 0.0);
        assert_eq!(a.interrupted_count(), 0);
        assert_eq!(a.dropped(), 0);
    }

    #[test]
    fn audit_overflow_tracks_dropped_entries() {
        let a = HookAudit::new();
        for _ in 0..(MAX_AUDIT_ENTRIES + 3) {
            a.push(make_entry(
                LifecycleEvent::PostToolUse,
                "true",
                Some(0),
                Duration::from_millis(1),
                false,
                false,
            ));
        }
        assert_eq!(a.len(), MAX_AUDIT_ENTRIES);
        assert_eq!(a.dropped(), 3);
    }
}
