//! L5 错误分类契约验收 —— `ClassifiedError for GsoeError` / `GsoeStateError`
//! （spec §5.2.1，W-V7 P3）
//!
//! # 锁什么
//! 1. **分类穷举**：两处 [`expected`] 均为**无通配臂** `match` —— 新增变体而
//!    未补分类即**编译失败**（编译期覆盖保证，不靠人工清单）；
//! 2. **稳定错误码**：必须 `&'static str`（类型断言）、格式合规
//!    （`^[a-z_]+\.[a-z0-9_]+$`）、跨变体**唯一**；
//! 3. **裁决语义不可重试**：除 `CiGateExecutionFailed`（子进程不可达/超时，
//!    属执行面抖动）外，`GsoeError` 全部是**裁决结果**——重试只会重放同一
//!    必然失败的判定；`GsoeStateError` 的 `RevisionConflict`/`Unavailable`
//!    是并发/存储抖动，可退避重试。
#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use gsoe_evolution::{CiFailure, CiFailureKind, GsoeError, GsoeStateError};
use nexus_contracts::spec::formal_props::{FormalEvidenceError, FormalPropertyId};
use nexus_contracts::spec::l5_error::{ClassifiedError, RetryClass};
use proptest::prelude::*;

/// `GsoeError` 变体数（= 样本表行数）。
const GSOE_ROW_COUNT: usize = 13;
/// `GsoeStateError` 变体数（= 样本表行数）。
const STATE_ROW_COUNT: usize = 4;

fn gsoe_table() -> Vec<(GsoeError, RetryClass, &'static str, &'static str)> {
    vec![
        (
            GsoeError::InvalidPolicy {
                reason: "mutation_rate out of range".into(),
            },
            RetryClass::Permanent,
            "gsoe.invalid_policy",
            "InvalidPolicy",
        ),
        (
            GsoeError::MutationFailed {
                reason: "magnitude overflow".into(),
            },
            RetryClass::Permanent,
            "gsoe.mutation_failed",
            "MutationFailed",
        ),
        (
            GsoeError::ConfigError {
                reason: "bad value".into(),
            },
            RetryClass::Permanent,
            "gsoe.config_error",
            "ConfigError",
        ),
        (
            GsoeError::MaxGenerationReached { max_generation: 10 },
            RetryClass::Permanent,
            "gsoe.max_generation_reached",
            "MaxGenerationReached",
        ),
        (
            GsoeError::CiGateExecutionFailed {
                reason: "cargo test subprocess timeout".into(),
            },
            RetryClass::Transient,
            "gsoe.ci_gate_execution_failed",
            "CiGateExecutionFailed",
        ),
        (
            GsoeError::DelegationCycleDetected {
                cycle_path: vec!["A".into(), "B".into(), "A".into()],
            },
            RetryClass::Permanent,
            "gsoe.delegation_cycle_detected",
            "DelegationCycleDetected",
        ),
        (
            GsoeError::VetoEvidenceInsufficient {
                regression_streak: 2,
                significance: 0.125,
            },
            RetryClass::Permanent,
            "gsoe.veto_evidence_insufficient",
            "VetoEvidenceInsufficient",
        ),
        (
            GsoeError::ImmutableSurfaceViolated {
                reason: "spec 'critical-rule' immutable=true".into(),
            },
            RetryClass::Permanent,
            "gsoe.immutable_surface_violated",
            "ImmutableSurfaceViolated",
        ),
        (
            GsoeError::FormalVerificationFailed {
                property: "critic-monotonicity".into(),
                detail: "score decreased".into(),
            },
            RetryClass::Permanent,
            "gsoe.formal_verification_failed",
            "FormalVerificationFailed",
        ),
        (
            GsoeError::FormalVerificationRejected {
                failures: vec![CiFailure::new(
                    CiFailureKind::FormalPropertyViolated,
                    "violated",
                )],
            },
            RetryClass::Permanent,
            "gsoe.formal_verification_rejected",
            "FormalVerificationRejected",
        ),
        (
            GsoeError::ShadowModeCircuitBroken {
                cause: "regret diverged".into(),
            },
            RetryClass::Permanent,
            "gsoe.shadow_mode_circuit_broken",
            "ShadowModeCircuitBroken",
        ),
        (
            GsoeError::StaleProposal {
                reason: "binding mismatch".into(),
            },
            RetryClass::Permanent,
            "gsoe.stale_proposal",
            "StaleProposal",
        ),
        (
            GsoeError::FormalEvidenceRejected {
                source: FormalEvidenceError::Duplicate(FormalPropertyId::LineageDag),
            },
            RetryClass::Permanent,
            "gsoe.formal_evidence_rejected",
            "FormalEvidenceRejected",
        ),
    ]
}

