//! 端口适配 — `WikiStore` 对 `ports` 三个 trait 的薄转发实现。
//!
//! # WHY 实现落在 `store` 子模块而非 `ports/`
//! `WikiLifecyclePort` 要读 `hnsw_epoch` / `hnsw` 私有字段并写 `bus` 插槽,而这些
//! 字段的可见性是 `crate::store` 模块私有(未标 `pub(crate)`)。把 impl 放在
//! `store` 的子模块里即可**零放宽**地访问它们 —— 不必为端口面把内部状态改成
//! `pub(crate)`,也就不会把「索引槽 / 事件插槽」额外暴露成 crate 内可变面。
//!
//! # WHY 一律显式 `WikiStore::method(self, ...)`
//! 端口方法与固有方法同名,`self.method(...)` 依赖「固有方法优先于 trait 方法」的
//! 隐式解析(N-04)。显式路径把「这里转发的是固有实现」在编译期钉死:后续若有人
//! 给固有方法改名、或新增同名 trait 默认实现,这里会立刻编译失败,而不是静默
//! 转发到错误目标。

use std::sync::atomic::Ordering;

use event_bus::EventBus;
use nexus_contracts::knowledge::{IdempotencyKey, WikiEntryId};
use nexus_contracts::Quest;
use uuid::Uuid;

use crate::contradiction::ContradictionResult;
use crate::error::WikiError;
use crate::fts::FtsCapability;
use crate::iscm::{IscmAnchor, Layer};
use crate::ports::{BoxFuture, IndexState, WikiLifecyclePort, WikiReadPort, WikiWritePort};
use crate::store::{ArchiveReason, IngestSummary, WikiStore, WriteReceipt};
use crate::types::{WikiConfig, WikiEntry};

impl WikiWritePort for WikiStore {
    fn insert<'a>(&'a self, entry: WikiEntry) -> BoxFuture<'a, Result<(), WikiError>> {
        Box::pin(async move { WikiStore::insert(self, entry).await })
    }

    fn upsert_current<'a>(
        &'a self,
        entry: WikiEntry,
        key: IdempotencyKey,
    ) -> BoxFuture<'a, Result<WriteReceipt, WikiError>> {
        Box::pin(async move { WikiStore::upsert_current(self, entry, key).await })
    }

    fn insert_batch<'a>(&'a self, entries: Vec<WikiEntry>) -> BoxFuture<'a, Result<(), WikiError>> {
        Box::pin(async move { WikiStore::insert_batch(self, entries).await })
    }

    fn insert_with_contradiction_check<'a>(
        &'a self,
        entry: WikiEntry,
    ) -> BoxFuture<'a, Result<ContradictionResult, WikiError>> {
        Box::pin(async move { WikiStore::insert_with_contradiction_check(self, entry).await })
    }

    fn delete<'a>(&'a self, entry_id: String) -> BoxFuture<'a, Result<(), WikiError>> {
        Box::pin(async move { WikiStore::delete(self, entry_id).await })
    }

    fn archive<'a>(
        &'a self,
        entry_id: WikiEntryId,
        reason: ArchiveReason,
    ) -> BoxFuture<'a, Result<WriteReceipt, WikiError>> {
        Box::pin(async move { WikiStore::archive(self, entry_id, reason).await })
    }

    fn create_anchor<'a>(
        &'a self,
        layer: Layer,
        crate_name: String,
        entity_id: String,
    ) -> BoxFuture<'a, Result<IscmAnchor, WikiError>> {
        Box::pin(async move { WikiStore::create_anchor(self, layer, crate_name, entity_id).await })
    }

    fn resolve_anchor<'a>(
        &'a self,
        anchor_id: Uuid,
    ) -> BoxFuture<'a, Result<WikiEntry, WikiError>> {
        Box::pin(async move { WikiStore::resolve_anchor(self, anchor_id).await })
    }

    fn mark_dangling<'a>(&'a self, anchor_id: Uuid) -> BoxFuture<'a, Result<(), WikiError>> {
        Box::pin(async move { WikiStore::mark_dangling(self, anchor_id).await })
    }

    fn ingest_quest<'a>(
        &'a self,
        quest: &'a Quest,
    ) -> BoxFuture<'a, Result<IngestSummary, WikiError>> {
        Box::pin(async move { WikiStore::ingest_quest(self, quest).await })
    }
}

