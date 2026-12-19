//! 主题七：配置边界 —— fail-closed **完备性**、**零副作用**与旧线格式基线。
//!
//! # 与既有 target 的分工（不重复）
//! - `config_bounds_contract`：锁 `read_pool_size` / `write_queue_capacity` 的 **4 个
//!   固定越界点**（0 与上界 + 1）经 `WikiStore::open_with_config` 被拒，并锁区间内
//!   仍可打开；
//! - `types.rs` / `config.rs` 的内嵌单测：锁 serde 默认值与 builder 链。
//!
//! 两者合起来留三个缺口，本模块逐一补上：
//!
//! 1. **`from_parts` 的随机完备性**：`WikiConfig::from_parts` 是 P1 新增的映射入口，
//!    在 repo-wiki 测试面**零覆盖**（既有 target 无一调用它）。本模块用 proptest
//!    随机取参数，断言「任一有界字段越界 ⇒ 必 `Err`」与「全部合法 ⇒ `Ok` 且返回值
//!    与入参**逐字段相等**（零 clamp）」。
//! 2. **fail-closed 的零副作用面**：非法配置必须在**打开任何连接之前**被拒 ——
//!    既有测试只断言 `is_err()`，**没有**断言「目标 db 文件未被创建」。若校验被
//!    挪到 `Connection::open` 之后，一次配置笔误会先建库、再失败，留下一个半初始化
//!    的数据库文件（后续用正确配置打开会看到空库）。
//! 3. **旧线格式基线**：最小旧 JSON（仅 3 个必填字段）反序列化后必须与生产基线
//!    `WikiConfig::default()` **逐字段相等**，且经 `from_parts` 往返后仍相等。
//!    内嵌单测只分别覆盖了三个 `#[serde(default)]` 字段，没有整体对拍。
//! 4. **`WorkflowPortConfig::validate` 的零容量拒绝**：既有只覆盖了 breaker 策略
//!    （`workflow_breaker`）与 `max_retry_budget` 不校验（`workflow_retry_budget`），
//!    **7 个必填字段的 0 值拒绝从未被任何测试覆盖**。
//!
//! # 违反后果
//! - 完备性缺口：某个边界被漏校验 ⇒ 写错一个 0 就得到一个与预期完全不同、且**不报错**
//!   的系统（`max_runs = 0` 让所有提交被拒；`db_read_concurrency = 0` 让资源门恒不可
//!   acquire）；
//! - 零副作用缺口：配置笔误留下半初始化数据库文件，后续正确配置打开的是空库，
//!   表现为「历史知识全部消失」且无任何错误信号。

#![allow(clippy::unwrap_used, clippy::expect_used)]
// 测试代码惯用法；E-5 棘轮只针对生产码（check_lint_ratchet.py V2 对文件头 inner allow 的集成测试单元整文件豁免）

use std::path::PathBuf;
use std::time::Duration;

use proptest::prelude::*;
use repo_wiki::config::mapping::WikiConfigParts;
use repo_wiki::types::{WikiConfig, MAX_READ_POOL_SIZE, MAX_VECTOR_DIM, MAX_WRITE_QUEUE_CAPACITY};
use repo_wiki::workflow::WorkflowPortConfig;
use repo_wiki::WikiStore;

/// 合法基线 parts（全部字段取生产默认）。
fn baseline_parts(db_path: PathBuf) -> WikiConfigParts {
    let config = WikiConfig::default();
    WikiConfigParts {
        db_path,
        vector_dim: config.vector_dim,
        wal_enabled: config.wal_enabled,
        read_pool_size: config.read_pool_size,
        fts_enabled: config.fts_enabled,
        hnsw: config.hnsw,
        hybrid_search: config.hybrid_search,
        write_queue_capacity: config.write_queue_capacity,
    }
}

/// 逐字段相等（`WikiConfig` 未派生 `PartialEq`）。
fn assert_config_equals(actual: &WikiConfig, expected: &WikiConfigParts, context: &str) {
    assert_eq!(actual.db_path, expected.db_path, "{context}: db_path");
    assert_eq!(
        actual.vector_dim, expected.vector_dim,
        "{context}: vector_dim"
    );
    assert_eq!(
        actual.wal_enabled, expected.wal_enabled,
        "{context}: wal_enabled"
    );
    assert_eq!(
        actual.read_pool_size, expected.read_pool_size,
        "{context}: read_pool_size"
    );
    assert_eq!(
        actual.fts_enabled, expected.fts_enabled,
        "{context}: fts_enabled"
    );
    assert_eq!(actual.hnsw, expected.hnsw, "{context}: hnsw");
    assert_eq!(
        actual.hybrid_search, expected.hybrid_search,
        "{context}: hybrid_search"
    );
    assert_eq!(
        actual.write_queue_capacity, expected.write_queue_capacity,
        "{context}: write_queue_capacity"
    );
}

