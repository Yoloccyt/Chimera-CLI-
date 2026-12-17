//! L5 错误分类契约验收 —— `ClassifiedError for WikiError`（spec §5.2.1，W-V7 P3）
//!
//! # 锁什么
//! 1. **分类穷举**：[`expected`] 是**无通配臂**的 `match` —— 新增 `WikiError`
//!    变体而未补分类即**编译失败**（编译期覆盖保证，不靠人工清单）；
//! 2. **稳定错误码**：`error_code()` 必须是 `&'static str`（类型断言）、
//!    格式合规（`^[a-z_]+\.[a-z0-9_]+$`）、跨变体**唯一**（审计/指标聚合的键
//!    一旦重复即静默合并两类故障）；
//! 3. **分类基线以改动前的既有信封为权威**：改动前 `workflow/handler.rs` 的
//!    私有映射 `wiki_workflow_error` 已把每个变体钉死在一个 `WorkflowError`
//!    信封上，并有既有测试断言。因此 `DatabaseError` **不按** `SQLITE_BUSY=5` /
//!    `SQLITE_LOCKED=6` 分流（改动前全部走 `Transient`），`HnswRebuildExhausted`
//!    必须是 `Permanent`（内部 `MAX_REBUILD_ATTEMPTS` 有界重试已耗尽，外层再
//!    重试只是重放必然失败的重建）。信封对拍见 `workflow_error_map_parity.rs`。
//!
//! WHY 表格驱动 + `match` 穷举双轨：表格给可读性（一眼看出 24 个变体的
//! 分类），`match` 给编译期保证（漏一个变体即红）。只做前者会在新增变体时
//! 静默漏测；只做后者则读不出分类全貌。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use nexus_contracts::spec::l5_error::{ClassifiedError, RetryClass};
use proptest::prelude::*;
use repo_wiki::WikiError;

/// 表格行数（= `WikiError` 变体数 + `DatabaseError` 的忙/非忙两条样本）。
const ROW_COUNT: usize = 25;

/// 变体标签（唯一键；`DatabaseError` 的两条样本共享同一标签与同一错误码）。
const VARIANT_COUNT: usize = 24;

/// 构造 `spawn_blocking` / `spawn` 任务被取消或 panic 时的 `JoinError`。
///
/// WHY 只能真造：`tokio::task::JoinError` 没有公开构造器，必须让一个任务
/// 真的 panic 才能拿到实例；用独立 current-thread runtime 保证本测试文件
/// 的同步测试与 proptest 用例都能调用。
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

/// `SQLITE_BUSY`（5）/ `SQLITE_LOCKED`（6）的 `rusqlite` 错误样本。
fn sqlite_failure(result_code: i32) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(result_code), None)
}

