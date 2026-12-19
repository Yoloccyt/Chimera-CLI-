//! repo-wiki 工作流运行注册表 + 提交幂等键 —— W-V7 P5 SubTask 5.1
//!
//! 对应架构层:L5 Knowledge（repo-wiki::workflow 的运行面状态）
//!
//! # 位置与边界
//! 本模块只承载「运行句柄 / 有界注册表 / 快照数据模型 / 提交幂等键」四件事，
//! 零调度逻辑、零 await：注册表的每一次加锁都是短临界区（查找 / 插入 /
//! 克隆 `Arc`），**锁内不得 await**（既有铁律）。
//!
//! # WHY 幂等键默认关闭
//! 重复提交在网络重试 / 编排层重放场景下会产生重复副作用（重复写库、重复发
//! 事件、重复计费），去重必须显式开启；而默认关保证既有行为**逐字等价**、
//! 默认路径零额外开销（连摘要都不算）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nexus_contracts::workflow_contract::{
    NodeId, NodeSpec, WorkflowError, WorkflowNodeState, WorkflowRunId, WorkflowRunState,
    WorkflowSubmission,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

/// 字段分隔符（ASCII US）。
///
/// WHY 需要显式分隔符：只把各字段串接后哈希，会让 `("ab", "c")` 与
/// `("a", "bc")` 折叠成同一摘要——去重会误判两个不同提交为重复。
const FIELD_SEPARATOR: &[u8] = b"\x1f";
/// 记录分隔符（ASCII RS），隔离节点之间 / 节点与输入之间的边界。
const RECORD_SEPARATOR: &[u8] = b"\x1e";

/// 规范化线名 —— serde 线名是唯一真值源（与 `mod.rs::kind_wire` 同款实现）。
///
/// WHY 不手写映射表：手写表与 L0 枚举的 `#[serde(rename_all = "snake_case")]`
/// 漂移时，幂等键会把两种不同资源类别 / 优先级静默折叠成同一键。
fn wire<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "\"unknown\"".to_string())
        .trim_matches('"')
        .to_string()
}

/// 提交幂等键 —— 规范化提交内容的 SHA-256 摘要（hex）。
///
/// # WHY 哈希规范化内容而非直接用 `run_id` / 提交序号
/// 幂等要回答的是「这两次提交是不是同一件事」，而不是「这两次调用是不是同一
/// 次」。摘要覆盖 **DAG 标识 + 节点集合形状 + 每个节点的输入正文**，任何一项
/// 变化都必须产生新键。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// 由提交内容求幂等键。
    ///
    /// # 规范化内容
    /// - `spec.id`;
    /// - 节点按 `node.id` **字典序**排序后逐个喂入：`id` / `kind` 线名 /
    ///   `resource` 线名 / `priority` 线名 / **排序后**的 `dependencies` /
    ///   `input_digest`;
    /// - `inputs` 按 `NodeId` **字典序**排序后逐个喂入：键 + **输入正文本身的
    ///   SHA-256**。
    ///
    /// # WHY 必须哈希输入正文而不只信 `input_digest`
    /// `input_digest` 由调用方自填，可能与真实正文不一致；只信它会把「内容不同
    /// 但 digest 相同」的两次提交误判为重复——那是最坏的一类去重 bug（静默丢
    /// 一次真实执行）。
    ///
    /// # WHY 必须排序
    /// `HashMap` 迭代序不稳定；键必须与插入序无关，否则同一提交在两次调用里
    /// 会算出不同键，去重恒不命中。
    #[must_use]
    pub fn from_submission(submission: &WorkflowSubmission) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(submission.spec.id.as_str().as_bytes());
        hasher.update(FIELD_SEPARATOR);

        let mut nodes: Vec<&NodeSpec> = submission.spec.nodes.iter().collect();
        nodes.sort_by(|left, right| left.id.as_str().cmp(right.id.as_str()));
        for node in nodes {
            hasher.update(node.id.as_str().as_bytes());
            hasher.update(FIELD_SEPARATOR);
            hasher.update(wire(&node.kind).as_bytes());
            hasher.update(FIELD_SEPARATOR);
            hasher.update(wire(&node.resource).as_bytes());
            hasher.update(FIELD_SEPARATOR);
            hasher.update(wire(&node.priority).as_bytes());
            hasher.update(FIELD_SEPARATOR);
            let mut dependencies: Vec<&str> =
                node.dependencies.iter().map(NodeId::as_str).collect();
            dependencies.sort_unstable();
            for dependency in dependencies {
                hasher.update(dependency.as_bytes());
                hasher.update(FIELD_SEPARATOR);
            }
            hasher.update(RECORD_SEPARATOR);
            hasher.update(node.input_digest.as_bytes());
            hasher.update(RECORD_SEPARATOR);
        }

        let mut inputs: Vec<(&NodeId, &Vec<u8>)> = submission.inputs.iter().collect();
        inputs.sort_by(|left, right| left.0.as_str().cmp(right.0.as_str()));
        for (node_id, body) in inputs {
            hasher.update(node_id.as_str().as_bytes());
            hasher.update(FIELD_SEPARATOR);
            let mut body_hasher = Sha256::new();
            body_hasher.update(body.as_slice());
            hasher.update(body_hasher.finalize());
            hasher.update(RECORD_SEPARATOR);
        }

        Self(format!("{:x}", hasher.finalize()))
    }
}

