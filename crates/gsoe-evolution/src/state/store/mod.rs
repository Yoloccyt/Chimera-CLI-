//! EvolutionStateStore — GSOE 状态持久化端口与 SQLite 实现(计划 §3.7,Task 6 / D-07)
//!
//! # 端口语义
//!
//! 对象安全 trait(方法返回 boxed future),组合根按
//! `Option<Arc<dyn EvolutionStateStore>>` 注入:
//!
//! - **默认无 store(非 r2_unfreeze 装配)**:引擎/注册表行为与 Task 5 之前
//!   完全一致(纯内存态),`save`/`load` 从不被调用;
//! - **r2_unfreeze 组合根**:`SqliteEvolutionStateStore::open` eager 打开,
//!   失败 fail-closed(错误上抛,绝不静默退回内存态——裁决 3)。
//!
//! # 事务与 CAS(计划 §3.7 Step 3)
//!
//! `save` 在**单事务**内完成:snapshot 行(revision CAS 守卫)+ outbox 行。
//! CAS 语义:`expected_revision` 与库内当前 revision 不等即整事务回滚并返回
//! `RevisionConflict { expected, actual }`——并发写者(两个进程共享同一
//! 状态文件)的后者显式失败,不覆盖前者。空库当前 revision 视为 0,
//! 首个快照以 `expected_revision = 0` 落盘。
//!
//! # 崩溃语义(至少一次 outbox)
//!
//! 正常序:`save(state+events)` → 发布事件 → `mark_outbox_published`。
//! 「save 后、mark 前崩溃」→ 下次启动 `drain_outbox` 重放未发布事件;
//! 「发布后、mark 前崩溃」→ 事件重复发布。**重复发布由事件消费方幂等承担**
//! (至少一次语义,裁决 4);事件总线订阅者本就必须容忍重复。
//!
//! # 异步边界(裁决 2)
//!
//! rusqlite 非 async(AGENTS.md §4.4 反模式 2):所有 trait 实现内部经
//! `tokio::task::spawn_blocking` 执行,`std::sync::Mutex<Connection>` 的
//! 临界区全部在 blocking 闭包内获取与释放,**锁不跨任何 await 点**。
//! `open` 保持同步(仅文件创建 + 迁移 + 版本守卫,亚毫秒),
//! 使组合根可在 sync 的 `build()` 内 fail-closed。

use std::path::{Path, PathBuf};

mod error;
mod sql;
mod sqlite;
mod trait_def;

pub use error::GsoeStateError;
pub use sqlite::SqliteEvolutionStateStore;
pub use trait_def::{EvolutionStateStore, SaveReceipt, StateBoxFuture};

/// 环境变量:覆盖 GSOE 状态库路径(测试封闭专用;生产默认 `~/.chimera/gsoe/state.db`)。
pub const STATE_DB_PATH_ENV: &str = "CHIMERA_GSOE_STATE_DB";

/// 解析默认状态库路径:`CHIMERA_GSOE_STATE_DB` 覆盖优先,否则
/// `~/.chimera/gsoe/state.db`。
///
/// # 展开约定
/// 本 crate 无 nexus-core 依赖(B1/ADR-311 生产边已删),`~` 展开内联实现:
/// 取 `HOME`(类 Unix)/ `USERPROFILE`(Windows)环境变量;取不到则返回
/// 原字面路径(调用方 `open` 会因目录创建失败而显式报错,fail-closed,
/// 不静默落到进程 CWD)。
///
/// WHY env 覆盖:集成测试需要进程级 hermetic(真实二进制子进程无法注入
/// 路径参数);生产用户不应设置该变量。
#[must_use]
pub fn default_state_db_path() -> PathBuf {
    if let Ok(override_path) = std::env::var(STATE_DB_PATH_ENV) {
        if !override_path.trim().is_empty() {
            return PathBuf::from(override_path);
        }
    }
    expand_tilde(Path::new("~/.chimera/gsoe/state.db"))
}

/// 内联 `~` 家目录展开(仅前缀展开;非 `~` 开头原样返回)。
fn expand_tilde(path: &Path) -> PathBuf {
    let Some(first) = path.components().next() else {
        return path.to_path_buf();
    };
    let std::path::Component::Normal(os_str) = first else {
        return path.to_path_buf();
    };
    if os_str != "~" {
        return path.to_path_buf();
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let Some(home) = home else {
        return path.to_path_buf();
    };
    home.join(path.strip_prefix("~").unwrap_or(path))
}
