//! 访问模式学习与推测性预取 — 基于一阶马尔可夫链的上下文访问预测
//!
//! 对应架构层:L3 Storage
//! 对应创新点:SCC(Speculative Context Cache)的推测性预取机制
//!
//! # 核心职责
//! - `AccessPatternLearner`:学习上下文访问转移模式(一阶马尔可夫链)
//! - `record_access`:记录上下文转移(current → next),更新转移计数
//! - `predict_next`:预测下一步可能访问的上下文及概率(按概率降序)
//! - `prefetch`:对高概率上下文预取(预热)到缓存,发布 CachePrefetched 事件
//!   返回 `(predicted, warmed)`:概率达阈值的**候选集** vs **实际预热成功集**
//!
//! # 设计决策(WHY)
//! - **一阶马尔可夫链**:当前状态 → 下一步状态概率,简单有效(spec.md 决策 1)。
//!   不用高阶马尔可夫链(N-gram),因为上下文访问的马尔可夫性质足够强,
//!   且一阶模型内存开销低(HashMap<ContextId, HashMap<ContextId, u32>>)
//! - **std::sync::RwLock 而非 tokio::sync::RwLock**:record_access/predict_next
//!   是同步方法(spec 签名要求),std::sync::RwLock 支持同步读写在非 async 上下文调用
//! - **tokio::spawn 后台更新**:record_access_background 将模式更新放入后台任务,
//!   不阻塞主流程。WHY 函数调用包装:std::sync::RwLockWriteGuard 是 !Send,
//!   不能直接在 async 块中持有。将锁获取放在 record_access 函数调用内,
//!   守卫是函数栈帧的局部变量,不进入 Future 状态机,Future 仍为 Send
//! - **预取阈值 0.6**:平衡预取命中率与预取消耗(spec.md 决策 2)
//! - **预取失败静默处理**:预取的上下文不在缓存中时仅 tracing::warn! 日志,
//!   不返回错误,不阻塞主流程(spec.md 要求)
//! - **预取返回二元组**:调用方需要区分「预测出来的候选」与「真正预取成功的」,
//!   故返回 `(predicted, warmed)`;预热失败者只出现在 predicted 中

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use event_bus::EventBus;
use nexus_contracts::{PrefetchPolicy, PrefetchStrategy};
use nexus_events::{EventMetadata, NexusEvent};

use crate::cache::SccCache;
use crate::types::{AccessPattern, ContextId};

/// 默认转移矩阵容量上限
///
/// WHY 10000: 在长期运行场景中,上下文 ID 数量可能无限增长。
/// 10000 个活跃上下文足以覆盖典型会话的局部性,同时将内存占用
/// 控制在可预测范围(约数 MB),符合 Ω-Sparse 定律。
const DEFAULT_PATTERN_CAPACITY: usize = 10_000;

/// LRU 节点 — 使用 Vec 索引实现的无 unsafe 双向链表节点
///
/// WHY 不用 `std::collections::LinkedList`:其 Cursor API 在 Rust 2021
/// 中不稳定,无法在不使用 unsafe 指针的情况下 O(1) 移动节点。
/// 用 Vec 索引 + prev/next 指针可在 `#![forbid(unsafe_code)]` 约束下
/// 实现真正的 O(1) LRU 维护。
#[derive(Debug)]
struct LruNode {
    /// 当前上下文 ID
    key: ContextId,
    /// 前驱节点索引(`None` 表示当前节点是 LRU 头)
    prev: Option<usize>,
    /// 后继节点索引(`None` 表示当前节点是 MRU 尾)
    next: Option<usize>,
}

/// 容量受限的 LRU 访问模式图
///
/// 存储结构:current → (节点索引, {next → count})。
///
/// WHY: 一阶马尔可夫链随上下文 ID 数量线性增长;无界 HashMap 在
/// 长期运行中会导致内存无限膨胀。LruPatternMap 在保持 O(1) 查找/
/// 更新的前提下,通过 LRU 策略将活跃上下文数量限制在固定容量内,
/// 符合 Ω-Sparse 定律。
///
/// # 与「淘汰判定单一真值源」的关系（ADR-328 D6）
///
/// **缓存条目**的淘汰判定已下沉 L1 `nexus_core::eviction`
/// （`select_lru_oldest` / `select_lowest_heat`）。本结构是**访问模式索引自身**
/// 的有界 LRU——被驱逐的是「模式」而非「缓存条目」，关注点不同，
/// 故**不并入**同一模块（避免把两个抽象混成一个）；二者共享的是「LRU」这个词，
/// 不是同一份实现。
struct LruPatternMap {
    /// current → (节点索引, 转移计数表)
    data: HashMap<ContextId, (usize, HashMap<ContextId, u32>)>,
    /// 双向链表节点池。使用 Vec 索引而非指针,避免 unsafe。
    nodes: Vec<LruNode>,
    /// 可复用的节点索引(被驱逐节点留下的空位)
    free_indices: Vec<usize>,
    /// 链表头索引:最近最少使用(LRU)
    head: Option<usize>,
    /// 链表尾索引:最近最多使用(MRU)
    tail: Option<usize>,
    /// 最大容量
    capacity: usize,
}

