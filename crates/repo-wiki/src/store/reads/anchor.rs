use rusqlite::params;

use crate::error::WikiError;
use crate::iscm::{IscmAnchor, Layer};
use crate::store::{row_to_anchor, WikiStore};

use super::DEFAULT_LIST_LIMIT;

impl WikiStore {
    /// 异步列出指定实体的所有锚点(跨层引用查询)
    ///
    /// 用于审计:查看某知识实体被哪些层、哪些 crate 引用。
    ///
    /// # 上限(W-V8 P2 / ADR-369,**可观察行为变更**)
    /// 本方法此前**无上限**(`WHERE entity_id = ?1 ORDER BY created_at ASC` 无 `LIMIT`),
    /// 大库下一次读回该实体的全部锚点。自本波次起施加 `DEFAULT_LIST_LIMIT`,
    /// 与 `list_by_tag` / `list_all` 的 D-13 有界物化同口径;`created_at ASC` 顺序不变。
    /// 端口面 `WikiReadPort::list_anchors_by_entity` 逐字转发本方法,故两者同界。
    pub async fn list_anchors_by_entity(
        &self,
        entity_id: String,
    ) -> Result<Vec<IscmAnchor>, WikiError> {
        self.with_read_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling
                 FROM anchors WHERE entity_id = ?1 ORDER BY created_at ASC LIMIT ?2;",
            )?;
            let rows = stmt.query_map(
                params![
                    entity_id,
                    i64::try_from(DEFAULT_LIST_LIMIT).unwrap_or(i64::MAX)
                ],
                row_to_anchor,
            )?;
            let mut anchors = Vec::new();
            for row in rows {
                anchors.push(row?);
            }
            Ok(anchors)
        })
        .await
    }

    /// 异步列出指定层的所有锚点(层内审计)
    ///
    /// 用于层内自检:查看某层引用了哪些知识实体。
    pub async fn list_anchors_by_layer(&self, layer: Layer) -> Result<Vec<IscmAnchor>, WikiError> {
        let layer_str = layer.as_str();
        self.with_read_conn(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT anchor_id, layer, crate_name, entity_id, created_at, updated_at, is_dangling
                 FROM anchors WHERE layer = ?1 ORDER BY created_at ASC;",
            )?;
            let rows = stmt.query_map(params![layer_str], row_to_anchor)?;
            let mut anchors = Vec::new();
            for row in rows {
                anchors.push(row?);
            }
            Ok(anchors)
        })
        .await
    }
}
