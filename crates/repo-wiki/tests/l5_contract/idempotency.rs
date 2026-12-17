//! 主题六：幂等 —— `IdempotencyKey` 的**顺序无关性**与**字段敏感性**。
//!
//! # 与既有 target 的分工（不重复）
//! `workflow_idempotency` 锁的是：默认关 / 开启去重 / 命中已完成与在飞运行 /
//! 驱逐摘键，以及一条 proptest「同提交同键 + 改正文变键」；其确定性用例覆盖的内容
//! 敏感性只有三项 —— **输入正文**、**`input_digest`**、**节点集合**。
//!
//! `IdempotencyKey::from_submission` 的规范化内容实际覆盖
//! `spec.id` / 节点 `id` / `kind` 线名 / `resource` 线名 / `priority` 线名 /
//! **排序后的** `dependencies` / `input_digest` / **排序后的** `inputs`（键 + 正文摘要）。
//! 其中两类性质**从未被任何测试覆盖**：
//!
//! 1. **顺序无关性**：`from_submission` 的模块 doc 明写「键必须与插入序无关，否则
//!    同一提交在两次调用里会算出不同键，去重恒不命中」。既有 proptest 的 twin 是
//!    **同序构造**的，因此「乱序声明 ⇒ 键不变」这条性质从未被验证 —— 而它正是
//!    排序代码存在的唯一理由。
//! 2. **字段敏感性**：`kind` / `resource` / `priority` / `dependencies` 四个字段
//!    参与哈希，但没有任何用例验证「扰动它们 ⇒ 键必变」。漏哈希其中一个字段的后果
//!    是**静默丢一次真实执行**（两类不同提交被判为重复），比「去重不命中」严重得多。
//!
//! # 违反后果
//! - 顺序相关性：同一提交因节点/依赖/输入的声明顺序不同而算出不同键 ⇒ 去重恒不命中，
//!   幂等形同虚设（且默认关闭时完全无感）；
//! - 字段漏哈希：改了优先级/资源类别/依赖的两次提交被判为重复 ⇒ 第二次真实执行被
//!   静默丢弃。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy, WorkflowKind,
    WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use proptest::prelude::*;
use repo_wiki::workflow::registry::IdempotencyKey;

use crate::support::{starts_recorder, ScriptedTask};

/// 固定的 3 节点 DAG：n0 无依赖；n1 依赖 n0；n2 依赖 {n0, n1}。
const NODE_IDS: [&str; 3] = ["n0", "n1", "n2"];

/// 节点 ID → 依赖列表（下标对齐 `NODE_IDS`）。
const DEPS: [&[&str]; 3] = [&[], &["n0"], &["n0", "n1"]];

/// 构造一个节点规格（字段可逐项扰动）。
fn spec_with(
    id: &str,
    deps: &[&str],
    kind: WorkflowKind,
    resource: ResourceClass,
    priority: TaskPriority,
) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind,
        dependencies: deps.iter().map(|dep| NodeId::new(*dep)).collect(),
        priority,
        resource,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration: Duration::from_secs(30),
        },
        retry: RetryPolicy {
            max_attempts: 1,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(2),
        },
        input_digest: format!("digest-{id}"),
    }
}