impl LruPatternMap {
    /// 创建指定容量的空模式图
    fn with_capacity(capacity: usize) -> Self {
        assert!(capacity > 0, "LruPatternMap capacity must be > 0");
        Self {
            data: HashMap::with_capacity(capacity),
            nodes: Vec::with_capacity(capacity),
            free_indices: Vec::new(),
            head: None,
            tail: None,
            capacity,
        }
    }

    /// 当前存储的 current 上下文数量
    fn len(&self) -> usize {
        self.data.len()
    }

    /// 记录一次状态转移,并在需要时触发 LRU 淘汰
    ///
    /// 复杂度:O(1) 平均。
    fn record_transition(&mut self, current: &ContextId, next: &ContextId) {
        // 先在一个独立作用域内更新转移计数,避免 `self.data.get_mut` 借用
        // 与后续 `self.move_to_tail` 的 `&mut self` 冲突。
        let idx = if let Some((idx, transitions)) = self.data.get_mut(current) {
            transitions
                .entry(next.clone())
                .and_modify(|count| *count = count.saturating_add(1))
                .or_insert(1);
            Some(*idx)
        } else {
            None
        };

        if let Some(idx) = idx {
            // 已存在:移到 MRU
            self.move_to_tail(idx);
        } else {
            // 新 current:先淘汰 LRU 再插入
            if self.data.len() >= self.capacity {
                self.evict_lru();
            }

            let mut transitions = HashMap::new();
            transitions.insert(next.clone(), 1);

            let idx = self.alloc_node(current.clone());
            self.append_to_tail(idx);
            self.data.insert(current.clone(), (idx, transitions));
        }
    }

    /// 获取指定 current 的转移计数表(只读,不更新 LRU)
    fn get_transitions(&self, current: &ContextId) -> Option<&HashMap<ContextId, u32>> {
        self.data.get(current).map(|(_, t)| t)
    }

    /// 分配一个节点(复用空闲索引或追加新节点)
    fn alloc_node(&mut self, key: ContextId) -> usize {
        if let Some(idx) = self.free_indices.pop() {
            self.nodes[idx] = LruNode {
                key,
                prev: None,
                next: None,
            };
            idx
        } else {
            let idx = self.nodes.len();
            self.nodes.push(LruNode {
                key,
                prev: None,
                next: None,
            });
            idx
        }
    }

    /// 将节点追加到 MRU 尾
    fn append_to_tail(&mut self, idx: usize) {
        if let Some(tail_idx) = self.tail {
            self.nodes[tail_idx].next = Some(idx);
            self.nodes[idx].prev = Some(tail_idx);
        } else {
            // 第一个节点
            self.head = Some(idx);
            self.nodes[idx].prev = None;
        }
        self.nodes[idx].next = None;
        self.tail = Some(idx);
    }

    /// 将已存在节点移动到 MRU 尾
    fn move_to_tail(&mut self, idx: usize) {
        if self.tail == Some(idx) {
            return;
        }

        let node = &self.nodes[idx];
        let prev = node.prev;
        let next = node.next;

        // 从当前位置移除
        if let Some(p) = prev {
            self.nodes[p].next = next;
        } else {
            self.head = next;
        }
        if let Some(n) = next {
            self.nodes[n].prev = prev;
        }

        // 追加到尾部;不变量:列表存在 ⇒ tail=Some。head==None(单节点被拆完前驱)
        // 时该节点自身即旧尾(上方 move_to_tail 早退已排除 idx==tail),防御性
        // 退化为自环而非 panic(E-5:去 expect,语义等价于原“不可能”分支的静默容错)。
        match self.tail {
            Some(tail_idx) => {
                self.nodes[tail_idx].next = Some(idx);
                self.nodes[idx].prev = Some(tail_idx);
            }
            None => {
                self.nodes[idx].prev = Some(idx);
            }
        }
        self.nodes[idx].next = None;
        self.tail = Some(idx);
    }

