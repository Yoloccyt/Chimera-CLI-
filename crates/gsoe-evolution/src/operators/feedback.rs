//! 进化反馈有界状态 — router、三因子选择器与变体/父本订阅器共享的单一反馈面。
//!
//! 对应架构层：L5 Knowledge（gsoe-evolution 内嵌模块）。
//! 对应任务：Task 7 反馈状态收敛（D-08 / D-09 关闭）。
//!
//! # 核心职责
//!
//! - 以有界容器承载三类此前无上限的订阅状态：父本选择历史（窗口 4096）、
//!   三因子选择器 visit map（LRU 1024）、已批准变体注册表（LRU 1024）。
//! - 为 router 选择路径（经 [`ThreeFactorSelector`] 共享存储）与
//!   `spawn_variant_event_subscriber` 提供**同一**写入面，使 ParentSelected
//!   反馈真正影响后续 parent/operator 选择（selector 读此状态）。
//! - 维护 lag/drop/poison/evict 四计数；组合根周期镜像进 BusLogger 的
//!   Prometheus 计数器（现有 metrics 面），并让观测端真实读取状态快照
//!   （消除"生产写入但无读者"的 write-only 内存增长，D-08）。
//!
//! # 淘汰语义
//!
//! 所有容器超容即淘汰最旧项并累计 `evicted_entries`：visit/approved 走 LRU
//! （最近写入者保留），父本历史走滚动窗口（与 router 的 `HISTORY_CAP` 同构）。
//! 被淘汰的 visit 计数归零后该节点重回 UCB 未访问态（`f32::MAX` bonus），
//! 这是一种有界的"再探索" rejuvenation 语义，而非数据丢失事故。

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};
use std::time::SystemTime;

/// 父本选择历史滚动窗口容量（与 router 算子历史的 `HISTORY_CAP` 同量级）。
pub const PARENT_HISTORY_CAP: usize = 4096;
/// 三因子选择器 visit map 容量（LRU 淘汰最旧节点）。
pub const VISIT_MAP_CAP: usize = 1024;
/// 已批准变体注册表容量（LRU 淘汰最旧批准记录）。
pub const APPROVED_CAP: usize = 1024;

/// 批准变体记录。
#[derive(Clone, Debug)]
pub struct ApprovedVariant {
    /// 变体标识。
    pub variant_id: String,
    /// 议会审议评分。
    pub score: f32,
    /// 批准时刻（Unix 秒）。
    pub approved_at: u64,
}

impl ApprovedVariant {
    /// 登记一条批准记录，`approved_at` 取当前 Unix 秒（时钟回拨时退化为 0）。
    pub fn new(variant_id: String, score: f32) -> Self {
        let approved_at = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        Self {
            variant_id,
            score,
            approved_at,
        }
    }
}

/// 父本选择历史记录。
#[derive(Clone, Debug)]
pub struct ParentSelectionRecord {
    /// 所属任务 ID。
    pub task_id: String,
    /// 父本节点 ID。
    pub parent_node_id: String,
    /// quality 因子。
    pub quality: f32,
    /// progress 因子。
    pub progress: f32,
    /// novelty 因子。
    pub novelty: f32,
}

/// 反馈健康指标 — lag/drop/poison/evict 四计数（饱和递增，永不清零）。
///
/// 语义约定：
/// - `lagged_events`：广播通道 `SlowConsumerDropped`（订阅者落后被总线丢弃）次数；
/// - `dropped_events`：事件流终止（recv 致命错误）次数，终止后的事件无人消费；
/// - `poisoned_locks`：反馈状态互斥锁中毒后恢复的次数（恢复即继续处理，不丢事件）；
/// - `evicted_entries`：三类容器累计淘汰条目数（LRU 淘汰 + 历史窗口溢出）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FeedbackMetrics {
    /// 广播滞后次数。
    pub lagged_events: u64,
    /// 事件流终止次数。
    pub dropped_events: u64,
    /// 互斥锁中毒恢复次数。
    pub poisoned_locks: u64,
    /// 容器淘汰条目总数。
    pub evicted_entries: u64,
}

impl FeedbackMetrics {
    fn saturating_inc(value: &mut u64) {
        *value = value.saturating_add(1);
    }

    /// 记录一次广播滞后。
    pub fn note_lagged(&mut self) {
        Self::saturating_inc(&mut self.lagged_events);
    }

    /// 记录一次事件流终止。
    pub fn note_dropped(&mut self) {
        Self::saturating_inc(&mut self.dropped_events);
    }