/// 节点跟踪 —— 快照/审计/报告的终态记账
#[derive(Debug, Clone)]
pub(super) struct NodeTrack {
    pub(super) state: WorkflowNodeState,
    pub(super) attempts: u32,
    pub(super) error: Option<String>,
    /// 资源门（per-class 信号量）排队等待毫秒数；未取到 permit 前为 `None`
    pub(super) permit_wait_ms: Option<u64>,
    /// 启动间隔 limiter 排队等待毫秒数；未进入 limiter 段前为 `None`
    pub(super) limiter_wait_ms: Option<u64>,
    /// 业务种类（`kind_wire` 线名；构造点填入，报告/审计同源）
    pub(super) kind: String,
    /// 资源类别（`resource_wire` 线名；构造点填入，报告/等待直方图同源）
    pub(super) resource: String,
    /// 节点耗时（毫秒；由节点 future 在一次尝试返回后写入）
    ///
    /// WHY 记在 track 而非只留审计行：报告面要能在不直读 SQLite 的前提下回答
    /// 「这个节点跑了多久」；审计行是 append-only 的排障面，不是聚合观测面。
    pub(super) duration_ms: Option<u64>,
    /// 稳定错误码（**与审计行同源**：与 `sink.record_node` 传入的是同一个取值）
    pub(super) error_code: Option<String>,
    /// 产出 digest（终态成功时）
    pub(super) output_digest: Option<String>,
}

/// 运行期快照数据（`snapshot` 与 `run_report` 的单一真值源）
#[derive(Debug)]
pub(super) struct SnapshotData {
    pub(super) run_state: WorkflowRunState,
    pub(super) nodes: HashMap<NodeId, NodeTrack>,
    pub(super) started_at: String,
    pub(super) finished_at: Option<String>,
    /// DAG 模板标识（与运行审计行同源；报告面据此回答「这是哪张图」）
    pub(super) dag_id: String,
}

/// 运行句柄 —— 取消/快照/完成标记
pub(super) struct RunHandle {
    pub(super) cancel: CancellationToken,
    /// 协作式取消旗标（`WorkflowContext.cancelled` 的共享源,先置位后取消）
    pub(super) flag: Arc<AtomicBool>,
    pub(super) snapshot: Arc<Mutex<SnapshotData>>,
    pub(super) finished: Arc<AtomicBool>,
}

/// 有界运行注册表（`Mutex` 保护,**锁内不 await**——所有锁内操作均为
/// 短临界区:查找/插入/克隆 `Arc`）
pub(super) struct RunRegistry {
    pub(super) runs: HashMap<WorkflowRunId, RunHandle>,
    max: usize,
    /// 幂等键 → run_id 反查表。
    ///
    /// WHY 与 `runs` 同生共死：命中去重返回的是 `runs` 里的 `run_id`；一旦
    /// 驱逐只清 `runs` 不清本表，去重会返回一个已不在注册表的 `run_id`，
    /// 随后 `cancel` / `snapshot` 恒 `InvalidInput`。
    by_key: HashMap<IdempotencyKey, WorkflowRunId>,
}

impl RunRegistry {
    /// 新建注册表（容量下限 1，与既有 `max_runs.max(1)` 口径一致）
    pub(super) fn new(max: usize) -> Self {
        Self {
            runs: HashMap::new(),
            max: max.max(1),
            by_key: HashMap::new(),
        }
    }

    /// 按幂等键查既有 run_id（默认配置下 `by_key` 恒空 ⇒ 恒 `None`）
    pub(super) fn find_by_key(&self, key: &IdempotencyKey) -> Option<WorkflowRunId> {
        self.by_key.get(key).cloned()
    }

    /// 注册新运行;满载时先驱逐已完成运行,仍满则拒绝（显式背压）
    pub(super) fn insert(
        &mut self,
        run_id: WorkflowRunId,
        handle: RunHandle,
    ) -> Result<(), WorkflowError> {
        self.insert_with_key(run_id, handle, None)
    }

    /// 带幂等键的注册。
    ///
    /// # 两条强制不变量
    /// 1. **驱逐同步摘键**：被驱逐的 run 必须在 `by_key` 中一并摘除；
    /// 2. **拒绝不留残留**：返回 `Err`（背压拒绝）时 `by_key` 不得留下指向
    ///    本次 `run_id` 的条目。
    pub(super) fn insert_with_key(
        &mut self,
        run_id: WorkflowRunId,
        handle: RunHandle,
        key: Option<IdempotencyKey>,
    ) -> Result<(), WorkflowError> {
        if self.runs.len() >= self.max {
            self.runs
                .retain(|_, handle| !handle.finished.load(Ordering::Relaxed));
            let runs = &self.runs;
            self.by_key
                .retain(|_, existing| runs.contains_key(existing));
        }
        if self.runs.len() >= self.max {
            return Err(WorkflowError::Transient(format!(
                "workflow run registry full (max {})",
                self.max
            )));
        }
        self.runs.insert(run_id.clone(), handle);
        if let Some(key) = key {
            self.by_key.insert(key, run_id);
        }
        Ok(())
    }
}
