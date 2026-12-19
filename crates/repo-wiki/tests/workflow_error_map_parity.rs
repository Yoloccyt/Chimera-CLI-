//! 新旧映射对照表 —— `wiki_error_to_workflow` 零行为变更证明（W-V7 P3）
//!
//! # 锁什么
//! 本波次把 `WikiError → WorkflowError` 的映射从 `workflow/handler.rs` 的私有
//! 函数搬到集中入口 [`repo_wiki::workflow::error_map::wiki_error_to_workflow`]。
//! 搬运**不允许改变任何可观察语义**：
//! 1. [`legacy_wiki_workflow_error`] 是改动前实现的**逐字副本**（oracle）；
//! 2. [`expected_tag`] 是**无通配臂** `match` —— 新增变体即编译失败，强制补对照行；
//! 3. 每个变体同时断言「显式期望信封类别」与「旧实现 ≡ 新实现」。
//!
//! # 文案规范化的唯一豁免
//! `WriteQueueFull` 走 [`RetryClass::Backpressure`]，经
//! `to_workflow_message` 后仍落 `Transient` **变体**（类别不变），仅在文案前
//! 加 `backpressure: ` 前缀以便与真瞬态区分。比对前统一剥离该前缀，
//! 除此以外 payload 必须逐字相等。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use nexus_contracts::spec::l5_error::RetryClass;
use nexus_contracts::workflow_contract::WorkflowError;
use repo_wiki::workflow::error_map::wiki_error_to_workflow;
use repo_wiki::WikiError;

/// 改动前 `workflow/handler.rs::wiki_workflow_error` 的逐字副本（oracle）。
///
/// WHY 保留副本而不是只写期望值：期望值是「我以为的旧行为」，副本是「真正的
/// 旧行为」；两者对拍才能证明搬运没有夹带语义变更。
fn legacy_wiki_workflow_error(error: WikiError) -> WorkflowError {
    match error {
        WikiError::InvalidInput(reason) => WorkflowError::InvalidInput(reason),
        WikiError::SearchInputTooLong { .. }
        | WikiError::SearchLimitExceeded { .. }
        | WikiError::EmbeddingDimensionMismatch { .. } => {
            WorkflowError::InvalidInput(error.to_string())
        }
        WikiError::SensitiveContent(reason) | WikiError::InvalidEmbedding { reason, .. } => {
            WorkflowError::Permanent(reason)
        }
        WikiError::TemporalStateRegression { .. }
        | WikiError::IdempotencyConflict(_)
        | WikiError::CorruptEntry { .. }
        | WikiError::Json1Unavailable { .. }
        | WikiError::EntryNotFound(_)
        | WikiError::AnchorDangling(_)
        | WikiError::SerializationError(_)
        | WikiError::SchemaMigration(_)
        | WikiError::CountOverflow { .. }
        | WikiError::WriteChannelClosed => WorkflowError::Permanent(error.to_string()),
        WikiError::WriteQueueFull { .. } => WorkflowError::Transient(error.to_string()),
        WikiError::HnswRebuildExhausted { .. } => WorkflowError::Permanent(error.to_string()),
        WikiError::DatabaseError(_)
        | WikiError::VectorIndexError(_)
        | WikiError::IoError(_)
        | WikiError::BlockingJoinError(_)
        | WikiError::EventBusError(_)
        | WikiError::WorkflowStorage(_) => WorkflowError::Transient(error.to_string()),
    }
}

/// 改动前信封类别（**无通配臂**）：新增变体漏登记即编译失败。
fn expected_tag(error: &WikiError) -> &'static str {
    match error {
        WikiError::InvalidInput(_) => "InvalidInput",
        WikiError::SearchInputTooLong { .. } => "InvalidInput",
        WikiError::SearchLimitExceeded { .. } => "InvalidInput",
        WikiError::EmbeddingDimensionMismatch { .. } => "InvalidInput",
        WikiError::SensitiveContent(_) => "Permanent",
        WikiError::InvalidEmbedding { .. } => "Permanent",
        WikiError::TemporalStateRegression { .. } => "Permanent",
        WikiError::IdempotencyConflict(_) => "Permanent",
        WikiError::CorruptEntry { .. } => "Permanent",
        WikiError::Json1Unavailable { .. } => "Permanent",
        WikiError::EntryNotFound(_) => "Permanent",
        WikiError::AnchorDangling(_) => "Permanent",
        WikiError::SerializationError(_) => "Permanent",
        WikiError::SchemaMigration(_) => "Permanent",
        WikiError::CountOverflow { .. } => "Permanent",
        WikiError::WriteChannelClosed => "Permanent",
        WikiError::HnswRebuildExhausted { .. } => "Permanent",
        WikiError::WriteQueueFull { .. } => "Transient",
        WikiError::DatabaseError(_) => "Transient",
        WikiError::VectorIndexError(_) => "Transient",
        WikiError::IoError(_) => "Transient",
        WikiError::BlockingJoinError(_) => "Transient",
        WikiError::EventBusError(_) => "Transient",
        WikiError::WorkflowStorage(_) => "Transient",
    }
}

