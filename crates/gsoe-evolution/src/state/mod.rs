//! GSOE 核心状态持久化(计划 §3.7,Task 6 / D-07)
//!
//! 独立 SQLite 状态库(`~/.chimera/gsoe/state.db`,与 repo-wiki 知识库
//! 完全隔离)承载:`EvolutionSnapshot` 单快照行(revision CAS)+ `outbox`
//! 至少一次事件队列 + `schema_meta` 版本守卫。子模块分工:
//!
//! - [`snapshot`]:快照 schema、预算上限(8 MiB / 10,000 spec 版本,
//!   计划 Assumption 3 首版值,待真实数据校准)与编解码;
//! - [`outbox`]:待发布事件的载荷类型与 at-least-once 语义文档;
//! - [`migration`]:v1 三表迁移与 `FutureSchema` 版本守卫(旧二进制
//!   不打开新文件,回滚安全);
//! - [`store`]:对象安全端口 [`EvolutionStateStore`] 与
//!   [`SqliteEvolutionStateStore`] 实现(spawn_blocking 包裹 rusqlite,
//!   §4.4 反模式 2)。
//!
//! # 接线位置
//!
//! 本模块只提供持久化机制;「提交前 load、提交后 save」的编排逻辑在
//! L10 组合根 `chimera-cli::composition::EvolutionOrchestrator`
//! (r2_unfreeze feature 门后),store 经 `with_state_store` 注入。

pub mod migration;
pub mod outbox;
pub mod snapshot;
pub mod store;

pub use outbox::OutboxEvent;
pub use snapshot::{
    EvolutionSnapshot, PersistedCheckpoint, PersistedShadowRow, PersistedSpec, RegistrySnapshot,
    SignificanceState, MAX_SNAPSHOT_BYTES, MAX_SPEC_VERSIONS,
};
pub use store::{
    default_state_db_path, EvolutionStateStore, GsoeStateError, SaveReceipt,
    SqliteEvolutionStateStore, StateBoxFuture, STATE_DB_PATH_ENV,
};
