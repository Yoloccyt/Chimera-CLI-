//! 共享 DAG 内核 — 图校验、拓扑推进与就绪队列（x-23 Task 9，关 C-08）
//!
//! 对应架构层:L0-B 核心基础面（nexus-compute；L5 领域工作流与 L7 ToolPlan
//! 共用的调度图内核，ADR-349 决策 2 的运行时半边）
//!
//! # 设计约束
//! - **零业务类型**:本模块不引用 L5(`WorkflowKind`)/L7(`ToolPlan`)任何类型,
//!   节点身份对图而言只是构建期的 `Eq + Hash` 键,运行时一律按下标索引;
//! - **每条边计一次**:入度/后继均按**原始边表的边出现次数**计数
//!   (重复边计多次,与 gqep `Graph` 逐位同语义——重复递减的最后一次跨零才入队,
//!   保证下游输入字节与旧实现一致);本模块**不去重**;
//! - **环在构建期 100% 拒绝**(Kahn 放置计数):gqep 侧 `ToolPlan::validate`
//!   已先行拒绝,内核再查一次是防御加深,合法计划行为零变化;
//! - **就绪队列双形态**:`Fifo`(VecDeque,声明序播种/边表序推进,gqep 写序
//!   可复现性的载体)与 `Priority`(BinaryHeap,`(优先级, 入队时刻, 序号)`
//!   字典序,L5 工作流优先级 + 等待超时提升一级防饥饿)。

use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::hash::Hash;

/// DAG 构建错误 — 校验即拒(环/重复 ID/悬空边 100% 拒绝)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DagBuildError<I> {
    /// 重复节点 ID(携带重复的那个 ID)
    DuplicateNodeId(I),
    /// 边端点不存在的悬空 ID(携带查无的那个 ID)
    UnknownNode(I),
    /// 图含环(Kahn 放置数 < 节点数)
    Cycle,
}

impl<I: std::fmt::Display> std::fmt::Display for DagBuildError<I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateNodeId(id) => write!(f, "duplicate node id: {id}"),
            Self::UnknownNode(id) => write!(f, "unknown node id: {id}"),
            Self::Cycle => write!(f, "graph contains a cycle"),
        }
    }
}

impl<I: std::fmt::Debug + std::fmt::Display> std::error::Error for DagBuildError<I> {}

/// 就绪队列形态 — 构建图时选定,运行期不变
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadyOrderKind {
    /// FIFO:播种按下标升序、推进按边表序 ⇒ 同一图的派发序可复现
    /// (gqep 写屏障的写序可复现性依赖此形态)
    Fifo,
    /// 优先级:大顶堆按 `(priority, 入队时刻, 序号)` 弹出(L5 工作流);
    /// `aging_tick_threshold` 为「等待超时提升一级」的阈值(单位=调度循环轮数),
    /// `None` 关闭防饥饿提升
    Priority {
        /// 节点在就绪队列等待超过该轮数即提升一级(0 或 None = 关闭)
        aging_tick_threshold: Option<u64>,
    },
}

/// 节点放置状态 — 调度推进的唯一真值源
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mark {
    /// 未放置(等待依赖或就绪在队)
    Pending,
    /// 已成功提交(出边可推进)
    Placed,
    /// 被失败传播跳过(终态,不再调度)
    Skipped,
}

/// 优先级就绪队列的堆项
///
/// Ord 为**弹出序**:优先级大者先出;同优先级入队时刻早者先出;再同则序号小者先出。
/// `generation` 用于失效旧堆项(promote 后旧项变 stale,弹出时跳过)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReadyEntry {
    priority: u8,
    submitted_tick: u64,
    sequence: u64,
    generation: u64,
    index: usize,
}

impl Ord for ReadyEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.priority
            .cmp(&other.priority)
            // 反序:入队时刻早 = 更大 = 先弹出
            .then_with(|| other.submitted_tick.cmp(&self.submitted_tick))
            .then_with(|| other.sequence.cmp(&self.sequence))
    }
}

impl PartialOrd for ReadyEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// 优先级就绪队列 — 二叉堆 + 每节点有效代际
#[derive(Debug, Default)]
struct PriorityReady {
    heap: BinaryHeap<ReadyEntry>,
    /// 每节点当前有效优先级/代际/最后入队时刻/是否在队
    priority: Vec<u8>,
    generation: Vec<u64>,
    enqueued_tick: Vec<u64>,
    in_queue: Vec<bool>,
    /// 单调序号(同 tick 入队时的稳定次序)
    sequence: u64,
}

impl PriorityReady {
    fn with_capacity(n: usize) -> Self {
        Self {
            heap: BinaryHeap::new(),
            priority: vec![0; n],
            generation: vec![0; n],
            enqueued_tick: vec![0; n],
            in_queue: vec![false; n],
            sequence: 0,
        }
    }

