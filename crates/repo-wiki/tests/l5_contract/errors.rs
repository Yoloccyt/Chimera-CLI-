//! 主题二：错误分类 —— L0 `RetryClass` ⇔ L5 `error_map` 的**交叉一致性**。
//!
//! # 与既有 target 的分工（不重复）
//! - `error_classification_contract`：逐变体锁「分类 + 码」两列（表格驱动 + 编译期
//!   穷举双轨），并锁 crate **内**码唯一与格式合规；
//! - `workflow_error_map_parity`：锁集中映射与改动前实现的**逐字等价**（oracle 对拍）。
//!
//! 两者各自成立，但**都没有锁这两个面之间的关系**。本模块锁的正是那条关系：
//!
//! 1. **分类—信封交叉一致性**：`WikiError::retry_class()` 经 L0
//!    `RetryClass::to_workflow_message` 派生的信封**变体类别**，必须与 L5
//!    `error_map::wiki_error_to_workflow` 实际产出的信封变体类别一致 ——
//!    **唯一例外**是 `RetryClass` 在类型上无法表达的 `WorkflowError::InvalidInput`
//!    （见 `error_map` 模块头「WHY 不统一走 to_workflow_message」）。
//! 2. **例外集合的完备性**：例外必须**恰好**是那 4 个变体（不多不少）。
//!    多一个 ⇒ 存在被静默降格的输入缺陷；少一个 ⇒ 分类面与信封面在某变体上互相
//!    矛盾而无人发现。断言用**无通配臂** `match` 钉死，新增变体漏登记即编译失败。
//! 3. **L0 映射的根因性质**：`RetryClass` 五个分类**在任何入参下都产不出
//!    `InvalidInput` 信封** —— 这是例外集合存在的根因，属跨 crate（L0）性质。
//! 4. **跨 crate 命名空间隔离**：repo-wiki 的全部稳定码 domain 段恒为 `wiki`，
//!    与同层 `gsoe-evolution` 的 `gsoe` / `gsoe_state` 域**结构性不相交** ——
//!    这是「跨 crate 码全局唯一」在**不引入跨 crate 依赖**前提下的可判定形式
//!    （本 crate 的 dev-deps 不含 `gsoe-evolution`，且本波次禁止改 `Cargo.toml`）。
//! 5. **码的载荷无关性**：同一变体在不同 payload 下 `error_code()` / `retry_class()`
//!    恒不变。既有表格驱动测试每个变体只取**一个**固定 payload 样本，因此
//!    「码是否随文案漂移」这条性质从未被验证过 —— 而码随文案漂移正是稳定码契约
//!    要防的**唯一**失效模式。
//!
//! # 违反后果
//! 分类面与信封面一旦分叉，调度器按 `retry_class()` 做的退避决策会与实际跨 L5→L0
//! 边界的信封语义矛盾（例如把「调用方输入缺陷」当成可重试的瞬态反复重放），而
//! 两侧各自的单测都仍然全绿。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use nexus_contracts::spec::l5_error::{ClassifiedError, RetryClass};
use nexus_contracts::workflow_contract::WorkflowError;
use proptest::prelude::*;
use repo_wiki::workflow::error_map::wiki_error_to_workflow;
use repo_wiki::WikiError;

/// `WikiError` 变体数（与 `error_classification_contract` 的样本表同口径）。
const VARIANT_COUNT: usize = 24;

/// 必须走 `InvalidInput` 信封、因而**不**与 `retry_class()` 派发一致的变体数。
const INVALID_INPUT_ENVELOPE_COUNT: usize = 4;

/// 携带 `String` 载荷的变体构造器个数。
const STRING_CTOR_COUNT: usize = 13;
/// 携带数值载荷的变体构造器个数。
const NUMERIC_CTOR_COUNT: usize = 6;

/// 构造 `spawn_blocking` / `spawn` 任务被取消或 panic 时的 `JoinError`。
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

/// `rusqlite` 错误样本（`result_code` 决定结果码）。
fn sqlite_failure(result_code: i32) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(result_code), None)
}

