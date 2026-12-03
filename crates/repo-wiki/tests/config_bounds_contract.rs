//! A4 红灯契约测试 —— Wiki 配置必须有显式边界（越界 ⇒ 显式失败，不得静默 clamp）。
//!
//! # 锁什么
//! `WikiConfig` 的两个资源上界项必须被 fail-closed 地拒绝：
//!
//! | 字段 | 越界形态 | 期望 |
//! |---|---|---|
//! | `read_pool_size` | `0` | 显式失败（`validate()` 返回 Err） |
//! | `write_queue_capacity` | `0` | 显式失败 |
//! | `read_pool_size` | 超上界 | 显式失败 |
//! | `write_queue_capacity` | 超上界 | 显式失败 |
//!
//! # 红灯根因（实现前快照，ADR-357 DEC-L5-19；现已由 open 路径校验闭合）
//! - `crates/repo-wiki/src/types.rs:35-81`：`WikiConfig` 仅有 `#[serde(default)]`，
//!   **无范围校验**、无 `validate()`；
//! - `crates/repo-wiki/src/store.rs:359-367`：`write_queue_capacity` 今日被
//!   **clamp 为 1 并告警**（静默降级）；
//! - `crates/repo-wiki/src/store.rs:386`：`read_pool_size` 今日被 **`.max(1)`**
//!   （静默降级）；
//! - `crates/gsoe-evolution/src/config.rs:50-101` + `:18`：同仓已有的 fail-closed
//!   先例（`GsoeConfig::validate` + `MAX_ROLLOUT_COUNT = 65_536` 上界）。
//!
//! # 上界取值说明
//! 上界真值源是生产常量 `MAX_READ_POOL_SIZE` / `MAX_WRITE_QUEUE_CAPACITY`
//! （`repo_wiki::types`），本测试直接引用，禁止重复字面量
//! 造成双源漂移。超界探针取「上界 + 1」，避免超大值引入无关的资源耗尽。
//!
//! # 本测试不依赖未实现 API
//! 只用公开面：`repo_wiki::WikiConfig`（含 builder）、
//! `repo_wiki::WikiStore::open_with_config` 与上界常量；校验由 open 路径
//! 在打开任何连接前执行。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::path::Path;

use repo_wiki::types::{MAX_READ_POOL_SIZE, MAX_WRITE_QUEUE_CAPACITY};
use repo_wiki::{WikiConfig, WikiStore};

/// 越界读池探针值：恰在上界之上（再多一个连接）。
///
/// WHY 取「上界 + 1」而非天文数字：该值不会先造成文件句柄耗尽，
/// 断言失败因此能稳定归因于「缺少上界校验」。
const OVER_LIMIT_READ_POOL_SIZE: usize = MAX_READ_POOL_SIZE + 1;
/// 越界写队列探针值：恰在上界之上。
const OVER_LIMIT_WRITE_QUEUE_CAPACITY: usize = MAX_WRITE_QUEUE_CAPACITY + 1;

fn config_at(db_path: &Path) -> WikiConfig {
    WikiConfig::with_path(db_path)
}

/// `read_pool_size = 0` ⇒ 显式失败（今日被 `.max(1)` 静默降级）。
#[test]
fn zero_read_pool_size_is_rejected() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let config = config_at(&tmp.path().join("wiki.db")).read_pool_size(0);

    let result = WikiStore::open_with_config(config);
    assert!(
        result.is_err(),
        "read_pool_size = 0 必须显式失败（配置边界 fail-closed），实得成功打开: {:?}",
        result.err()
    );
}

/// `write_queue_capacity = 0` ⇒ 显式失败（今日被 clamp 为 1 并告警）。
#[test]
fn zero_write_queue_capacity_is_rejected() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let config = config_at(&tmp.path().join("wiki.db")).write_queue_capacity(0);

    let result = WikiStore::open_with_config(config);
    assert!(
        result.is_err(),
        "write_queue_capacity = 0 必须显式失败（配置边界 fail-closed），实得成功打开: {:?}",
        result.err()
    );
}

/// `read_pool_size` 超上界 ⇒ 显式失败（今日无上界校验，超大值直接开连接）。
#[test]
fn over_limit_read_pool_size_is_rejected() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let config = config_at(&tmp.path().join("wiki.db")).read_pool_size(OVER_LIMIT_READ_POOL_SIZE);

    let result = WikiStore::open_with_config(config);
    assert!(
        result.is_err(),
        "read_pool_size = {OVER_LIMIT_READ_POOL_SIZE} 超过上界 {MAX_READ_POOL_SIZE} \
         必须显式失败，实得成功打开: {:?}",
        result.err()
    );
}

/// `write_queue_capacity` 超上界 ⇒ 显式失败。
#[test]
fn over_limit_write_queue_capacity_is_rejected() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let config = config_at(&tmp.path().join("wiki.db"))
        .write_queue_capacity(OVER_LIMIT_WRITE_QUEUE_CAPACITY);

    let result = WikiStore::open_with_config(config);
    assert!(
        result.is_err(),
        "write_queue_capacity = {OVER_LIMIT_WRITE_QUEUE_CAPACITY} 超过上界 \
         {MAX_WRITE_QUEUE_CAPACITY} 必须显式失败，实得成功打开: {:?}",
        result.err()
    );
}

/// 绿灯对照：区间内的合法配置必须仍能打开（防止 fail-closed 变成「一律拒绝」）。
#[test]
fn in_range_config_still_opens() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let config = config_at(&tmp.path().join("wiki.db"))
        .read_pool_size(4)
        .write_queue_capacity(1024);

    let store = WikiStore::open_with_config(config)
        .expect("区间内的合法配置必须能正常打开（fail-closed 不得退化为一律拒绝）");
    drop(store);
}