/// 合法 parts ⇒ `from_parts` 成功且**零 clamp**（返回值与入参逐字段相等）。
#[test]
fn from_parts_returns_the_input_verbatim_for_a_legal_config() {
    let parts = baseline_parts(PathBuf::from("verbatim.db"));
    let config = WikiConfig::from_parts(parts.clone()).expect("合法配置必须通过");
    assert_config_equals(&config, &parts, "from_parts 合法路径");
    config
        .validate()
        .expect("from_parts 产物必须仍通过 validate");
}

/// 三个公开上界字段的**两端**（0 与上界 + 1）都必须被 `from_parts` 拒绝。
///
/// # 与 `config_bounds_contract` 的差异
/// 既有测试走 `open_with_config`（会打开连接），本用例走 `from_parts`（纯函数映射入口）
/// —— 后者是 L10 映射面的直接依赖，必须自身就是 fail-closed 的。
#[test]
fn from_parts_rejects_both_ends_of_every_public_bound() {
    let base = baseline_parts(PathBuf::from("bounds.db"));

    let mut zero_read_pool = base.clone();
    zero_read_pool.read_pool_size = 0;
    assert!(
        WikiConfig::from_parts(zero_read_pool).is_err(),
        "read_pool_size = 0 必须被 from_parts 拒绝"
    );

    let mut over_read_pool = base.clone();
    over_read_pool.read_pool_size = MAX_READ_POOL_SIZE + 1;
    assert!(
        WikiConfig::from_parts(over_read_pool).is_err(),
        "read_pool_size 超上界必须被 from_parts 拒绝"
    );

    let mut zero_queue = base.clone();
    zero_queue.write_queue_capacity = 0;
    assert!(
        WikiConfig::from_parts(zero_queue).is_err(),
        "write_queue_capacity = 0 必须被 from_parts 拒绝"
    );

    let mut over_queue = base.clone();
    over_queue.write_queue_capacity = MAX_WRITE_QUEUE_CAPACITY + 1;
    assert!(
        WikiConfig::from_parts(over_queue).is_err(),
        "write_queue_capacity 超上界必须被 from_parts 拒绝"
    );

    let mut zero_dim = base.clone();
    zero_dim.vector_dim = 0;
    assert!(
        WikiConfig::from_parts(zero_dim).is_err(),
        "vector_dim = 0 必须被 from_parts 拒绝"
    );

    let mut over_dim = base.clone();
    over_dim.vector_dim = MAX_VECTOR_DIM + 1;
    assert!(
        WikiConfig::from_parts(over_dim).is_err(),
        "vector_dim 超上界必须被 from_parts 拒绝"
    );
}

/// HNSW 四个有界参数的 0 值必须被 `from_parts` 拒绝；`ef_search = None` 必须合法。
///
/// # 与既有覆盖的差异
/// `config_bounds_contract` 只覆盖 `read_pool_size` / `write_queue_capacity`，
/// **完全没有**覆盖 P1 新增的 `vector_dim` 与 `hnsw.*` 边界。
#[test]
fn from_parts_rejects_zero_hnsw_parameters_but_accepts_adaptive_ef_search() {
    let base = baseline_parts(PathBuf::from("hnsw-bounds.db"));

    let mut zero_m = base.clone();
    zero_m.hnsw.max_nb_connection = 0;
    assert!(
        WikiConfig::from_parts(zero_m).is_err(),
        "hnsw.max_nb_connection = 0 必须被拒绝（图退化为孤立点）"
    );

    let mut zero_layer = base.clone();
    zero_layer.hnsw.max_layer = 0;
    assert!(
        WikiConfig::from_parts(zero_layer).is_err(),
        "hnsw.max_layer = 0 必须被拒绝"
    );

    let mut zero_ef_construction = base.clone();
    zero_ef_construction.hnsw.ef_construction = 0;
    assert!(
        WikiConfig::from_parts(zero_ef_construction).is_err(),
        "hnsw.ef_construction = 0 必须被拒绝（构建候选集为空）"
    );

    let mut explicit_zero = base.clone();
    explicit_zero.hnsw.ef_search = Some(0);
    assert!(
        WikiConfig::from_parts(explicit_zero).is_err(),
        "hnsw.ef_search = Some(0) 必须被拒绝（显式模式不得为 0）"
    );

    let mut adaptive = base.clone();
    adaptive.hnsw.ef_search = None;
    assert!(
        WikiConfig::from_parts(adaptive).is_ok(),
        "hnsw.ef_search = None 是自适应模式的合法语义，不得拒绝"
    );
}