fn state_table() -> Vec<(GsoeStateError, RetryClass, &'static str, &'static str)> {
    vec![
        (
            GsoeStateError::Unavailable {
                reason: "db locked".into(),
            },
            RetryClass::Transient,
            "gsoe_state.unavailable",
            "Unavailable",
        ),
        (
            GsoeStateError::RevisionConflict {
                expected: 3,
                actual: 4,
            },
            RetryClass::Transient,
            "gsoe_state.revision_conflict",
            "RevisionConflict",
        ),
        (
            GsoeStateError::BudgetExceeded {
                limit: "1 MiB".into(),
                actual: "2 MiB".into(),
            },
            RetryClass::Permanent,
            "gsoe_state.budget_exceeded",
            "BudgetExceeded",
        ),
        (
            GsoeStateError::FutureSchema {
                found: 9,
                supported: 1,
            },
            RetryClass::Permanent,
            "gsoe_state.future_schema",
            "FutureSchema",
        ),
    ]
}

/// 编译期穷举（**故意不写 `_` 通配臂**）：新增变体漏分类即编译失败。
fn expected_gsoe(error: &GsoeError) -> (RetryClass, &'static str) {
    match error {
        GsoeError::InvalidPolicy { .. } => (RetryClass::Permanent, "gsoe.invalid_policy"),
        GsoeError::MutationFailed { .. } => (RetryClass::Permanent, "gsoe.mutation_failed"),
        GsoeError::ConfigError { .. } => (RetryClass::Permanent, "gsoe.config_error"),
        GsoeError::MaxGenerationReached { .. } => {
            (RetryClass::Permanent, "gsoe.max_generation_reached")
        }
        GsoeError::CiGateExecutionFailed { .. } => {
            (RetryClass::Transient, "gsoe.ci_gate_execution_failed")
        }
        GsoeError::DelegationCycleDetected { .. } => {
            (RetryClass::Permanent, "gsoe.delegation_cycle_detected")
        }
        GsoeError::VetoEvidenceInsufficient { .. } => {
            (RetryClass::Permanent, "gsoe.veto_evidence_insufficient")
        }
        GsoeError::ImmutableSurfaceViolated { .. } => {
            (RetryClass::Permanent, "gsoe.immutable_surface_violated")
        }
        GsoeError::FormalVerificationFailed { .. } => {
            (RetryClass::Permanent, "gsoe.formal_verification_failed")
        }
        GsoeError::FormalVerificationRejected { .. } => {
            (RetryClass::Permanent, "gsoe.formal_verification_rejected")
        }
        GsoeError::ShadowModeCircuitBroken { .. } => {
            (RetryClass::Permanent, "gsoe.shadow_mode_circuit_broken")
        }
        GsoeError::StaleProposal { .. } => (RetryClass::Permanent, "gsoe.stale_proposal"),
        GsoeError::FormalEvidenceRejected { .. } => {
            (RetryClass::Permanent, "gsoe.formal_evidence_rejected")
        }
    }
}

