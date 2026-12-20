//! 孤儿调用检测器
//!
//! 对应 Claude Code 尸检教训:5.4% 孤儿调用(void Promise 无 await)。
//!
//! ## 机制
//!
//! `OrphanDetector` 负责收集与查询孤儿调用报告。
//! 真正的检测逻辑由 `OrphanGuard`(在 `protocol.rs` 中)实现:
//! - `entangle()` 创建 future 时,同时创建 `OrphanGuard`
//! - `OrphanGuard` 持有一个 `completed: Arc<AtomicBool>` 标志
//! - future 正常完成时,`entangle()` 将 `completed` 设为 `true`
//! - future 被 drop(未完成)时,`OrphanGuard::drop` 检测到 `completed == false`,
//!   生成 `OrphanReport` 并调用 `OrphanDetector::report_orphan`
//!
//! 这种设计利用 Rust 的 Drop 语义,无论 future 因何种原因被 drop
//! (超时、取消、调用者不 await),都能被检测到。

use crate::types::OrphanReport;

/// 孤儿调用检测器
///
/// 收集所有由 `OrphanGuard` 报告的孤儿调用,提供查询与清理接口。
/// 在 `QeepProtocol` 中通过 `Mutex<OrphanDetector>` 包装,实现内部可变性。
///
/// WHY 无后台扫描线程(W3-A / P-8 契约面收缩,2026-11):孤儿检测完全由
/// `OrphanGuard::drop` 同步驱动(Drop 语义兜底),detector 只是报告队列。
/// 原 `detection_interval` 死字段(带 `#[allow(dead_code)]`)是"未来周期扫描"
/// 的占位承诺,从未实施,已删除。
pub struct OrphanDetector {
    /// 已检测到的孤儿调用报告列表
    orphans: Vec<OrphanReport>,
}

impl Default for OrphanDetector {
    fn default() -> Self {
        Self::new()
    }
}

impl OrphanDetector {
    /// 创建新的孤儿检测器(空队列)。
    pub fn new() -> Self {
        Self {
            orphans: Vec::new(),
        }
    }

    /// 报告一个孤儿调用(由 `OrphanGuard::drop` 调用)。
    pub fn report_orphan(&mut self, report: OrphanReport) {
        self.orphans.push(report);
    }

    /// 获取所有已检测到的孤儿调用报告(只读视图)。
    pub fn detect_orphans(&self) -> &[OrphanReport] {
        &self.orphans
    }

    /// 取走全部孤儿调用报告并清空队列(drain 语义)。
    ///
    /// 与 [`Self::detect_orphans`] 的只读视图不同,本方法**消费**报告:
    /// 返回已积累的全部报告,同时将内部队列重置为空。
    /// WHY drain 而非只读快照:发布方(如 gqep-executor 的
    /// `publish_orphan_events`)需要「发布即清空」语义——否则孤儿队列
    /// 只增不清,每轮发布都全量重发历史报告,形成 Critical 事件重复风暴
    /// (M11)。
    pub fn take(&mut self) -> Vec<OrphanReport> {
        std::mem::take(&mut self.orphans)
    }

    /// 获取孤儿调用数量。
    pub fn orphan_count(&self) -> usize {
        self.orphans.len()
    }

    /// 清空所有孤儿调用报告(用于测试或周期性归档后重置)。
    pub fn clear(&mut self) {
        self.orphans.clear();
    }
}
