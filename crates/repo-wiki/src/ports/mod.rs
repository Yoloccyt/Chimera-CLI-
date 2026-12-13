//! L5 写面 / 生命周期面 / 读面端口(W-V7 P4 / spec §5.2.3;读面为 W-V8 P2 / ADR-369 新增)。
//!
//! # 职责
//! 把 `WikiStore` 的写面、生命周期面与读面收敛成三个**对象安全** trait,使 L10 组合根
//! 只依赖端口、不依赖 `WikiStore` 具体类型(依赖倒置的前置条件)。
//!
//! # WHY 端口定义在 L5 内部而非上提 L0
//! 写面 / 读面语义是 **L5 领域概念**:`ArchiveReason` / `WriteReceipt` / `IscmAnchor` /
//! `Layer` / `IngestSummary` / `ContradictionResult` 全部是 repo-wiki 自有领域类型。
//! 上提到 L0 `nexus-contracts` 会把这些领域模型泄漏进契约层,违反 ADR-033
//! 「L0 = 纯类型 + 受控纯逻辑、零业务依赖」的精神;而 L10 → L5 属向下依赖,
//! 在 §2.2 依赖铁律内合法,无需 L0 中转。
//!
//! # 与 `knowledge_ports` 的分工(并存,不合并)
//! `knowledge_ports` 承载的是 **L0 已定义**的 `KnowledgeSearchPort` /
//! `TextEmbeddingPort` 适配(跨层检索契约,类型归 L0);本模块承载 **L5 自有**的
//! 写面 / 生命周期面 / 读面契约。前者是「实现别人的契约」,后者是「暴露自己的契约」,
//! 合并会把两类语义混进同一个模块,让「谁是契约所有者」变得不可判定。

pub mod lifecycle;
pub mod read;
pub mod write;

pub use lifecycle::{IndexState, WikiLifecyclePort};
pub use read::WikiReadPort;
pub use write::{BoxFuture, WikiWritePort};
