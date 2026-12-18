//! 搜索树管理器 — OpenMLE 经验卡片进化树（设计文档 §14.1）
//!
//! 对应架构层: **L9 Quest**（quest-engine 子模块）
//! 对应设计源: `Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范_二十三篇论文融合权威版.md` §14.1
//! 对应论文: 清华 OpenMLE（搜索树扩展/选择/剪枝/最优路径）
//! 对应 ADR: ADR-049 决策 1（规范字面独立 crate search-tree-manager，内嵌落点）
//!
//! # 核心职责
//!
//! OpenMLE 经验卡片进化树管理（节点 = L0 [`ExperienceCard`]）：
//! - `create_root`: 任务根节点（Draft 算子 + default_root 三因子）
//! - `expand_node`: 扩展子节点（max_depth 门控 + best_node 追踪）
//! - `get_best_path`: 经 parent_id 回溯最优路径（根→最佳叶）
//! - `prune`: 低分叶节点剪枝（保留有子节点与根节点）
//! - `get_stats`: 树统计（节点数/深度/最佳分/叶节点数）
//!
//! # 语义边界（与 dag.rs）
//!
//! - 本模块：经验卡片进化树（OpenMLE 搜索语义，节点=ExperienceCard）
//! - `dag.rs`：任务 DAG（Task 依赖图，节点=任务）——两者零交互并存
//!
//! # 落层偏差记录
//!
//! 1. 原型 `current_depth += 1` 全局递增语义偏差 → 实现为节点深度
//!    parent_depth + 1（工程准确性，max_depth 门控语义正确）
//! 2. 原型 ExperienceCard 字段 String → 实际 L0 全部 `Box<str>`（Box::from 适配）
//!
//! # 设计约束（铁律）
//!
//! - **铁律3**: 卡片只读消费（树不修改卡片内容，版本化由 L0 保证）
//! - **铁律4**: prune/get_stats 纯函数语义（确定性）
//!
//! # 长时程信用分配协同边界（D-6）
//!
//! 规范 §14 无长时程信用分配条款；该语义由既有组件覆盖：
//! L8 `parliament::sharp`（SHARP Shapley 精确归因）+ L1 `SegmentAwarePER`
//! （分段奖励传播）+ 本 crate `trajectory_exporter`（铁律6 轨迹导出）。

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use nexus_contracts::experience_card::{
    AtomicOperator, CardMetadata, ExecutionStatus, ThreeFactorScore,
};
use nexus_contracts::ExperienceCard;
use thiserror::Error;

use crate::memory_sync_hook::{MemorySyncHook, NoopMemorySyncHook};

/// 默认记忆同步钩子（serde 反序列化时用，trait 对象不可序列化）
fn default_memory_sync_hook() -> Box<dyn MemorySyncHook> {
    Box::new(NoopMemorySyncHook)
}

/// 搜索树错误（库层 thiserror，§4.1）
#[derive(Debug, Error, PartialEq)]
#[non_exhaustive]
pub enum TreeError {
    /// 已达最大深度
    #[error("Max depth reached")]
    MaxDepthReached,
    /// 父节点不存在
    #[error("Parent not found")]
    ParentNotFound,
    /// 节点 ID 已存在（禁止覆盖/重复插入）
    #[error("Duplicate node id: {0}")]
    DuplicateNode(String),
    /// 节点将自身作为父节点
    #[error("Node cannot be its own parent: {0}")]
    SelfParent(String),
}

/// 搜索树统计（规范 §14.1 TreeStats）
#[derive(Clone, Debug, PartialEq)]
pub struct TreeStats {
    /// 节点总数
    pub total_nodes: usize,
    /// 当前最大节点深度
    pub max_depth: u32,
    /// 最佳节点评分
    pub best_score: f32,
    /// 叶节点数
    pub leaf_nodes: usize,
}

