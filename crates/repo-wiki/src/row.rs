//! Wiki 持久化行 DTO — 在存储边界严格解码字段，损坏数据不降级为默认值。
//!
//! 对应架构层:L5 Knowledge；对应任务:A4 严格读取与 A5 schema 版本化。

use chrono::{DateTime, Utc};
use nexus_contracts::TemporalMeta;
use rusqlite::Row;

use crate::error::WikiError;
use crate::store::{blob_to_embedding, decode_embedding_blob, embedding_to_blob};
use crate::types::WikiEntry;

/// SQLite `entries` 行的原始表示；字段顺序与所有物化 SELECT 保持一致。
#[derive(Debug)]
pub(crate) struct EntryRow {
    pub(crate) entry_id: String,
    pub(crate) title: String,
    pub(crate) content: String,
    pub(crate) tags_json: String,
    pub(crate) embedding_blob: Vec<u8>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    pub(crate) temporal_meta_json: Option<String>,
}

impl EntryRow {
    /// 仅读取原始列；语义校验延迟到携带配置维度的 `into_entry`。
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            entry_id: row.get(0)?,
            title: row.get(1)?,
            content: row.get(2)?,
            tags_json: row.get(3)?,
            embedding_blob: row.get(4)?,
            created_at: row.get(5)?,
            updated_at: row.get(6)?,
            temporal_meta_json: row.get(7)?,
        })
    }

    /// 严格解码为领域条目；`expected_dim=None` 供无配置的兼容物化 API 使用。
    pub(crate) fn into_entry(self, expected_dim: Option<usize>) -> Result<WikiEntry, WikiError> {
        let tags = serde_json::from_str(&self.tags_json)
            .map_err(|error| self.corrupt(format!("tags JSON is invalid: {error}")))?;
        let temporal_meta = self
            .temporal_meta_json
            .as_deref()
            .map(|json| {
                serde_json::from_str::<TemporalMeta>(json).map_err(|error| {
                    self.corrupt(format!("temporal_meta JSON is invalid: {error}"))
                })
            })
            .transpose()?;
        let created_at = parse_timestamp("created_at", &self.created_at)
            .map_err(|reason| self.corrupt(reason))?;
        let updated_at = parse_timestamp("updated_at", &self.updated_at)
            .map_err(|reason| self.corrupt(reason))?;
        let embedding = match expected_dim {
            Some(dim) => decode_embedding_blob(&self.entry_id, &self.embedding_blob, dim)
                .map_err(|error| self.corrupt(error.to_string()))?,
            None => {
                if !self.embedding_blob.len().is_multiple_of(4) {
                    return Err(self.corrupt(format!(
                        "embedding BLOB length {} is not divisible by 4",
                        self.embedding_blob.len()
                    )));
                }
                let values = blob_to_embedding(&self.embedding_blob);
                if values.iter().any(|value| !value.is_finite()) {
                    return Err(self.corrupt("embedding contains NaN or infinity".into()));
                }
                values
            }
        };
        Ok(WikiEntry {
            entry_id: self.entry_id,
            title: self.title,
            content: self.content,
            tags,
            embedding,
            created_at,
            updated_at,
            temporal_meta,
        })
    }

    fn corrupt(&self, reason: String) -> WikiError {
        WikiError::CorruptEntry {
            entry_id: self.entry_id.clone(),
            reason,
        }
    }
}

impl EntryRow {
    /// 从借用条目构造写行，避免写入热路径克隆正文与向量。
    pub(crate) fn from_entry(entry: &WikiEntry) -> Result<Self, WikiError> {
        if entry.embedding.iter().any(|value| !value.is_finite()) {
            return Err(WikiError::InvalidEmbedding {
                entry_id: entry.entry_id.clone(),
                reason: "contains NaN or infinity".into(),
            });
        }
        Ok(Self {
            tags_json: serde_json::to_string(&entry.tags)?,
            embedding_blob: embedding_to_blob(&entry.embedding),
            created_at: entry.created_at.to_rfc3339(),
            updated_at: entry.updated_at.to_rfc3339(),
            temporal_meta_json: entry
                .temporal_meta
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            entry_id: entry.entry_id.clone(),
            title: entry.title.clone(),
            content: entry.content.clone(),
        })
    }
}

impl TryFrom<WikiEntry> for EntryRow {
    type Error = WikiError;

    fn try_from(entry: WikiEntry) -> Result<Self, Self::Error> {
        Self::from_entry(&entry)
    }
}

/// 将原始行迭代器整体收集后再逐行语义解码，保留首个损坏行的错误身份。
pub(crate) fn collect_entries(
    rows: impl Iterator<Item = rusqlite::Result<EntryRow>>,
    expected_dim: Option<usize>,
) -> Result<Vec<WikiEntry>, WikiError> {
    rows.collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|row| row.into_entry(expected_dim))
        .collect()
}

fn parse_timestamp(field: &str, value: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|error| format!("{field} timestamp '{value}' is invalid: {error}"))
}
