//! 主题八：调度 span 字段契约 —— `submit` / `execute` / `commit` 三个 span 的
//! **运行时**字段断言（checklist C7）。
//!
//! # WHY 归本套件而非独立 target
//! ① 本套件已是 L5 契约面的单一入口，新增独立 target 会改变既有 target 基线；
//! ② span 字段是「调度内核 ↔ L5 适配层」之间的可观测契约，与本套件其余主题同族；
//! ③ 捕获层必须是**进程级**全局默认订阅器 —— 驱动任务由 `tokio::spawn` 拉起，
//!    可能落到别的线程，线程局部订阅器看不到它；`OnceLock` 保证整个二进制只装一次。
//!
//! # 捕获层为何不依赖 `tracing-subscriber`
//! `tracing-subscriber` **不是** `repo-wiki` 的 dev-dependency，且本波次禁止改
//! `Cargo.toml`。`tracing` 是本 crate 的**生产依赖**，`Subscriber` / `Dispatch` /
//! `span::{Attributes, Id, Record}` / `field::{Field, Visit}` 全部由它再导出，
//! 故手写一个最小订阅器即可，**零新增依赖**。
//!
//! # 字段口径（为什么「出现在捕获表里」= 「已被 record、不是 Empty」）
//! `tracing::field::Empty` 的 `Value::record` 是空实现，`new_span` 阶段的访问器
//! **看不到** `Empty` 字段；它们只在后续 `Span::record` 触发 `Subscriber::record`
//! 时才出现。故「字段出现在捕获表里」本身就是「已被动态 record」的机器可判定证据。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use nexus_contracts::workflow_contract::{ResourceClass, WorkflowPort, WorkflowRunState};
use repo_wiki::workflow::{WikiWorkflowPort, WorkflowPortConfig};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

use crate::support::{node, starts_recorder, submission, wait_terminal, Behavior};

/// 一次 span 的捕获快照（建 span 的静态字段 + 后续 `record` 的动态字段合并）。
#[derive(Debug, Clone)]
struct CapturedSpan {
    id: u64,
    name: &'static str,
    fields: HashMap<&'static str, String>,
}

/// 字段访问器 —— 把每个被访问到的字段落成 `name -> 文本`。
#[derive(Default)]
struct FieldVisitor {
    fields: HashMap<&'static str, String>,
}

impl Visit for FieldVisitor {
    /// `Span::record("run_id", &str)` 走本方法：原样存文本（默认实现会给字符串加引号）。
    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields.insert(field.name(), value.to_string());
    }

    /// `attempt` / `permit_wait_ms` 均为 `u64`/`u32` 数值字段。
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields.insert(field.name(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.fields.insert(field.name(), format!("{value:?}"));
    }
}

/// 最小 span 捕获订阅器（只实现 `Subscriber` 的必选方法，零新增依赖）。
struct SpanRecorder {
    spans: Arc<Mutex<Vec<CapturedSpan>>>,
    next_id: AtomicU64,
}

impl Subscriber for SpanRecorder {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        let mut visitor = FieldVisitor::default();
        attrs.record(&mut visitor);
        // span ID 必须 > 0（`Id::from_u64` 对 0 会 panic），故从 1 起编。
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.spans.lock().expect("span 记录锁").push(CapturedSpan {
            id,
            name: attrs.metadata().name(),
            fields: visitor.fields,
        });
        Id::from_u64(id)
    }

    fn record(&self, span: &Id, values: &Record<'_>) {
        let mut visitor = FieldVisitor::default();
        values.record(&mut visitor);
        let mut spans = self.spans.lock().expect("span 记录锁");
        if let Some(captured) = spans.iter_mut().find(|item| item.id == span.into_u64()) {
            captured.fields.extend(visitor.fields);
        }
    }

    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, _event: &Event<'_>) {}

    fn enter(&self, _span: &Id) {}

    fn exit(&self, _span: &Id) {}
}

/// 进程级捕获面（全局默认订阅器整个进程只能装一次 ⇒ `OnceLock` 收口）。
fn recorder() -> &'static Arc<Mutex<Vec<CapturedSpan>>> {
    static SPANS: OnceLock<Arc<Mutex<Vec<CapturedSpan>>>> = OnceLock::new();
    SPANS.get_or_init(|| {
        let spans = Arc::new(Mutex::new(Vec::new()));
        let subscriber = SpanRecorder {
            spans: Arc::clone(&spans),
            next_id: AtomicU64::new(0),
        };
        // 已被别处装过则返回 Err：此时本模块的捕获面收不到任何 span，
        // 下面的断言必然失败 —— 显式 panic 比静默通过更诚实。
        tracing::dispatcher::set_global_default(tracing::Dispatch::new(subscriber))
            .expect("全局默认订阅器必须由本模块首次安装");
        spans
    })
}