/// 搜索树管理器 — OpenMLE 经验卡片进化树（规范 §14.1）
///
/// 派生 `Serialize + Deserialize` 支持 LHQP 检查点联动（Wave 2）：
/// 搜索树状态可序列化为 MessagePack bytes，与 Checkpoint 关联存储，
/// 检查点恢复时重建搜索树。ExperienceCard 已有 serde，HashMap 天然支持。
///
/// L2 记忆层协同（Wave 3）：可选注入 [`MemorySyncHook`]，best_node 更新时
/// 同步最优路径摘要到记忆层；默认 Noop（不破坏既有 new() 行为）。
/// hook 为 trait 对象不可序列化，`#[serde(skip)]` 反序列化时用 Noop 重建。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct SearchTreeManager {
    /// 节点表: node_id → 经验卡片（铁律3 只读承载）
    nodes: HashMap<String, ExperienceCard>,
    /// 子节点表: node_id → 子 node_id 列表
    children: HashMap<String, Vec<String>>,
    /// 节点深度表: node_id → 深度（根=0，D-3 偏差适配）
    node_depth: HashMap<String, u32>,
    /// 最大深度门控
    max_depth: u32,
    /// 当前最佳节点 ID
    best_node_id: Option<String>,
    /// L2 记忆层同步钩子（Wave 3，依赖倒置，默认 Noop）
    #[serde(skip, default = "default_memory_sync_hook")]
    memory_sync_hook: Box<dyn MemorySyncHook>,
}

impl Default for SearchTreeManager {
    fn default() -> Self {
        Self {
            nodes: HashMap::new(),
            children: HashMap::new(),
            node_depth: HashMap::new(),
            max_depth: 0,
            best_node_id: None,
            memory_sync_hook: Box::new(NoopMemorySyncHook),
        }
    }
}

impl SearchTreeManager {
    /// 创建搜索树管理器（max_depth 深度门控）
    pub fn new(max_depth: u32) -> Self {
        Self {
            max_depth,
            ..Default::default()
        }
    }

    /// 注入 L2 记忆层同步钩子（Wave 3，依赖倒置，不破坏既有 new() 行为）
    ///
    /// 未注入时默认 Noop；注入后 best_node 更新时同步最优路径摘要到记忆层。
    pub fn with_memory_sync_hook(mut self, hook: Box<dyn MemorySyncHook>) -> Self {
        self.memory_sync_hook = hook;
        self
    }

    /// 创建任务根节点（规范 §14.1 create_root）
    ///
    /// 根卡片：Draft 算子 + `default_root()` 三因子（无父本参照）+
    /// method_family="root"；根节点即初始最佳节点。
    pub fn create_root(&mut self, task_id: &str) -> String {
        // 单根不变量：新根替换旧树，避免历史上多 root 残留导致 prune/trace 误判
        self.nodes.clear();
        self.children.clear();
        self.node_depth.clear();
        self.best_node_id = None;
        let root_id = format!("root_{task_id}");
        let root = ExperienceCard {
            card_id: Box::from(format!("card_root_{task_id}")),
            task_id: Box::from(task_id),
            node_id: Box::from(root_id.as_str()),
            parent_id: None,
            created_at: Utc::now(),
            operator: AtomicOperator::Draft,
            score: 0.0,
            delta_vs_parent: 0.0,
            method_family: Box::from("root"),
            error_signature: None,
            three_factor: ThreeFactorScore::default_root(),
            execution_status: ExecutionStatus::Success,
            token_evidence_ids: Vec::new(),
            segment_id: None,
            metadata: CardMetadata::default(),
        };
        self.nodes.insert(root_id.clone(), root);
        self.children.insert(root_id.clone(), Vec::new());
        self.node_depth.insert(root_id.clone(), 0);
        self.best_node_id = Some(root_id.clone());
        root_id
    }

    /// 扩展子节点（规范 §14.1 expand_node）
    ///
    /// 门控：max_depth（D-3: 子节点深度 = parent_depth + 1）+
    /// 父节点存在性；扩展后追踪 best_node。
    pub fn expand_node(
        &mut self,
        parent_id: &str,
        card: ExperienceCard,
    ) -> Result<String, TreeError> {
        let parent_depth = *self
            .node_depth
            .get(parent_id)
            .ok_or(TreeError::ParentNotFound)?;
        let child_id = card.node_id.to_string();
        if child_id == parent_id {
            return Err(TreeError::SelfParent(child_id));
        }
        if self.nodes.contains_key(&child_id) {
            return Err(TreeError::DuplicateNode(child_id));
        }
        let child_depth = parent_depth + 1;
        if child_depth > self.max_depth {
            return Err(TreeError::MaxDepthReached);
        }
        self.children
            .entry(parent_id.to_string())
            .or_default()
            .push(child_id.clone());
        self.nodes.insert(child_id.clone(), card);
        self.children.insert(child_id.clone(), Vec::new());
        self.node_depth.insert(child_id.clone(), child_depth);
        self.update_best_node(&child_id);
        Ok(child_id)
    }

