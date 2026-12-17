use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::iscm::IscmAnchor;

/// 将 SQLite 行映射为 IscmAnchor
///
/// 字段顺序与 `SELECT anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling` 对齐。
/// 时间戳与 layer 解析失败时降级处理(不阻断查询),保证审计查询的健壮性。
pub(super) fn row_to_anchor(row: &rusqlite::Row<'_>) -> rusqlite::Result<IscmAnchor> {
    let anchor_id_str: String = row.get(0)?;
    let layer_str: String = row.get(1)?;
    let crate_name: String = row.get(2)?;
    let entity_id: String = row.get(3)?;
    let created_iso: String = row.get(4)?;
    let updated_iso: String = row.get(5)?;
    let is_dangling_i: i64 = row.get(6)?;

    // UUID 解析,失败时返回错误(锚点 ID 损坏属于数据完整性问题,不应静默降级)
    let anchor_id = Uuid::parse_str(&anchor_id_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;

    // layer 解析,失败时降级为 L5_Knowledge(默认知识层,保证查询不阻断)
    let layer =
        crate::iscm::Layer::from_str(&layer_str).unwrap_or(crate::iscm::Layer::L5_Knowledge);

    // 时间戳解析,失败时降级为当前时间
    let created_at = DateTime::parse_from_rfc3339(&created_iso)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let updated_at = DateTime::parse_from_rfc3339(&updated_iso)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());

    Ok(IscmAnchor {
        anchor_id,
        layer,
        crate_name,
        entity_id,
        created_at,
        updated_at,
        is_dangling: is_dangling_i != 0,
    })
}
