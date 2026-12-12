use nexus_contracts::HarnessSpec;
use std::collections::{HashMap, HashSet};

use super::gate::CiGateError;

// ============================================================
// DelegationEdge — gsoe-evolution 内独立的 INV-9 输入类型
// ============================================================

/// 委托边 — gsoe-evolution 内 INV-9 委托图无环检查的输入单元(P5.2.1)
///
/// WHY 独立类型而非复用 `chimera_mas::invariants::DelegationEdge`:
/// gsoe-evolution (L5) 不能依赖 chimera-mas (L9),违反 §2.2 依赖铁律。
/// 本类型在 L5 层独立定义,与 L9 的同名类型语义镜像但实现分离。
///
/// ## 设计决策(与 chimera-mas 对齐)
///
/// - `String` owned 而非 `&str`:纯函数接口需 `'static` 生命周期
/// - `pub` 字段:纯数据类型,无不变量需保护
/// - `new(impl Into<String>, impl Into<String>)`:API 友好,接受 `&str`/`String`
///
/// ## 示例
///
/// ```
/// use gsoe_evolution::ci_gate::DelegationEdge;
///
/// let edge = DelegationEdge::new("root-agent", "main-agent-1");
/// assert_eq!(edge.from, "root-agent");
/// assert_eq!(edge.to, "main-agent-1");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DelegationEdge {
    /// 委托方 Agent ID(父 Agent,委托发起方)
    pub from: String,
    /// 被委托方 Agent ID(子 Agent,委托接收方)
    pub to: String,
}

impl DelegationEdge {
    /// 创建新的委托边
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
        }
    }
}

// ============================================================
// INV-9 检查 — gsoe-evolution 内独立 DFS 三色标记法实现
// ============================================================

/// DFS 节点颜色 — INV-9 环检测标记(CLRS §22.3)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeColor {
    /// 正在访问(在 DFS 递归栈中,遇到即构成回边)
    Gray,
    /// 已完成访问(子树已全部遍历,再次遇到可安全跳过)
    Black,
}

/// 检查委托图是否无环(gsoe-evolution 内独立 INV-9 实现)
///
/// 算法: DFS 三色标记法(Cormen et al., CLRS §22.3),O(V+E) 时间复杂度。
/// 与 `chimera_mas::invariants::check_inv9_delegation_acyclic` 语义镜像,
/// 但在 L5 层独立实现,避免 L5→L9 依赖违规(详见模块级文档"设计偏差")。
///
/// # 参数
/// - `edges`: 委托边列表,每条边 `from → to` 表示父 Agent 委托子 Agent
///
/// # 返回
/// - `Ok(())`: 委托图无环,允许继续
/// - `Err(cycle_path)`: 检测到环,返回环路径(首尾相同,如 `["A", "B", "A"]`)
///
/// # 边界场景
///
/// - 空边列表:通过(无委托关系,无环)
/// - 单条边(A→B):通过(无环)
/// - 自环(A→A):拒绝(单节点环,`[A, A]`)
/// - 两节点环(A→B, B→A):拒绝(环路径 `[A, B, A]`)
/// - 多连通分量:各分量独立检查,任一含环即拒绝
pub fn check_inv9_delegation_acyclic(edges: &[DelegationEdge]) -> Result<(), Vec<String>> {
    // 空图:无委托关系,直接通过
    if edges.is_empty() {
        return Ok(());
    }

    // 构建邻接表 + 收集所有节点(from / to 均纳入)
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut nodes: HashSet<&str> = HashSet::new();
    for edge in edges {
        adj.entry(edge.from.as_str())
            .or_default()
            .push(edge.to.as_str());
        nodes.insert(edge.from.as_str());
        nodes.insert(edge.to.as_str());
    }

    // DFS 三色标记法:遍历所有节点,每个未访问节点(HashMap 缺失 = White)启动 DFS
    let mut color: HashMap<&str, NodeColor> = HashMap::new();
    let mut path: Vec<&str> = Vec::new();

    for &node in &nodes {
        // 仅对未访问节点(White)启动 DFS,已完成的(Black)跳过
        if !color.contains_key(node) {
            if let Some(cycle) = dfs_visit_cycle(node, &adj, &mut color, &mut path) {
                return Err(cycle.into_iter().map(String::from).collect());
            }
        }
    }

    Ok(())
}

/// 迭代 DFS 遍历单个节点；显式帧栈避免深委托图耗尽调用栈。
fn dfs_visit_cycle<'a>(
    start: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    color: &mut HashMap<&'a str, NodeColor>,
    path: &mut Vec<&'a str>,
) -> Option<Vec<&'a str>> {
    let mut stack = vec![(start, 0_usize)];
    color.insert(start, NodeColor::Gray);
    path.push(start);
    while let Some((node, next_neighbor)) = stack.last_mut() {
        let neighbors = adj.get(*node).map(Vec::as_slice).unwrap_or(&[]);
        if *next_neighbor == neighbors.len() {
            color.insert(node, NodeColor::Black);
            path.pop();
            stack.pop();
            continue;
        }
        let neighbor = neighbors[*next_neighbor];
        *next_neighbor += 1;
        match color.get(neighbor).copied() {
            Some(NodeColor::Gray) => {
                let cycle_start = path.iter().position(|&entry| entry == neighbor)?;
                let mut cycle = path[cycle_start..].to_vec();
                cycle.push(neighbor);
                return Some(cycle);
            }
            None => {
                color.insert(neighbor, NodeColor::Gray);
                path.push(neighbor);
                stack.push((neighbor, 0));
            }
            Some(NodeColor::Black) => {}
        }
    }
    None
}

