//! repo-wiki 工作流 `driver::execute` 纯抽取拆分的等价性护栏 —— W-V8 H11
//!
//! # 锁什么
//! `WikiDriver::execute`（原 148 行）被纯抽取拆成「编排骨架 + 三个私有辅助函数」
//! （`run_retry_loop` / `run_attempt` / `handle_failed_attempt`）。本文件同时锁两层：
//!
//! 1. **结构层**（`execute_is_a_thin_orchestrator_with_named_split_helpers`）：
//!    `execute` 必须降为薄编排骨架、单跳执行面必须已搬出、三个 G-87 符号
//!    （`run_chunk_via_bridge` / `run_cpu_chunked` / `run_cpu_via_bridge`）必须**仍定义
//!    在 `driver.rs`**（G-87 按符号定义核验，不是行号）。拆分前该用例**红**（`execute`
//!    148 行 > 阈值、三个辅助函数不存在），拆分后转绿。
//! 2. **行为层**（其余用例）：同一输入在拆分前后必须产出**逐项相同**的
//!    `WorkflowOutput` / 审计事件序列 / 熔断窗口 `record` 次数与顺序 / 取消语义 /
//!    错误映射。覆盖四类：正常路径、边界（空 DAG / 单节点 / 分块开启）、异常
//!    （取消 / 瞬态失败 / 永久失败 / 熔断窗口 / 重试预算耗尽）。
//!
//! # 观测面（同源三通道）
//! - `run_report()`（L5 固有方法）——每节点 `state` / `attempts` / `error` / `error_code`
//!   / `duration_ms` / `permit_wait_ms` / `limiter_wait_ms` / `output_digest`；
//! - `workflow_node_audit` 表按 `seq` 升序 —— 事件**序列**（含 `output_digest` / `error`
//!   / `error_code` 三列）；
//! - `telemetry()` —— `nodes_finished{kind,state}` / `breaker_rejections` /
//!   `retry_budget_exhausted`。
//!
//! # 纪律
//! 本文件**零** `unwrap` / `expect` 调用（`check_lint_ratchet.py` V2 覆盖 `tests/`），
//! 一律 `-> TestResult` + `?`；**零** lint 豁免属性。
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_contracts::workflow_contract::{
    BoxFuture, DagId, DagSpec, NodeId, NodeSpec, ResourceBudget, ResourceClass, RetryPolicy,
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowNodeState, WorkflowOutput, WorkflowPort,
    WorkflowRunId, WorkflowRunState, WorkflowSubmission, WorkflowTask,
};
use nexus_contracts::TaskPriority;
use repo_wiki::workflow::breaker::BreakerPolicy;
use repo_wiki::workflow::chunked::{ChunkedCpuTask, CHUNKED_HANDLER_MISSING_PREFIX};
use repo_wiki::workflow::state::NodeReport;
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

// ───────────────────────── 结构层护栏（拆分前红） ─────────────────────────

/// 按 `audit_fnlen.py` 同款口径（`fn` 关键字所在行 → 花括号配平的收尾行）量函数行数。
fn fn_lines(source: &str, name: &str) -> TestResult<usize> {
    let needle = format!("fn {name}(");
    let start = source
        .find(&needle)
        .ok_or_else(|| format!("driver.rs 中未找到 `fn {name}(`"))?;
    let open = source[start..]
        .find('{')
        .ok_or_else(|| format!("`fn {name}` 没有函数体"))?
        + start;
    let mut depth = 0usize;
    let mut close = None;
    let mut in_line_comment = false;
    let mut in_string = false;
    let mut chars = source[open..].char_indices().peekable();
    while let Some((offset, ch)) = chars.next() {
        if in_line_comment {
            if ch == '\n' {
                in_line_comment = false;
            }
            continue;
        }
        if in_string {
            if ch == '\\' {
                chars.next();
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '/' if chars.peek().map(|(_, next)| *next) == Some('/') => {
                in_line_comment = true;
                chars.next();
            }
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(open + offset);
                    break;
                }
            }
            _ => {}
        }
    }
    let close = close.ok_or_else(|| format!("`fn {name}` 花括号不配平"))?;
    let start_line = source[..start].matches('\n').count() + 1;
    let end_line = source[..close].matches('\n').count() + 1;
    Ok(end_line - start_line + 1)
}

