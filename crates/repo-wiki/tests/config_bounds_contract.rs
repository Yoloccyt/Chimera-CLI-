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
//! # 红灯根因（ADR-357 DEC-L5-19）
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
//! 规格 A-4 记「上界须以历史实测校准」，当前**尚无生产上界常量**。本文件先在
//! 测试内声明期望区间常量（`EXPECTED_MAX_*`），并在注释中标注「实现落地后应改为
//! 引用生产常量」。为了让红灯在实现前后都能被机械核对，取值刻意宽松：上界取
//! SQLite 连接数惯例的保守上界（读池 64 / 写队列 65_536），超界探针取明显越界的
//! 数量级。
//!
//! # 本测试不依赖未实现 API
//! 只用当前已存在的公开面：`repo_wiki::WikiConfig`（含 builder）与
//! `repo_wiki::WikiStore::open_with_config`。**不**调用尚未存在的
//! `WikiConfig::validate()`（红灯必须能在当前代码上编译并运行）。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::path::Path;

use repo_wiki::{WikiConfig, WikiStore};

/// 期望的读连接池上界（测试内声明；实现落地后应引用生产常量，如
/// `repo_wiki::types::MAX_READ_POOL_SIZE`）。
const EXPECTED_MAX_READ_POOL_SIZE: usize = 64;
/// 期望的写队列容量上界（测试内声明；实现落地后应引用生产常量，如
/// `repo_wiki::types::MAX_WRITE_QUEUE_CAPACITY`）。取值对齐同仓
/// `gsoe_evolution::config::MAX_ROLLOUT_COUNT = 65_536` 的既有先例。
const EXPECTED_MAX_WRITE_QUEUE_CAPACITY: usize = 65_536;

/// 越界读池探针值：恰在上界之上（再多一个连接）。
///
/// WHY 取「上界 + 1」而非天文数字：今日（无上界校验）该值仍能正常打开，
/// 红灯因此**只**由「缺少上界校验」引起，不会被「文件句柄耗尽」之类的
/// 无关 IO 失败掩盖成绿灯。
const OVER_LIMIT_READ_POOL_SIZE: usize = EXPECTED_MAX_READ_POOL_SIZE + 1;
/// 越界写队列探针值：恰在上界之上。
const OVER_LIMIT_WRITE_QUEUE_CAPACITY: usize = EXPECTED_MAX_WRITE_QUEUE_CAPACITY + 1;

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
        "read_pool_size = {OVER_LIMIT_READ_POOL_SIZE} 超过上界 {EXPECTED_MAX_READ_POOL_SIZE} \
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
         {EXPECTED_MAX_WRITE_QUEUE_CAPACITY} 必须显式失败，实得成功打开: {:?}",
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
