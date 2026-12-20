//! QuestRuntime 端口与运行统计 DTO（L9 自有契约，不依赖 L8/L10）。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::MemoryTidyHook;

/// 停止策略评估上下文（L9 自有 DTO，不依赖 L8 类型）。
#[derive(Debug, Clone)]
pub struct StopContext {
    /// Quest ID。
    pub quest_id: String,
    /// 终局奖励信号。
    pub terminal_reward: f32,
    /// 历史步骤奖励序列。
    pub step_rewards: Vec<f32>,
}

/// 停止策略端口裁决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopDecision {
    /// 继续（不发布停止裁决事件）。
    Continue,
    /// 停止并发布 `StopRulingIssued`。
    Stop {
        /// 停止原因。
        reason: String,
        /// 是否保留历史最佳。
        preserve_best: bool,
    },
}

/// 停止策略端口 — 由 L10 组合根注入 L8 适配器，L9 不直接依赖 L8。
pub trait StopPolicyPort: Send + Sync {
    /// 评估终局上下文并给出裁决。
    fn evaluate(&self, context: &StopContext) -> StopDecision;
}

/// 经验卡端口 — 由 L10/L5/L2 适配器注入；未注入或无卡片时不发布 `ParentSelected`。
pub trait ExperienceCardSource: Send + Sync {
    /// 返回某 Quest 的真实经验卡。
    fn cards_for(&self, quest_id: &str) -> Vec<nexus_contracts::ExperienceCard>;
}

/// 无头运行时启动选项。
///
/// R3-W1：派生 `PartialEq, Eq` 供组合根 `AppContext::ensure_quest_runtime` 校验
/// 二次调用请求的配置是否与首次一致（不一致仅 warn，不二次启动）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuestRuntimeConfig {
    /// 是否启动 Ambient 后台订阅者。
    pub ambient: bool,
    /// 是否启动 Quest 生命周期组件桥。
    pub lifecycle_bridge: bool,
}

impl Default for QuestRuntimeConfig {
    fn default() -> Self {
        Self {
            ambient: true,
            lifecycle_bridge: true,
        }
    }
}

/// 运行时端口集合；缺省字段表示无真实输入，不合成事件。
#[derive(Default)]
pub struct QuestRuntimePorts {
    /// 停止策略端口。
    pub stop_policy: Option<Arc<dyn StopPolicyPort>>,
    /// 经验卡来源端口。
    pub card_source: Option<Arc<dyn ExperienceCardSource>>,
    /// 记忆整理钩子端口。
    pub memory_tidy: Option<Arc<dyn MemoryTidyHook>>,
}

/// 运行时统计快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeStats {
    /// 生命周期桥观察到的广播事件数。
    pub lifecycle_events_seen: u64,
    /// 生命周期桥遇到的广播 lag 次数。
    pub lifecycle_lagged: u64,
    /// lag 后按引擎快照对账重建/清理的 Quest 数。
    pub span_reconciled: u64,
    /// 对账补发的终态事件数。
    pub terminals_flushed: u64,
    /// 当前持有后台任务数。
    pub pending_handles: usize,
}

/// 内部原子计数（供后台任务写入）。
#[derive(Debug, Default)]
pub(crate) struct RuntimeMetrics {
    events_seen: AtomicU64,
    lagged: AtomicU64,
    reconciled: AtomicU64,
    terminals_flushed: AtomicU64,
}

impl RuntimeMetrics {
    pub(crate) fn record_event(&self) {
        self.events_seen.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_lagged(&self) {
        self.lagged.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_reconciled(&self, count: u64) {
        self.reconciled.fetch_add(count, Ordering::Relaxed);
    }

    pub(crate) fn record_terminals_flushed(&self, count: u64) {
        self.terminals_flushed.fetch_add(count, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self, pending_handles: usize) -> RuntimeStats {
        RuntimeStats {
            lifecycle_events_seen: self.events_seen.load(Ordering::Relaxed),
            lifecycle_lagged: self.lagged.load(Ordering::Relaxed),
            span_reconciled: self.reconciled.load(Ordering::Relaxed),
            terminals_flushed: self.terminals_flushed.load(Ordering::Relaxed),
            pending_handles,
        }
    }
}