impl WikiLifecyclePort for WikiStore {
    fn refresh_metrics<'a>(&'a self) -> BoxFuture<'a, Result<(), WikiError>> {
        Box::pin(async move { WikiStore::refresh_metrics(self).await })
    }

    fn ensure_index<'a>(&'a self) -> BoxFuture<'a, Result<IndexState, WikiError>> {
        Box::pin(async move {
            self.ensure_hnsw_index().await?;
            Ok(WikiLifecyclePort::index_state(self))
        })
    }

    fn index_state(&self) -> IndexState {
        IndexState {
            // WHY Acquire:与写线程提交后路径的 Release 前移配对(D13),
            // 保证「读到 epoch 前进」与「该次写入已提交」之间有 happens-before。
            epoch: self.hnsw_epoch.load(Ordering::Acquire),
            built_epoch: self.hnsw_built_epoch(),
            built: self
                .hnsw
                .read()
                .map(|guard| guard.is_some())
                .unwrap_or(false),
        }
    }

    fn with_event_bus(&self, bus: EventBus) {
        self.set_event_bus(bus);
    }

    fn config(&self) -> &WikiConfig {
        WikiStore::config(self)
    }

    fn fts_capability(&self) -> FtsCapability {
        WikiStore::fts_capability(self)
    }
}

/// 读面端口实现(W-V8 P2 / ADR-369)—— **纯转发,零逻辑**。
///
/// 每个方法一行委托到 `store::reads` 的既有固有实现;签名与固有方法逐字一致,
/// 因此适配层不需要任何拆包 / 重建 / 归一(见 `ports/read.rs` 的
/// 「WHY 签名逐字一致」段)。
impl WikiReadPort for WikiStore {
    fn journal_mode<'a>(&'a self) -> BoxFuture<'a, Result<String, WikiError>> {
        Box::pin(async move { WikiStore::journal_mode(self).await })
    }

    fn get<'a>(&'a self, entry_id: String) -> BoxFuture<'a, Result<Option<WikiEntry>, WikiError>> {
        Box::pin(async move { WikiStore::get(self, entry_id).await })
    }

    fn list_by_tag<'a>(&'a self, tag: String) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>> {
        Box::pin(async move { WikiStore::list_by_tag(self, tag).await })
    }

    fn list_by_tag_bounded<'a>(
        &'a self,
        tag: String,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>> {
        Box::pin(async move { WikiStore::list_by_tag_bounded(self, tag, limit).await })
    }

    fn list_by_tag_current<'a>(
        &'a self,
        tag: String,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>> {
        Box::pin(async move { WikiStore::list_by_tag_current(self, tag, limit).await })
    }

    fn search_fulltext_ids<'a>(
        &'a self,
        query: String,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<String>, WikiError>> {
        Box::pin(async move { WikiStore::search_fulltext_ids(self, query, limit).await })
    }

    fn list_all<'a>(&'a self) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>> {
        Box::pin(async move { WikiStore::list_all(self).await })
    }

    fn list_all_page<'a>(
        &'a self,
        limit: usize,
        offset: usize,
    ) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>> {
        Box::pin(async move { WikiStore::list_all_page(self, limit, offset).await })
    }

    fn list_all_current<'a>(
        &'a self,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<WikiEntry>, WikiError>> {
        Box::pin(async move { WikiStore::list_all_current(self, limit).await })
    }

    fn list_anchors_by_entity<'a>(
        &'a self,
        entity_id: String,
    ) -> BoxFuture<'a, Result<Vec<IscmAnchor>, WikiError>> {
        Box::pin(async move { WikiStore::list_anchors_by_entity(self, entity_id).await })
    }

    fn list_anchors_by_layer<'a>(
        &'a self,
        layer: Layer,
    ) -> BoxFuture<'a, Result<Vec<IscmAnchor>, WikiError>> {
        Box::pin(async move { WikiStore::list_anchors_by_layer(self, layer).await })
    }
}