/// 变体构造器 —— `WikiError` 未实现 `Clone`，每个变体一个可重复构造的函数。
type Ctor = (&'static str, fn(&str) -> WikiError);

/// 携带 `String` 载荷的 13 个变体（`payload` 注入全部字符串字段）。
fn string_ctors() -> Vec<Ctor> {
    vec![
        ("InvalidInput", |p| WikiError::InvalidInput(p.to_string())),
        ("IdempotencyConflict", |p| {
            WikiError::IdempotencyConflict(p.to_string())
        }),
        ("SchemaMigration", |p| {
            WikiError::SchemaMigration(p.to_string())
        }),
        ("SensitiveContent", |p| {
            WikiError::SensitiveContent(p.to_string())
        }),
        ("VectorIndexError", |p| {
            WikiError::VectorIndexError(p.to_string())
        }),
        ("EntryNotFound", |p| WikiError::EntryNotFound(p.to_string())),
        ("AnchorDangling", |p| {
            WikiError::AnchorDangling(p.to_string())
        }),
        ("SerializationError", |p| {
            WikiError::SerializationError(p.to_string())
        }),
        ("WorkflowStorage", |p| {
            WikiError::WorkflowStorage(p.to_string())
        }),
        ("InvalidEmbedding", |p| WikiError::InvalidEmbedding {
            entry_id: p.to_string(),
            reason: p.to_string(),
        }),
        ("TemporalStateRegression", |p| {
            WikiError::TemporalStateRegression {
                entry_id: p.to_string(),
            }
        }),
        ("Json1Unavailable", |p| WikiError::Json1Unavailable {
            reason: p.to_string(),
        }),
        ("CorruptEntry", |p| WikiError::CorruptEntry {
            entry_id: p.to_string(),
            reason: p.to_string(),
        }),
    ]
}

/// 携带数值载荷的 6 个变体（`payload` 解析为 `u64`，解析失败取 `u64::MAX`）。
fn numeric_ctors() -> Vec<Ctor> {
    vec![
        ("CountOverflow", |p| WikiError::CountOverflow {
            count: p.parse::<i64>().unwrap_or(i64::MAX),
        }),
        ("HnswRebuildExhausted", |p| {
            WikiError::HnswRebuildExhausted {
                attempts: p.parse::<usize>().unwrap_or(usize::MAX),
            }
        }),
        ("EmbeddingDimensionMismatch", |p| {
            WikiError::EmbeddingDimensionMismatch {
                expected: 512,
                actual: p.parse::<usize>().unwrap_or(usize::MAX),
            }
        }),
        ("WriteQueueFull", |p| WikiError::WriteQueueFull {
            capacity: p.parse::<usize>().unwrap_or(usize::MAX),
        }),
        ("SearchInputTooLong", |p| WikiError::SearchInputTooLong {
            actual: p.parse::<usize>().unwrap_or(usize::MAX),
            max: 4096,
        }),
        ("SearchLimitExceeded", |p| WikiError::SearchLimitExceeded {
            actual: p.parse::<usize>().unwrap_or(usize::MAX),
            max: 1000,
        }),
    ]
}

/// 无参数载荷的 5 个变体（`payload` 被忽略）。
fn fixed_ctors() -> Vec<Ctor> {
    vec![
        ("DatabaseError", |p| {
            let code = p.parse::<i32>().unwrap_or(5);
            WikiError::DatabaseError(sqlite_failure(code))
        }),
        ("IoError", |p| {
            WikiError::IoError(std::io::Error::new(std::io::ErrorKind::NotFound, p))
        }),
        ("BlockingJoinError", |_| {
            WikiError::BlockingJoinError(join_error())
        }),
        ("WriteChannelClosed", |_| WikiError::WriteChannelClosed),
        ("EventBusError", |_| {
            WikiError::EventBusError(event_bus::EventBusError::ChannelClosed)
        }),
    ]
}

/// 全部 24 个变体的构造器表（顺序固定：字符串 → 数值 → 无参数）。
fn all_ctors() -> Vec<Ctor> {
    let mut rows = string_ctors();
    rows.extend(numeric_ctors());
    rows.extend(fixed_ctors());
    rows
}

/// 编译期穷举：该变体的信封是否**必须**是 `InvalidInput`（即与 `retry_class()`
/// 派发结果**不一致**的例外）。
///
/// **故意不写 `_` 通配臂** —— 新增 `WikiError` 变体而漏登记本表即编译失败，
/// 「例外集合恰为 4 个」这条不变量无法被静默绕过。
fn expects_invalid_input_envelope(error: &WikiError) -> bool {
    match error {
        // `RetryClass` 五分类在类型上产不出 `WorkflowError::InvalidInput`；
        // 这四个变体的既有信封正是 `InvalidInput`，必须保留（见 error_map 模块头）。
        WikiError::InvalidInput(_)
        | WikiError::SearchInputTooLong { .. }
        | WikiError::SearchLimitExceeded { .. }
        | WikiError::EmbeddingDimensionMismatch { .. } => true,
        WikiError::IdempotencyConflict(_)
        | WikiError::DatabaseError(_)
        | WikiError::SchemaMigration(_)
        | WikiError::CountOverflow { .. }
        | WikiError::SensitiveContent(_)
        | WikiError::VectorIndexError(_)
        | WikiError::HnswRebuildExhausted { .. }
        | WikiError::InvalidEmbedding { .. }
        | WikiError::TemporalStateRegression { .. }
        | WikiError::Json1Unavailable { .. }
        | WikiError::EntryNotFound(_)
        | WikiError::AnchorDangling(_)
        | WikiError::CorruptEntry { .. }
        | WikiError::SerializationError(_)
        | WikiError::IoError(_)
        | WikiError::BlockingJoinError(_)
        | WikiError::WriteChannelClosed
        | WikiError::WriteQueueFull { .. }
        | WikiError::EventBusError(_)
        | WikiError::WorkflowStorage(_) => false,
    }
}

/// 信封变体标签（只比类别，不比 payload —— 集中映射允许文案规范化）。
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

/// 稳定码的 domain 段（`"<domain>.<snake_case>"` 的前半）。
fn domain_of(code: &str) -> &str {
    code.split_once('.')
        .map(|(domain, _)| domain)
        .unwrap_or(code)
}

/// 构造器表必须恰好覆盖 24 个变体（防「少登记一个变体而测试仍绿」）。
#[test]
fn ctor_table_covers_every_variant() {
    let rows = all_ctors();
    assert_eq!(rows.len(), VARIANT_COUNT, "构造器表行数漂移");
    let labels: std::collections::BTreeSet<&str> = rows.iter().map(|row| row.0).collect();
    assert_eq!(labels.len(), VARIANT_COUNT, "变体标签重复或缺失");
    assert_eq!(
        string_ctors().len(),
        STRING_CTOR_COUNT,
        "字符串构造器数漂移"
    );
    assert_eq!(
        numeric_ctors().len(),
        NUMERIC_CTOR_COUNT,
        "数值构造器数漂移"
    );
}

/// 分类—信封交叉一致性：除 4 个 `InvalidInput` 信封变体外，
/// `retry_class()` 派生的信封类别必须等于集中映射产出的信封类别。
#[test]
fn retry_class_dispatch_agrees_with_the_central_envelope_map() {
    let mut exceptions = 0usize;
    for (label, make) in all_ctors() {
        let error = make("payload");
        let class = error.retry_class();
        let dispatched = class.to_workflow_message("detail".to_string());
        let mapped = wiki_error_to_workflow(error);

        if expects_invalid_input_envelope(&make("payload")) {
            exceptions += 1;
            assert_eq!(
                tag(&mapped),
                "InvalidInput",
                "{label}: 例外变体的信封必须是 InvalidInput"
            );
            assert_eq!(
                class,
                RetryClass::Permanent,
                "{label}: InvalidInput 信封变体的分类必须是 Permanent（不得被判为可重试）"
            );
        } else {
            assert_eq!(
                tag(&mapped),
                tag(&dispatched),
                "{label}: 集中映射信封与 retry_class() 派发信封类别分叉"
            );
        }
    }
    assert_eq!(
        exceptions, INVALID_INPUT_ENVELOPE_COUNT,
        "例外集合必须恰好是 {INVALID_INPUT_ENVELOPE_COUNT} 个 InvalidInput 信封变体"
    );
}

/// 例外存在的根因（跨 crate L0 性质）：`RetryClass` 五分类**产不出** `InvalidInput`。
#[test]
fn retry_class_can_never_produce_an_invalid_input_envelope() {
    for class in [
        RetryClass::Transient,
        RetryClass::Permanent,
        RetryClass::Backpressure,
        RetryClass::Cancelled,
        RetryClass::Deadline,
    ] {
        for detail in ["", "detail", "backpressure: detail"] {
            let envelope = class.to_workflow_message(detail.to_string());
            assert_ne!(
                tag(&envelope),
                "InvalidInput",
                "{class:?} 不得产出 InvalidInput 信封（否则例外集合的存在理由不成立）"
            );
        }
    }
}

/// 跨 crate 命名空间隔离：repo-wiki 的全部稳定码 domain 段恒为 `wiki`。
///
/// # WHY 这是「跨 crate 码全局唯一」的可判定形式
/// 同层 `gsoe-evolution` 的码域为 `gsoe` / `gsoe_state`。本 crate 的 dev-deps
/// **不含** `gsoe-evolution`（且本波次禁止改 `Cargo.toml`），故无法直接枚举两侧
/// 求交集；domain 段恒等才是结构性不相交的充分条件 —— 任一侧引入新域都会在此
/// 断言或对侧测试上显形。
#[test]
fn every_stable_code_stays_inside_the_wiki_domain() {
    for (label, make) in all_ctors() {
        let code: &'static str = make("payload").error_code();
        assert_eq!(
            domain_of(code),
            "wiki",
            "{label}: 稳定码 {code} 逸出 wiki 域（会与同层其它 crate 的码空间相交）"
        );
    }
}

proptest! {
    /// 载荷无关性：同一变体在任意 payload 下 `error_code()` / `retry_class()` 恒不变。
    ///
    /// # 不变量陈述
    /// 稳定码与重试分类是**变体级**属性，不得随文案（payload）漂移。
    ///
    /// # 违反后果
    /// 审计/指标按码分桶；码若随文案变化，改写一句排障文案就会让历史告警面板
    /// 静默断链，而「每个变体一个固定样本」的表格驱动测试对此完全无感。
    #[test]
    fn stable_code_and_class_are_invariant_under_payload(
        index in 0usize..VARIANT_COUNT,
        payload in "[a-zA-Z0-9 _\\-]{0,32}",
    ) {
        let rows = all_ctors();
        let (label, make) = rows[index];
        let reference = make("reference-payload");
        let mutated = make(&payload);

        let reference_code: &'static str = reference.error_code();
        let mutated_code: &'static str = mutated.error_code();
        prop_assert_eq!(
            mutated_code, reference_code,
            "{}: 稳定码随 payload 漂移（{} -> {}）", label, reference_code, mutated_code
        );
        prop_assert_eq!(
            mutated.retry_class(), reference.retry_class(),
            "{}: 重试分类随 payload 漂移", label
        );
        prop_assert_eq!(
            domain_of(mutated_code), "wiki",
            "{}: 稳定码逸出 wiki 域", label
        );
    }

    /// 交叉一致性在任意 payload 下恒成立（例外集合不随文案变化）。
    ///
    /// # 不变量陈述
    /// 「集中映射信封类别 == `retry_class()` 派发信封类别」这条关系对**任意** payload
    /// 成立，唯一例外是那 4 个 `InvalidInput` 信封变体。
    #[test]
    fn envelope_and_class_stay_consistent_under_payload(
        index in 0usize..VARIANT_COUNT,
        payload in "[a-zA-Z0-9 _\\-]{0,32}",
    ) {
        let rows = all_ctors();
        let (label, make) = rows[index];
        let probe = make(&payload);
        let exception = expects_invalid_input_envelope(&probe);
        let class = probe.retry_class();
        let dispatched = class.to_workflow_message("detail".to_string());
        let mapped = wiki_error_to_workflow(probe);

        if exception {
            prop_assert_eq!(tag(&mapped), "InvalidInput", "{}: 例外变体信封漂移", label);
            prop_assert_eq!(class, RetryClass::Permanent, "{}: 例外变体分类漂移", label);
        } else {
            prop_assert_eq!(
                tag(&mapped), tag(&dispatched),
                "{}: 集中映射信封与 retry_class() 派发信封类别分叉", label
            );
        }
    }
}