    /// 记录一次互斥锁中毒恢复。
    pub fn note_poison(&mut self) {
        Self::saturating_inc(&mut self.poisoned_locks);
    }

    /// 记录 `n` 条淘汰条目。
    pub fn note_evicted(&mut self, n: u64) {
        self.evicted_entries = self.evicted_entries.saturating_add(n);
    }
}

/// 有界 LRU 容器：HashMap 存值 + VecDeque 记写入序（队首 = 最旧）。
///
/// 仅在写入路径刷新时序（读取不刷新，避免选择热路径上的顺序抖动）；
/// 超容插入淘汰队首最旧项，由调用方累计 `evicted_entries`。
#[derive(Debug)]
struct LruContainer<T> {
    entries: HashMap<String, T>,
    order: VecDeque<String>,
    cap: usize,
}

impl<T> LruContainer<T> {
    fn new(cap: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    /// 插入或更新；返回本操作淘汰的条目数（0 或 1）。
    fn upsert(&mut self, key: &str, value: T) -> u64 {
        if self.entries.contains_key(key) {
            // 已存在：仅刷新值与 LRU 位置，容量不变。
            self.entries.insert(key.to_string(), value);
            if let Some(position) = self.order.iter().position(|k| k == key) {
                self.order.remove(position);
            }
            self.order.push_back(key.to_string());
            return 0;
        }
        let mut evicted = 0u64;
        if self.entries.len() >= self.cap {
            // 淘汰最旧项（队首）。order 与 entries 恒同长度，pop 必命中。
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
                evicted = 1;
            }
        }
        self.order.push_back(key.to_string());
        self.entries.insert(key.to_string(), value);
        evicted
    }

    fn get(&self, key: &str) -> Option<&T> {
        self.entries.get(key)
    }

    /// 按最近写入序导出快照（观测端消费口径稳定）。
    fn snapshot(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.order
            .iter()
            .filter_map(|key| self.entries.get(key).cloned())
            .collect()
    }
}

/// 进化反馈有界状态 — router 选择、事件订阅器共享写入的单一状态面（Task 7）。
///
/// 组合根创建唯一实例并注入 router（经三因子选择器共享存储）与
/// `spawn_variant_event_subscriber`；任何一路写入对另一路立即可见，
/// 从机制上消除了旧实现中"订阅器写独立容器、选择器读自有 map"的漂移。
///
/// `Default` 等价于 [`Self::new`]（LruContainer 的 cap 不变量不允许 derive）。
#[derive(Debug)]
pub struct EvolutionFeedbackState {
    parent_history: VecDeque<ParentSelectionRecord>,
    approved: LruContainer<ApprovedVariant>,
    visits: LruContainer<u32>,
    total_visits: u32,
    metrics: FeedbackMetrics,
}

impl Default for EvolutionFeedbackState {
    fn default() -> Self {
        Self::new()
    }
}

impl EvolutionFeedbackState {
    /// 创建空反馈状态（三个容器均按各自容量上限构造）。
    pub fn new() -> Self {
        Self {
            parent_history: VecDeque::new(),
            approved: LruContainer::new(APPROVED_CAP),
            visits: LruContainer::new(VISIT_MAP_CAP),
            total_visits: 0,
            metrics: FeedbackMetrics::default(),
        }
    }

    /// 消费一次 `ParentSelected`：visit +1 并追加父本历史（窗口溢出计 evict）。
    pub fn record_parent_selection(&mut self, record: ParentSelectionRecord) {
        self.record_visit(&record.parent_node_id);
        self.parent_history.push_back(record);
        if self.parent_history.len() > PARENT_HISTORY_CAP {
            self.parent_history.pop_front();
            self.metrics.note_evicted(1);
        }
    }

    /// 选择器 visit 同步入口（router 选择路径与订阅器同源共享）。
    pub fn record_visit(&mut self, node_id: &str) {
        let next = self
            .visits
            .get(node_id)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        let evicted = self.visits.upsert(node_id, next);
        self.metrics.note_evicted(evicted);
        self.total_visits = self.total_visits.saturating_add(1);
    }

    /// 消费一次 `VariantApproved`：登记批准变体（LRU 1024，淘汰计 evict）。
    pub fn record_approved(&mut self, variant: ApprovedVariant) {
        let evicted = self.approved.upsert(&variant.variant_id.clone(), variant);
        self.metrics.note_evicted(evicted);
    }

    /// 查询变体是否已批准（LRU 淘汰的变体返回 false，属再探索语义）。
    pub fn is_approved(&self, variant_id: &str) -> bool {
        self.approved.get(variant_id).is_some()
    }