/// fail-closed 的**零副作用面**：非法配置不得创建数据库文件。
///
/// # 不变量陈述
/// 校验必须发生在打开任何连接之前 —— 非法配置下目标 db 路径**不存在**。
///
/// # 违反后果
/// 校验若被挪到 `Connection::open` 之后，一次配置笔误会先建库再失败，留下一个
/// 半初始化数据库文件；后续用正确配置打开看到的是空库，表现为「历史知识全部消失」
/// 且无任何错误信号。
#[test]
fn an_invalid_config_never_creates_the_database_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("must-not-exist.db");

    let invalid = WikiConfig::with_path(&db_path).read_pool_size(0);
    assert!(
        WikiStore::open_with_config(invalid).is_err(),
        "非法配置必须被拒绝"
    );
    assert!(
        !db_path.exists(),
        "非法配置不得创建数据库文件（校验必须先于任何连接）：{}",
        db_path.display()
    );

    let mut invalid_dim = WikiConfig::with_path(&db_path);
    invalid_dim.vector_dim = 0;
    assert!(
        WikiStore::open_with_config(invalid_dim).is_err(),
        "vector_dim = 0 必须被拒绝"
    );
    assert!(!db_path.exists(), "vector_dim 越界同样不得创建数据库文件");
}

/// 最小旧线格式（仅 3 个必填字段）⇒ 与生产基线 `WikiConfig::default()` 逐字段相等。
///
/// # 锁什么
/// 旧配置文件（无 `hnsw` / `hybrid_search` / `write_queue_capacity` / `read_pool_size` /
/// `fts_enabled` 段）反序列化后必须**逐字段**等于生产默认基线 —— 这是跨版本线格式
/// 契约。既有内嵌单测只分别断言了三个 `#[serde(default)]` 字段，没有整体对拍。
#[test]
fn minimal_legacy_wire_format_equals_the_production_baseline() {
    let legacy = r#"{"db_path":"wiki.db","vector_dim":512,"wal_enabled":true}"#;
    let parsed: WikiConfig = serde_json::from_str(legacy).expect("旧线格式必须可反序列化");
    let baseline = WikiConfig::default();

    assert_eq!(parsed.db_path, baseline.db_path, "db_path");
    assert_eq!(parsed.vector_dim, baseline.vector_dim, "vector_dim");
    assert_eq!(parsed.wal_enabled, baseline.wal_enabled, "wal_enabled");
    assert_eq!(
        parsed.read_pool_size, baseline.read_pool_size,
        "read_pool_size"
    );
    assert_eq!(parsed.fts_enabled, baseline.fts_enabled, "fts_enabled");
    assert_eq!(parsed.hnsw, baseline.hnsw, "hnsw");
    assert_eq!(
        parsed.hybrid_search, baseline.hybrid_search,
        "hybrid_search"
    );
    assert_eq!(
        parsed.write_queue_capacity, baseline.write_queue_capacity,
        "write_queue_capacity"
    );

    // 旧线格式经 `from_parts` 往返后仍与基线相等（映射面不得引入漂移）。
    let parts = WikiConfigParts {
        db_path: parsed.db_path.clone(),
        vector_dim: parsed.vector_dim,
        wal_enabled: parsed.wal_enabled,
        read_pool_size: parsed.read_pool_size,
        fts_enabled: parsed.fts_enabled,
        hnsw: parsed.hnsw.clone(),
        hybrid_search: parsed.hybrid_search.clone(),
        write_queue_capacity: parsed.write_queue_capacity,
    };
    let round_tripped = WikiConfig::from_parts(parts.clone()).expect("旧线格式必须通过校验");
    assert_config_equals(&round_tripped, &parts, "旧线格式往返");
    assert_eq!(round_tripped.vector_dim, baseline.vector_dim);
    assert_eq!(round_tripped.hnsw, baseline.hnsw);
}

/// `WorkflowPortConfig::default()` 必须通过校验（防 fail-closed 退化成「一律拒绝」）。
#[test]
fn default_workflow_port_config_validates() {
    WorkflowPortConfig::default()
        .validate()
        .expect("默认配置必须通过 validate");
}