    /// 最优路径 — 根 → 最佳节点（规范 §14.1 get_best_path）
    pub fn get_best_path(&self) -> Vec<&ExperienceCard> {
        match &self.best_node_id {
            Some(id) => self.trace_path(id),
            None => Vec::new(),
        }
    }

    /// 低分叶节点剪枝（规范 §14.1 prune）
    ///
    /// 剪枝条件：score < threshold 且为叶节点（无子节点）；
    /// 根节点与有子节点不剪（保护树结构完整性）。
    pub fn prune(&mut self, threshold: f32) {
        let root_id = self.root_id();
        let to_remove: HashSet<String> = self
            .nodes
            .values()
            .filter(|n| {
                let is_leaf = self
                    .children
                    .get(n.node_id.as_ref())
                    .map(|c| c.is_empty())
                    .unwrap_or(true);
                let is_root = root_id.as_deref() == Some(n.node_id.as_ref());
                n.score < threshold && is_leaf && !is_root
            })
            .map(|n| n.node_id.to_string())
            .collect();
        if to_remove.is_empty() {
            return;
        }
        for node_id in &to_remove {
            self.nodes.remove(node_id);
            self.children.remove(node_id);
            self.node_depth.remove(node_id);
        }
        // 单次遍历重建子列表（而非每个删除节点都扫描全表）
        for children in self.children.values_mut() {
            children.retain(|c| !to_remove.contains(c));
        }
        if self
            .best_node_id
            .as_deref()
            .is_some_and(|id| to_remove.contains(id))
        {
            self.best_node_id = self.root_id();
        }
    }

    /// 树统计（规范 §14.1 get_stats）
    pub fn get_stats(&self) -> TreeStats {
        TreeStats {
            total_nodes: self.nodes.len(),
            max_depth: self.node_depth.values().copied().max().unwrap_or(0),
            best_score: self
                .best_node_id
                .as_ref()
                .and_then(|id| self.nodes.get(id))
                .map(|n| n.score)
                .unwrap_or(0.0),
            leaf_nodes: self
                .nodes
                .keys()
                .filter(|id| {
                    self.children
                        .get(id.as_str())
                        .map(|c| c.is_empty())
                        .unwrap_or(true)
                })
                .count(),
        }
    }

    /// 节点只读访问（铁律3 只读消费）
    pub fn get_node(&self, node_id: &str) -> Option<&ExperienceCard> {
        self.nodes.get(node_id)
    }

    /// 节点深度只读访问（D-3 偏差适配的可观测性）
    pub fn node_depth(&self, node_id: &str) -> Option<u32> {
        self.node_depth.get(node_id).copied()
    }

    /// 经 parent_id 回溯路径并反转（根 → 目标节点）
    fn trace_path(&self, node_id: &str) -> Vec<&ExperienceCard> {
        let mut path = Vec::new();
        let mut current = node_id;
        // 防御环: 深度上限即迭代上限（parent 链不可能超过节点深度）
        let mut guard = self.nodes.len() + 1;
        while let Some(card) = self.nodes.get(current) {
            path.push(card);
            match &card.parent_id {
                Some(parent) => current = parent.as_ref(),
                None => break,
            }
            guard -= 1;
            if guard == 0 {
                break;
            }
        }
        path.reverse();
        path
    }