/// 编译期穷举（**故意不写 `_` 通配臂**）：新增变体漏分类即编译失败。
fn expected_state(error: &GsoeStateError) -> (RetryClass, &'static str) {
    match error {
        GsoeStateError::Unavailable { .. } => (RetryClass::Transient, "gsoe_state.unavailable"),
        GsoeStateError::RevisionConflict { .. } => {
            (RetryClass::Transient, "gsoe_state.revision_conflict")
        }
        GsoeStateError::BudgetExceeded { .. } => {
            (RetryClass::Permanent, "gsoe_state.budget_exceeded")
        }
        GsoeStateError::FutureSchema { .. } => (RetryClass::Permanent, "gsoe_state.future_schema"),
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
fn gsoe_table_covers_every_variant() {
    let rows = gsoe_table();
    assert_eq!(rows.len(), GSOE_ROW_COUNT, "GsoeError 样本表行数漂移");
    let labels: std::collections::BTreeSet<&str> = rows.iter().map(|row| row.3).collect();
    assert_eq!(labels.len(), GSOE_ROW_COUNT, "GsoeError 变体覆盖数漂移");
}

#[test]
fn state_table_covers_every_variant() {
    let rows = state_table();
    assert_eq!(rows.len(), STATE_ROW_COUNT, "GsoeStateError 样本表行数漂移");
    let labels: std::collections::BTreeSet<&str> = rows.iter().map(|row| row.3).collect();
    assert_eq!(
        labels.len(),
        STATE_ROW_COUNT,
        "GsoeStateError 变体覆盖数漂移"
    );
}

#[test]
fn every_gsoe_variant_matches_its_declared_classification() {
    for (error, class, code, label) in gsoe_table() {
        let actual_code: &'static str = error.error_code();
        assert_eq!(
            error.retry_class(),
            class,
            "{label} 的 retry_class 与契约基线不一致"
        );
        assert_eq!(actual_code, code, "{label} 的 error_code 与契约基线不一致");
        assert_eq!(
            expected_gsoe(&error),
            (class, code),
            "{label} 的编译期穷举表与表格驱动样本不一致"
        );
    }
}

#[test]
fn every_state_variant_matches_its_declared_classification() {
    for (error, class, code, label) in state_table() {
        let actual_code: &'static str = error.error_code();
        assert_eq!(
            error.retry_class(),
            class,
            "{label} 的 retry_class 与契约基线不一致"
        );
        assert_eq!(actual_code, code, "{label} 的 error_code 与契约基线不一致");
        assert_eq!(
            expected_state(&error),
            (class, code),
            "{label} 的编译期穷举表与表格驱动样本不一致"
        );
    }
}

#[test]
fn error_codes_are_unique_and_well_formed() {
    let mut seen: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
    for (error, _class, _code, label) in gsoe_table() {
        let code: &'static str = error.error_code();
        assert!(is_well_formed(code), "{label} 的错误码 {code} 不合规");
        assert!(
            seen.insert(code, label).is_none(),
            "错误码 {code} 重复（{label}）"
        );
    }
    for (error, _class, _code, label) in state_table() {
        let code: &'static str = error.error_code();
        assert!(is_well_formed(code), "{label} 的错误码 {code} 不合规");
        assert!(
            seen.insert(code, label).is_none(),
            "错误码 {code} 重复（{label}）"
        );
    }
    assert_eq!(
        seen.len(),
        GSOE_ROW_COUNT + STATE_ROW_COUNT,
        "错误码总数必须等于两个枚举的变体数之和"
    );
}

#[test]
fn verdict_errors_are_never_retryable() {
    // 裁决类结果：重试只会重放同一必然失败的判定
    for error in [
        GsoeError::ShadowModeCircuitBroken {
            cause: "regret diverged".into(),
        },
        GsoeError::StaleProposal {
            reason: "binding mismatch".into(),
        },
        GsoeError::FormalVerificationFailed {
            property: "critic-monotonicity".into(),
            detail: "score decreased".into(),
        },
        GsoeError::FormalVerificationRejected {
            failures: vec![CiFailure::new(
                CiFailureKind::FormalPropertyViolated,
                "violated",
            )],
        },
        GsoeError::FormalEvidenceRejected {
            source: FormalEvidenceError::Duplicate(FormalPropertyId::LineageDag),
        },
    ] {
        assert_eq!(
            error.retry_class(),
            RetryClass::Permanent,
            "裁决结果不得被判为可重试"
        );
    }
}

proptest! {
    /// 随机抽样两条 `GsoeError` 样本：格式合规 + 跨变体错误码不重复。
    #[test]
    fn sampled_gsoe_error_codes_are_well_formed_and_distinct(
        i in 0usize..GSOE_ROW_COUNT,
        j in 0usize..GSOE_ROW_COUNT,
    ) {
        let rows = gsoe_table();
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

    /// 随机抽样两条 `GsoeStateError` 样本：格式合规 + 跨变体错误码不重复。
    #[test]
    fn sampled_state_error_codes_are_well_formed_and_distinct(
        i in 0usize..STATE_ROW_COUNT,
        j in 0usize..STATE_ROW_COUNT,
    ) {
        let rows = state_table();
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