fn driver_source() -> TestResult<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/workflow/driver.rs");
    Ok(std::fs::read_to_string(path)?)
}

/// 拆分后 `execute` 必须是薄编排骨架，单跳执行面必须已搬出，且三个 G-87 符号
/// 必须仍定义在 `driver.rs`（**按符号定义核验**，不是行号）。
#[test]
fn execute_is_a_thin_orchestrator_with_named_split_helpers() -> TestResult {
    let source = driver_source()?;

    for symbol in [
        "run_chunk_via_bridge",
        "run_cpu_chunked",
        "run_cpu_via_bridge",
    ] {
        assert!(
            source.contains(&format!("async fn {symbol}(")),
            "G-87 符号 `{symbol}` 必须仍定义在 driver.rs（不得移出、不得改名）"
        );
    }

    for helper in ["run_retry_loop", "run_attempt", "handle_failed_attempt"] {
        assert!(
            source.contains(&format!("async fn {helper}(")),
            "纯抽取辅助函数 `{helper}` 必须存在"
        );
    }

    let execute_lines = fn_lines(&source, "execute")?;
    assert!(
        execute_lines <= 72,
        "execute 必须降为薄编排骨架（实测 {execute_lines} 行；拆分前 148 行）"
    );

    let needle = "fn execute(";
    let start = source
        .find(needle)
        .ok_or_else(|| "driver.rs 中未找到 `fn execute(`".to_string())?;
    let body = &source[start..];
    let body_end = body
        .find("fn commit(")
        .ok_or_else(|| "driver.rs 中未找到 `fn commit(`".to_string())?;
    let execute_region = &body[..body_end];
    assert!(
        !execute_region.contains("run_one_attempt("),
        "单跳执行面（`run_one_attempt`）必须已搬出 execute"
    );
    assert!(
        !execute_region.contains("tokio::time::sleep("),
        "退避等待必须已搬出 execute"
    );
    Ok(())
}

// ───────────────────────── 测试夹具 ─────────────────────────

/// 节点行为脚本 —— 按输入正文（= 节点名）键控，按声明顺序消费。
#[derive(Clone)]
enum Behavior {
    Ok,
    Fail(WorkflowError),
    /// 本跳**先置协作取消旗标**再返回给定错误（把「重试环顶部早退」变成确定性时序）。
    SetFlagThenFail(WorkflowError),
}

struct ScriptedTask {
    plan: Arc<Mutex<HashMap<String, Vec<Behavior>>>>,
    starts: Arc<Mutex<Vec<String>>>,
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
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&key)
            .and_then(|script| (!script.is_empty()).then(|| script.remove(0)));
        let starts = Arc::clone(&self.starts);
        Box::pin(async move {
            starts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(key.clone());
            match behavior {
                Some(Behavior::Ok) | None => Ok(WorkflowOutput {
                    output_digest: format!("digest-{key}"),
                    artifacts: Vec::new(),
                    metrics: Vec::new(),
                }),
                Some(Behavior::Fail(error)) => Err(error),
                Some(Behavior::SetFlagThenFail(error)) => {
                    context.cancelled.store(true, Ordering::Relaxed);
                    Err(error)
                }
            }
        })
    }
}

/// CPU 单闭包执行体（分块开启时**不得**被静默执行）。
struct PlainCpuTask {
    ran: Arc<AtomicUsize>,
}

impl WorkflowTask for PlainCpuTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_cpu(
        &self,
        input: &[u8],
        _context: &WorkflowContext,
    ) -> Result<WorkflowOutput, WorkflowError> {
        self.ran.fetch_add(1, Ordering::SeqCst);
        Ok(WorkflowOutput {
            output_digest: format!("plain-{}", String::from_utf8_lossy(input)),
            artifacts: Vec::new(),
            metrics: Vec::new(),
        })
    }
}

/// 脚本化分块执行体 —— 逐块计数 / `merge` 计数。
struct ScriptedChunked {
    executed: Arc<AtomicUsize>,
    merged: Arc<AtomicUsize>,
    stops_at: usize,
}