    /// 追踪最佳节点（分数严格大于当前最佳才更新）
    ///
    /// best_node 更新时同步调用 L2 记忆层钩子（Wave 3），
    /// 传递最优路径摘要（根 → best 节点的 method_family 链）。
    fn update_best_node(&mut self, node_id: &str) {
        // 先取新节点分数与 task_id（不可变借用，NLL 结束后才可可变更新）
        let new_score = self.nodes.get(node_id).map(|c| c.score);
        let Some(new_score) = new_score else {
            return;
        };
        let should_update = self
            .best_node_id
            .as_ref()
            .and_then(|id| self.nodes.get(id))
            .map(|best| new_score > best.score)
            .unwrap_or(true);
        if should_update {
            self.best_node_id = Some(node_id.to_string());
            // Wave 3: best_node 更新时同步最优路径摘要到 L2 记忆层
            let task_id = self
                .nodes
                .get(node_id)
                .map(|c| c.task_id.to_string())
                .unwrap_or_default();
            let summary = self.best_path_summary();
            self.memory_sync_hook
                .on_search_tree_best_path(&task_id, &summary);
        }
    }

    /// 最优路径摘要 — 根 → best 节点的 method_family 链（Wave 3，供 L2 记忆层）
    fn best_path_summary(&self) -> String {
        self.get_best_path()
            .iter()
            .map(|c| c.method_family.as_ref().to_string())
            .collect::<Vec<_>>()
            .join(" → ")
    }

    /// 根节点 ID（node_depth=0 的唯一节点）
    fn root_id(&self) -> Option<String> {
        self.node_depth
            .iter()
            .find(|(_, depth)| **depth == 0)
            .map(|(id, _)| id.clone())
    }

    /// 序列化为 MessagePack bytes（LHQP 检查点联动，Wave 2）
    ///
    /// 搜索树状态序列化后由调用方与 Checkpoint 关联存储（不修改 L0 Checkpoint）。
    ///
    /// # 错误
    /// - `QuestError::SerializationError`: MessagePack 编码失败
    pub fn to_bytes(&self) -> Result<Vec<u8>, crate::error::QuestError> {
        // 具名 map 编码(ADR-213 R7):见 from_bytes 侧实测——同一 from_slice 读得到新旧两种形态
        rmp_serde::to_vec_named(self)
            .map_err(|e| crate::error::QuestError::SerializationError(e.to_string()))
    }

    /// 从 MessagePack bytes 反序列化重建搜索树（LHQP 检查点恢复）— **降级形态**
    ///
    /// ⚠ 降级语义：`memory_sync_hook` 为 trait 对象不可序列化（`#[serde(skip)]`），
    /// 反序列化后硬编码重置为 Noop —— L2 记忆同步链路随之中断。检查点恢复等
    /// 需要保持注入组件身份的场景，请改用 [`Self::from_bytes_with`] 显式传入 hook。
    ///
    /// # 错误
    /// - `QuestError::SerializationError`: MessagePack 解码失败（数据损坏/版本不兼容）
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, crate::error::QuestError> {
        // 委托注入版 + Noop 默认：保持旧签名向后兼容，降级语义集中在此文档注明
        Self::from_bytes_with(bytes, Box::new(NoopMemorySyncHook))
    }

    /// 从 MessagePack bytes 反序列化重建搜索树 — 参数注入形态（LHQP 检查点恢复）
    ///
    /// WHY 参数注入而非硬编码 Noop（卫星态接线工作包，from_bytes 降级缺陷修复）：
    /// hook 字段 `#[serde(skip, default = "default_memory_sync_hook")]`，旧
    /// `from_bytes` 反序列化后 L2 记忆同步身份被静默丢弃。本方法在反序列化后
    /// 重注调用方传入的 hook，恢复后 `expand_node` → best_node 更新 →
    /// `on_search_tree_best_path` 链路与崩溃前同源不断。
    ///
    /// # 错误
    /// - `QuestError::SerializationError`: MessagePack 解码失败（数据损坏/版本不兼容）
    pub fn from_bytes_with(
        bytes: &[u8],
        memory_sync_hook: Box<dyn MemorySyncHook>,
    ) -> Result<Self, crate::error::QuestError> {
        let mut tree: Self = rmp_serde::from_slice(bytes)
            .map_err(|e| crate::error::QuestError::SerializationError(e.to_string()))?;
        // 覆盖 serde-skip 的 Noop 默认：注入调用方持有的 hook 实例
        tree.memory_sync_hook = memory_sync_hook;
        Ok(tree)
    }
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn card(node_id: &str, parent_id: Option<&str>, score: f32) -> ExperienceCard {
        ExperienceCard {
            card_id: Box::from(format!("card_{node_id}")),
            task_id: Box::from("task-1"),
            node_id: Box::from(node_id),
            parent_id: parent_id.map(Box::from),
            created_at: Utc::now(),
            operator: AtomicOperator::Improve,
            score,
            delta_vs_parent: 0.1,
            method_family: Box::from("test"),
            error_signature: None,
            three_factor: ThreeFactorScore {
                quality: score,
                progress: 0.1,
                novelty: 0.5,
            },
            execution_status: ExecutionStatus::Success,
            token_evidence_ids: Vec::new(),
            segment_id: None,
            metadata: CardMetadata::default(),
        }
    }