    /// 节点访问计数（可观测性 / 选择器 UCB 读取）。
    pub fn visit_count(&self, node_id: &str) -> u32 {
        self.visits.get(node_id).copied().unwrap_or(0)
    }

    /// 累计访问总数（选择器冷却因子与 UCB 基准）。
    pub fn total_visits(&self) -> u32 {
        self.total_visits
    }

    /// 父本历史快照（最近在前，窗口 ≤ 4096）。
    pub fn parent_history_snapshot(&self) -> Vec<ParentSelectionRecord> {
        self.parent_history.iter().cloned().collect()
    }

    /// 已批准变体快照（按最近写入序，容量 ≤ 1024）。
    pub fn approved_snapshot(&self) -> Vec<ApprovedVariant> {
        self.approved.snapshot()
    }

    /// 已批准变体数。
    pub fn approved_len(&self) -> usize {
        self.approved.len()
    }

    /// 父本选择历史长度（≤ PARENT_HISTORY_CAP）。
    pub fn parent_history_len(&self) -> usize {
        self.parent_history.len()
    }

    /// visit map 规模（≤ VISIT_MAP_CAP）。
    pub fn visit_map_len(&self) -> usize {
        self.visits.len()
    }

    /// 四计数健康指标快照（组合根周期镜像入 Prometheus 计数器）。
    pub fn metrics(&self) -> FeedbackMetrics {
        self.metrics
    }

    /// 记录一次广播滞后（订阅器消费 `SlowConsumerDropped` 时调用）。
    pub fn note_lagged(&mut self) {
        self.metrics.note_lagged();
    }

    /// 记录一次事件流终止（订阅器 recv 致命错误退出时调用）。
    pub fn note_dropped(&mut self) {
        self.metrics.note_dropped();
    }

    /// 记录一次互斥锁中毒恢复（[`lock_feedback_state`] 内部调用）。
    pub fn note_poison(&mut self) {
        self.metrics.note_poison();
    }
}