    /// 驱逐最近最少使用的 current 上下文
    fn evict_lru(&mut self) {
        // 调用方仅在超容量时驱逐(非空保证);head==None 属不可能态,
        // E-5 去 expect 后以文档化 no-op 防御(空列表无可驱逐，与调用契约一致)。
        let Some(lru_idx) = self.head else {
            debug_assert!(false, "evict_lru 不应在空列表上被调用");
            return;
        };
        let lru_key = self.nodes[lru_idx].key.clone();
        let new_head = self.nodes[lru_idx].next;

        self.data.remove(&lru_key);

        if let Some(n) = new_head {
            self.nodes[n].prev = None;
        } else {
            // 唯一节点被移除
            self.tail = None;
        }
        self.head = new_head;
        self.free_indices.push(lru_idx);
    }
}

/// 访问模式学习器 — 基于一阶马尔可夫链的上下文访问预测
///
/// # 马尔可夫链模型
/// `patterns: RwLock<LruPatternMap>`
/// - 外层 key:当前上下文 ID
/// - 内层 key:下一步上下文 ID
/// - 内层 value:转移计数(current → next 出现次数)
///
/// 概率计算:`P(next | current) = count(current → next) / Σ count(current → *)`
///
/// # 线程安全
/// `patterns` 使用 `std::sync::RwLock` 保护,支持并发读、独占写。
/// `record_access` 获取写锁,`predict_next` 获取读锁,两者均满足 `Send + Sync`。
pub struct AccessPatternLearner {
    /// 一阶马尔可夫链:current → {next → count},带 LRU 容量上限
    patterns: RwLock<LruPatternMap>,
    /// 事件总线(预取完成后发布 CachePrefetched 事件)
    event_bus: EventBus,
    /// 预取概率阈值(默认 0.6)
    prefetch_threshold: f32,
}

impl AccessPatternLearner {
    /// 创建访问模式学习器(使用默认容量 10000)
    ///
    /// # 参数
    /// - `event_bus`:事件总线(预取完成后发布 CachePrefetched 事件)
    /// - `prefetch_threshold`:预取概率阈值,概率 >= 此值的上下文会被预取
    pub fn new(event_bus: EventBus, prefetch_threshold: f32) -> Self {
        Self::with_capacity(event_bus, prefetch_threshold, DEFAULT_PATTERN_CAPACITY)
    }

    /// 创建指定容量的访问模式学习器
    ///
    /// # 参数
    /// - `event_bus`:事件总线(预取完成后发布 CachePrefetched 事件)
    /// - `prefetch_threshold`:预取概率阈值
    /// - `capacity`:转移矩阵容量上限,至少为 1
    ///
    /// WHY 显式容量构造函数:测试需要构造小容量场景以快速验证 LRU 行为,
    /// 同时生产代码通过 `new()` 获得合理的默认上限。
    pub fn with_capacity(event_bus: EventBus, prefetch_threshold: f32, capacity: usize) -> Self {
        Self {
            patterns: RwLock::new(LruPatternMap::with_capacity(capacity)),
            event_bus,
            prefetch_threshold,
        }
    }

    /// 返回当前存储的 current 上下文数量(用于监控与测试)
    ///
    /// WHY 暴露此指标:调用方可据此观察学习器内存占用,并在测试中
    /// 验证 LRU 容量上限是否生效。
    pub fn pattern_count(&self) -> usize {
        let patterns = self.patterns.read().unwrap_or_else(|e| {
            tracing::warn!("patterns RwLock poisoned, recovering");
            e.into_inner()
        });
        patterns.len()
    }

    /// 记录上下文访问转移 — 更新马尔可夫链转移计数
    ///
    /// # 参数
    /// - `current`:当前访问的上下文 ID
    /// - `next`:下一步访问的上下文 ID
    ///
    /// # 并发安全
    /// 获取 `patterns` 写锁更新转移计数。锁持有时间极短(HashMap entry 操作),
    /// 不影响并发性能。
    pub fn record_access(&self, current: &ContextId, next: &ContextId) {
        let mut patterns = self.patterns.write().unwrap_or_else(|e| {
            tracing::warn!("patterns RwLock poisoned, recovering");
            e.into_inner()
        });

        patterns.record_transition(current, next);
    }