/// `submit` / `execute` / `commit` 三个 span 的字段契约。
///
/// - `wiki_workflow_submit`（运行级）：`dag_id` + `run_id`，且**非空**；
/// - `wiki_workflow_node`（节点级）：`run_id` / `node_id` / `kind` / `resource` /
///   `attempt` / `permit_wait_ms`，后两者声明为 `Empty`，**必须已被 record**；
/// - `wiki_workflow_commit`（同步回调）：`run_id` / `node_id` / `kind` /
///   `resource` / `attempt`。
#[tokio::test]
async fn submit_node_and_commit_spans_carry_their_contract_fields() {
    let spans = recorder();
    spans.lock().expect("span 记录锁").clear();

    let starts = starts_recorder();
    let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
    let node_id = "span-probe";
    let run_id = port
        .submit(submission(
            "span-dag",
            vec![node(
                node_id,
                &[],
                ResourceClass::DbRead,
                1,
                Duration::from_secs(30),
            )],
            vec![(node_id, vec![Behavior::Ok])],
            &starts,
        ))
        .await
        .expect("submit 受理");
    assert_eq!(
        wait_terminal(&port, run_id.clone()).await,
        WorkflowRunState::Succeeded,
        "单节点 DAG 必须成功，否则 span 字段没有完整生命周期可断言"
    );

    let captured = spans.lock().expect("span 记录锁").clone();

    // —— submit：运行级，只有 dag_id / run_id（运行级本就没有节点上下文）——
    // 按 `dag_id` 过滤：本二进制内并行用例也会产生同名 span。
    let submit_span = captured
        .iter()
        .find(|item| {
            item.name == "wiki_workflow_submit"
                && item.fields.get("dag_id").map(String::as_str) == Some("span-dag")
        })
        .expect("本次提交的 wiki_workflow_submit span 必须存在");
    let dag_id = submit_span
        .fields
        .get("dag_id")
        .map(String::as_str)
        .expect("submit span 必须含 dag_id");
    assert!(!dag_id.is_empty(), "submit span 的 dag_id 必须非空");
    assert_eq!(
        dag_id, "span-dag",
        "submit span 的 dag_id 必须是受理的 DAG 标识"
    );
    let submit_run_id = submit_span
        .fields
        .get("run_id")
        .map(String::as_str)
        .expect("submit span 必须含 run_id（声明为 Empty ⇒ 必须已被 record）");
    assert!(!submit_run_id.is_empty(), "submit span 的 run_id 必须非空");
    assert_eq!(
        submit_run_id,
        run_id.as_str(),
        "submit span 的 run_id 必须等于受理返回的 run_id"
    );

    // —— execute：节点级，六个字段齐备 ——
    let node_span = captured
        .iter()
        .find(|item| {
            item.name == "wiki_workflow_node"
                && item.fields.get("node_id").map(String::as_str) == Some(node_id)
        })
        .expect("本节点的 wiki_workflow_node span 必须存在");
    for field in [
        "run_id",
        "node_id",
        "kind",
        "resource",
        "attempt",
        "permit_wait_ms",
    ] {
        assert!(
            node_span.fields.contains_key(field),
            "node span 缺字段 {field}（Empty 字段只有在被 record 之后才会出现在捕获表里）"
        );
    }
    assert_eq!(
        node_span.fields.get("run_id").map(String::as_str),
        Some(run_id.as_str()),
        "node span 的 run_id 必须与受理返回的 run_id 同源"
    );
    let attempt: u64 = node_span.fields["attempt"]
        .parse()
        .expect("attempt 必须可解析为 u64");
    assert!(
        attempt >= 1,
        "attempt 必须是已消耗的尝试序号（≥1）: {attempt}"
    );
    let permit_wait_ms: u64 = node_span.fields["permit_wait_ms"]
        .parse()
        .expect("permit_wait_ms 必须可解析为 u64");
    assert!(
        permit_wait_ms < 60_000,
        "permit_wait_ms 必须是合理值（默认配置下接近 0）: {permit_wait_ms}"
    );

    // —— commit：同步回调，五个字段齐备 ——
    let commit_span = captured
        .iter()
        .find(|item| {
            item.name == "wiki_workflow_commit"
                && item.fields.get("node_id").map(String::as_str) == Some(node_id)
        })
        .expect("本节点的 wiki_workflow_commit span 必须存在");
    for field in ["run_id", "node_id", "kind", "resource", "attempt"] {
        assert!(
            commit_span.fields.contains_key(field),
            "commit span 缺字段 {field}"
        );
    }
    assert_eq!(
        commit_span.fields.get("run_id").map(String::as_str),
        Some(run_id.as_str()),
        "commit span 的 run_id 必须与受理返回的 run_id 同源"
    );
    let attempt_text = attempt.to_string();
    assert_eq!(
        commit_span.fields.get("attempt").map(String::as_str),
        Some(attempt_text.as_str()),
        "commit span 的 attempt 必须与 node span 记录的是同一次尝试"
    );
}