impl ChunkedCpuTask for ScriptedChunked {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_chunk(
        &self,
        _input: &[u8],
        chunk_index: usize,
        _chunk_size: usize,
        _context: &WorkflowContext,
    ) -> Result<Option<WorkflowOutput>, WorkflowError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        if chunk_index >= self.stops_at {
            return Ok(None);
        }
        Ok(Some(WorkflowOutput {
            output_digest: format!("chunk-{chunk_index}"),
            artifacts: vec![format!("ref://chunk-{chunk_index}")],
            metrics: vec![("chunk".to_string(), chunk_index as f64)],
        }))
    }

    fn merge(&self, parts: Vec<WorkflowOutput>) -> Result<WorkflowOutput, WorkflowError> {
        self.merged.fetch_add(1, Ordering::SeqCst);
        Ok(WorkflowOutput {
            output_digest: format!("merged-{}", parts.len()),
            artifacts: parts
                .iter()
                .flat_map(|part| part.artifacts.clone())
                .collect(),
            metrics: vec![("parts".to_string(), parts.len() as f64)],
        })
    }
}

fn node(id: &str, deps: Vec<&str>, resource: ResourceClass, max_attempts: u32) -> NodeSpec {
    NodeSpec {
        id: NodeId::new(id),
        kind: WorkflowKind::WikiSearch,
        dependencies: deps.into_iter().map(NodeId::new).collect(),
        priority: TaskPriority::Medium,
        resource,
        budget: ResourceBudget {
            max_items: 1_000,
            max_bytes: 64 * 1024,
            max_duration: Duration::from_secs(30),
        },
        retry: RetryPolicy {
            max_attempts,
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(2),
        },
        input_digest: format!("digest-{id}"),
    }
}

fn cpu_node(id: &str) -> NodeSpec {
    node(id, Vec::new(), ResourceClass::Cpu, 1)
}

fn submission(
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

fn cpu_submission(nodes: Vec<NodeSpec>, handler: Arc<dyn WorkflowTask>) -> WorkflowSubmission {
    let inputs: HashMap<NodeId, Vec<u8>> = nodes
        .iter()
        .map(|spec| (spec.id.clone(), spec.id.as_str().as_bytes().to_vec()))
        .collect();
    let mut handlers: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
    handlers.insert(WorkflowKind::WikiSearch, handler);
    WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new("split-chunked-dag"),
            nodes,
        },
        inputs,
        handlers,
    }
}

fn starts_recorder() -> Arc<Mutex<Vec<String>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn starts_of(starts: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    starts
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn count_starts(starts: &Arc<Mutex<Vec<String>>>, name: &str) -> usize {
    starts_of(starts)
        .iter()
        .filter(|key| key.as_str() == name)
        .count()
}

async fn wait_terminal(
    port: &WikiWorkflowPort,
    run_id: &WorkflowRunId,
) -> TestResult<WorkflowRunState> {
    for _ in 0..4_000 {
        let snapshot = port.snapshot(run_id.clone()).await?;
        if snapshot.state != WorkflowRunState::Running {
            return Ok(snapshot.state);
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    Err("运行未在 8s 内收敛".into())
}

/// 审计行 `(node_id, state, attempts, output_digest, error, error_code)`，按 `seq` 升序。
type AuditRow = (
    String,
    String,
    u32,
    Option<String>,
    Option<String>,
    Option<String>,
);

fn audit_rows(db_dir: &Path, run_id: &str) -> TestResult<Vec<AuditRow>> {
    let connection = rusqlite::Connection::open(db_dir.join("wiki.db"))?;
    let mut statement = connection.prepare(
        "SELECT node_id, state, attempts, output_digest, error, error_code
         FROM workflow_node_audit WHERE run_id = ?1 ORDER BY seq",
    )?;
    let rows = statement.query_map([run_id], |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
        ))
    })?;
    let collected: Result<Vec<AuditRow>, rusqlite::Error> = rows.collect();
    Ok(collected?)
}

