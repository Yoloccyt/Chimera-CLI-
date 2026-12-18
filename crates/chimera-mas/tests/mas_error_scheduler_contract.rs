//! MasError 分类契约。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use chimera_mas::{MasError, MasErrorKind};

#[test]
fn mas_error_kind_and_retryability_mapping() {
    let cases = [
        (
            MasError::MaxDepthExceeded {
                current_depth: 5,
                max_depth: 5,
            },
            MasErrorKind::Depth,
            false,
        ),
        (
            MasError::InvalidConfig {
                field: "top_k".into(),
                value: "0".into(),
            },
            MasErrorKind::Config,
            false,
        ),
        (
            MasError::AdmissionGateDenied {
                m_total: 118,
                m_budget: 130,
                new_agent_tier: "L3".into(),
                reason: "over".into(),
            },
            MasErrorKind::Invariant,
            false,
        ),
        (
            MasError::IoError(std::io::Error::other("io")),
            MasErrorKind::Io,
            true,
        ),
        (
            MasError::Internal("internal".into()),
            MasErrorKind::Internal,
            false,
        ),
    ];
    for (error, kind, retryable) in cases {
        assert_eq!(error.kind(), kind);
        assert_eq!(error.is_retryable(), retryable);
    }
}