    #[test]
    fn create_root_semantics() {
        let mut tree = SearchTreeManager::new(10);
        let root_id = tree.create_root("task-1");
        assert_eq!(root_id, "root_task-1");
        let root = tree.get_node(&root_id).expect("根节点存在");
        assert_eq!(root.operator, AtomicOperator::Draft);
        assert_eq!(root.method_family.as_ref(), "root");
        // default_root 三因子：quality/progress=0，novelty=1
        assert_eq!(root.three_factor.novelty, 1.0);
        assert!(root.parent_id.is_none());
        assert_eq!(tree.node_depth(&root_id), Some(0));
    }

    #[test]
    fn expand_tracks_depth_and_best() {
        let mut tree = SearchTreeManager::new(10);
        let root_id = tree.create_root("task-1");
        let child_id = tree
            .expand_node(&root_id, card("n1", Some(root_id.as_str()), 0.8))
            .expect("扩展成功");
        assert_eq!(tree.node_depth(&child_id), Some(1), "D-3: 深度 = 父+1");
        // 子节点分数 > 根(0.0) → best 更新
        assert_eq!(tree.get_stats().best_score, 0.8);
    }

    #[test]
    fn expand_max_depth_gating() {
        let mut tree = SearchTreeManager::new(1);
        let root_id = tree.create_root("task-1");
        let child_id = tree
            .expand_node(&root_id, card("n1", Some(root_id.as_str()), 0.5))
            .expect("深度 1 允许");
        // 深度 2 > max_depth=1 → 拒绝
        let err = tree
            .expand_node(&child_id, card("n2", Some(child_id.as_str()), 0.6))
            .expect_err("应拒绝");
        assert_eq!(err, TreeError::MaxDepthReached);
    }

    #[test]
    fn expand_parent_not_found() {
        let mut tree = SearchTreeManager::new(10);
        let err = tree
            .expand_node("ghost", card("n1", None, 0.5))
            .expect_err("父节点不存在");
        assert_eq!(err, TreeError::ParentNotFound);
    }

    #[test]
    fn best_path_traces_to_root() {
        let mut tree = SearchTreeManager::new(10);
        let root_id = tree.create_root("task-1");
        let n1 = tree
            .expand_node(&root_id, card("n1", Some(root_id.as_str()), 0.5))
            .expect("扩展");
        let n2 = tree
            .expand_node(&n1, card("n2", Some(n1.as_str()), 0.9))
            .expect("扩展");
        let path = tree.get_best_path();
        // 路径：root → n1 → n2（best = n2）
        assert_eq!(path.len(), 3);
        assert_eq!(path[0].node_id.as_ref(), root_id.as_str());
        assert_eq!(path[2].node_id.as_ref(), n2.as_str());
    }

    #[test]
    fn prune_removes_low_score_leaves_only() {
        let mut tree = SearchTreeManager::new(10);
        let root_id = tree.create_root("task-1");
        // 低分叶 + 高分叶 + 低分有子节点
        tree.expand_node(&root_id, card("low-leaf", Some(root_id.as_str()), 0.1))
            .expect("扩展");
        tree.expand_node(&root_id, card("high-leaf", Some(root_id.as_str()), 0.9))
            .expect("扩展");
        let low_parent = tree
            .expand_node(&root_id, card("low-parent", Some(root_id.as_str()), 0.2))
            .expect("扩展");
        tree.expand_node(
            &low_parent,
            card("child-of-low", Some(low_parent.as_str()), 0.8),
        )
        .expect("扩展");

        tree.prune(0.5);
        // low-leaf 被剪；high-leaf 保留（分数高）；low-parent 保留（有子）
        assert!(tree.get_node("low-leaf").is_none());
        assert!(tree.get_node("high-leaf").is_some());
        assert!(tree.get_node("low-parent").is_some());
        assert_eq!(tree.get_stats().total_nodes, 4);
    }

