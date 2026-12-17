//! 套件共享夹具 —— 端口 / 错误 / 调度三类契约测试共用的最小构造器。
//!
//! # WHY 独立成文件
//! 七个主题子模块各自只关心**被锁的不变量**，构造器（条目 / 节点规格 / 脚本化
//! 执行体 / 收敛等待）是被反复复用的机械细节。放一处可避免七份副本随被测 API
//! 演进同时漂移。
//!
//! # 确定性纪律
//! 本文件提供的所有夹具都**不依赖 sleep 猜窗口**：
//! - 需要「节点停在某处」时用 `Behavior::Gate(Arc<Semaphore>)`（显式闸门，
//!   由测试决定何时放行）；
//! - 需要「节点耗时超过某 deadline」时用 `Behavior::CensorAfter`（handler 自己
//!   按 `WorkflowContext.deadline` 裁决，与被测的节点级 deadline 语义同源）；
//! - `wait_terminal` 只做**状态轮询**（等待运行离开 `Running`），不做时序断言。
//!
//! 任何「可能 A 也可能 B」的断言都**不允许**出现在本套件里；不确定处一律改写为
//! 守恒 / 无残留 / 集合包含这类在任意交错下都成立的不变量。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowPort, WorkflowRunId,
    WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::WikiWorkflowPort;
use repo_wiki::{WikiConfig, WikiEntry, WikiStore};
use tokio::sync::Semaphore;

/// 与 `WikiConfig::default()` 对齐的向量维度。
pub(crate) const DIM: usize = 512;

/// 构造一条合法条目（`DIM` 维、Current 态）。
pub(crate) fn entry(id: &str) -> WikiEntry {
    entry_with_dim(id, DIM)
}

/// 构造指定维度的条目（用于制造 `InvalidEmbedding` 维度不符）。
pub(crate) fn entry_with_dim(id: &str, dim: usize) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("content-{id}"),
        vec!["l5-contract".to_string()],
        vec![0.5; dim],
    )
}

/// 含私钥 PEM 的条目 —— 敏感扫描必须拦截（`SensitiveContent`）。
pub(crate) fn sensitive_entry(id: &str) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        "参考如下密钥 -----BEGIN PRIVATE KEY-----\nMIIEvQIBADAN\n结束".to_string(),
        vec!["l5-contract".to_string()],
        vec![0.5; DIM],
    )
}

/// 以默认配置在 `dir` 下打开一个 store（文件名由调用方给，用于开多库对拍）。
pub(crate) fn open_store(dir: &Path, name: &str) -> WikiStore {
    WikiStore::open_with_config(WikiConfig::with_path(dir.join(name))).expect("打开 WikiStore 失败")
}

/// 节点行为脚本 —— 按输入正文（= 节点名）键控，按声明顺序消费。
#[derive(Clone)]
pub(crate) enum Behavior {
    /// 正常成功。
    Ok,
    /// 挂起在显式闸门上，直到测试放行（`Semaphore::add_permits`）。
    Gate(Arc<Semaphore>),
    /// 睡满给定时长后成功（用于跨越 run 级 deadline）。
    Sleep(Duration),
    /// 睡满给定时长后**按 `WorkflowContext.deadline` 自裁**：已过界 ⇒
    /// `DeadlineExceeded`，未过界 ⇒ 成功。
    ///
    /// WHY 需要这一态：L5 的节点级 deadline 是**自裁语义**（`WorkflowContext.deadline`
    /// 只交给 handler 读，适配层不替它 timeout），与内核强制的 run 级 deadline 是
    /// 两条不同的机制；要区分二者必须让 handler 自己裁决。
    CensorAfter(Duration),
    /// 先置协作取消旗标再返回给定错误（等价于「外部已请求取消」的确定性注入）。
    SetFlagThenFail(WorkflowError),
}

/// 脚本化执行体：逐次消费该节点的行为脚本，并逐次记录 handler 启动。
pub(crate) struct ScriptedTask {
    pub(crate) plan: Arc<Mutex<HashMap<String, Vec<Behavior>>>>,
    pub(crate) starts: Arc<Mutex<Vec<String>>>,
}