fn node_report<'a>(
    report: &'a repo_wiki::workflow::state::RunReport,
    name: &str,
) -> &'a NodeReport {
    let found = report
        .nodes
        .iter()
        .find(|node| node.node_id.as_str() == name);
    match found {
        Some(node) => node,
        None => panic!("节点 {name} 必须在报告中"),
    }
}

fn node_finished(port: &WikiWorkflowPort, kind: &str, state: &str) -> u64 {
    port.telemetry()
        .nodes_finished
        .get_or_create(&[("kind".into(), kind.into()), ("state".into(), state.into())])
        .get()
}

fn policy(
    window: usize,
    min_samples: u32,
    ratio: f64,
    cooldown: Duration,
) -> TestResult<BreakerPolicy> {
    Ok(BreakerPolicy::new(window, min_samples, ratio, cooldown)?)
}

// ───────────────────────── 正常路径 ─────────────────────────

/// 两节点链（a → b）全成功：`WorkflowOutput` / 审计序列 / 报告字段逐项钉死。
#[tokio::test]
async fn success_path_keeps_output_digest_and_audit_sequence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(
        &dir.path().join("wiki.db"),
        WorkflowPortConfig {
            max_parallel: 1,
            ..WorkflowPortConfig::default()
        },
    )?;
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            "split-success",
            vec![
                node("a", Vec::new(), ResourceClass::DbRead, 1),
                node("b", vec!["a"], ResourceClass::DbRead, 1),
            ],
            vec![("a", vec![Behavior::Ok]), ("b", vec![Behavior::Ok])],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Succeeded
    );
    assert_eq!(starts_of(&starts), vec!["a".to_string(), "b".to_string()]);

    let report = port.run_report(run_id.clone()).await?;
    assert_eq!(report.state, WorkflowRunState::Succeeded);
    assert_eq!((report.total, report.succeeded, report.failed), (2, 2, 0));
    assert_eq!((report.skipped, report.cancelled), (0, 0));
    for (name, digest) in [("a", "digest-a"), ("b", "digest-b")] {
        let node = node_report(&report, name);
        assert_eq!(node.state, WorkflowNodeState::Succeeded, "{name}");
        assert_eq!(node.attempts, 1, "{name}");
        assert_eq!(node.error, None, "{name}");
        assert_eq!(node.error_code, None, "{name}");
        assert_eq!(node.output_digest.as_deref(), Some(digest), "{name}");
        assert!(
            node.duration_ms.is_some(),
            "{name} 成功跳必须写 duration_ms"
        );
        assert!(
            node.permit_wait_ms.is_some(),
            "{name} 必须有 permit 等待样本"
        );
        assert!(
            node.limiter_wait_ms.is_some(),
            "{name} 必须有 limiter 等待样本"
        );
    }

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), run_id.as_str())?;
    assert_eq!(rows.len(), 2, "恰好两行节点终态审计: {rows:?}");
    assert_eq!(rows[0].0, "a");
    assert_eq!(rows[0].1, "succeeded");
    assert_eq!(rows[0].2, 1);
    assert_eq!(rows[0].3.as_deref(), Some("digest-a"));
    assert_eq!(rows[0].4, None, "成功行不得带错误文案");
    assert_eq!(rows[0].5, None, "成功行 error_code 必须为 NULL");
    assert_eq!(rows[1].0, "b");
    assert_eq!(rows[1].1, "succeeded");
    assert_eq!(rows[1].3.as_deref(), Some("digest-b"));

    assert_eq!(node_finished(&port, "wiki_search", "succeeded"), 2);
    assert_eq!(node_finished(&port, "wiki_search", "failed"), 0);
    Ok(())
}

// ───────────────────────── 边界：单节点 / 空 DAG ─────────────────────────

#[tokio::test]
async fn single_node_dag_keeps_one_terminal_audit_row() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())?;
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            "split-single",
            vec![node("solo", Vec::new(), ResourceClass::DbRead, 1)],
            vec![("solo", vec![Behavior::Ok])],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Succeeded
    );
    assert_eq!(count_starts(&starts, "solo"), 1);

    let report = port.run_report(run_id.clone()).await?;
    assert_eq!(report.total, 1);
    assert_eq!(report.succeeded, 1);
    assert_eq!(
        node_report(&report, "solo").output_digest.as_deref(),
        Some("digest-solo")
    );

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), run_id.as_str())?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1, "succeeded");
    Ok(())
}