    fn push(&mut self, index: usize, priority: u8, tick: u64) {
        self.sequence += 1;
        self.priority[index] = priority;
        self.enqueued_tick[index] = tick;
        self.in_queue[index] = true;
        self.heap.push(ReadyEntry {
            priority,
            submitted_tick: tick,
            sequence: self.sequence,
            generation: self.generation[index],
            index,
        });
    }

    /// 弹出当前有效堆项(跳过 promote 前的 stale 项)
    fn pop(&mut self) -> Option<usize> {
        while let Some(entry) = self.heap.pop() {
            if entry.generation == self.generation[entry.index] && self.in_queue[entry.index] {
                self.in_queue[entry.index] = false;
                return Some(entry.index);
            }
        }
        None
    }

    fn peek(&self) -> Option<usize> {
        self.heap
            .iter()
            .find(|e| e.generation == self.generation[e.index] && self.in_queue[e.index])
            .map(|e| e.index)
    }

    /// 提升一级(防饥饿)——旧堆项经代际失效;入队时刻保留(等待时长按首次入队计)
    fn promote(&mut self, index: usize, new_priority: u8) {
        if !self.in_queue[index] {
            return;
        }
        self.priority[index] = new_priority;
        self.generation[index] += 1;
        let tick = self.enqueued_tick[index];
        self.push(index, new_priority, tick);
    }

    /// 等待超时提升:在队节点等待超过阈值者统一升一级
    fn age(&mut self, tick: u64, threshold: u64) {
        if threshold == 0 {
            return;
        }
        let stalled: Vec<usize> = (0..self.in_queue.len())
            .filter(|&i| {
                self.in_queue[i] && tick.saturating_sub(self.enqueued_tick[i]) >= threshold
            })
            .collect();
        for index in stalled {
            let bumped = self.priority[index].saturating_add(1);
            self.promote(index, bumped);
        }
    }
}

/// 就绪队列 — 运行期形态由 [`ReadyOrderKind`] 决定
#[derive(Debug)]
enum ReadyQueue {
    Fifo(VecDeque<usize>),
    Priority {
        inner: PriorityReady,
        aging: Option<u64>,
    },
}

impl ReadyQueue {
    fn new(kind: ReadyOrderKind, n: usize) -> Self {
        match kind {
            ReadyOrderKind::Fifo => Self::Fifo(VecDeque::with_capacity(n)),
            ReadyOrderKind::Priority {
                aging_tick_threshold,
            } => Self::Priority {
                inner: PriorityReady::with_capacity(n),
                aging: aging_tick_threshold,
            },
        }
    }

    fn push(&mut self, index: usize, priority: u8, tick: u64) {
        match self {
            Self::Fifo(q) => q.push_back(index),
            // Fifo 形态忽略优先级,播种/推进序即调度序(gqep 可复现性)
            Self::Priority { inner, .. } => inner.push(index, priority, tick),
        }
    }

    fn pop(&mut self) -> Option<usize> {
        match self {
            Self::Fifo(q) => q.pop_front(),
            Self::Priority { inner, .. } => inner.pop(),
        }
    }

    fn peek(&self) -> Option<usize> {
        match self {
            Self::Fifo(q) => q.front().copied(),
            Self::Priority { inner, .. } => inner.peek(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Fifo(q) => q.len(),
            Self::Priority { inner, .. } => inner.heap.len(),
        }
    }

    /// FIFO 专属:按队序检视(Fifo 形态返回队列克隆;Priority 返回 None)
    fn fifo_entries(&self) -> Option<Vec<usize>> {
        match self {
            Self::Fifo(q) => Some(q.iter().copied().collect()),
            Self::Priority { .. } => None,
        }
    }

    /// FIFO 专属:按偏移摘除并返回(ConflictAware 写准入的跳冲突取法;
    /// 调用方把返回值视为已弹出,队列内不再保留)
    fn fifo_take_offset(&mut self, offset: usize) -> Option<usize> {
        match self {
            Self::Fifo(q) => q.remove(offset),
            Self::Priority { .. } => None,
        }
    }

    /// 防饥饿老化(仅 Priority;Fifo 为 no-op,不影响 gqep 可复现性)
    fn age(&mut self, tick: u64) {
        if let Self::Priority {
            inner,
            aging: Some(threshold),
        } = self
        {
            inner.age(tick, *threshold);
        }
    }

    /// 提升就绪节点(仅 Priority 形态;Fifo no-op)
    fn promote(&mut self, index: usize, new_priority: u8) {
        if let Self::Priority { inner, .. } = self {
            inner.promote(index, new_priority);
        }
    }
}

/// 就绪队列编辑面 — 经 [`DagDriver`](super::runner::DagDriver) 的 `pick` 暴露,
/// 是驱动方接触就绪队列的唯一通道
pub struct ReadyEdit<'a> {
    queue: &'a mut ReadyQueue,
}