    /// 异步后台记录访问转移 — 不阻塞主流程
    ///
    /// 将 `record_access` 包装在 `tokio::spawn` 后台任务中,调用方无需 await。
    ///
    /// # WHY self: `Arc<Self>`
    /// `tokio::spawn` 要求 Future 为 `Send + 'static`。`self: Arc<Self>` 将
    /// 学习器的所有权移入任务,任务内调用 `self.record_access(&current, &next)`。
    /// `record_access` 内部的 `RwLockWriteGuard` 是函数栈帧局部变量,
    /// 不进入 Future 状态机,Future 仍为 `Send`。
    ///
    /// # 使用方式
    /// ```no_run
    /// # use std::sync::Arc;
    /// # use scc_cache::{AccessPatternLearner, ContextId};
    /// # use event_bus::EventBus;
    /// # async fn demo() {
    /// let learner = Arc::new(AccessPatternLearner::new(EventBus::new(), 0.6));
    /// Arc::clone(&learner).record_access_background(
    ///     ContextId::new("ctx-a"),
    ///     ContextId::new("ctx-b"),
    /// );
    /// // learner 仍可使用(Arc::clone 保留了引用)
    /// # }
    /// ```
    pub fn record_access_background(self: Arc<Self>, current: ContextId, next: ContextId) {
        tokio::spawn(async move {
            self.record_access(&current, &next);
        });
    }

    /// 预测下一步可能访问的上下文及概率 — 按概率降序排列
    ///
    /// # 参数
    /// - `current`:当前上下文 ID
    ///
    /// # 返回
    /// `(ContextId, 概率)` 列表,按概率降序。未知上下文返回空 Vec。
    ///
    /// # 概率计算
    /// `P(next | current) = count(current → next) / Σ count(current → *)`
    pub fn predict_next(&self, current: &ContextId) -> Vec<(ContextId, f32)> {
        let mut predictions = self.transition_probs(current);
        // 锁外排序:按概率降序(partial_cmp 安全处理 NaN)。
        // WI-G15① 复核(G-21 行转 GREEN):本函数保留**全序**契约(doc 声明 +
        // 测试锁定,诊断/全序消费用);top-k 截断型消费路径已规范化到 L0
        // `xts_top_k_by`(见 `prefetch_with_policy`),本行不再承担 top-k 选择职责。
        predictions.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        predictions
    }

    /// 转移概率表 — 未排序内核（锁内仅 collect，排序/选择在锁外执行）
    ///
    /// `predict_next`(全序)与 `prefetch_with_policy`(过滤+Top-K)共用——WI-G15①
    /// 抽出防两处漂移;读锁持有时间降至 O(n) collect,不阻塞并发写请求。
    fn transition_probs(&self, current: &ContextId) -> Vec<(ContextId, f32)> {
        let patterns = self.patterns.read().unwrap_or_else(|e| {
            tracing::warn!("patterns RwLock poisoned, recovering");
            e.into_inner()
        });

        let transitions = match patterns.get_transitions(current) {
            Some(t) => t,
            None => return Vec::new(),
        };

        let total: u32 = transitions.values().sum();
        if total == 0 {
            return Vec::new();
        }

        transitions
            .iter()
            .map(|(id, &count)| (id.clone(), count as f32 / total as f32))
            .collect()
    }

    /// 获取指定上下文的访问模式快照
    ///
    /// 返回 `AccessPattern`,包含当前上下文 ID 与转移计数列表(按计数降序)。
    /// 未知上下文返回 None。
    pub fn get_pattern(&self, current: &ContextId) -> Option<AccessPattern> {
        let patterns = self.patterns.read().unwrap_or_else(|e| {
            tracing::warn!("patterns RwLock poisoned, recovering");
            e.into_inner()
        });

        patterns.get_transitions(current).map(|transitions| {
            let mut sorted: Vec<(ContextId, u32)> =
                transitions.iter().map(|(id, &c)| (id.clone(), c)).collect();
            sorted.sort_by_key(|b| std::cmp::Reverse(b.1));
            AccessPattern {
                current: current.clone(),
                transitions: sorted,
            }
        })
    }