/// 空 DAG：零节点提交必须照常受理并收敛为 `Succeeded`（零节点终态行）。
#[tokio::test]
async fn empty_dag_is_accepted_and_converges_without_node_rows() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())?;
    let starts = starts_recorder();

    let run_id = port
        .submit(submission("split-empty", Vec::new(), Vec::new(), &starts))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Succeeded
    );
    assert!(starts_of(&starts).is_empty(), "空 DAG 不得启动任何 handler");

    let report = port.run_report(run_id.clone()).await?;
    assert_eq!(report.total, 0);
    assert!(report.nodes.is_empty());
    assert_eq!(
        (
            report.succeeded,
            report.failed,
            report.skipped,
            report.cancelled
        ),
        (0, 0, 0, 0)
    );

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), run_id.as_str())?;
    assert!(rows.is_empty(), "空 DAG 不得产生节点终态行: {rows:?}");
    Ok(())
}

// ───────────────────────── 边界：分块开启 ─────────────────────────

/// `cpu_chunk_size > 0` + 已注册：多块全执行、`merge` 一次、产出 digest 来自 `merge`。
#[tokio::test]
async fn chunked_enabled_runs_every_chunk_and_merges_once() -> TestResult {
    let executed = Arc::new(AtomicUsize::new(0));
    let merged = Arc::new(AtomicUsize::new(0));
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 1,
        ..WorkflowPortConfig::default()
    });
    port.register_chunked_cpu_handler(Arc::new(ScriptedChunked {
        executed: Arc::clone(&executed),
        merged: Arc::clone(&merged),
        stops_at: 3,
    }))?;

    let run_id = port
        .submit(cpu_submission(
            vec![cpu_node("a")],
            Arc::new(PlainCpuTask {
                ran: Arc::new(AtomicUsize::new(0)),
            }),
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Succeeded
    );
    assert_eq!(
        executed.load(Ordering::SeqCst),
        4,
        "3 个产出块 + 1 个终止块"
    );
    assert_eq!(merged.load(Ordering::SeqCst), 1, "merge 必须恰好一次");

    let report = port.run_report(run_id).await?;
    let node = node_report(&report, "a");
    assert_eq!(node.state, WorkflowNodeState::Succeeded);
    assert_eq!(node.output_digest.as_deref(), Some("merged-3"));
    Ok(())
}

/// `cpu_chunk_size > 0` + 未注册：fail-closed 拒绝，单闭包路径**不得**被静默执行。
#[tokio::test]
async fn chunked_enabled_without_handler_is_rejected_not_downgraded() -> TestResult {
    let ran = Arc::new(AtomicUsize::new(0));
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        cpu_chunk_size: 4,
        ..WorkflowPortConfig::default()
    });

    let run_id = port
        .submit(cpu_submission(
            vec![cpu_node("a")],
            Arc::new(PlainCpuTask {
                ran: Arc::clone(&ran),
            }),
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Failed
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "fail-closed 拒绝时单闭包不得执行"
    );

    let report = port.run_report(run_id).await?;
    let node = node_report(&report, "a");
    assert_eq!(node.state, WorkflowNodeState::Failed);
    let error = match node.error.as_deref() {
        Some(error) => error,
        None => panic!("失败节点必须带错误面"),
    };
    let payload = error.strip_prefix("permanent failure: ").unwrap_or(error);
    assert!(
        payload.starts_with(CHUNKED_HANDLER_MISSING_PREFIX),
        "错误载荷必须以稳定前缀开头: {error}"
    );
    Ok(())
}

// ───────────────────────── 异常：取消语义 ─────────────────────────