/// 按给定顺序构造提交。
///
/// # 参数
/// - `node_order`：节点**声明顺序**（`NODE_IDS` 的一个排列）；
/// - `dep_order`：多依赖节点 `n2` 的**依赖声明顺序**（`[0, 1]` 的排列）；
/// - `input_order`：`inputs` 的**插入顺序**（`NODE_IDS` 的一个排列）。
///
/// `handlers` 留空：`IdempotencyKey::from_submission` 只哈希 `spec` 与 `inputs`，
/// 不看执行体注册表（这本身也是被锁的事实 —— 换执行体实例不得改变幂等键）。
fn build(
    node_order: &[usize],
    dep_order: &[usize],
    input_order: &[usize],
    mutate: Option<(usize, u8)>,
) -> WorkflowSubmission {
    let mut nodes = Vec::new();
    for &index in node_order {
        let id = NODE_IDS[index];
        let mut deps: Vec<&str> = DEPS[index].to_vec();
        if deps.len() > 1 {
            deps = dep_order.iter().map(|&slot| DEPS[index][slot]).collect();
        }
        let (kind, resource, priority) = match mutate {
            Some((target, variant)) if target == index => match variant % 3 {
                0 => (
                    WorkflowKind::WikiIngest,
                    ResourceClass::DbRead,
                    TaskPriority::Medium,
                ),
                1 => (
                    WorkflowKind::WikiSearch,
                    ResourceClass::Io,
                    TaskPriority::Medium,
                ),
                _ => (
                    WorkflowKind::WikiSearch,
                    ResourceClass::DbRead,
                    TaskPriority::Critical,
                ),
            },
            _ => (
                WorkflowKind::WikiSearch,
                ResourceClass::DbRead,
                TaskPriority::Medium,
            ),
        };
        nodes.push(spec_with(id, &deps, kind, resource, priority));
    }
    let mut inputs: HashMap<NodeId, Vec<u8>> = HashMap::new();
    for &index in input_order {
        inputs.insert(
            NodeId::new(NODE_IDS[index]),
            format!("body-{}", NODE_IDS[index]).into_bytes(),
        );
    }
    let handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("idempotency-contract-dag"),
            nodes,
        },
        inputs,
        handlers,
    }
}

/// 基线提交（节点序 0,1,2 / 依赖序 0,1 / 输入序 0,1,2 / 无扰动）。
fn baseline() -> WorkflowSubmission {
    build(&[0, 1, 2], &[0, 1], &[0, 1, 2], None)
}

/// 声明顺序（节点 / 依赖 / 输入）全部置换 ⇒ 幂等键恒等。
///
/// # 不变量陈述
/// 幂等键只由**规范化后**的提交内容决定，与声明顺序无关。
#[test]
fn key_is_invariant_to_declaration_order() {
    let reference = IdempotencyKey::from_submission(&baseline());
    let permutations: [(&[usize], &[usize], &[usize]); 5] = [
        (&[2, 1, 0], &[0, 1], &[2, 1, 0]),
        (&[1, 0, 2], &[1, 0], &[1, 2, 0]),
        (&[0, 2, 1], &[1, 0], &[0, 2, 1]),
        (&[2, 0, 1], &[0, 1], &[1, 0, 2]),
        (&[1, 2, 0], &[1, 0], &[2, 0, 1]),
    ];
    for (nodes, deps, inputs) in permutations {
        let permuted = build(nodes, deps, inputs, None);
        assert_eq!(
            IdempotencyKey::from_submission(&permuted),
            reference,
            "声明顺序 {nodes:?}/{deps:?}/{inputs:?} 不得改变幂等键"
        );
    }
}

/// `kind` / `resource` / `priority` / `dependencies` 四个字段各自参与哈希。
///
/// # 锁什么
/// 每个字段单独扰动都必须产生**不同**的键 —— 漏哈希任一字段都会让两类不同提交
/// 被判为重复（静默丢一次真实执行）。
#[test]
fn key_is_sensitive_to_kind_resource_priority_and_dependencies() {
    let reference = IdempotencyKey::from_submission(&baseline());

    // kind 扰动（n0: WikiSearch → WikiIngest）
    let mut kind_changed = baseline();
    kind_changed.spec.nodes[0].kind = WorkflowKind::WikiIngest;
    assert_ne!(
        IdempotencyKey::from_submission(&kind_changed),
        reference,
        "kind 变化必须改变幂等键"
    );

    // resource 扰动（n0: DbRead → Io）
    let mut resource_changed = baseline();
    resource_changed.spec.nodes[0].resource = ResourceClass::Io;
    assert_ne!(
        IdempotencyKey::from_submission(&resource_changed),
        reference,
        "resource 变化必须改变幂等键"
    );

    // priority 扰动（n0: Medium → Critical）
    let mut priority_changed = baseline();
    priority_changed.spec.nodes[0].priority = TaskPriority::Critical;
    assert_ne!(
        IdempotencyKey::from_submission(&priority_changed),
        reference,
        "priority 变化必须改变幂等键"
    );

    // dependencies 扰动（n2 去掉一个依赖）
    let mut deps_changed = baseline();
    let n2 = deps_changed
        .spec
        .nodes
        .iter_mut()
        .find(|spec| spec.id.as_str() == "n2")
        .expect("n2 必须存在");
    n2.dependencies = vec![NodeId::new("n0")];
    assert_ne!(
        IdempotencyKey::from_submission(&deps_changed),
        reference,
        "dependencies 集合变化必须改变幂等键"
    );

    // spec.id 扰动
    let mut dag_changed = baseline();
    dag_changed.spec.id = DagId::new("other-dag");
    assert_ne!(
        IdempotencyKey::from_submission(&dag_changed),
        reference,
        "DAG 标识变化必须改变幂等键"
    );
}