    #[test]
    fn prune_preserves_best_node() {
        let mut tree = SearchTreeManager::new(10);
        let root_id = tree.create_root("task-1");
        tree.expand_node(&root_id, card("n1", Some(root_id.as_str()), 0.9))
            .expect("扩展");
        tree.prune(0.5);
        // best_node（n1 0.9）不受剪枝影响
        assert_eq!(tree.get_stats().best_score, 0.9);
    }

    #[test]
    fn stats_math() {
        let mut tree = SearchTreeManager::new(10);
        let root_id = tree.create_root("task-1");
        tree.expand_node(&root_id, card("n1", Some(root_id.as_str()), 0.7))
            .expect("扩展");
        let stats = tree.get_stats();
        assert_eq!(stats.total_nodes, 2);
        assert_eq!(stats.max_depth, 1);
        assert_eq!(stats.best_score, 0.7);
        assert_eq!(stats.leaf_nodes, 1, "n1 为唯一叶（根有子）");
    }

    #[test]
    fn cards_readonly_consumption() {
        // 铁律3: 树仅提供只读访问（get_node 返回 &ExperienceCard）
        let mut tree = SearchTreeManager::new(10);
        let root_id = tree.create_root("task-1");
        let card_ref: &ExperienceCard = tree.get_node(&root_id).expect("存在");
        assert_eq!(card_ref.task_id.as_ref(), "task-1");
    }

    /// from_bytes_with 注入验证（卫星态接线工作包）：hook 由调用方传入而非
    /// 硬编码重置 Noop —— 恢复后 expand_node 触发 best 更新时 hook 被调用，
    /// L2 记忆同步链路不被降级。
    #[test]
    fn from_bytes_with_reinjects_hook() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::sync::Arc;

        #[derive(Debug, Default)]
        struct CountingHook {
            best_path_calls: AtomicU32,
        }
        impl crate::memory_sync_hook::MemorySyncHook for CountingHook {
            fn on_search_tree_best_path(&self, _quest_id: &str, _summary: &str) {
                self.best_path_calls.fetch_add(1, Ordering::SeqCst);
            }
            fn on_task_map_step(&self, _quest_id: &str, _summary: &str) {}
        }
        // Arc 代理：断言与注入的 Box<dyn MemorySyncHook> 共享同一计数实例
        #[derive(Debug)]
        struct CountingHookProxy {
            inner: Arc<CountingHook>,
        }
        impl crate::memory_sync_hook::MemorySyncHook for CountingHookProxy {
            fn on_search_tree_best_path(&self, quest_id: &str, summary: &str) {
                self.inner.on_search_tree_best_path(quest_id, summary);
            }
            fn on_task_map_step(&self, quest_id: &str, summary: &str) {
                self.inner.on_task_map_step(quest_id, summary);
            }
        }

        let hook = Arc::new(CountingHook::default());

        // 源树：root + 1 子节点（可序列化状态）
        let mut source = SearchTreeManager::new(10);
        let root_id = source.create_root("task-1");
        let bytes = source.to_bytes().expect("序列化成功");

        // 注入重建（hook 为测试自造实例，非 Noop 默认）
        let mut restored = SearchTreeManager::from_bytes_with(
            &bytes,
            Box::new(CountingHookProxy {
                inner: Arc::clone(&hook),
            }),
        )
        .expect("反序列化成功");

        // 结构还原
        assert_eq!(restored.get_stats().total_nodes, 1);

        // 注入 hook 生效：expand_node 使子节点成为新 best（0.5 > 根 0.0）
        // → on_search_tree_best_path 被调用（不降级 Noop）
        restored
            .expand_node(&root_id, card("n1", Some(root_id.as_str()), 0.5))
            .expect("扩展成功");
        assert_eq!(
            hook.best_path_calls.load(Ordering::SeqCst),
            1,
            "恢复后 expand_node 必须触发注入的 hook（不降级 Noop）"
        );
    }
}