/// handler 自报 `Err(Cancelled)` ⇒ 节点/运行终态 `Cancelled`、恰好一条 `cancelled` 行、
/// 无 `failed` 遥测、**不消耗** run 级重试预算。
#[tokio::test]
async fn self_reported_cancel_keeps_cancelled_terminal_and_budget() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(
        &dir.path().join("wiki.db"),
        WorkflowPortConfig {
            max_retry_budget: 1,
            ..WorkflowPortConfig::default()
        },
    )?;
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            "split-cancel",
            vec![node("c", Vec::new(), ResourceClass::DbRead, 5)],
            vec![("c", vec![Behavior::Fail(WorkflowError::Cancelled)])],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Cancelled
    );
    assert_eq!(count_starts(&starts, "c"), 1, "取消必须立即终态");

    let report = port.run_report(run_id.clone()).await?;
    let node = node_report(&report, "c");
    assert_eq!(node.state, WorkflowNodeState::Cancelled);
    assert_eq!(node.error, None, "取消行不得带错误文案");
    assert_eq!(node.error_code, None);
    assert_eq!(node.output_digest, None);
    assert_eq!(
        port.telemetry().retry_budget_exhausted.get(),
        0,
        "取消路径不得递增 retry_budget_exhausted"
    );

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), run_id.as_str())?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1, "cancelled");
    assert_eq!(rows[0].2, 1);
    assert_eq!(rows[0].4, None);
    assert_eq!(rows[0].5, None);
    assert_eq!(node_finished(&port, "wiki_search", "cancelled"), 1);
    assert_eq!(node_finished(&port, "wiki_search", "failed"), 0);
    Ok(())
}

/// 重试环顶部早退：第 1 跳置协作旗标 ⇒ 第 2 跳在环顶早退，审计序列恒为
/// `["retry_wait", "cancelled"]`（末行不得滞留 `retry_wait`）。
#[tokio::test]
async fn retry_loop_top_early_exit_keeps_row_sequence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())?;
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            "split-cancel-top",
            vec![node("r", Vec::new(), ResourceClass::DbRead, 2)],
            vec![(
                "r",
                vec![Behavior::SetFlagThenFail(WorkflowError::Transient(
                    "lock busy".into(),
                ))],
            )],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Cancelled
    );
    assert_eq!(count_starts(&starts, "r"), 1, "第 2 跳必须在重试环顶部早退");

    let report = port.run_report(run_id.clone()).await?;
    assert_eq!(
        node_report(&report, "r").state,
        WorkflowNodeState::Cancelled
    );

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), run_id.as_str())?;
    let states: Vec<&str> = rows.iter().map(|row| row.1.as_str()).collect();
    assert_eq!(states, vec!["retry_wait", "cancelled"], "{rows:?}");
    Ok(())
}

// ───────────────────────── 异常：瞬态 / 永久失败 ─────────────────────────

/// `Transient` 重试到耗尽：两跳 + `["retry_wait", "failed"]` + 错误文案逐字不变。
#[tokio::test]
async fn transient_failure_keeps_retry_wait_then_failed_rows() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())?;
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            "split-transient",
            vec![node("t", Vec::new(), ResourceClass::DbRead, 2)],
            vec![(
                "t",
                vec![
                    Behavior::Fail(WorkflowError::Transient("lock busy".into())),
                    Behavior::Fail(WorkflowError::Transient("lock busy".into())),
                ],
            )],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Failed
    );
    assert_eq!(count_starts(&starts, "t"), 2, "max_attempts = 2 ⇒ 两跳");

    let report = port.run_report(run_id.clone()).await?;
    let node = node_report(&report, "t");
    assert_eq!(node.state, WorkflowNodeState::Failed);
    assert_eq!(node.attempts, 2);
    assert_eq!(
        node.error.as_deref(),
        Some("transient failure: lock busy"),
        "错误映射文案必须逐字不变"
    );
    assert_eq!(
        node.error_code, None,
        "handler 直接构造的 WorkflowError 无稳定码"
    );

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), run_id.as_str())?;
    let states: Vec<&str> = rows.iter().map(|row| row.1.as_str()).collect();
    assert_eq!(states, vec!["retry_wait", "failed"], "{rows:?}");
    assert_eq!(rows[0].2, 1);
    assert_eq!(rows[1].2, 2);
    assert_eq!(rows[1].4.as_deref(), Some("transient failure: lock busy"));
    assert_eq!(node_finished(&port, "wiki_search", "failed"), 1);
    Ok(())
}

