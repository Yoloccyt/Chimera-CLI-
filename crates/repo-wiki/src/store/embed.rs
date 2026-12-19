use crate::error::WikiError;

use super::validate::validate_embedding_values;

/// 将 f32 向量序列化为小端序 BLOB
pub(crate) fn embedding_to_blob(embedding: &[f32]) -> Vec<u8> {
    let mut blob = Vec::with_capacity(embedding.len() * 4);
    for &v in embedding {
        blob.extend_from_slice(&v.to_le_bytes());
    }
    blob
}

/// 将小端序 BLOB 反序列化为 f32 向量
pub(crate) fn blob_to_embedding(blob: &[u8]) -> Vec<f32> {
    if !blob.len().is_multiple_of(4) {
        return Vec::new();
    }
    let (chunks, _) = blob.as_chunks::<4>();
    chunks
        .iter()
        .map(|bytes| f32::from_le_bytes(*bytes))
        .collect()
}

/// 严格解码持久化 embedding,拒绝坏长度、错维度及非有限数值
pub(crate) fn decode_embedding_blob(
    entry_id: &str,
    blob: &[u8],
    expected_dim: usize,
) -> Result<Vec<f32>, WikiError> {
    let Some(expected_bytes) = expected_dim.checked_mul(4) else {
        return Err(WikiError::InvalidEmbedding {
            entry_id: entry_id.to_string(),
            reason: "configured dimension overflows BLOB byte length".to_string(),
        });
    };
    if blob.len() != expected_bytes {
        return Err(WikiError::InvalidEmbedding {
            entry_id: entry_id.to_string(),
            reason: format!(
                "BLOB length mismatch: expected {expected_bytes} bytes for {expected_dim} dimensions, got {}",
                blob.len()
            ),
        });
    }
    let embedding = blob_to_embedding(blob);
    validate_embedding_values(entry_id, &embedding, expected_dim)?;
    Ok(embedding)
}