    /// 推测性预取 — 对高概率上下文预热到缓存
    ///
    /// # 行为
    /// 1. 调用 `predict_next` 获取预测列表
    /// 2. 过滤概率 >= `prefetch_threshold` 的上下文 ⇒ **predicted**(候选集)
    /// 3. 对每个候选调用 `cache.warm_entry` 预热 ⇒ **warmed**(实际成功子集)
    /// 4. 发布 `CachePrefetched` 事件(携带成功预热的 ID 列表)
    /// 5. 返回 `(predicted, warmed)`
    ///
    /// # 返回
    /// `(predicted, warmed)` 二元组:
    /// - `predicted`:概率达阈值的**候选**上下文 ID(预测出来的)
    /// - `warmed`:**实际预取成功**的上下文 ID(候选中确实存在于缓存并被预热者)
    ///
    /// WHY 二元组:候选上下文可能不在缓存中(无后端存储可加载),此时预热必然失败;
    /// 只返回候选集会让调用方无法区分「预测出来的」与「真正预取成功的」。
    ///
    /// # 预取失败处理
    /// 预测的上下文不在缓存中时(无后端存储可加载),仅 `tracing::warn!` 日志,
    /// 不返回错误,不阻塞主流程;该候选只出现在 `predicted` 中,不进入 `warmed`。
    ///
    /// # 同步预热(WHY 不再走 tokio::spawn 后台任务)
    /// `warm_entry` 是纯内存操作(DashMap 查找 + Arc 克隆 + 逻辑时钟更新,微秒级、
    /// 无 IO),spawn 后台任务并不能降低单次预取的代价,却让「实际预取成功」的集合
    /// 在返回时不可知 ⇒ 返回值语义含混。改为同步预热后 `warmed` 精确,
    /// 且本方法不再要求调用方处于 Tokio 运行时上下文。
    ///
    /// # 跨层依赖修正(spec.md 决策 5)
    /// SCC(L3)→ GQEP(L6) 向上依赖禁止。预取逻辑在 SCC 内部完成,不调用上层 crate。
    pub fn prefetch(
        &self,
        current: &ContextId,
        cache: &SccCache,
    ) -> (Vec<ContextId>, Vec<ContextId>) {
        let predictions = self.predict_next(current);
        let threshold = self.prefetch_threshold;

        // 过滤概率 >= 阈值的上下文(候选集)
        let predicted: Vec<ContextId> = predictions
            .into_iter()
            .filter(|(_, prob)| *prob >= threshold)
            .map(|(id, _)| id)
            .collect();

        if predicted.is_empty() {
            return (Vec::new(), Vec::new());
        }

        let warmed = self.warm_candidates(&predicted, cache);
        (predicted, warmed)
    }

    /// 预热候选集合 — 返回实际预热成功的 ID 子集
    ///
    /// WHY 同步执行:见 `prefetch` 的「同步预热」说明(微秒级纯内存操作,
    /// 且返回值需要精确的「实际成功」集合)。
    ///
    /// # 参数
    /// - `candidates`:待预热的候选上下文 ID
    /// - `cache`:共享 SCC 缓存(`SccCache` 是 Clone,内部 Arc 共享状态)
    ///
    /// # 返回
    /// 实际预热成功的上下文 ID(候选中存在于缓存并被预热者)
    fn warm_candidates(&self, candidates: &[ContextId], cache: &SccCache) -> Vec<ContextId> {
        let mut warmed = Vec::with_capacity(candidates.len());
        for id in candidates {
            if cache.warm_entry(id) {
                warmed.push(id.clone());
            } else {
                // 预取失败:上下文不在缓存中,静默处理(仅 warn 日志)
                tracing::warn!(context_id = %id, "预取失败:上下文不在缓存中");
            }
        }

        // 预取完成后发布 CachePrefetched 事件(仅携带成功预热的 ID)
        // WHY publish_blocking:本方法为同步方法,crate 内同步事件发布统一走
        // publish_blocking(见 SccCache::get_or_prefetch),避免 async 污染调用方。
        if !warmed.is_empty() {
            let _ = self.event_bus.publish_blocking(NexusEvent::CachePrefetched {
                metadata: EventMetadata::new("scc-cache"),
                prefetched_ids: warmed.iter().map(|id| id.to_string()).collect(),
            });
        }

        warmed
    }