/// `Permanent` 不重试：一跳 + 单行 `failed` + 错误文案逐字不变。
#[tokio::test]
async fn permanent_failure_keeps_single_failed_row() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(&dir.path().join("wiki.db"), WorkflowPortConfig::default())?;
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            "split-permanent",
            vec![node("p", Vec::new(), ResourceClass::DbRead, 3)],
            vec![(
                "p",
                vec![Behavior::Fail(WorkflowError::Permanent("语义错误".into()))],
            )],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Failed
    );
    assert_eq!(count_starts(&starts, "p"), 1, "Permanent 不得进重试");

    let report = port.run_report(run_id.clone()).await?;
    assert_eq!(
        node_report(&report, "p").error.as_deref(),
        Some("permanent failure: 语义错误")
    );

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), run_id.as_str())?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1, "failed");
    assert_eq!(rows[0].2, 1);
    assert_eq!(rows[0].4.as_deref(), Some("permanent failure: 语义错误"));
    Ok(())
}

/// run 级重试预算耗尽：第 2 跳判定先于记账 ⇒ 记 `failed`（不得滞留 `retry_wait`）。
#[tokio::test]
async fn retry_budget_exhaustion_keeps_failed_row_and_counter() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(
        &dir.path().join("wiki.db"),
        WorkflowPortConfig {
            max_retry_budget: 1,
            ..WorkflowPortConfig::default()
        },
    )?;
    let starts = starts_recorder();

    let run_id = port
        .submit(submission(
            "split-budget",
            vec![node("b", Vec::new(), ResourceClass::DbRead, 5)],
            vec![(
                "b",
                vec![
                    Behavior::Fail(WorkflowError::Transient("lock busy".into())),
                    Behavior::Fail(WorkflowError::Transient("lock busy".into())),
                    Behavior::Ok,
                ],
            )],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &run_id).await?,
        WorkflowRunState::Failed
    );
    assert_eq!(count_starts(&starts, "b"), 2, "预算 1 ⇒ 只放行 1 次重试");
    assert_eq!(port.telemetry().retry_budget_exhausted.get(), 1);

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), run_id.as_str())?;
    let states: Vec<&str> = rows.iter().map(|row| row.1.as_str()).collect();
    assert_eq!(states, vec!["retry_wait", "failed"], "{rows:?}");
    assert_eq!(rows[1].4.as_deref(), Some("retry budget exhausted"));
    Ok(())
}

// ───────────────────────── 异常：熔断窗口（record 次数与顺序） ─────────────────────────

/// 两次真失败 ⇒ `record(class, false)` ×2 ⇒ 窗口 `2/2` ⇒ 后续同 class 节点被拒
/// （**先于资源门**：被拒节点无 permit 等待样本）。
#[tokio::test]
async fn breaker_window_records_two_failures_then_rejects_before_gates() -> TestResult {
    let dir = tempfile::tempdir()?;
    let port = WikiWorkflowPort::open(
        &dir.path().join("wiki.db"),
        WorkflowPortConfig {
            max_parallel: 1,
            breaker: Some(policy(4, 2, 0.9, Duration::from_secs(60))?),
            ..WorkflowPortConfig::default()
        },
    )?;
    let starts = starts_recorder();

    for (dag, name) in [("trip-1", "io1"), ("trip-2", "io2")] {
        let run_id = port
            .submit(submission(
                dag,
                vec![node(name, Vec::new(), ResourceClass::Io, 1)],
                vec![(
                    name,
                    vec![Behavior::Fail(WorkflowError::Permanent("down".into()))],
                )],
                &starts,
            ))
            .await?;
        assert_eq!(
            wait_terminal(&port, &run_id).await?,
            WorkflowRunState::Failed
        );
    }
    assert_eq!(port.telemetry().breaker_rejections.get(), 0);

    let rejected_id = port
        .submit(submission(
            "rejected",
            vec![node("io3", Vec::new(), ResourceClass::Io, 1)],
            vec![("io3", vec![Behavior::Ok])],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &rejected_id).await?,
        WorkflowRunState::Failed
    );
    assert_eq!(count_starts(&starts, "io3"), 0, "被拒节点不得执行 handler");
    assert_eq!(port.telemetry().breaker_rejections.get(), 1);

    let report = port.run_report(rejected_id.clone()).await?;
    let node = node_report(&report, "io3");
    assert_eq!(node.state, WorkflowNodeState::Failed);
    assert_eq!(node.attempts, 0, "熔断判定发生在任何尝试之前");
    assert_eq!(node.permit_wait_ms, None, "熔断判定必须先于资源门");
    assert_eq!(node.limiter_wait_ms, None);
    assert!(
        node.error
            .as_deref()
            .is_some_and(|error| error.contains("breaker open")),
        "被拒节点错误面必须含稳定前缀: {:?}",
        node.error
    );

    port.flush_audit().await?;
    let rows = audit_rows(dir.path(), rejected_id.as_str())?;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].1, "failed");
    assert_eq!(rows[0].2, 0);
    assert_eq!(rows[0].5, None, "适配层合成失败无稳定码");
    Ok(())
}