/// 锁定共享反馈状态；互斥锁中毒时计入 poison 指标并恢复继续处理。
///
/// WHY 恢复而非拒绝：反馈路径的设计契约是"统计尽力不丢"——中毒恢复
/// （`into_inner`）保证订阅事件与选择器计数不被静默丢弃，同时 poison
/// 计数让中毒异常在 metrics 面可见（fail-visible，不 fail-silent）。
pub fn lock_feedback_state(
    state: &Mutex<EvolutionFeedbackState>,
) -> MutexGuard<'_, EvolutionFeedbackState> {
    match state.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            guard.note_poison();
            guard
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parent_history_window_bounded_with_evict_metric() {
        let mut state = EvolutionFeedbackState::new();
        for i in 0..(PARENT_HISTORY_CAP + 10) {
            state.record_parent_selection(ParentSelectionRecord {
                task_id: format!("t-{i}"),
                parent_node_id: format!("node-{i}"),
                quality: 0.5,
                progress: 0.1,
                novelty: 0.2,
            });
        }
        assert_eq!(state.parent_history_len(), PARENT_HISTORY_CAP);
        // 淘汰总数 = visit map 淘汰(4106 个不同节点 - 1024 容量) + 历史窗口溢出 10
        let expected_evicted = (PARENT_HISTORY_CAP + 10 - VISIT_MAP_CAP + 10) as u64;
        assert_eq!(state.metrics().evicted_entries, expected_evicted);
        // 窗口保最新：最旧 10 条已被淘汰（记录 t-0..t-4105 共 4106 条，留 4096）
        let snapshot = state.parent_history_snapshot();
        assert_eq!(snapshot.first().expect("非空").task_id, "t-10");
        assert_eq!(snapshot.last().expect("非空").task_id, "t-4105");
        assert_eq!(state.total_visits(), (PARENT_HISTORY_CAP + 10) as u32);
    }

    #[test]
    fn visit_map_lru_bounded_and_rejuvenates() {
        let mut state = EvolutionFeedbackState::new();
        for i in 0..VISIT_MAP_CAP {
            state.record_visit(&format!("node-{i}"));
        }
        assert_eq!(state.visit_map_len(), VISIT_MAP_CAP);
        assert_eq!(state.visit_count("node-0"), 1);

        // 写入第 1025 个节点 → 最旧的 node-0 被淘汰,计数归零(再探索语义)
        state.record_visit("node-flood");
        assert_eq!(state.visit_map_len(), VISIT_MAP_CAP);
        assert_eq!(state.visit_count("node-0"), 0, "最旧节点被淘汰");
        assert_eq!(state.visit_count("node-1"), 1);
        assert_eq!(state.visit_count("node-flood"), 1);
        assert_eq!(state.metrics().evicted_entries, 1);

        // 重复写入刷新 LRU 位置:node-1 刚被写过,下轮淘汰跳过它
        state.record_visit("node-1");
        state.record_visit("node-fresh");
        assert_eq!(state.visit_count("node-1"), 2, "新近写入者保留");
        assert_eq!(state.visit_count("node-2"), 0, "次旧节点被淘汰");
    }

    #[test]
    fn visit_counters_saturate_instead_of_wrapping() {
        let mut state = EvolutionFeedbackState::new();
        for _ in 0..2 {
            state.record_visit("hot");
        }
        // 直接注入饱和边界(同 crate 测试可触内部):再增一仍饱和。
        state.total_visits = u32::MAX;
        state.record_visit("hot");
        assert_eq!(state.visit_count("hot"), 3);
        assert_eq!(state.total_visits(), u32::MAX);
    }

    #[test]
    fn approved_registry_lru_bounded() {
        let mut state = EvolutionFeedbackState::new();
        for i in 0..APPROVED_CAP {
            state.record_approved(ApprovedVariant::new(format!("spec-{i}"), 0.8));
        }
        assert_eq!(state.approved_len(), APPROVED_CAP);
        assert!(state.is_approved("spec-0"));

        state.record_approved(ApprovedVariant::new("spec-flood".to_string(), 0.9));
        assert_eq!(state.approved_len(), APPROVED_CAP, "容量守恒");
        assert!(!state.is_approved("spec-0"), "最旧批准记录被淘汰");
        assert!(state.is_approved("spec-flood"));
        assert_eq!(state.metrics().evicted_entries, 1);

        // 重复批准同一变体:刷新位置但不增长、不淘汰
        state.record_approved(ApprovedVariant::new("spec-flood".to_string(), 0.95));
        assert_eq!(state.approved_len(), APPROVED_CAP);
        assert_eq!(state.metrics().evicted_entries, 1);
        let snapshot = state.approved_snapshot();
        assert_eq!(snapshot.len(), APPROVED_CAP);
    }

    #[test]
    fn parent_selection_records_visit_and_history() {
        let mut state = EvolutionFeedbackState::new();
        state.record_parent_selection(ParentSelectionRecord {
            task_id: "t-1".to_string(),
            parent_node_id: "node-9".to_string(),
            quality: 0.9,
            progress: 0.6,
            novelty: 0.3,
        });
        assert_eq!(state.visit_count("node-9"), 1);
        assert_eq!(state.total_visits(), 1);
        assert_eq!(state.parent_history_len(), 1);
        let snapshot = state.parent_history_snapshot();
        assert_eq!(snapshot[0].parent_node_id, "node-9");
        assert_eq!(snapshot[0].quality, 0.9);
    }

    #[test]
    fn metrics_saturate_and_accumulate() {
        let mut state = EvolutionFeedbackState::new();
        state.metrics = FeedbackMetrics {
            lagged_events: u64::MAX,
            dropped_events: u64::MAX,
            poisoned_locks: u64::MAX,
            evicted_entries: u64::MAX,
        };
        state.note_lagged();
        state.note_dropped();
        state.note_poison();
        state.metrics.note_evicted(7);
        let metrics = state.metrics();
        assert_eq!(metrics.lagged_events, u64::MAX);
        assert_eq!(metrics.dropped_events, u64::MAX);
        assert_eq!(metrics.poisoned_locks, u64::MAX);
        assert_eq!(metrics.evicted_entries, u64::MAX);
    }

    #[test]
    fn lock_helper_recovers_poison_and_counts() {
        let state = Mutex::new(EvolutionFeedbackState::new());
        // 持锁 panic 使互斥锁中毒(guard 在 unwind 中释放并标毒)
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut guard = state.lock().expect("首次加锁成功");
            guard.note_lagged();
            panic!("模拟持锁 panic 中毒");
        }));
        assert!(panicked.is_err());
        assert!(state.is_poisoned());
        let guard = lock_feedback_state(&state);
        assert_eq!(
            guard.metrics().poisoned_locks,
            1,
            "中毒恢复计入 poison 计数"
        );
        assert_eq!(guard.metrics().lagged_events, 1, "中毒前的写入仍生效");
    }
}