    /// 策略感知的推测性预取 — 根据 `PrefetchPolicy` 调整阈值与 Top-K
    ///
    /// # P4-W14.2 S3 接缝接入
    ///
    /// 此方法是 `omega-learner` 异步下发 `PrefetchPolicy::Learned` 的接入点。
    /// 上层编排器（chimera-cli / quest-engine）调用 `PrefetchLearnerHolder::current_policy()`
    /// 获取当前策略，然后传入此方法执行策略感知的预取。
    ///
    /// # 行为
    /// 1. 从 `policy.strategy()` 派生预取阈值与 Top-K 限制
    /// 2. 读取转移概率表,过滤概率 >= 策略阈值的上下文,并按 Top-K 截断 ⇒ **predicted**
    /// 3. 对每个候选调用 `cache.warm_entry` 预热 ⇒ **warmed**(实际成功子集)
    /// 4. 发布 `CachePrefetched` 事件(携带成功预热的 ID 列表)
    /// 5. 返回 `(predicted, warmed)`
    ///
    /// # 与 `prefetch` 方法的差异
    ///
    /// - `prefetch`（既有）：使用 `self.prefetch_threshold` 硬编码字段,向后兼容
    /// - `prefetch_with_policy`（新增）：使用 `policy.strategy()` 派生阈值与 Top-K
    ///
    /// # C4 合规
    ///
    /// `policy` 由调用方传入（来自 `PrefetchLearnerHolder`），不依赖全局 static
    /// 或 feature flag。`PrefetchPolicy::fallback()` 返回 `Static(Standard)`，
    /// 行为等价于 `prefetch(threshold=0.6)`，向后兼容。
    ///
    /// # 参数
    /// - `current`: 当前上下文 ID
    /// - `cache`: 共享 SCC 缓存（`SccCache` 是 Clone，内部 Arc 共享状态）
    /// - `policy`: 预取策略（`Static` 或 `Learned`）
    ///
    /// # 返回
    /// `(predicted, warmed)` 二元组：概率达策略阈值且进入 Top-K 的**候选**上下文 ID
    /// 列表，与其中**实际预取成功**的子集（语义同 `prefetch`）。
    pub fn prefetch_with_policy(
        &self,
        current: &ContextId,
        cache: &SccCache,
        policy: &PrefetchPolicy,
    ) -> (Vec<ContextId>, Vec<ContextId>) {
        let strategy = policy.strategy();
        let threshold = strategy.prefetch_threshold();
        let top_k = strategy.top_k();

        // NoPrefetch 快速路径：直接返回空列表，避免无谓的预测计算
        if strategy.disabled() || top_k == 0 {
            return (Vec::new(), Vec::new());
        }

        // WI-G15① 规范化：原「全序 predict_next + take(top_k)」→ 单源过滤 +
        // L0 `xts_top_k_by`（O(n) select_nth;与 sort_by+truncate 语义等价,util.rs
        // 等价性单测/ proptest 锁定）。消费者核实(2026-10-07)：mca-gateway
        // `CacheAffinityIntegration` 不消费本预测序(仅 should_inject_cache_control
        // 断点注入);top-k 截断消费方 = 本函数——原 G-21 DEFER 疑虑解除,行转 GREEN。
        let mut candidates: Vec<(ContextId, f32)> = Vec::new();
        for (id, prob) in self.transition_probs(current) {
            if prob >= threshold {
                candidates.push((id, prob));
            }
        }
        let predicted: Vec<ContextId> =
            nexus_contracts::util::xts_top_k_by(&mut candidates, top_k, |a, b| {
                b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
            })
            .iter()
            .map(|(id, _)| id.clone())
            .collect();

        if predicted.is_empty() {
            return (Vec::new(), Vec::new());
        }

        let warmed = self.warm_candidates(&predicted, cache);
        (predicted, warmed)
    }
}

// ============================================================
// PrefetchLearnerHolder — P4-W14.2 S3 接缝运行时策略持有器
// ============================================================