/// 「关闭 / 不限」语义的字段取 0 / `false` 仍是合法配置，不得被拒绝。
///
/// # 锁什么
/// `io_start_interval` / `subprocess_start_interval` 的 `ZERO`（只限并发不限启动间隔）、
/// `aging_tick_threshold = 0`（关闭防饥饿）、`max_retry_budget = 0`（不限）、
/// `cpu_chunk_size = 0`（不分块）、`idempotency_enabled = false`（关闭）都是**合法语义**；
/// 校验面若把它们判为非法，会把默认配置判成非法配置。
#[test]
fn disabled_and_unlimited_semantics_stay_legal() {
    WorkflowPortConfig {
        io_start_interval: Duration::ZERO,
        subprocess_start_interval: Duration::ZERO,
        aging_tick_threshold: 0,
        idempotency_enabled: false,
        max_retry_budget: 0,
        cpu_chunk_size: 0,
        breaker: None,
        ..WorkflowPortConfig::default()
    }
    .validate()
    .expect("关闭 / 不限语义必须合法");
}

proptest! {
    /// `from_parts` 的 fail-closed **完备性**（随机参数）。
    ///
    /// # 不变量陈述
    /// 三个公开上界字段（`read_pool_size` / `write_queue_capacity` / `vector_dim`）
    /// 中**任一**越界 ⇒ `from_parts` 必 `Err`；三者全部落在合法区间 ⇒ `Ok` 且返回值
    /// 与入参逐字段相等（零 clamp）。
    ///
    /// # 违反后果
    /// 漏校验某个边界 ⇒ 写错一个值就得到一个与预期完全不同、且**不报错**的系统；
    /// 静默 clamp ⇒ 调用方以为配的是 A、实际跑的是 B，排障时无从发现。
    #[test]
    fn from_parts_is_fail_closed_for_random_bounds(
        read_pool in 0usize..=(MAX_READ_POOL_SIZE + 8),
        queue in 0usize..=(MAX_WRITE_QUEUE_CAPACITY + 8),
        dim in 0usize..=(MAX_VECTOR_DIM + 8),
    ) {
        let mut parts = baseline_parts(PathBuf::from("proptest.db"));
        parts.read_pool_size = read_pool;
        parts.write_queue_capacity = queue;
        parts.vector_dim = dim;

        let in_range = (1..=MAX_READ_POOL_SIZE).contains(&read_pool)
            && (1..=MAX_WRITE_QUEUE_CAPACITY).contains(&queue)
            && (1..=MAX_VECTOR_DIM).contains(&dim);

        match WikiConfig::from_parts(parts.clone()) {
            Ok(config) => {
                prop_assert!(
                    in_range,
                    "越界参数被接受：read_pool={} queue={} dim={}", read_pool, queue, dim
                );
                // 零 clamp：返回值必须与入参逐字段相等
                prop_assert_eq!(config.read_pool_size, read_pool, "read_pool_size 被静默修改");
                prop_assert_eq!(config.write_queue_capacity, queue, "write_queue_capacity 被静默修改");
                prop_assert_eq!(config.vector_dim, dim, "vector_dim 被静默修改");
                prop_assert_eq!(config.hnsw, parts.hnsw, "hnsw 被静默修改");
                prop_assert_eq!(
                    config.hybrid_search, parts.hybrid_search,
                    "hybrid_search 被静默修改"
                );
            }
            Err(error) => {
                prop_assert!(
                    !in_range,
                    "合法参数被拒绝：read_pool={} queue={} dim={} error={}",
                    read_pool, queue, dim, error
                );
            }
        }
    }

    /// `WorkflowPortConfig::validate` 的零容量 fail-closed 完备性。
    ///
    /// # 不变量陈述
    /// 7 个必填字段（`max_runs` / `max_parallel` / `run_timeout` / 四类并发上限）中
    /// **任一**取 0 ⇒ `validate()` 必 `Err`。
    ///
    /// # 违反后果
    /// `max_runs = 0` 让注册表恒满、所有提交立刻被拒；`max_parallel = 0` 让在飞窗口
    /// 为 0、DAG 永不推进；并发上限为 0 让对应资源门恒不可 acquire —— 三者都是
    /// 「写错一个 0 就得到一个与预期完全不同、且不报错的系统」。
    #[test]
    fn zero_capacity_in_any_required_field_is_rejected(field in 0usize..7) {
        let mut config = WorkflowPortConfig::default();
        match field {
            0 => config.max_runs = 0,
            1 => config.max_parallel = 0,
            2 => config.run_timeout = Duration::ZERO,
            3 => config.db_read_concurrency = 0,
            4 => config.cpu_concurrency = 0,
            5 => config.io_concurrency = 0,
            _ => config.subprocess_concurrency = 0,
        }
        prop_assert!(
            config.validate().is_err(),
            "字段 #{} 取 0 必须被 validate 拒绝",
            field
        );
    }
}