impl WorkflowTask for ScriptedTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        let key = String::from_utf8_lossy(input).to_string();
        let behavior = self
            .plan
            .lock()
            .expect("plan 锁")
            .get_mut(&key)
            .and_then(|script| (!script.is_empty()).then(|| script.remove(0)));
        let starts = Arc::clone(&self.starts);
        Box::pin(async move {
            starts.lock().expect("starts 记录").push(key.clone());
            let output = WorkflowOutput {
                output_digest: format!("digest-{key}"),
                artifacts: Vec::new(),
                metrics: Vec::new(),
            };
            match behavior {
                Some(Behavior::Ok) | None => Ok(output),
                Some(Behavior::Gate(semaphore)) => {
                    if semaphore.acquire().await.is_err() {
                        return Err(WorkflowError::Transient("gate closed".into()));
                    }
                    Ok(output)
                }
                Some(Behavior::Sleep(duration)) => {
                    tokio::time::sleep(duration).await;
                    Ok(output)
                }
                Some(Behavior::CensorAfter(duration)) => {
                    tokio::time::sleep(duration).await;
                    if Instant::now() > context.deadline {
                        Err(WorkflowError::DeadlineExceeded)
                    } else {
                        Ok(output)
                    }
                }
                Some(Behavior::SetFlagThenFail(error)) => {
                    context.cancelled.store(true, Ordering::Relaxed);
                    Err(error)
                }
            }
        })
    }
}

/// handler 启动顺序记录器。
pub(crate) fn starts_recorder() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

/// 读取启动记录快照。
pub(crate) fn starts_of(starts: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    starts.lock().expect("starts 记录").clone()
}

/// 构造节点规格。
///
/// # 参数
/// - `id`：节点 ID（图内唯一）；
/// - `deps`：前驱节点 ID；
/// - `resource`：资源类别（决定走哪条资源门）；
/// - `max_attempts`：最大尝试次数（`1` = 不重试）；
/// - `max_duration`：节点级预算时长（**自裁 deadline 的来源**）。
pub(crate) fn node(
    id: &str,
    deps: &[&str],
    resource: ResourceClass,
    max_attempts: u32,
    max_duration: Duration,
) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: deps.iter().map(|dep| NodeId::new(*dep)).collect(),
        priority: TaskPriority::Medium,
        resource,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration,
        },
        retry: RetryPolicy {
            max_attempts,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(2),
        },
        input_digest: format!("digest-{id}"),
    }
}

/// 构造提交（inputs 正文 = 节点 ID；handlers 统一注册 `WikiSearch` 脚本化执行体）。
pub(crate) fn submission(
    dag_id: &str,
    nodes: Vec<NodeSpec>,
    behaviors: Vec<(&str, Vec<Behavior>)>,
    starts: &Arc<Mutex<Vec<String>>>,
) -> WorkflowSubmission {
    let inputs: HashMap<NodeId, Vec<u8>> = nodes
        .iter()
        .map(|spec| (spec.id.clone(), spec.id.as_str().as_bytes().to_vec()))
        .collect();
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(
        WorkflowKind::WikiSearch,
        Arc::new(ScriptedTask {
            plan: Arc::new(Mutex::new(
                behaviors
                    .into_iter()
                    .map(|(id, script)| (id.to_string(), script))
                    .collect(),
            )),
            starts: Arc::clone(starts),
        }),
    );
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new(dag_id),
            nodes,
        },
        inputs,
        handlers,
    }
}

/// 轮询直到运行离开 `Running`（**只等状态，不做时序断言**）。
///
/// 轮询上限 10s（5000 × 2ms）；超时即 panic —— 运行不收敛本身是缺陷信号。
pub(crate) async fn wait_terminal(
    port: &WikiWorkflowPort,
    run_id: WorkflowRunId,
) -> WorkflowRunState {
    for _ in 0..5_000 {
        let snapshot = port.snapshot(run_id.clone()).await.expect("snapshot 可读");
        if snapshot.state != WorkflowRunState::Running {
            return snapshot.state;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("运行未在 10s 内收敛");
}