fn tag(error: &WorkflowError) -> &'static str {
    match error {
        WorkflowError::InvalidInput(_) => "InvalidInput",
        WorkflowError::Cancelled => "Cancelled",
        WorkflowError::DeadlineExceeded => "DeadlineExceeded",
        WorkflowError::Transient(_) => "Transient",
        WorkflowError::Permanent(_) => "Permanent",
        WorkflowError::DependencyFailed(_) => "DependencyFailed",
    }
}

fn payload(error: &WorkflowError) -> String {
    match error {
        WorkflowError::InvalidInput(detail)
        | WorkflowError::Transient(detail)
        | WorkflowError::Permanent(detail)
        | WorkflowError::DependencyFailed(detail) => detail.clone(),
        WorkflowError::Cancelled | WorkflowError::DeadlineExceeded => String::new(),
    }
}

/// 剥离 `Backpressure` 派发引入的唯一文案前缀（变体类别不受影响）。
fn normalize(detail: String) -> String {
    detail
        .strip_prefix("backpressure: ")
        .map(str::to_string)
        .unwrap_or(detail)
}

/// 归一 `tokio::task::JoinError` 的 `task <id>` 片段。
///
/// WHY 只对 `BlockingJoinError` 生效：`JoinError` 的 `Display` 含
/// `task <id> panicked ...`，而 id 由 runtime 递增分配 —— 旧/新两侧各自
/// 构造一个样本必然拿到不同 id，属**夹具噪声**而非语义变更。不归一会让
/// 对照表恒假红；只对这一行归一则不削弱其余变体的逐字比对。
fn canonicalize_task_id(detail: String) -> String {
    let mut out = String::with_capacity(detail.len());
    let mut rest = detail.as_str();
    while let Some(pos) = rest.find("task ") {
        out.push_str(&rest[..pos + 5]);
        rest = &rest[pos + 5..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 {
            out.push('N');
            rest = &rest[digits..];
        }
    }
    out.push_str(rest);
    out
}

fn join_error() -> tokio::task::JoinError {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("测试 runtime");
    runtime.block_on(async {
        tokio::spawn(async { panic!("fixture: 制造 JoinError") })
            .await
            .expect_err("任务必须 panic 才能产出 JoinError")
    })
}

fn sqlite_failure(result_code: i32) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(result_code), None)
}

