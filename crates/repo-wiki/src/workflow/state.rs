//! repo-wiki 工作流 run 级聚合报告数据模型 —— W-V7 P5 SubTask 5.6
//!
//! 对应架构层:L5 Knowledge（repo-wiki::workflow 的观测面）
//!
//! # WHY 需要独立的报告模型
//! `WorkflowPort::snapshot` 是 L0 契约，只回「运行终态 + 每节点终态/尝试次数/错误
//! 摘要」——它回答不了「这个节点跑了多久、是被哪个稳定错误码打掉的、排了多久的
//! 资源门、产出了什么 digest」。而这些字段**已经**存在于本层的节点跟踪与审计行里；
//! 报告模型把它们一次性投影出来，避免调用方为了拿一个耗时去直读 SQLite。
//!
//! # WHY 是 inherent 方法的返回类型而非 L0 `WorkflowPort` 的扩展
//! L0 `WorkflowPort` 只有提交/取消/快照三方法且本波次**禁止改 L0**；把 L5 的观测
//! 细节塞进契约层会让其它端口实现被迫补齐。报告由
//! [`crate::workflow::WikiWorkflowPort::run_report`] 提供，
//! [`crate::workflow::WikiWorkflowPort::node_wait_metrics`] 是它的子集视图。
//!
//! # WHY 节点按 `node_id` 字典序
//! 与既有 `snapshot` 同款理由：报告是观测面，调用方会拿它做 diff / 落盘 / 对拍；
//! `HashMap` 迭代序不稳定会让同一份运行两次读出两份不同顺序的报告。

use nexus_contracts::workflow_contract::{
    NodeId, WorkflowNodeState, WorkflowRunId, WorkflowRunState,
};

/// 单节点聚合报告 —— `snapshot` 节点视图 + 本层观测字段。
#[derive(Debug, Clone, PartialEq)]
pub struct NodeReport {
    /// 节点 ID
    pub node_id: NodeId,
    /// 业务种类（`kind_wire` 线名；与审计行同源）
    pub kind: String,
    /// 资源类别（`resource_wire` 线名；与等待直方图标签同源）
    pub resource: String,
    /// 节点终态/非终端态
    pub state: WorkflowNodeState,
    /// 已消耗尝试次数
    pub attempts: u32,
    /// 节点级错误摘要（与 `snapshot` 同源）
    pub error: Option<String>,
    /// 稳定错误码（**与审计行同源**，不得二次推断）
    pub error_code: Option<String>,
    /// 节点耗时（毫秒；未执行到 handler 的节点为 `None`）
    pub duration_ms: Option<u64>,
    /// 资源门（per-class 信号量）排队等待毫秒数；未取到 permit 前为 `None`
    pub permit_wait_ms: Option<u64>,
    /// 启动间隔 limiter 排队等待毫秒数；未进入 limiter 段前为 `None`
    pub limiter_wait_ms: Option<u64>,
    /// 产出 digest（终态成功时）
    pub output_digest: Option<String>,
}

/// 运行级聚合报告 —— 运行终态 + 全部节点报告 + 四类终态计数。
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    /// 运行标识
    pub run_id: WorkflowRunId,
    /// DAG 模板标识
    pub dag_id: String,
    /// 运行终态
    pub state: WorkflowRunState,
    /// 受理时刻（RFC 3339）
    pub started_at: String,
    /// 终局时刻（RFC 3339；未终局为 `None`）
    pub finished_at: Option<String>,
    /// 节点报告清单（**按 `node_id` 字典序确定性排序**）
    pub nodes: Vec<NodeReport>,
    /// 节点总数（恒等于 `nodes.len()`）
    pub total: u32,
    /// 成功节点数
    pub succeeded: u32,
    /// 失败节点数
    pub failed: u32,
    /// 被跳过节点数（依赖失败传播）
    pub skipped: u32,
    /// 被取消节点数
    pub cancelled: u32,
}
