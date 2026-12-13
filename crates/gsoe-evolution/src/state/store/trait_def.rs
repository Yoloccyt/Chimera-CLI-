use std::future::Future;
use std::pin::Pin;

use nexus_events::NexusEvent;

use super::super::outbox::OutboxEvent;
use super::super::snapshot::EvolutionSnapshot;
use super::error::GsoeStateError;

/// 对象安全 future 别名(等价 `futures::future::BoxFuture`,但零新增依赖)。
pub type StateBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// save 的落盘结果 — 新修订号 + 本批 outbox 上界 seq。
///
/// WHY 携带 `outbox_up_to_seq`:outbox `seq` 是 AUTOINCREMENT 主键,与
/// revision 无等值关系(每批事件递增 seq 数不定);调用方 mark 必须以
/// 本批最大 seq 为上界,否则少标/多标(评审 I-2 修复)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SaveReceipt {
    /// CAS 成功后的新修订号(`expected_revision + 1`)。
    pub revision: u64,
    /// 本批入箱事件的 seq 上界;本批无事件时为 0(此时无须 mark)。
    pub outbox_up_to_seq: u64,
}

/// GSOE 进化状态存储端口 — 快照 load/save + outbox 至少一次队列。
///
/// 实现须满足:
///
/// - `save` 快照与 outbox **同一事务**(崩溃不产生「状态已存、事件未入箱」);
/// - `save` 的 revision CAS 在 **SQL 语句层原子生效**(`ON CONFLICT … WHERE`
///   守卫,无 read-check-write 窗口,trait 承诺无并发覆盖);
/// - `drain_outbox` 只读未发布行,`mark_outbox_published` 按 seq 上界整批置标(幂等)。
pub trait EvolutionStateStore: Send + Sync {
    /// 加载最新快照;空库返回 `Ok(None)`。
    ///
    /// 载荷内 schema_version 大于当前代码时返回 `FutureSchema`(双保险,
    /// 打开侧守卫之外的载荷级检查)。
    fn load(&self) -> StateBoxFuture<'_, Result<Option<EvolutionSnapshot>, GsoeStateError>>;

    /// 单事务写快照 + outbox 事件,revision CAS(SQL 层原子)。
    ///
    /// # 参数
    /// - `snapshot`:待存快照(`revision` 字段由本方法以 CAS 结果覆写);
    /// - `expected_revision`:调用方持有的当前修订号(空库 = 0);
    /// - `outbox_events`:本次提交产生、随事务入箱的待发布事件。
    ///
    /// # 返回
    /// [`SaveReceipt`]:新修订号 + 本批 outbox seq 上界(供发布后 mark)。
    fn save(
        &self,
        snapshot: &EvolutionSnapshot,
        expected_revision: u64,
        outbox_events: Vec<NexusEvent>,
    ) -> StateBoxFuture<'_, Result<SaveReceipt, GsoeStateError>>;

    /// 读取全部未发布 outbox 事件(按 seq 升序);不修改任何状态。
    fn drain_outbox(&self) -> StateBoxFuture<'_, Result<Vec<OutboxEvent>, GsoeStateError>>;

    /// 把 seq ≤ `up_to_seq` 的 outbox 行整批标记为已发布(幂等)。
    fn mark_outbox_published(
        &self,
        up_to_seq: u64,
    ) -> StateBoxFuture<'_, Result<(), GsoeStateError>>;
}