/// 样本行：变体标签 + 构造器（`WikiError` 未实现 `Clone`，需可重复构造）。
type Sample = (&'static str, fn() -> WikiError);

/// 每个变体一个构造器。
fn samples() -> Vec<Sample> {
    vec![
        ("InvalidInput", || WikiError::InvalidInput("bad".into())),
        ("IdempotencyConflict", || {
            WikiError::IdempotencyConflict("key".into())
        }),
        ("DatabaseError(busy)", || {
            WikiError::DatabaseError(sqlite_failure(5))
        }),
        ("DatabaseError(corrupt)", || {
            WikiError::DatabaseError(sqlite_failure(11))
        }),
        ("DatabaseError(non-sqlite)", || {
            WikiError::DatabaseError(rusqlite::Error::InvalidParameterName("bad".into()))
        }),
        ("SchemaMigration", || {
            WikiError::SchemaMigration("v9".into())
        }),
        ("CountOverflow", || WikiError::CountOverflow {
            count: i64::MAX,
        }),
        ("SensitiveContent", || {
            WikiError::SensitiveContent("private key".into())
        }),
        ("VectorIndexError", || {
            WikiError::VectorIndexError("dim mismatch".into())
        }),
        ("HnswRebuildExhausted", || WikiError::HnswRebuildExhausted {
            attempts: 4,
        }),
        ("EmbeddingDimensionMismatch", || {
            WikiError::EmbeddingDimensionMismatch {
                expected: 512,
                actual: 256,
            }
        }),
        ("InvalidEmbedding", || WikiError::InvalidEmbedding {
            entry_id: "e-1".into(),
            reason: "nan".into(),
        }),
        ("TemporalStateRegression", || {
            WikiError::TemporalStateRegression {
                entry_id: "e-1".into(),
            }
        }),
        ("Json1Unavailable", || WikiError::Json1Unavailable {
            reason: "no json1".into(),
        }),
        ("EntryNotFound", || WikiError::EntryNotFound("e-1".into())),
        ("AnchorDangling", || WikiError::AnchorDangling("a-1".into())),
        ("CorruptEntry", || WikiError::CorruptEntry {
            entry_id: "e-1".into(),
            reason: "bad blob".into(),
        }),
        ("SerializationError", || {
            WikiError::SerializationError("json".into())
        }),
        ("IoError", || {
            WikiError::IoError(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"))
        }),
        ("BlockingJoinError", || {
            WikiError::BlockingJoinError(join_error())
        }),
        ("WriteChannelClosed", || WikiError::WriteChannelClosed),
        ("WriteQueueFull", || WikiError::WriteQueueFull {
            capacity: 8,
        }),
        ("SearchInputTooLong", || WikiError::SearchInputTooLong {
            actual: 4097,
            max: 4096,
        }),
        ("SearchLimitExceeded", || WikiError::SearchLimitExceeded {
            actual: 1001,
            max: 1000,
        }),
        ("EventBusError", || {
            WikiError::EventBusError(event_bus::EventBusError::ChannelClosed)
        }),
        ("WorkflowStorage", || {
            WikiError::WorkflowStorage("audit db".into())
        }),
    ]
}

#[test]
fn centralized_map_is_variant_for_variant_identical_to_legacy() {
    let rows = samples();
    assert_eq!(
        rows.len(),
        26,
        "样本表行数漂移（含 DatabaseError 三条样本）"
    );
    for (label, make) in rows {
        let old = legacy_wiki_workflow_error(make());
        let new = wiki_error_to_workflow(make());
        assert_eq!(
            tag(&new),
            tag(&old),
            "{label}: 集中映射改变了 WorkflowError 变体类别（禁止）"
        );
        let (mut old_payload, mut new_payload) = (payload(&old), payload(&new));
        if label == "BlockingJoinError" {
            old_payload = canonicalize_task_id(old_payload);
            new_payload = canonicalize_task_id(new_payload);
        }
        assert_eq!(
            normalize(new_payload),
            normalize(old_payload),
            "{label}: 集中映射改变了 payload 文案（除 backpressure 前缀外禁止）"
        );
    }
}

#[test]
fn centralized_map_matches_the_pinned_legacy_envelope_class() {
    for (label, make) in samples() {
        let error = make();
        let expected = expected_tag(&error);
        let actual = tag(&wiki_error_to_workflow(error));
        assert_eq!(
            actual, expected,
            "{label}: 集中映射信封类别与改动前对照表不一致"
        );
    }
}

#[test]
fn only_write_queue_full_gains_the_backpressure_prefix() {
    for (label, make) in samples() {
        let new = wiki_error_to_workflow(make());
        let old = legacy_wiki_workflow_error(make());
        let prefixed = payload(&new).starts_with("backpressure: ");
        assert_eq!(
            prefixed,
            label == "WriteQueueFull",
            "{label}: backpressure 前缀只允许出现在 WriteQueueFull"
        );
        assert_eq!(tag(&new), tag(&old), "{label}: 前缀不得改变变体类别");
    }
}

#[test]
fn backpressure_class_still_lands_on_transient_envelope() {
    let error = WikiError::WriteQueueFull { capacity: 8 };
    assert_eq!(
        RetryClass::Backpressure.to_workflow_message("detail".into()),
        WorkflowError::Transient("backpressure: detail".into()),
        "Backpressure 必须仍落 Transient 变体（否则改动前后的重试语义会变）"
    );
    assert_eq!(
        tag(&wiki_error_to_workflow(error)),
        "Transient",
        "写队列满必须仍判为可退避重试"
    );
}
