//! 生命周期 / 运维端口 — 索引、指标、事件注入与配置观测。
//!
//! # WHY 与写面端口分开
//! 写面是**每次调用都改存储状态**的数据面;本端口是**低频运维动作 + 只读观测**
//! (重建索引、刷新 gauge、注入事件总线、读配置/能力位)。两者变更频率、调用方
//! 与失败处置都不同,合成一个 trait 会让 L10 组合根对「只读观测」也持有写权限。

use event_bus::EventBus;

use crate::error::WikiError;
use crate::fts::FtsCapability;
use crate::types::WikiConfig;

use super::write::BoxFuture;

/// 生命周期 / 运维端口。
pub trait WikiLifecyclePort: Send + Sync {
    /// 从数据库全量重读并刷新条目 gauge(主动校准入口)。
    fn refresh_metrics<'a>(&'a self) -> BoxFuture<'a, Result<(), WikiError>>;

    /// 确保 dense 索引可用且未过期,返回调用后的索引状态快照。
    ///
    /// WHY 返回 `IndexState`:调用方需要区分「本次调用真的重建了」与「快路径直接
    /// 命中」,而重建是否发生只能从前后 epoch 关系读出,单回 `()` 会把该信息丢掉。
    fn ensure_index<'a>(&'a self) -> BoxFuture<'a, Result<IndexState, WikiError>>;

    /// 同步读取索引状态快照(不触发重建)。
    fn index_state(&self) -> IndexState;

    /// 注入事件总线 — 幂等,后注入者覆盖插槽。
    ///
    /// WHY `&self`:L10 持有 `Arc<dyn WikiLifecyclePort>` 时无法按值消费 self;
    /// 固有方法 `WikiStore::with_event_bus(self, bus) -> Self` 保持不变(既有调用点
    /// 零改动),端口面由不消费 self 的等价实现承载。
    fn with_event_bus(&self, bus: EventBus);

    /// 返回配置的引用。
    fn config(&self) -> &WikiConfig;

    /// 返回 FTS5 tokenizer 能力状态(open 时检测一次的结果)。
    fn fts_capability(&self) -> FtsCapability;
}

/// 索引状态快照 — 观测 / 门禁用(不含内部 `Arc`,可自由跨层传递与比较)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IndexState {
    /// 当前数据版本 — 写操作在提交后路径前移。
    pub epoch: usize,
    /// 已发布索引对应的数据版本;`None` = 从未成功构建。
    pub built_epoch: Option<usize>,
    /// 索引槽内是否已有可用索引。
    pub built: bool,
}