/// 预取策略学习器持有器 — 运行时可变的 `PrefetchPolicy` 容器
///
/// 承载 `omega-learner` 异步下发的学习策略，为 `AccessPatternLearner` 的
/// `prefetch_with_policy` 路径提供策略感知能力。所有方法线程安全（`RwLock` 保护）。
///
/// # 设计决策（WHY）
///
/// - **独立 struct 而非嵌入 AccessPatternLearner**: 单一职责，便于单测与复用
/// - **`RwLock<PrefetchPolicy>` 而非 `AtomicU8`**: `PrefetchPolicy` 是枚举
///   （Static/Learned），原子化需要 `AtomicU8` + 手动重建枚举，复杂且易错
/// - **`std::sync::RwLock` 而非 `tokio::sync::RwLock`**: 读路径是 sync
///   （prefetch 是 sync 路径的辅助查询），持锁时间极短（~10ns）
///
/// # 依赖铁律合规（WHY scc-cache 不直接依赖 omega-learner）
///
/// ```text
/// L6 omega-learner  ────(learned PrefetchPolicy)───▶  上层编排器
///      │                                                │
///      │ L6 → L0 ✓                                     │ L0 → 注入
///      ▼                                                ▼
/// L0 nexus-contracts  ◀──(PrefetchPolicy 类型)──  L3 scc-cache
///      PrefetchPolicy                                     │
///      PrefetchStrategy                                    │ L3 → L0 ✓
///                                                        ▼
///                                                PrefetchLearnerHolder
/// ```
///
/// scc-cache (L3) 只依赖 `nexus-contracts` (L0) 的 `PrefetchPolicy` 类型，
/// **不直接依赖** `omega-learner` (L6)，遵守 §2.2 依赖铁律。
/// `omega-learner` 输出的 `PrefetchPolicy::Learned` 由上层编排器
/// （chimera-cli / quest-engine）通过 `update_policy()` 注入。
///
/// # C4 合规（能力场灰度，非运行时旗）
///
/// - **默认值层**: `PrefetchLearnerHolder::new()` 初始化为
///   `PrefetchPolicy::Static(PrefetchStrategy::Standard)`（编译期常量 fallback）
/// - **异常回退层**: `RwLock::write().unwrap_or_else()` 处理 `PoisonError` 自动回退
/// - **熔断入口层**: `fallback_to_static()` 供 `omega-learner` 触发学习熔断
///   （spec.md:335 S3 灰度命中率降 >2%）时主动回退
///
/// 三层叠加实现"learner panic/超时时调用方本地 fallback，无跨 crate 旗标传播"
/// 的 C4 合规要求（spec.md:334）。
///
/// # 与 MemoryStrategyLearnerHolder / DensityLearnerHolder / SelectorLearnerHolder 的对称设计
///
/// S1/S2/S3/S4 四接缝共用相同骨架:
/// - 枚举 + `Static`/`Learned` 双变体策略
/// - `RwLock<Policy>` + `new`/`with_policy`/`update_policy`/`fallback_to_static`
/// - `current_policy`/`is_learned`/`version`/`Default`/`Clone`
///
/// 差异仅在策略类型与感知方法:
/// - S1: `DensityPolicy` + `select_with_density`（HCW 密度感知选择）
/// - S2: `MemoryStrategyPolicy` + `recall_by_clv_with_strategy`（MLC 记忆策略感知）
/// - S3: `PrefetchPolicy` + `prefetch_with_policy`（SCC 预取策略感知）
/// - S4: `SelectorPolicy` + `compute_importance_with_policy`（HCW selector 权重感知）
///
/// # 线程安全
///
/// 内部用 `RwLock<PrefetchPolicy>` 保护策略状态:
/// - **写锁**: `update_policy()` 异步下发（低频，每秒 < 1 次）
/// - **读锁**: `current_policy()` / `strategy()` 热路径查询（高频）
///
/// 读写分离避免锁竞争。`RwLock` 选择 `std::sync::RwLock` 而非 `tokio::sync::RwLock`:
/// - 读路径需要 sync 访问（prefetch 是 sync 路径的辅助查询）
/// - 持锁时间极短（仅读取 `PrefetchPolicy` 枚举，~10ns）
///
/// # 示例
///
/// ## 基础 fallback 行为
///
/// ```
/// use scc_cache::prefetch::PrefetchLearnerHolder;
/// use nexus_contracts::{PrefetchPolicy, PrefetchStrategy};
///
/// let holder = PrefetchLearnerHolder::new();
///
/// // 初始化为 Static fallback（Standard）
/// let policy = holder.current_policy();
/// assert!(policy.is_static());
/// assert_eq!(policy.strategy(), PrefetchStrategy::Standard);
/// ```
///
/// ## 异步下发学习策略
///
/// ```
/// use scc_cache::prefetch::PrefetchLearnerHolder;
/// use nexus_contracts::{PrefetchPolicy, PrefetchStrategy};
///
/// let holder = PrefetchLearnerHolder::new();
///
/// // omega-learner 异步下发学习策略（Aggressive，激进预取）
/// holder.update_policy(PrefetchPolicy::learned(42, PrefetchStrategy::Aggressive));
///
/// let policy = holder.current_policy();
/// assert!(policy.is_learned());
/// assert_eq!(policy.version(), Some(42));
/// assert_eq!(policy.strategy(), PrefetchStrategy::Aggressive);
/// ```
#[derive(Debug)]
pub struct PrefetchLearnerHolder {
    /// 当前激活的策略（`RwLock` 保护，读写分离）
    ///
    /// WHY 用 `RwLock` 而非 `Mutex`:
    /// - 读路径（`current_policy`/`strategy`）高频且只读
    /// - 写路径（`update_policy`）低频（每秒 < 1 次）
    /// - `RwLock` 允许并发读，避免读路径串行化
    policy: RwLock<PrefetchPolicy>,
}

impl PrefetchLearnerHolder {
    /// 创建持有器，初始化为 `PrefetchPolicy::Static(Standard)`（fallback）
    ///
    /// WHY 初始化为 Static(Standard): C4 合规要求默认行为零变化，
    /// `Standard` 对应既有 `prefetch_threshold=0.6 + top_k=10` 行为，向后兼容。
    pub fn new() -> Self {
        Self {
            policy: RwLock::new(PrefetchPolicy::fallback()),
        }
    }

    /// 创建持有器，指定初始策略（便于测试）
    ///
    /// WHY 提供: 单测需要构造特定策略场景（如 Learned 初始状态）
    pub fn with_policy(policy: PrefetchPolicy) -> Self {
        Self {
            policy: RwLock::new(policy),
        }
    }

