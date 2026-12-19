//! 读路径 — 精确读取、list 检索、全文检索与混合检索编排
//!
//! 对应架构层:L5 Knowledge(L5 重构计划 Task 4 从 `store.rs` 按职责迁入)
//!
//! # 本模块承载的硬化(D-11 / D-12 / D-13)
//! - **D-13(list 无上限)**:`get_many` 超上限 fail-closed;`list_all` /
//!   `list_by_tag` 保留旧签名但内部走默认有界路径(`DEFAULT_LIST_LIMIT`),
//!   新增 `list_all_page`(分页)、`list_all_current` / `list_by_tag_current`
//!   (Current-only 有界)变体取回更多/更精确的数据。
//! - **D-12(search_fulltext 两阶段读)**:`search_fulltext` 改为**单条 SQL**
//!   同时完成 FTS5/LIKE 排名与条目物化(`fts::search_fts_entries` /
//!   `fts::search_like_entries`),一条 SELECT 一个 WAL 读快照,消除
//!   「先取 id 再回取」两阶段之间归档/写入穿插造成的 Current-only 中间态。
//! - **D-11(sparse/dense 串行)**:`hybrid_query_core` 用 `tokio::join!`
//!   并行调度两路检索,总延迟 = max(两路) 而非 sum;dense 重建不再阻塞
//!   sparse 通道。
//! - **RRF 权重 fail-closed**:融合前经 `validate_rrf_weights` 拒绝
//!   NaN/Inf/负值权重(配置来自 TOML,属系统边界)。

use std::sync::atomic::Ordering;
use std::sync::Arc;

use rusqlite::Connection;
use tokio::task::spawn_blocking;

use crate::error::WikiError;
use crate::store::{WikiStore, MAX_SEARCH_LIMIT};

mod anchor;
mod conn;
mod list;
mod search;

/// list 类查询的默认物化上限(D-13)。
///
/// WHY:旧 `list_all` / `list_by_tag` 无界物化,大库下一次读回全表。
/// 取与单次检索相同的上限(现网与全部既有测试的调用规模 ≤ 10 条,
/// 默认上限对行为无可见变化);确需更多数据时走 `list_all_page` 分页
/// 或 `*_current` 有界变体。
pub const DEFAULT_LIST_LIMIT: usize = MAX_SEARCH_LIMIT;

/// list 类有界变体的上限校验(D-13,fail-closed):超过单次上限显式拒绝,
/// 绝不静默截断——调用方要更多数据应显式分页。
fn validate_list_limit(limit: usize) -> Result<(), WikiError> {
    if limit > MAX_SEARCH_LIMIT {
        return Err(WikiError::SearchLimitExceeded {
            actual: limit,
            max: MAX_SEARCH_LIMIT,
        });
    }
    Ok(())
}

impl WikiStore {
    /// 在读连接上执行查询的通用包装
    ///
    /// WHY:所有读操作共用同一模式(round-robin 选连接 + spawn_blocking + 上锁),
    /// 抽成 helper 避免重复,并确保 `MutexGuard` 不会跨越 `.await`。
    ///
    /// D-10 相关约定:闭包必须**短命**——行快照物化后即返回,把 CPU 密集
    /// 后续工作(HNSW 建图)留给 `store::hnsw` 的无连接阶段;长时间持锁
    /// 会饿死 pool=1 下的并发读。
    pub(crate) async fn with_read_conn<F, R>(&self, f: F) -> Result<R, WikiError>
    where
        F: FnOnce(&Connection) -> Result<R, WikiError> + Send + 'static,
        R: Send + 'static,
    {
        let pool = Arc::clone(&self.read_conns);
        let len = pool.len();
        let idx = self.next_reader.fetch_add(1, Ordering::Relaxed) % len;
        spawn_blocking(move || {
            let conn = pool[idx]
                .lock()
                .map_err(|e| WikiError::VectorIndexError(format!("mutex poisoned: {e}")))?;
            f(&conn)
        })
        .await
        .map_err(WikiError::BlockingJoinError)?
    }

    /// 同步读连接访问（Milestone B-5）— 供同步库 API（如 AgentGrep::search）
    ///
    /// 只读契约（D-02 关闭,L5 Task 2 / ADR-349）：交付给闭包的是
    /// `&Connection` 且连接处于 `PRAGMA query_only=ON` 状态,INSERT /
    /// UPDATE / DELETE / DDL 一律被 SQLite 拒绝。公开 API 不再暴露任何
    /// `&mut Connection` 可写读连接路径;合法写需求一律经有界写队列
    /// （`enqueue`）进入专用写线程。
    ///
    /// # 约束（§4.4 红线 2）
    /// 本方法为同步（锁内执行闭包）；async 上下文调用方必须用 `spawn_blocking`
    /// 包裹本方法本身（CLI grep 命令即如此）。
    pub fn with_read_conn_sync<F, R>(&self, f: F) -> Result<R, WikiError>
    where
        F: FnOnce(&Connection) -> Result<R, WikiError>,
    {
        let pool = Arc::clone(&self.read_conns);
        let len = pool.len();
        let idx = self.next_reader.fetch_add(1, Ordering::Relaxed) % len;
        let conn = pool[idx]
            .lock()
            .map_err(|e| WikiError::VectorIndexError(format!("mutex poisoned: {e}")))?;
        // 入口双保险(D-02):读池创建时已钉死 query_only=ON,此处每次进入
        // 同步读路径再设置一次——若连接曾被池外逻辑重置(如未来维护者重开
        // 替换池内连接),入口仍能保证只读契约不被静默削弱。
        conn.pragma_update(None, "query_only", true)?;
        f(&conn)
    }
}
