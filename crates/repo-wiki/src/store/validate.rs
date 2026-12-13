use nexus_contracts::knowledge::IdempotencyKey;

use crate::error::WikiError;
use crate::metrics::WikiMetrics;
use crate::types::WikiEntry;

use super::{MAX_SEARCH_LIMIT, MAX_SEARCH_QUERY_CHARS};

pub(super) fn observe_corrupt_read(metrics: &WikiMetrics, error: WikiError) -> WikiError {
    if matches!(
        error,
        WikiError::CorruptEntry { .. } | WikiError::InvalidEmbedding { .. }
    ) {
        metrics.record_corrupt_row();
    }
    error
}

pub(crate) fn validate_search_input(query: &str, limit: usize) -> Result<(), WikiError> {
    if query.chars().count() > MAX_SEARCH_QUERY_CHARS {
        return Err(WikiError::SearchInputTooLong {
            actual: query.chars().count(),
            max: MAX_SEARCH_QUERY_CHARS,
        });
    }
    if limit > MAX_SEARCH_LIMIT {
        return Err(WikiError::SearchLimitExceeded {
            actual: limit,
            max: MAX_SEARCH_LIMIT,
        });
    }
    Ok(())
}

// v2.3 §(b.5) 写入敏感扫描策略(单点定义)。
//
// WHY 抽取：写入口(insert / insert_batch /
// insert_with_contradiction_check,见 `store::writes`)必须共用同一
// 判定;内联字面量复制多份会让“只改一处策略”成为可能——与抽取前语义
// 逐字等价(同一 ScanPolicy 字面量)。与 `cmt-tiering/src/ice.rs:78-82`
// 保持同口径。
pub(super) fn wiki_scan_policy() -> nexus_contracts::sensitive::ScanPolicy {
    nexus_contracts::sensitive::ScanPolicy {
        on_high_entropy: nexus_contracts::sensitive::SensitiveDisposition::Pass,
        on_secret_kv: nexus_contracts::sensitive::SensitiveDisposition::Pass,
        ..Default::default()
    }
}

pub(super) fn validate_entry_for_write(
    entry: &WikiEntry,
    expected_dim: usize,
) -> Result<(), WikiError> {
    validate_embedding(entry, expected_dim)?;
    if nexus_contracts::sensitive::scan(
        &format!("{}\n{}", entry.title, entry.content),
        &wiki_scan_policy(),
    )
    .is_blocked()
    {
        return Err(WikiError::SensitiveContent(entry.entry_id.clone()));
    }
    Ok(())
}

pub(crate) fn validate_idempotency_key(key: &IdempotencyKey) -> Result<(), WikiError> {
    if key.as_str().trim().is_empty() || key.as_str().len() > 256 {
        return Err(WikiError::InvalidInput(
            "idempotency key must contain 1..=256 bytes".into(),
        ));
    }
    Ok(())
}

/// 校验条目 embedding 与配置维度一致且每个值均为有限数
pub(super) fn validate_embedding(entry: &WikiEntry, expected_dim: usize) -> Result<(), WikiError> {
    validate_embedding_values(&entry.entry_id, &entry.embedding, expected_dim)
}

/// 校验 embedding 的维度与有限性,写入口和查询入口共用
pub(super) fn validate_embedding_values(
    entry_id: &str,
    embedding: &[f32],
    expected_dim: usize,
) -> Result<(), WikiError> {
    if embedding.len() != expected_dim {
        return Err(WikiError::InvalidEmbedding {
            entry_id: entry_id.to_string(),
            reason: format!(
                "dimension mismatch: expected {expected_dim}, got {}",
                embedding.len()
            ),
        });
    }
    if embedding.iter().any(|value| !value.is_finite()) {
        return Err(WikiError::InvalidEmbedding {
            entry_id: entry_id.to_string(),
            reason: "contains NaN or infinity".to_string(),
        });
    }
    Ok(())
}