    /// 异步下发策略 — 接收 `omega-learner` 学习到的 `PrefetchPolicy`
    ///
    /// # 设计
    ///
    /// - 写入 `RwLock`（独占写锁，~10ns）
    /// - 不返回错误: 任何异常（如 PoisonError）静默 fallback 到 Static
    ///
    /// # C4 合规
    ///
    /// 调用方（chimera-cli / quest-engine）在 `omega-learner` panic/超时时
    /// 不调用此方法，`PrefetchLearnerHolder` 保持上一次的有效策略。
    /// 若需强制回退到 fallback，调用方传入 `PrefetchPolicy::fallback()`。
    ///
    /// # 参数
    /// - `policy`: 新策略（Static 或 Learned）
    ///
    /// # 示例
    ///
    /// ```
    /// use scc_cache::prefetch::PrefetchLearnerHolder;
    /// use nexus_contracts::{PrefetchPolicy, PrefetchStrategy};
    ///
    /// let holder = PrefetchLearnerHolder::new();
    /// holder.update_policy(PrefetchPolicy::learned(1, PrefetchStrategy::TopK3));
    /// assert_eq!(holder.current_policy().strategy(), PrefetchStrategy::TopK3);
    /// ```
    pub fn update_policy(&self, policy: PrefetchPolicy) {
        // WHY unwrap_or_else: RwLock poison 时 fallback 到 Static(Standard)
        // 避免调用方处理 PoisonError（C4 合规：本地 fallback，无错误传播）
        let mut guard = self.policy.write().unwrap_or_else(|p| {
            // PoisonError 时恢复锁并写入 fallback
            let mut guard = p.into_inner();
            *guard = PrefetchPolicy::fallback();
            guard
        });
        *guard = policy;
    }

    /// 强制回退到 fallback 策略（`Static(Standard)`）
    ///
    /// WHY 提供: `omega-learner` 触发学习熔断（spec.md:335 S3 灰度命中率
    /// 降 >2%）时，上层调用方调用此方法立即回退到静态策略。
    ///
    /// # 示例
    ///
    /// ```
    /// use scc_cache::prefetch::PrefetchLearnerHolder;
    /// use nexus_contracts::PrefetchStrategy;
    ///
    /// let holder = PrefetchLearnerHolder::new();
    /// holder.fallback_to_static();
    /// assert!(holder.current_policy().is_static());
    /// assert_eq!(holder.current_policy().strategy(), PrefetchStrategy::Standard);
    /// ```
    pub fn fallback_to_static(&self) {
        self.update_policy(PrefetchPolicy::fallback());
    }

    /// 返回当前激活的策略（快照）
    ///
    /// 返回 `PrefetchPolicy` 的 Copy（枚举整体 Copy），调用方无需持有锁。
    ///
    /// # 性能
    ///
    /// 读锁 + Copy 枚举，~10ns。热路径调用无性能影响。
    pub fn current_policy(&self) -> PrefetchPolicy {
        let guard = self.policy.read().unwrap_or_else(|p| p.into_inner());
        *guard
    }

    /// 返回当前激活的预取策略（便捷方法）
    ///
    /// 等价于 `current_policy().strategy()`，但避免调用方重复 match。
    /// 用于 `prefetch_with_policy` 路径的策略感知决策。
    ///
    /// # 示例
    ///
    /// ```
    /// use scc_cache::prefetch::PrefetchLearnerHolder;
    /// use nexus_contracts::{PrefetchPolicy, PrefetchStrategy};
    ///
    /// let holder = PrefetchLearnerHolder::new();
    /// assert_eq!(holder.strategy(), PrefetchStrategy::Standard);
    ///
    /// holder.update_policy(PrefetchPolicy::learned(1, PrefetchStrategy::Aggressive));
    /// assert_eq!(holder.strategy(), PrefetchStrategy::Aggressive);
    /// ```
    pub fn strategy(&self) -> PrefetchStrategy {
        self.current_policy().strategy()
    }

    /// 返回是否已激活学习策略
    ///
    /// 便于上层编排器查询当前是否在灰度阶段。
    pub fn is_learned(&self) -> bool {
        self.current_policy().is_learned()
    }

    /// 返回当前学习版本号（Static 返回 None，Learned 返回 Some(version)）
    ///
    /// 便于上层编排器记录使用的版本号用于效果追踪与 A/B 测试。
    pub fn version(&self) -> Option<u64> {
        self.current_policy().version()
    }
}

impl Default for PrefetchLearnerHolder {
    /// 默认状态 = `PrefetchPolicy::Static(Standard)`（fallback，C4 合规）
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for PrefetchLearnerHolder {
    /// 克隆持有器（创建新的 RwLock，策略快照独立）
    ///
    /// WHY 提供: `AccessPatternLearner` 可能需要克隆 `PrefetchLearnerHolder`
    /// 用于快照或并行处理。克隆后两者策略独立演化，互不影响。
    fn clone(&self) -> Self {
        Self::with_policy(self.current_policy())
    }
}