/// 全部变体样本 + 期望分类 + 期望错误码 + 变体标签。
fn table() -> Vec<(WikiError, RetryClass, &'static str, &'static str)> {
    vec![
        (
            WikiError::InvalidInput("bad".into()),
            RetryClass::Permanent,
            "wiki.invalid_input",
            "InvalidInput",
        ),
        (
            WikiError::IdempotencyConflict("key".into()),
            RetryClass::Permanent,
            "wiki.idempotency_conflict",
            "IdempotencyConflict",
        ),
        // SQLITE_BUSY=5 → 锁竞争，可退避重试
        (
            WikiError::DatabaseError(sqlite_failure(5)),
            RetryClass::Transient,
            "wiki.database_error",
            "DatabaseError",
        ),
        // SQLITE_CORRUPT=11 → 改动前信封同样走 Transient，分类面不按忙/锁分流
        (
            WikiError::DatabaseError(sqlite_failure(11)),
            RetryClass::Transient,
            "wiki.database_error",
            "DatabaseError",
        ),
        (
            WikiError::SchemaMigration("v9".into()),
            RetryClass::Permanent,
            "wiki.schema_migration",
            "SchemaMigration",
        ),
        (
            WikiError::CountOverflow { count: i64::MAX },
            RetryClass::Permanent,
            "wiki.count_overflow",
            "CountOverflow",
        ),
        (
            WikiError::SensitiveContent("private key".into()),
            RetryClass::Permanent,
            "wiki.sensitive_content",
            "SensitiveContent",
        ),
        (
            WikiError::VectorIndexError("dim mismatch".into()),
            RetryClass::Transient,
            "wiki.vector_index_error",
            "VectorIndexError",
        ),
        // 内部 MAX_REBUILD_ATTEMPTS 已耗尽：外层重试只会重放必然失败的重建
        (
            WikiError::HnswRebuildExhausted { attempts: 4 },
            RetryClass::Permanent,
            "wiki.hnsw_rebuild_exhausted",
            "HnswRebuildExhausted",
        ),
        (
            WikiError::EmbeddingDimensionMismatch {
                expected: 512,
                actual: 256,
            },
            RetryClass::Permanent,
            "wiki.embedding_dimension_mismatch",
            "EmbeddingDimensionMismatch",
        ),
        (
            WikiError::InvalidEmbedding {
                entry_id: "e-1".into(),
                reason: "nan".into(),
            },
            RetryClass::Permanent,
            "wiki.invalid_embedding",
            "InvalidEmbedding",
        ),
        (
            WikiError::TemporalStateRegression {
                entry_id: "e-1".into(),
            },
            RetryClass::Permanent,
            "wiki.temporal_state_regression",
            "TemporalStateRegression",
        ),
        (
            WikiError::Json1Unavailable {
                reason: "no json1".into(),
            },
            RetryClass::Permanent,
            "wiki.json1_unavailable",
            "Json1Unavailable",
        ),
        (
            WikiError::EntryNotFound("e-1".into()),
            RetryClass::Permanent,
            "wiki.entry_not_found",
            "EntryNotFound",
        ),
        (
            WikiError::AnchorDangling("a-1".into()),
            RetryClass::Permanent,
            "wiki.anchor_dangling",
            "AnchorDangling",
        ),
        (
            WikiError::CorruptEntry {
                entry_id: "e-1".into(),
                reason: "bad blob".into(),
            },
            RetryClass::Permanent,
            "wiki.corrupt_entry",
            "CorruptEntry",
        ),
        (
            WikiError::SerializationError("json".into()),
            RetryClass::Permanent,
            "wiki.serialization_error",
            "SerializationError",
        ),
        (
            WikiError::IoError(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
            RetryClass::Transient,
            "wiki.io_error",
            "IoError",
        ),
        (
            WikiError::BlockingJoinError(join_error()),
            RetryClass::Transient,
            "wiki.blocking_join_error",
            "BlockingJoinError",
        ),
        (
            WikiError::WriteChannelClosed,
            RetryClass::Permanent,
            "wiki.write_channel_closed",
            "WriteChannelClosed",
        ),
        (
            WikiError::WriteQueueFull { capacity: 8 },
            RetryClass::Backpressure,
            "wiki.write_queue_full",
            "WriteQueueFull",
        ),
        (
            WikiError::SearchInputTooLong {
                actual: 4097,
                max: 4096,
            },
            RetryClass::Permanent,
            "wiki.search_input_too_long",
            "SearchInputTooLong",
        ),
        (
            WikiError::SearchLimitExceeded {
                actual: 1001,
                max: 1000,
            },
            RetryClass::Permanent,
            "wiki.search_limit_exceeded",
            "SearchLimitExceeded",
        ),
        (
            WikiError::EventBusError(event_bus::EventBusError::ChannelClosed),
            RetryClass::Transient,
            "wiki.event_bus_error",
            "EventBusError",
        ),
        (
            WikiError::WorkflowStorage("audit db".into()),
            RetryClass::Transient,
            "wiki.workflow_storage",
            "WorkflowStorage",
        ),
    ]
}

/// 编译期穷举的期望表 —— **故意不写 `_` 通配臂**：
/// 新增 `WikiError` 变体而漏分类时本函数直接编译失败，测试无法「绿着漏」。
fn expected(error: &WikiError) -> (RetryClass, &'static str) {
    match error {
        WikiError::InvalidInput(_) => (RetryClass::Permanent, "wiki.invalid_input"),
        WikiError::IdempotencyConflict(_) => (RetryClass::Permanent, "wiki.idempotency_conflict"),
        // 改动前信封对**全部** DatabaseError（含非忙/锁）走 Transient，分类面不按
        // SQLite 结果码分流——分流会把确定性 SQLite 失败翻成 Permanent，属语义变更
        WikiError::DatabaseError(_) => (RetryClass::Transient, "wiki.database_error"),
        WikiError::SchemaMigration(_) => (RetryClass::Permanent, "wiki.schema_migration"),
        WikiError::CountOverflow { .. } => (RetryClass::Permanent, "wiki.count_overflow"),
        WikiError::SensitiveContent(_) => (RetryClass::Permanent, "wiki.sensitive_content"),
        WikiError::VectorIndexError(_) => (RetryClass::Transient, "wiki.vector_index_error"),
        WikiError::HnswRebuildExhausted { .. } => {
            (RetryClass::Permanent, "wiki.hnsw_rebuild_exhausted")
        }
        WikiError::EmbeddingDimensionMismatch { .. } => {
            (RetryClass::Permanent, "wiki.embedding_dimension_mismatch")
        }
        WikiError::InvalidEmbedding { .. } => (RetryClass::Permanent, "wiki.invalid_embedding"),
        WikiError::TemporalStateRegression { .. } => {
            (RetryClass::Permanent, "wiki.temporal_state_regression")
        }
        WikiError::Json1Unavailable { .. } => (RetryClass::Permanent, "wiki.json1_unavailable"),
        WikiError::EntryNotFound(_) => (RetryClass::Permanent, "wiki.entry_not_found"),
        WikiError::AnchorDangling(_) => (RetryClass::Permanent, "wiki.anchor_dangling"),
        WikiError::CorruptEntry { .. } => (RetryClass::Permanent, "wiki.corrupt_entry"),
        WikiError::SerializationError(_) => (RetryClass::Permanent, "wiki.serialization_error"),
        WikiError::IoError(_) => (RetryClass::Transient, "wiki.io_error"),
        WikiError::BlockingJoinError(_) => (RetryClass::Transient, "wiki.blocking_join_error"),
        WikiError::WriteChannelClosed => (RetryClass::Permanent, "wiki.write_channel_closed"),
        WikiError::WriteQueueFull { .. } => (RetryClass::Backpressure, "wiki.write_queue_full"),
        WikiError::SearchInputTooLong { .. } => {
            (RetryClass::Permanent, "wiki.search_input_too_long")
        }
        WikiError::SearchLimitExceeded { .. } => {
            (RetryClass::Permanent, "wiki.search_limit_exceeded")
        }
        WikiError::EventBusError(_) => (RetryClass::Transient, "wiki.event_bus_error"),
        WikiError::WorkflowStorage(_) => (RetryClass::Transient, "wiki.workflow_storage"),
    }
}

/// `^[a-z_]+\.[a-z0-9_]+$` —— 不引入 regex 依赖（不得新增依赖）。
fn is_well_formed(code: &str) -> bool {
    let Some((domain, suffix)) = code.split_once('.') else {
        return false;
    };
    !domain.is_empty()
        && !suffix.is_empty()
        && domain.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        && suffix
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

#[test]
fn table_covers_every_variant() {
    let rows = table();
    assert_eq!(rows.len(), ROW_COUNT, "样本表行数漂移");
    let labels: std::collections::BTreeSet<&str> = rows.iter().map(|row| row.3).collect();
    assert_eq!(labels.len(), VARIANT_COUNT, "变体覆盖数漂移");
}

#[test]
fn every_variant_matches_its_declared_classification() {
    for (error, class, code, label) in table() {
        // 类型断言：`error_code()` 必须返回 `&'static str`（禁止动态生成）
        let actual_code: &'static str = error.error_code();
        assert_eq!(
            error.retry_class(),
            class,
            "{label} 的 retry_class 与契约基线不一致"
        );
        assert_eq!(actual_code, code, "{label} 的 error_code 与契约基线不一致");
        assert_eq!(
            expected(&error),
            (class, code),
            "{label} 的编译期穷举表与表格驱动样本不一致"
        );
    }
}

#[test]
fn error_codes_are_unique_per_variant_and_well_formed() {
    let rows = table();
    let mut code_to_label: std::collections::BTreeMap<&str, &str> =
        std::collections::BTreeMap::new();
    for (error, _class, _code, label) in &rows {
        let code: &'static str = error.error_code();
        assert!(is_well_formed(code), "{label} 的错误码 {code} 不合规");
        let previous = code_to_label.insert(code, label);
        assert!(
            previous.is_none() || previous == Some(label),
            "错误码 {code} 被 {previous:?} 与 {label} 两个变体共用"
        );
    }
    let distinct_codes = code_to_label.len();
    assert_eq!(
        distinct_codes, VARIANT_COUNT,
        "不同错误码数必须等于变体数（跨变体无重复）"
    );
}

#[test]
fn every_database_error_is_transient_regardless_of_sqlite_result_code() {
    // 改动前 `wiki_workflow_error` 对**全部** `DatabaseError` 无条件走
    // `WorkflowError::Transient`；分类面若按忙/锁分流，会把确定性 SQLite 失败
    // 翻成 `Permanent`——那是在没有 ADR 的情况下改 L5→L0 的可观察语义。
    // 这里把忙 / 锁 / 损坏 / 非 SqliteFailure 四类样本全部钉在 Transient。
    let busy = WikiError::DatabaseError(sqlite_failure(5));
    let locked = WikiError::DatabaseError(sqlite_failure(6));
    let corrupt = WikiError::DatabaseError(sqlite_failure(11));
    assert_eq!(busy.retry_class(), RetryClass::Transient, "SQLITE_BUSY=5");
    assert_eq!(
        locked.retry_class(),
        RetryClass::Transient,
        "SQLITE_LOCKED=6"
    );
    assert_eq!(
        corrupt.retry_class(),
        RetryClass::Transient,
        "SQLITE_CORRUPT=11 也必须与改动前信封一致（不按结果码分流）"
    );
    // 非 SqliteFailure 的 rusqlite 错误（如参数名非法）同样走 Transient
    let non_sqlite = WikiError::DatabaseError(rusqlite::Error::InvalidParameterName("bad".into()));
    assert_eq!(non_sqlite.retry_class(), RetryClass::Transient);
}

proptest! {
    /// 随机抽样两条样本：格式必须合规，且不同变体的错误码必须不同。
    #[test]
    fn sampled_error_codes_are_well_formed_and_distinct(
        i in 0usize..ROW_COUNT,
        j in 0usize..ROW_COUNT,
    ) {
        let rows = table();
        let (left, _lc, _lcode, left_label) = &rows[i];
        let (right, _rc, _rcode, right_label) = &rows[j];
        let left_code: &'static str = left.error_code();
        let right_code: &'static str = right.error_code();
        prop_assert!(is_well_formed(left_code), "{left_label} 错误码不合规");
        prop_assert!(is_well_formed(right_code), "{right_label} 错误码不合规");
        if left_label != right_label {
            prop_assert_ne!(left_code, right_code, "跨变体错误码重复");
        }
    }
}
