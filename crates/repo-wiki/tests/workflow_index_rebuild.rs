//! A2 红灯契约测试 —— `WorkflowKind::WikiIndexRebuild` 必须是**有实现**的契约面。
//!
//! # 锁什么
//! 1. **生产 handler 注册表**（`WikiWorkflowHandlers::into_registry`，即 L10 组合根
//!    `crates/chimera-cli/src/commands/wiki.rs` 使用的那一份）必须注册
//!    `WorkflowKind::WikiIndexRebuild` 的执行体；
//! 2. **DAG 提交面**：`WikiWorkflowPort` 受理含 `WikiIndexRebuild` 节点的 DAG 时，
//!    不得以 `InvalidInput("no handler registered for kind ...")` 拒绝。
//!
//! # 红灯根因（ADR-357 DEC-L5-18）
//! - `crates/nexus-contracts/src/spec/workflow_contract.rs:110-125`：L0 契约声明
//!   `WorkflowKind` 七变体，`WikiIndexRebuild` 在 `:114`；
//! - `crates/repo-wiki/src/workflow/handler.rs:113-147`：`into_registry` 只注册
//!   `WikiIngest` / `WikiSearch` / `SkillLoad` 三种 ⇒ `WikiIndexRebuild` 是
//!   「有定义无实现」的死面；
//! - `crates/repo-wiki/src/workflow/port.rs:280-349`：`build_graph_and_nodes` 按
//!   kind 查注册表，缺失即 `InvalidInput("no handler registered for kind ...")`。
//!
//! # 本测试不依赖未实现 API
//! 只用当前已存在的公开面：`repo_wiki::workflow::handler::{WikiWorkflowHandlers,
//! WorkflowSinks}` / `repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig}` /
//! `repo_wiki::ProgressiveSkillLoader` / `nexus_contracts::workflow_contract::*`。
//! 修复落地（Task 2.2：注册 `WikiIndexRebuild` handler，映射 `store::hnsw` 重建
//! 路径并经 `ComputeBridge::route` 派发）后，本文件由红转绿。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy, WorkflowKind,
    WorkflowPort, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::handler::{WikiWorkflowHandlers, WorkflowSinks};
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use repo_wiki::{ProgressiveSkillLoader, WikiStore};

/// 生产 handler 注册表（与 `crates/chimera-cli/src/commands/wiki.rs` 同源）。
fn production_handlers(store: WikiStore) -> HashMap<WorkflowKind, Arc<dyn WorkflowTask>> {
    WikiWorkflowHandlers::new(store, ProgressiveSkillLoader::new(0.5))
        .into_registry(Arc::new(WorkflowSinks::default()))
}

fn rebuild_node() -> NodeSpec {
    NodeSpec {
        id: NodeId::new("rebuild"),
        kind: WorkflowKind::WikiIndexRebuild,
        dependencies: Vec::new(),
        priority: TaskPriority::Medium,
        // WHY Cpu：HNSW 重建是纯 CPU 密集任务（spec §3.3）。
        resource: ResourceClass::Cpu,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration: Duration::from_secs(30),
        },
        retry: RetryPolicy {
            max_attempts: 1,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(4),
        },
        input_digest: "digest-rebuild".to_string(),
    }
}

/// 红灯 1：生产 handler 注册表必须含 `WikiIndexRebuild` 的执行体。
///
/// 当前 `into_registry` 只注册三种 kind ⇒ 本断言失败（契约死面）。
#[test]
fn wiki_index_rebuild_kind_has_production_handler() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("wiki.db")).expect("打开 WikiStore 失败");
    let handlers = production_handlers(store);

    assert!(
        handlers.contains_key(&WorkflowKind::WikiIndexRebuild),
        "生产 handler 注册表缺少 WorkflowKind::WikiIndexRebuild 的执行体 \
         （L0 契约变体有定义无实现 = 契约死面）；当前已注册 kind：{:?}",
        handlers.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        handlers
            .get(&WorkflowKind::WikiIndexRebuild)
            .expect("WikiIndexRebuild handler 应存在")
            .kind(),
        WorkflowKind::WikiIndexRebuild,
        "handler 自报的 kind 必须与注册键一致"
    );
}

/// 红灯 2：含 `WikiIndexRebuild` 节点的 DAG 必须被受理。
///
/// 当前端口在 `build_graph_and_nodes` 处直接返回
/// `InvalidInput("no handler registered for kind WikiIndexRebuild")` ⇒ 本断言失败。
#[tokio::test]
async fn wiki_index_rebuild_dag_is_accepted_by_port() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("wiki.db")).expect("打开 WikiStore 失败");
    let handlers = production_handlers(store);

    let node = rebuild_node();
    let submission = WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("index-rebuild"),
            nodes: vec![node.clone()],
        },
        inputs: HashMap::from([(node.id.clone(), Vec::new())]),
        handlers,
    };

    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
    let run_id = port
        .submit(submission)
        .await
        .expect("含 WikiIndexRebuild 节点的 DAG 必须被受理（当前因缺 handler 被拒）");

    // WHY 取消：断言只锁「受理面」，重建执行体自身的成败由 Task 2.3 的 epoch CAS
    // 专项回归覆盖，不在本契约测试内重复。
    port.cancel(run_id).await.expect("取消运行应成功");
}

/// 绿灯对照：另外两种 wiki kind 的受理面今天就是绿的——
///
/// 若本文件整体转红而这条也红，说明是端口面坏了而不是 `WikiIndexRebuild` 死面。
#[tokio::test]
async fn wiki_ingest_kind_is_still_accepted_by_port() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("wiki.db")).expect("打开 WikiStore 失败");
    let handlers = production_handlers(store);

    let node = NodeSpec {
        kind: WorkflowKind::WikiIngest,
        ..rebuild_node()
    };
    let submission = WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("ingest-control"),
            nodes: vec![node.clone()],
        },
        inputs: HashMap::from([(node.id.clone(), Vec::new())]),
        handlers,
    };

    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
    let run_id = port
        .submit(submission)
        .await
        .expect("WikiIngest DAG 必须被受理（对照项）");
    port.cancel(run_id).await.expect("取消运行应成功");
}
