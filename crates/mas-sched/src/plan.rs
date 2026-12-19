//! 工具调用依赖计划 — 控制面纯逻辑（DAG 校验、波次与重试裁决）。
//!
//! L9 只做计划/裁决，不执行工具；实际执行由 L10 组合根与 L7 执行面消费。

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// 工具调用节点 ID。
pub type ToolCallNodeId = String;

/// 副作用分类（决定是否允许自动重试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SideEffectClass {
    /// 只读调用。
    ReadOnly,
    /// 本地写。
    LocalWrite,
    /// 网络调用。
    Network,
    /// 控制面操作。
    ControlPlane,
}

/// 重试策略（控制面裁决，不执行工具）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RetryPolicy {
    /// 不重试。
    Never,
    /// 固定次数与退避。
    Fixed {
        /// 最多尝试次数（含首次）。
        max_attempts: u32,
        /// 退避毫秒。
        backoff_ms: u64,
    },
}

/// 单个工具调用节点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallNode {
    /// 节点 ID。
    pub id: ToolCallNodeId,
    /// 工具名。
    pub tool: String,
    /// 前置依赖节点 ID。
    pub dependencies: Vec<ToolCallNodeId>,
    /// 副作用分类。
    pub side_effect: SideEffectClass,
    /// 重试策略。
    pub retry: RetryPolicy,
    /// 超时毫秒。
    pub timeout_ms: u64,
    /// 预估成本单位。
    pub estimated_cost_units: u64,
    /// 幂等键；有副作用且为 None 时禁止自动重试。
    pub idempotency_key: Option<String>,
}

/// 工具调用计划。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallPlan {
    /// 节点集合。
    pub nodes: Vec<ToolCallNode>,
    /// 并发上限。
    pub max_concurrency: usize,
}

/// 计划校验错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// 并发上限非法。
    InvalidConcurrency(usize),
    /// 节点 ID 重复。
    DuplicateNode(ToolCallNodeId),
    /// 依赖不存在。
    UnknownDependency {
        /// 发起依赖的节点。
        node: ToolCallNodeId,
        /// 不存在的依赖。
        dep: ToolCallNodeId,
    },
    /// 依赖图有环。
    Cycle(Vec<ToolCallNodeId>),
}

/// 拓扑波次中的一层。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionWave {
    /// 波次序号（从 0 开始）。
    pub wave_index: usize,
    /// 本波可并发节点（按 ID 稳定排序）。
    pub nodes: Vec<ToolCallNodeId>,
}

/// 校验计划：并发上限、重复 ID、未知依赖、环检测。
pub fn validate_plan(plan: &ToolCallPlan) -> Result<(), PlanError> {
    if plan.max_concurrency == 0 {
        return Err(PlanError::InvalidConcurrency(0));
    }
    let mut seen = HashSet::new();
    for node in &plan.nodes {
        if !seen.insert(node.id.clone()) {
            return Err(PlanError::DuplicateNode(node.id.clone()));
        }
    }
    for node in &plan.nodes {
        for dep in &node.dependencies {
            if !seen.contains(dep) {
                return Err(PlanError::UnknownDependency {
                    node: node.id.clone(),
                    dep: dep.clone(),
                });
            }
        }
    }
    topological_waves(plan).map(|_| ())
}

/// 计算确定性拓扑波次（同层按节点 ID 字典序稳定排序）。
pub fn topological_waves(plan: &ToolCallPlan) -> Result<Vec<ExecutionWave>, PlanError> {
    if plan.max_concurrency == 0 {
        return Err(PlanError::InvalidConcurrency(0));
    }
    let mut seen = HashSet::new();
    for node in &plan.nodes {
        if !seen.insert(node.id.clone()) {
            return Err(PlanError::DuplicateNode(node.id.clone()));
        }
    }
    for node in &plan.nodes {
        for dep in &node.dependencies {
            if !seen.contains(dep) {
                return Err(PlanError::UnknownDependency {
                    node: node.id.clone(),
                    dep: dep.clone(),
                });
            }
        }
    }

    let mut remaining: HashSet<String> = plan.nodes.iter().map(|n| n.id.clone()).collect();
    let mut completed: HashSet<String> = HashSet::new();
    let mut waves = Vec::new();
    while !remaining.is_empty() {
        let mut ready: Vec<String> = plan
            .nodes
            .iter()
            .filter(|node| remaining.contains(&node.id))
            .filter(|node| node.dependencies.iter().all(|dep| completed.contains(dep)))
            .map(|node| node.id.clone())
            .collect();
        if ready.is_empty() {
            let mut cycle: Vec<String> = remaining.into_iter().collect();
            cycle.sort();
            return Err(PlanError::Cycle(cycle));
        }
        ready.sort();
        for id in &ready {
            remaining.remove(id);
            completed.insert(id.clone());
        }
        waves.push(ExecutionWave {
            wave_index: waves.len(),
            nodes: ready,
        });
    }
    Ok(waves)
}