/// 执行体注册表**不**参与幂等键 —— 换 handler 实例不得改变键。
#[test]
fn key_is_independent_of_the_handler_registry() {
    let starts = starts_recorder();
    let mut with_handlers = baseline();
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(
        WorkflowKind::WikiSearch,
        Arc::new(ScriptedTask {
            plan: Arc::new(std::sync::Mutex::new(HashMap::new())),
            starts: Arc::clone(&starts),
        }),
    );
    with_handlers.handlers = handlers;

    assert_eq!(
        IdempotencyKey::from_submission(&with_handlers),
        IdempotencyKey::from_submission(&baseline()),
        "执行体注册表不得参与幂等键（否则换实例即去重失效）"
    );
}

proptest! {
    /// 任意声明顺序置换 ⇒ 幂等键恒等。
    ///
    /// # 不变量陈述
    /// 节点声明顺序、依赖声明顺序、`inputs` 插入顺序的任意置换都不得改变幂等键。
    ///
    /// # 违反后果
    /// 顺序相关性会让同一提交在两次调用里算出不同键 ⇒ 去重恒不命中，幂等形同虚设
    /// （默认关闭时完全无感，开启后表现为「重复副作用」）。
    #[test]
    fn key_is_invariant_under_any_declaration_permutation(
        node_perm in proptest::collection::vec(0usize..3, 3),
        dep_perm in proptest::collection::vec(0usize..2, 2),
        input_perm in proptest::collection::vec(0usize..3, 3),
    ) {
        // proptest 的 vec 不保证是排列；用「去重后补齐」构造合法排列，避免生成非法输入。
        fn as_permutation(raw: &[usize], len: usize) -> Vec<usize> {
            let mut seen = std::collections::BTreeSet::new();
            let mut out = Vec::new();
            for &value in raw {
                if value < len && seen.insert(value) {
                    out.push(value);
                }
            }
            for value in 0..len {
                if seen.insert(value) {
                    out.push(value);
                }
            }
            out
        }
        let nodes = as_permutation(&node_perm, 3);
        let deps = as_permutation(&dep_perm, 2);
        let inputs = as_permutation(&input_perm, 3);

        let permuted = build(&nodes, &deps, &inputs, None);
        prop_assert_eq!(
            IdempotencyKey::from_submission(&permuted),
            IdempotencyKey::from_submission(&baseline()),
            "声明顺序 {:?}/{:?}/{:?} 不得改变幂等键",
            nodes,
            deps,
            inputs
        );
    }

    /// 任意单节点字段扰动（kind / resource / priority）⇒ 幂等键必变。
    ///
    /// # 不变量陈述
    /// 参与哈希的每个节点字段被扰动时，幂等键必须变化。
    ///
    /// # 违反后果
    /// 漏哈希任一字段会让「只改了优先级/资源类别/业务种类」的两次提交被判为重复，
    /// 第二次真实执行被静默丢弃。
    #[test]
    fn key_changes_when_any_hashed_node_field_is_perturbed(
        target in 0usize..3,
        variant in 0u8..3,
    ) {
        let reference = IdempotencyKey::from_submission(&baseline());
        let perturbed = build(&[0, 1, 2], &[0, 1], &[0, 1, 2], Some((target, variant)));
        prop_assert_ne!(
            IdempotencyKey::from_submission(&perturbed),
            reference,
            "节点 {} 的字段扰动（variant={}）必须改变幂等键",
            target,
            variant
        );
    }
}