impl ReadyEdit<'_> {
    /// 弹出下一个应派发的节点(Fifo=队首;Priority=最高优先级有效项)
    pub fn pop(&mut self) -> Option<usize> {
        self.queue.pop()
    }

    /// 窥视下一个将派发的节点(不弹出)
    pub fn peek(&self) -> Option<usize> {
        self.queue.peek()
    }

    /// 队列长度(含 Priority 形态的 stale 堆项——仅作上界参考)
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// 是否无可派发项(`peek` 语义:Priority 形态跳过 stale 堆项)
    pub fn is_empty(&self) -> bool {
        self.peek().is_none()
    }

    /// FIFO 专属:按队序检视(Fifo 形态返回队列克隆;Priority 返回 None——
    /// 堆序不可线性检视,调用方不得依赖)。克隆开销仅 ConflictAware 扫描路径承担。
    pub fn fifo_entries(&self) -> Option<Vec<usize>> {
        self.queue.fifo_entries()
    }

    /// FIFO 跳冲突准入(仅 Fifo 形态):按偏移摘除该节点并返回
    /// (调用方视为已弹出;Priority 形态返回 None)
    pub fn fifo_take_offset(&mut self, offset: usize) -> Option<usize> {
        self.queue.fifo_take_offset(offset)
    }
}

/// 依赖就绪调度图 — 节点一律按下标索引,零业务类型
///
/// WHY 下标而非 ID:调度热路径只碰 `usize`,ID 解析只发生在构建期一次性建表
/// (gqep 旧 `Graph` 同款形状,平移而非重设计)。
#[derive(Debug)]
pub struct DagGraph {
    /// 每条出边的目标下标(按原始边表序,重复边计多次)
    dependents: Vec<Vec<usize>>,
    /// 尚未满足的入边数;归零即就绪(重复边计多次)
    remaining: Vec<usize>,
    /// 每节点有效优先级(Priority 形态的入队键;promote 就地 bump)
    priorities: Vec<u8>,
    /// 每节点放置状态
    marks: Vec<Mark>,
    /// 就绪队列
    ready: ReadyQueue,
    /// 已放置(Kahn 语义)节点数 — 构建期环检测用,运行期推进
    placed: usize,
}