/// 从候选 auxiliary 显式解析委托边；缺失表示为空图，非法结构 fail-closed。
pub(crate) fn candidate_delegation_edges(
    spec: &HarnessSpec,
) -> Result<Vec<DelegationEdge>, CiGateError> {
    let Some(auxiliary) = &spec.auxiliary else {
        return Ok(Vec::new());
    };
    let value: toml::Value =
        toml::from_str(auxiliary).map_err(|error| CiGateError::InvalidCandidate {
            reason: format!("候选 auxiliary 无法解析: {error}"),
        })?;
    let Some(value) = value.get("delegation_edges") else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_array()
        .ok_or_else(|| CiGateError::InvalidCandidate {
            reason: "auxiliary.delegation_edges 必须是数组".to_string(),
        })?;
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let table = entry
                .as_table()
                .ok_or_else(|| CiGateError::InvalidCandidate {
                    reason: format!("auxiliary.delegation_edges[{index}] 必须是表"),
                })?;
            let from = table
                .get("from")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| CiGateError::InvalidCandidate {
                    reason: format!("auxiliary.delegation_edges[{index}].from 必须是非空字符串"),
                })?;
            let to = table
                .get("to")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| CiGateError::InvalidCandidate {
                    reason: format!("auxiliary.delegation_edges[{index}].to 必须是非空字符串"),
                })?;
            if from.is_empty() || to.is_empty() {
                return Err(CiGateError::InvalidCandidate {
                    reason: format!("auxiliary.delegation_edges[{index}] 端点不能为空"),
                });
            }
            Ok(DelegationEdge::new(from, to))
        })
        .collect()
}

// ============================================================
// 单元测试(P5.2.1)
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    // ============================================================
    // DelegationEdge 测试
    // ============================================================

    #[test]
    fn test_delegation_edge_new() {
        let edge = DelegationEdge::new("agent-a", "agent-b");
        assert_eq!(edge.from, "agent-a");
        assert_eq!(edge.to, "agent-b");
    }

    #[test]
    fn test_delegation_edge_equality() {
        let e1 = DelegationEdge::new("a", "b");
        let e2 = DelegationEdge::new("a", "b");
        let e3 = DelegationEdge::new("b", "a");
        assert_eq!(e1, e2);
        assert_ne!(e1, e3);
    }

    // ============================================================
    // check_inv9_delegation_acyclic 测试
    // ============================================================

    #[test]
    fn test_inv9_empty_edges_passes() {
        assert!(check_inv9_delegation_acyclic(&[]).is_ok());
    }

    #[test]
    fn test_inv9_single_edge_passes() {
        let edges = vec![DelegationEdge::new("a", "b")];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_linear_chain_passes() {
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("c", "d"),
        ];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_tree_passes() {
        let edges = vec![
            DelegationEdge::new("root", "a"),
            DelegationEdge::new("root", "b"),
            DelegationEdge::new("a", "c"),
            DelegationEdge::new("a", "d"),
        ];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_self_loop_rejected() {
        let edges = vec![DelegationEdge::new("a", "a")];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert!(cycle.len() >= 2);
        assert_eq!(cycle.first(), cycle.last());
    }

    #[test]
    fn test_inv9_two_node_cycle_rejected() {
        let edges = vec![DelegationEdge::new("a", "b"), DelegationEdge::new("b", "a")];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert!(cycle.len() >= 3);
        assert_eq!(cycle.first(), cycle.last());
    }

    #[test]
    fn test_inv9_three_node_cycle_rejected() {
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("c", "a"),
        ];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert!(cycle.len() >= 4);
        assert_eq!(cycle.first(), cycle.last());
    }

    #[test]
    fn test_inv9_dag_with_cross_edges_passes() {
        // A→B, A→C, B→D, C→D(D 有两父但无环)
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("a", "c"),
            DelegationEdge::new("b", "d"),
            DelegationEdge::new("c", "d"),
        ];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_multi_component_one_cycle_rejected() {
        // 分量 1: A→B→C(无环)
        // 分量 2: D→E→D(有环)
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("d", "e"),
            DelegationEdge::new("e", "d"),
        ];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
    }

    #[test]
    fn test_inv9_multi_component_all_acyclic_passes() {
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("c", "d"),
            DelegationEdge::new("e", "f"),
        ];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_dag_plus_back_edge_rejected() {
        // DAG: A→B→C→D, 回边: D→B(形成 B→C→D→B 环)
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("c", "d"),
            DelegationEdge::new("d", "b"),
        ];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert_eq!(cycle.first(), cycle.last());
    }

    #[test]
    fn test_inv9_duplicate_edges_passes() {
        // 重复边 A→B, A→B 不构成环
        let edges = vec![DelegationEdge::new("a", "b"), DelegationEdge::new("a", "b")];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_a8_inv9_deep_chain_and_cycle_are_iterative() {
        let mut edges: Vec<DelegationEdge> = (0..100_000)
            .map(|index| DelegationEdge::new(format!("n{index}"), format!("n{}", index + 1)))
            .collect();
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
        edges.push(DelegationEdge::new("n100000", "n0"));
        assert!(check_inv9_delegation_acyclic(&edges).is_err());
    }
}