/// 取消**不入窗**（`record` 零调用）：1 次取消 + 1 次真失败 ⇒ 样本数 1 < `min_samples`
/// ⇒ 不熔断；若取消被误记为失败，窗口会是 `2/2` 并拒绝后续节点。
#[tokio::test]
async fn cancel_does_not_enter_the_breaker_window() -> TestResult {
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_parallel: 1,
        breaker: Some(policy(4, 2, 0.9, Duration::from_secs(60))?),
        ..WorkflowPortConfig::default()
    });
    let starts = starts_recorder();

    let cancelled_id = port
        .submit(submission(
            "cancel-sample",
            vec![node("c1", Vec::new(), ResourceClass::Io, 1)],
            vec![("c1", vec![Behavior::Fail(WorkflowError::Cancelled)])],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &cancelled_id).await?,
        WorkflowRunState::Cancelled
    );

    let failed_id = port
        .submit(submission(
            "failure-sample",
            vec![node("f1", Vec::new(), ResourceClass::Io, 1)],
            vec![(
                "f1",
                vec![Behavior::Fail(WorkflowError::Permanent("down".into()))],
            )],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &failed_id).await?,
        WorkflowRunState::Failed
    );

    let healthy_id = port
        .submit(submission(
            "healthy-after",
            vec![node("ok1", Vec::new(), ResourceClass::Io, 1)],
            vec![("ok1", vec![Behavior::Ok])],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &healthy_id).await?,
        WorkflowRunState::Succeeded,
        "取消不入窗 ⇒ 窗口样本不足 ⇒ 不得拒绝健康节点"
    );
    assert_eq!(count_starts(&starts, "ok1"), 1);
    assert_eq!(port.telemetry().breaker_rejections.get(), 0);
    Ok(())
}

/// 成功样本入窗（`record(class, true)`）：1 成功 + 1 失败 ⇒ 失败率 0.5 < 0.9 ⇒ 不熔断。
#[tokio::test]
async fn success_sample_enters_the_window_as_a_non_failure() -> TestResult {
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig {
        max_parallel: 1,
        breaker: Some(policy(4, 2, 0.9, Duration::from_secs(60))?),
        ..WorkflowPortConfig::default()
    });
    let starts = starts_recorder();

    let success_id = port
        .submit(submission(
            "success-sample",
            vec![node("s1", Vec::new(), ResourceClass::Io, 1)],
            vec![("s1", vec![Behavior::Ok])],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &success_id).await?,
        WorkflowRunState::Succeeded
    );

    let failed_id = port
        .submit(submission(
            "failure-sample",
            vec![node("f1", Vec::new(), ResourceClass::Io, 1)],
            vec![(
                "f1",
                vec![Behavior::Fail(WorkflowError::Permanent("down".into()))],
            )],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &failed_id).await?,
        WorkflowRunState::Failed
    );

    let next_id = port
        .submit(submission(
            "next-healthy",
            vec![node("s2", Vec::new(), ResourceClass::Io, 1)],
            vec![("s2", vec![Behavior::Ok])],
            &starts,
        ))
        .await?;
    assert_eq!(
        wait_terminal(&port, &next_id).await?,
        WorkflowRunState::Succeeded
    );
    assert_eq!(port.telemetry().breaker_rejections.get(), 0);
    Ok(())
}