impl DagGraph {
    /// 一次性建图 — O(V+E),校验重复 ID / 悬空边 / 环
    ///
    /// # 参数
    /// - `priorities`:每节点初始优先级(`Priority` 形态入队键;`&[]` = 全零)。
    ///   长度与 `ids` 不一致时按全零处理(防御,调用方应传齐);
    ///
    /// # 语义契约(与 gqep 旧 `build_graph` 逐位一致)
    /// - 重复 ID → `DuplicateNodeId`(第一个被重复的 ID);
    /// - 边端点查无 → `UnknownNode`(查无的那个端点);
    /// - **重复边不去重**:`remaining`/`dependents` 按边出现次数计数,
    ///   最后一次重复递减跨零才入队(防止二次入队把副作用节点跑两遍);
    /// - 环 → `Cycle`(Kahn 放置数 < 节点数)。
    pub fn build<I>(
        ids: &[I],
        edges: &[(I, I)],
        order: ReadyOrderKind,
        priorities: &[u8],
    ) -> Result<Self, DagBuildError<I>>
    where
        I: Clone + Eq + Hash,
    {
        let mut index: HashMap<&I, usize> = HashMap::with_capacity(ids.len());
        for (pos, id) in ids.iter().enumerate() {
            if index.insert(id, pos).is_some() {
                return Err(DagBuildError::DuplicateNodeId(id.clone()));
            }
        }
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); ids.len()];
        let mut remaining: Vec<usize> = vec![0; ids.len()];
        for (from, to) in edges {
            let (Some(&from), Some(&to)) = (index.get(from), index.get(to)) else {
                let unknown = if index.contains_key(from) {
                    to.clone()
                } else {
                    from.clone()
                };
                return Err(DagBuildError::UnknownNode(unknown));
            };
            dependents[from].push(to);
            remaining[to] += 1;
        }

        // 环检测:scratch Kahn(按边出现次数计数,与运行期推进同规则)。
        // 合法 DAG 全额放置;放置数不足即环。gqep 侧 validate 已先行拒绝,
        // 此处为直接内核使用方(L5)提供不依赖外层校验的 100% 拒绝。
        let mut scratch_remaining = remaining.clone();
        let mut stack: Vec<usize> = (0..scratch_remaining.len())
            .filter(|&i| scratch_remaining[i] == 0)
            .collect();
        let mut placed_count = 0usize;
        while let Some(i) = stack.pop() {
            placed_count += 1;
            for &dep in &dependents[i] {
                scratch_remaining[dep] = scratch_remaining[dep].saturating_sub(1);
                if scratch_remaining[dep] == 0 {
                    stack.push(dep);
                }
            }
        }
        if placed_count < ids.len() {
            return Err(DagBuildError::Cycle);
        }

        let mut graph = Self {
            dependents,
            remaining,
            priorities: {
                let mut p = vec![0u8; ids.len()];
                for (i, slot) in p.iter_mut().enumerate() {
                    if let Some(&prio) = priorities.get(i) {
                        *slot = prio;
                    }
                }
                p
            },
            marks: vec![Mark::Pending; ids.len()],
            ready: ReadyQueue::new(order, ids.len()),
            placed: 0,
        };
        // 播种:下标升序(Fifo 即声明序;Priority 同 tick 时序号次序 = 下标序)
        for i in 0..graph.remaining.len() {
            if graph.remaining[i] == 0 {
                graph.ready.push(i, graph.priorities[i], 0);
            }
        }
        Ok(graph)
    }

    /// 节点数
    pub fn node_count(&self) -> usize {
        self.marks.len()
    }

    /// 提交一个节点后推进它的每条出边;某后继首次(最后一次重复递减)归零即入队
    ///
    /// WHY 判「从非零跨到零」而不是「当前为零」:`remaining` 与 `dependents` 同源于
    /// 原始边表,一旦不同步(重复边少计一次),`saturating_sub` 会让同一后继在每条
    /// 多余出边上再次满足「为零」而**二次入队** —— 副作用节点被执行两遍是最坏的一类
    /// 错误,比少执行贵得多,所以入队条件带上「此前非零」(gqep 旧 `Graph::advance`
    /// 逐位平移)。
    pub fn advance(&mut self, from: usize, tick: u64) {
        if self.marks.get(from) != Some(&Mark::Placed) {
            self.marks[from] = Mark::Placed;
            self.placed += 1;
        }
        for edge in 0..self.dependents[from].len() {
            let to = self.dependents[from][edge];
            if let Some(left) = self.remaining.get_mut(to) {
                let before = *left;
                *left = before.saturating_sub(1);
                if before > 0 && *left == 0 {
                    self.ready.push(to, self.priorities[to], tick);
                }
            }
        }
    }

    /// 失败传播:把 `from` 自身(若未放置)与其未放置后继的**传递闭包**标记为
    /// 终态(Skipped 口径),返回被跳过的后继下标(不含 `from` 自身——
    /// 调用方在 commit 时已记录它的真实失败态)
    ///
    /// 用于「失败只阻塞依赖节点,无关分支继续」(L5 §3.4):传播后这些节点永不成就绪,
    /// 调度循环排空在飞节点后由 `unplaced` 收敛。
    pub fn skip_dependents(&mut self, from: usize) -> Vec<usize> {
        if self.marks[from] == Mark::Pending {
            self.marks[from] = Mark::Skipped;
        }
        let mut skipped = Vec::new();
        let mut stack: Vec<usize> = self.dependents[from].clone();
        while let Some(i) = stack.pop() {
            if self.marks[i] != Mark::Pending {
                continue;
            }
            self.marks[i] = Mark::Skipped;
            skipped.push(i);
            stack.extend_from_slice(&self.dependents[i]);
        }
        skipped
    }

    /// 全部未放置节点下标(Pending 态)——失败传播/环残留的收敛清单
    pub fn unplaced(&self) -> Vec<usize> {
        (0..self.marks.len())
            .filter(|&i| self.marks[i] == Mark::Pending)
            .collect()
    }

    /// 是否全部节点到达终态(Placed 或 Skipped)
    pub fn is_finished(&self) -> bool {
        self.placed + self.marks.iter().filter(|&&m| m == Mark::Skipped).count()
            == self.marks.len()
    }

    /// 防饥饿老化(仅 Priority 形态生效;Fifo no-op)
    pub fn age_ready(&mut self, tick: u64) {
        self.ready.age(tick);
    }

    /// 就绪队列编辑面(供驱动方 `pick`)
    pub fn ready_edit(&mut self) -> ReadyEdit<'_> {
        ReadyEdit {
            queue: &mut self.ready,
        }
    }

    /// 提升一个就绪节点的优先级一级(防饥饿;饱和到 u8::MAX)
    ///
    /// 仅当节点当前在就绪队列中生效;Fifo 形态 no-op(gqep 可复现性不受影响)。
    pub fn promote(&mut self, idx: usize) {
        if !matches!(self.ready, ReadyQueue::Priority { .. }) {
            return;
        }
        self.priorities[idx] = self.priorities[idx].saturating_add(1);
        self.ready.promote(idx, self.priorities[idx]);
    }

    /// 入度表快照(测试/观测用)
    pub fn remaining_edges(&self) -> &[usize] {
        &self.remaining
    }
}