/// 返回当前可立即调度的节点（未完成、未运行且依赖已完成，按 ID 稳定排序）。
#[must_use]
pub fn ready_nodes<'a>(
    plan: &'a ToolCallPlan,
    completed: &HashSet<ToolCallNodeId>,
    running: &HashSet<ToolCallNodeId>,
) -> Vec<&'a ToolCallNode> {
    let mut ready: Vec<&ToolCallNode> = plan
        .nodes
        .iter()
        .filter(|node| {
            !completed.contains(&node.id)
                && !running.contains(&node.id)
                && node.dependencies.iter().all(|dep| completed.contains(dep))
        })
        .collect();
    ready.sort_by(|a, b| a.id.cmp(&b.id));
    ready.truncate(plan.max_concurrency.max(1));
    ready
}

/// 判定是否允许自动重试：有副作用且无幂等键时禁止重试。
#[must_use]
pub fn retry_decision(node: &ToolCallNode, attempted: u32, _now_ms: u64) -> bool {
    if node.side_effect != SideEffectClass::ReadOnly && node.idempotency_key.is_none() {
        return false;
    }
    match node.retry {
        RetryPolicy::Never => false,
        RetryPolicy::Fixed { max_attempts, .. } => attempted < max_attempts,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn node(id: &str, deps: &[&str], side_effect: SideEffectClass) -> ToolCallNode {
        ToolCallNode {
            id: id.into(),
            tool: "echo".into(),
            dependencies: deps.iter().map(|d| d.to_string()).collect(),
            side_effect,
            retry: RetryPolicy::Fixed {
                max_attempts: 3,
                backoff_ms: 10,
            },
            timeout_ms: 1000,
            estimated_cost_units: 1,
            idempotency_key: None,
        }
    }

    fn plan(nodes: Vec<ToolCallNode>) -> ToolCallPlan {
        ToolCallPlan {
            nodes,
            max_concurrency: 2,
        }
    }

    #[test]
    fn waves_are_deterministic_and_dependency_first() {
        let plan = plan(vec![
            node("c", &["a", "b"], SideEffectClass::ReadOnly),
            node("b", &[], SideEffectClass::ReadOnly),
            node("a", &[], SideEffectClass::ReadOnly),
        ]);
        let waves = topological_waves(&plan).unwrap();
        assert_eq!(waves[0].nodes, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(waves[1].nodes, vec!["c".to_string()]);
    }

    #[test]
    fn rejects_cycle_duplicate_unknown_and_bad_concurrency() {
        let cyclic = plan(vec![
            node("a", &["b"], SideEffectClass::ReadOnly),
            node("b", &["a"], SideEffectClass::ReadOnly),
        ]);
        assert!(matches!(
            topological_waves(&cyclic),
            Err(PlanError::Cycle(_))
        ));
        let dup = plan(vec![
            node("a", &[], SideEffectClass::ReadOnly),
            node("a", &[], SideEffectClass::ReadOnly),
        ]);
        assert_eq!(
            validate_plan(&dup).unwrap_err(),
            PlanError::DuplicateNode("a".into())
        );
        let unknown = plan(vec![node("a", &["missing"], SideEffectClass::ReadOnly)]);
        assert!(matches!(
            validate_plan(&unknown),
            Err(PlanError::UnknownDependency { .. })
        ));
        let zero = ToolCallPlan {
            nodes: vec![],
            max_concurrency: 0,
        };
        assert_eq!(
            validate_plan(&zero).unwrap_err(),
            PlanError::InvalidConcurrency(0)
        );
    }

    #[test]
    fn ready_nodes_respects_running_completed_and_concurrency() {
        let plan = plan(vec![
            node("a", &[], SideEffectClass::ReadOnly),
            node("b", &[], SideEffectClass::ReadOnly),
            node("c", &["a"], SideEffectClass::ReadOnly),
        ]);
        let completed = HashSet::from(["a".to_string()]);
        let running = HashSet::from(["b".to_string()]);
        let ready = ready_nodes(&plan, &completed, &running);
        assert_eq!(
            ready.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            vec!["c"]
        );
    }

    #[test]
    fn side_effect_without_idempotency_never_retries() {
        let mut n = node("w", &[], SideEffectClass::LocalWrite);
        assert!(!retry_decision(&n, 1, 0));
        n.idempotency_key = Some("key".into());
        assert!(retry_decision(&n, 1, 0));
        assert!(!retry_decision(&n, 3, 0));
        let read = node("r", &[], SideEffectClass::ReadOnly);
        assert!(retry_decision(&read, 1, 0));
    }
}
