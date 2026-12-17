//! 写面端口 — L10 只依赖本 trait,不依赖 `WikiStore` 具体类型。
//!
//! # WHY 签名与 `WikiStore` 固有方法逐字一致
//! 端口实现必须是**零逻辑薄转发**:参数 / 返回类型只要与固有方法有一处不同,
//! 适配层就得做转换(拆包、丢字段、重建对象),那不再是转发而是第二份实现,
//! 两条路径会随时间漂移。故本 trait 的每个方法签名都取自 `store::writes` /
//! `store::ingest` 的真实签名(差异处见各方法 doc)。
//!
//! # WHY 返回 `BoxFuture` 而非 `async fn`
//! 端口必须对象安全(`Arc<dyn WikiWritePort>` 才能进 L10 组合根),而 `async fn`
//! 在 trait 中不满足对象安全;`async-trait` 宏又会把额外依赖带进 L5。
//! 手写 boxed future 是 L0 `KnowledgeSearchPort` 已验证的同款口径。

use nexus_contracts::knowledge::{IdempotencyKey, WikiEntryId};
use nexus_contracts::Quest;
use uuid::Uuid;

use crate::contradiction::ContradictionResult;
use crate::error::WikiError;
use crate::iscm::{IscmAnchor, Layer};
use crate::store::{ArchiveReason, IngestSummary, WriteReceipt};
use crate::types::WikiEntry;

/// 装箱 future — 端口对象安全的最小代价(无 `async-trait` 依赖)。
pub type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// 写面端口 — 知识沉淀的全部写入口。
///
/// # 语义
/// 与 `WikiStore` 同名固有方法逐字等价(实现为薄转发),含错误变体与文案。
/// 调用方据端口编程即可获得与直接持有 `WikiStore` 相同的行为。
pub trait WikiWritePort: Send + Sync {
    /// 插入或更新条目(UPSERT 语义);派生状态由写线程在提交后路径统一应用。
    fn insert<'a>(&'a self, entry: WikiEntry) -> BoxFuture<'a, Result<(), WikiError>>;

    /// 只接受 Current 条目的幂等 UPSERT;同键同请求返回历史回执(`replayed=true`)。
    fn upsert_current<'a>(
        &'a self,
        entry: WikiEntry,
        key: IdempotencyKey,
    ) -> BoxFuture<'a, Result<WriteReceipt, WikiError>>;

    /// 批量插入或更新(单事务;任一条被守卫拒绝则整批零写入)。
    fn insert_batch<'a>(&'a self, entries: Vec<WikiEntry>) -> BoxFuture<'a, Result<(), WikiError>>;

    /// 带矛盾检测的插入;被矛盾的旧条目标记 Historical(归档不删除)。
    ///
    /// WHY 返回 `ContradictionResult` 而非 `Vec<EntryRelation>`:固有方法
    /// `WikiStore::insert_with_contradiction_check` 返回 `ContradictionResult`
    /// (含 `inserted` + `contradictions`);端口若只回 `Vec<EntryRelation>`,
    /// 适配层必须丢字段才能转发,「是否真实新增」这一可观察语义会在端口面消失。
    fn insert_with_contradiction_check<'a>(
        &'a self,
        entry: WikiEntry,
    ) -> BoxFuture<'a, Result<ContradictionResult, WikiError>>;

    /// 删除条目并联动标记悬空锚点;条目不存在时返回 `Ok(())`(幂等)。
    fn delete<'a>(&'a self, entry_id: String) -> BoxFuture<'a, Result<(), WikiError>>;

    /// 显式归档条目 — 保留物理行,Current/Transition → Historical。
    ///
    /// WHY 入参是 `WikiEntryId`、返回 `WriteReceipt`:固有方法
    /// `WikiStore::archive` 的真实签名如此(`changed=false` 表示已归档、
    /// 不存在条目返回 `EntryNotFound`);端口照抄以保持零逻辑转发。
    fn archive<'a>(
        &'a self,
        entry_id: WikiEntryId,
        reason: ArchiveReason,
    ) -> BoxFuture<'a, Result<WriteReceipt, WikiError>>;

    /// 创建跨层共享锚点;锚点 ID 由存储侧生成 UUIDv7,返回**实际落库**的锚点。
    ///
    /// WHY 入参是 `(layer, crate_name, entity_id)` 而非 `IscmAnchor`:固有方法
    /// `WikiStore::create_anchor` 内部生成锚点(新 UUIDv7 + 当前 UTC 时间戳);
    /// 若端口改为接收调用方构造的 `IscmAnchor`,适配层只能把它拆成三元组再交给
    /// 固有方法,调用方传入的 `anchor_id` / 时间戳会被静默丢弃 —— 那是语义变更,
    /// 不是转发。
    fn create_anchor<'a>(
        &'a self,
        layer: Layer,
        crate_name: String,
        entity_id: String,
    ) -> BoxFuture<'a, Result<IscmAnchor, WikiError>>;

    /// 解析锚点指向的条目;锚点不存在返回 `EntryNotFound`,悬空返回 `AnchorDangling`。
    fn resolve_anchor<'a>(&'a self, anchor_id: Uuid)
        -> BoxFuture<'a, Result<WikiEntry, WikiError>>;

    /// 标记锚点为悬空(幂等)。
    fn mark_dangling<'a>(&'a self, anchor_id: Uuid) -> BoxFuture<'a, Result<(), WikiError>>;

    /// 原子沉淀一个 Quest 的全部知识(条目 + FTS5 + 锚点,单事务)。
    ///
    /// WHY `quest: &'a Quest`:返回的装箱 future 捕获该引用,生命周期必须与
    /// `&'a self` 同界,否则 `Box<dyn Future + Send + 'a>` 无法成立。
    fn ingest_quest<'a>(
        &'a self,
        quest: &'a Quest,
    ) -> BoxFuture<'a, Result<IngestSummary, WikiError>>;
}
