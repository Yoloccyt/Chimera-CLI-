//! 正式验证与 R2 治理的纯数据契约（L0）。
//!
//! 对应架构层: L0 Contracts
//! 对应计划: L5 知识层深度重构 A6
//!
//! 本模块只承载验证器输入与治理裁决的数据结构及构造器/短访问器；
//! 图遍历、白名单状态与决策计数分别由 L4 `decay-engine` 的验证器和
//! R2 治理器持有。这里不引入 IO、async、随机数、环境输入或共享可变状态。

/// 谱系节点 — 代表一个版本快照。
///
/// 使用字符串 ID 是因为节点需同时编码 harness 名称与版本号。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LineageNode {
    /// 节点唯一标识（如 `quest-parse@v1`）。
    pub id: String,
}

impl LineageNode {
    /// 构造谱系节点。
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }
}

/// 谱系有向边 — 从父版本指向子版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageEdge {
    /// 源节点（父版本）。
    pub from: String,
    /// 目标节点（子版本）。
    pub to: String,
}

impl LineageEdge {
    /// 构造谱系边。
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
        }
    }
}

/// 谱系图 — 由节点与有向边组成的有向图。
#[derive(Debug, Clone)]
pub struct LineageGraph {
    /// 节点集合。
    pub nodes: Vec<LineageNode>,
    /// 有向边集合。
    pub edges: Vec<LineageEdge>,
}

impl LineageGraph {
    /// 构造空谱系图。
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
        }
    }

    /// 构造谱系图。
    pub fn with_nodes_and_edges(nodes: Vec<LineageNode>, edges: Vec<LineageEdge>) -> Self {
        Self { nodes, edges }
    }
}

impl Default for LineageGraph {
    fn default() -> Self {
        Self::new()
    }
}

/// 变异参数规格 — 描述单个变异操作的幅度。
#[derive(Debug, Clone, PartialEq)]
pub struct MutationSpec {
    /// 参数名称（供反例描述）。
    pub parameter_name: String,
    /// 变异幅度。
    pub amplitude: f64,
}

impl MutationSpec {
    /// 构造变异规格。
    pub fn new(parameter_name: impl Into<String>, amplitude: f64) -> Self {
        Self {
            parameter_name: parameter_name.into(),
            amplitude,
        }
    }
}

/// 不变量节点 — 单个系统不变量的可观测状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantNode {
    /// 不变量标识。
    pub id: String,
    /// 该不变量当前是否满足。
    pub satisfied: bool,
    /// 是否为终端安全锚点。
    pub terminal: bool,
}

impl InvariantNode {
    /// 构造不变量节点。
    pub fn new(id: impl Into<String>, satisfied: bool, terminal: bool) -> Self {
        Self {
            id: id.into(),
            satisfied,
            terminal,
        }
    }
}

/// 不变量依赖边 — `dependent` 的正确性建立在 `prerequisite` 之上。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvariantEdge {
    /// 依赖方不变量 ID。
    pub dependent: String,
    /// 前置不变量 ID。
    pub prerequisite: String,
}

impl InvariantEdge {
    /// 构造依赖边。
    pub fn new(dependent: impl Into<String>, prerequisite: impl Into<String>) -> Self {
        Self {
            dependent: dependent.into(),
            prerequisite: prerequisite.into(),
        }
    }
}

/// R2 解冻范围内的可更新目标标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RlUpdateTarget {
    /// GSOE 变体选择路径。
    GsoeVariantSelection,
    /// AutoDPO 偏好对更新路径。
    AutoDpoPreference,
    /// 接缝策略更新（接缝编号 1-8）。
    SeamPolicy(u8),
}

/// 范围判定裁决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeVerdict {
    /// 目标已显式纳入解冻范围。
    InScope,
    /// 目标不在解冻范围内。
    OutOfScope {
        /// 拒绝原因（供审计）。
        reason: String,
    },
}

impl ScopeVerdict {
    /// 是否在范围内。
    #[must_use]
    pub fn is_in_scope(&self) -> bool {
        matches!(self, Self::InScope)
    }
}

/// 决策被拒绝的维度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenialDimension {
    /// 目标不在解冻范围内。
    OutOfScope,
    /// 形式化验证未许可。
    VerificationNotPermitted,
    /// 两个维度均失败。
    Both,
}

impl DenialDimension {
    /// 人类可读标识。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OutOfScope => "out_of_scope",
            Self::VerificationNotPermitted => "verification_not_permitted",
            Self::Both => "both",
        }
    }
}

/// R2 解冻统一决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnfreezeDecision {
    /// 范围与验证两个维度均通过。
    Allowed,
    /// 决策被拒绝。
    Denied {
        /// 失败维度。
        dimension: DenialDimension,
        /// 拒绝原因（供审计）。
        reason: String,
    },
}

impl UnfreezeDecision {
    /// 是否允许。
    #[must_use]
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}
