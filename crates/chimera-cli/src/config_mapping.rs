//! L10 配置段 → L5 配置结构的**生产映射出口**（P1 / SubTask 1.3）
//!
//! 对应架构层:L10 Interface(chimera-cli 组合面)
//!
//! # 为什么需要具名出口
//! 配置面收敛的价值只有在「映射只有一处、且被所有生产打开点共用」时才成立。
//! 若映射逻辑散落在各命令里,`wiki` 走配置而 `grep` 走默认,同一个 DB 会被两套
//! `vector_dim` / `read_pool_size` 打开 ⇒ 维度不一致直接触发
//! `EmbeddingDimensionMismatch`,读池/写队列也会分裂。本模块是那条**唯一**映射边。
//!
//! # 依赖方向
//! L10 → L5 向下依赖合法(§2.2);L5 侧 `WikiConfigParts` / `from_parts` /
//! `WorkflowPortConfig::validate` 均为纯数据面,零 L10 类型,故本映射是纯函数,
//! 可被契约测试直接调用(不需要 DB + EventBus)。
//!
//! # fail-closed 纪律
//! 两条出口都**不**做静默 clamp / 默认值补全:越界值一律以
//! [`ChimeraCliError::ConfigError`] 显式失败(退出码 1 = 用户可纠正的配置错误)。
//!
//! 唯一「取默认值」的情形是 `repo_wiki` 维度双键的规则 2(**仅**旧键
//! `embedding_dim` 存在 ⇒ 忽略旧键取 512):那不是对非法值的兜底,而是让一个
//! 历史上从未生效的死键继续不生效 —— 与重构前行为逐字等价,详见
//! [`resolve_vector_dim`]。

use std::path::PathBuf;
use std::time::Duration;

use repo_wiki::config::mapping::WikiConfigParts;
use repo_wiki::search::HybridSearchConfig;
use repo_wiki::types::HnswConfig;
use repo_wiki::workflow::WorkflowPortConfig;
use repo_wiki::WikiConfig;

use crate::config_types::{RepoWikiConfig, WorkflowConfig, DEFAULT_VECTOR_DIM};
use crate::error::ChimeraCliError;

/// 把 L10 `RepoWikiConfig` 映射为 L5 `WikiConfig`(`db_path` 原样落地)。
///
/// # WHY 不在此展开 `~`
/// `db_path` 的 `~` 展开属**落盘路径语义**,由打开点统一经
/// `commands::wiki::expand_db_path` 解析后传入
/// [`repo_wiki_config_to_wiki_config_with_db_path`];映射函数保持纯数据搬运,
/// 既不读环境变量也不做 IO,才能被契约测试逐字段断言。
///
/// # 维度双键的 4 条判定规则(口径 B,实现在 [`resolve_vector_dim`])
/// 1. `vector_dim` 与 `embedding_dim` **同时存在且不等** ⇒ [`ChimeraCliError::ConfigError`]
///    (契约组 3;不静默选维);
/// 2. **仅** `embedding_dim` 存在(`vector_dim` 缺省)⇒ **忽略旧键**,
///    `vector_dim` 取默认 [`DEFAULT_VECTOR_DIM`](512)并 `tracing::warn!` 一次
///    —— 这条与重构前行为**逐字等价**:该键历史上是零消费者死配置,生产恒以 512 开库;
/// 3. 仅 `vector_dim` 存在 ⇒ 生效;
/// 4. 两者都缺省 ⇒ 默认 512。
///
/// # 错误
/// - 维度键冲突(规则 1);
/// - `vector_dim` 超出 `usize` 表示范围(平台相关);
/// - L5 `WikiConfig::from_parts` 的 fail-closed 校验拒绝(越界 `read_pool_size` /
///   `write_queue_capacity` / `vector_dim` / `hnsw.*`)。
///
/// 全部归类为 [`ChimeraCliError::ConfigError`]。
pub fn repo_wiki_config_to_wiki_config(
    cfg: &RepoWikiConfig,
) -> Result<WikiConfig, ChimeraCliError> {
    repo_wiki_config_to_wiki_config_with_db_path(cfg, PathBuf::from(cfg.db_path.as_str()))
}

/// 同 [`repo_wiki_config_to_wiki_config`],但 `db_path` 由调用方显式给出。
///
/// # WHY 需要这个变体
/// 生产打开点拿到的是**已展开 `~`** 的物理路径,而 `RepoWikiConfig.db_path`
/// 存的是用户写法。两条路径必须合流到同一个 `WikiConfig`,否则组合根与命令面
/// 会打开不同的库文件。
///
/// 维度双键的 4 条判定规则与 [`repo_wiki_config_to_wiki_config`] 完全一致
/// (两条出口共用 [`resolve_vector_dim`],不存在「一条判冲突、一条不判」的分叉)。
pub fn repo_wiki_config_to_wiki_config_with_db_path(
    cfg: &RepoWikiConfig,
    db_path: PathBuf,
) -> Result<WikiConfig, ChimeraCliError> {
    let parts = WikiConfigParts {
        db_path,
        vector_dim: resolve_vector_dim(cfg)?,
        wal_enabled: cfg.wal_enabled,
        read_pool_size: cfg.read_pool_size,
        fts_enabled: cfg.fts_enabled,
        hnsw: HnswConfig {
            max_nb_connection: cfg.hnsw.max_nb_connection,
            max_elements: cfg.hnsw.max_elements,
            max_layer: cfg.hnsw.max_layer,
            ef_construction: cfg.hnsw.ef_construction,
            ef_search: cfg.hnsw.ef_search,
        },
        hybrid_search: HybridSearchConfig {
            rrf_k: cfg.hybrid_search.rrf_k,
            dense_weight: cfg.hybrid_search.dense_weight,
            sparse_weight: cfg.hybrid_search.sparse_weight,
        },
        write_queue_capacity: cfg.write_queue_capacity,
    };
    // WHY 必须经 `from_parts`:它把「构造 + validate()」绑成一步,映射点自身即
    // fail-closed,不必依赖下游记得再调校验。
    WikiConfig::from_parts(parts).map_err(|e| {
        ChimeraCliError::ConfigError(format!("repo_wiki 配置映射失败(fail-closed): {e}"))
    })
}

/// 裁决 `repo_wiki` 段的**生效维度**(口径 B 的 4 条判定规则,唯一实现点)
///
/// # WHY 判定放在映射入口而不是加载边界
/// 旧实现用 `#[serde(alias = "embedding_dim")]` 把旧键接到 `vector_dim` 上,后果是
/// **历史上从未被消费的死键复活**:本机 `~/.chimera/omega.yaml` 里的
/// `embedding_dim: 256` 会让生产改以 256 维开库,而既有 SQLite 库与测试夹具是
/// 512 维 ⇒ `BLOB length mismatch`,数据面直接不可用。故旧键降级为独立死字段
/// (`RepoWikiConfig::embedding_dim`),只在**本函数**参与冲突检测与废弃告警,
/// **绝不**流进 `WikiConfigParts`。
///
/// # 4 条规则
/// 1. 两键**同时存在且不等** ⇒ [`ChimeraCliError::ConfigError`]。
///    WHY 显式失败:静默选维会让 HNSW 索引维度与条目嵌入维度错配,表现为运行期
///    `EmbeddingDimensionMismatch`(远晚于配置加载,定位成本高),也可能让用户
///    以为改的是新键、实际生效的是旧键。
/// 2. **仅**旧键存在(`vector_dim` 缺省)⇒ 忽略旧键,取 [`DEFAULT_VECTOR_DIM`],
///    并 `tracing::warn!` 一次提示迁移。WHY 忽略而非读入:与重构前行为逐字等价
///    (该键零消费者,生产恒以 512 开库)。
/// 3. 仅 `vector_dim` 存在 ⇒ 生效。
/// 4. 两者都缺省 ⇒ [`DEFAULT_VECTOR_DIM`]。
///
/// 两键并存且**相等**不构成冲突(用户显式写了同一个值,处置等价于规则 3),
/// 也不告警——告警只服务「旧键仍在误导用户」这一种情形,避免噪声。
fn resolve_vector_dim(cfg: &RepoWikiConfig) -> Result<usize, ChimeraCliError> {
    let effective = match (cfg.vector_dim_is_explicit(), cfg.embedding_dim) {
        // 规则 1:两键并存且不等 ⇒ 显式失败
        (true, Some(legacy)) if legacy != cfg.vector_dim => {
            return Err(ChimeraCliError::ConfigError(format!(
                "repo_wiki 维度键冲突:vector_dim={} 与已废弃的 embedding_dim={} 并存且不等;\
                 请删除 embedding_dim,只保留 vector_dim",
                cfg.vector_dim, legacy
            )));
        }
        // 规则 2:仅旧键存在 ⇒ 忽略旧键 + 告警一次
        (false, Some(legacy)) => {
            tracing::warn!(
                "repo_wiki.embedding_dim={} 是历史上从未生效的废弃键,已忽略并按默认 {} 维开库;\
                 请迁移到 repo_wiki.vector_dim",
                legacy,
                DEFAULT_VECTOR_DIM
            );
            DEFAULT_VECTOR_DIM
        }
        // 规则 3 / 4(以及两键并存且相等):新键生效;缺省时 cfg.vector_dim 已是默认值
        _ => cfg.vector_dim,
    };
    // WHY try_from 而非 as:L5 侧是 usize,`as` 在窄平台会静默截断,
    // 与「配置写错必须看得见」的 fail-closed 纪律相悖。
    usize::try_from(effective).map_err(|e| {
        ChimeraCliError::ConfigError(format!("repo_wiki.vector_dim 超出 usize 范围: {e}"))
    })
}

/// 把 L10 `WorkflowConfig` 映射为 L5 `WorkflowPortConfig`。
///
/// # WHY 用 `..Default::default()` 兜底
/// `cpu_task_kind`(计算面归因键)不进 L10 配置段,保持 L5 默认
/// `TaskKind::Generic`;`..Default::default()` 同时为 P5(B-3)新增字段留位,
/// 使本映射在未来扩字段时不破坏编译。
///
/// # 错误
/// L5 `WorkflowPortConfig::validate()` 拒绝(任一并发上限 `< 1` 或
/// `run_timeout` 为 0)⇒ [`ChimeraCliError::ConfigError`]。
///
/// # `run_timeout` 的来源
/// 直接取 `cfg.run_timeout_ms`;L10 默认段钉的是**生产基线** 900s
/// (重构前 `composition.rs` 的 `WORKFLOW_RUN_TIMEOUT` 硬编码),不是 L5 库默认 300s,
/// 见 [`WorkflowConfig`] 的默认值口径。
pub fn workflow_config_to_port_config(
    cfg: &WorkflowConfig,
) -> Result<WorkflowPortConfig, ChimeraCliError> {
    let port = WorkflowPortConfig {
        max_runs: cfg.max_runs,
        max_parallel: cfg.max_parallel,
        run_timeout: Duration::from_millis(cfg.run_timeout_ms),
        db_read_concurrency: cfg.db_read_concurrency,
        cpu_concurrency: cfg.cpu_concurrency,
        io_concurrency: cfg.io_concurrency,
        subprocess_concurrency: cfg.subprocess_concurrency,
        io_start_interval: Duration::from_millis(cfg.io_start_interval_ms),
        subprocess_start_interval: Duration::from_millis(cfg.subprocess_start_interval_ms),
        aging_tick_threshold: cfg.aging_tick_threshold,
        // W-V8 P3（ADR-370）：CPU 分块开关。默认 0 ⇒ L5 driver 走单闭包路径，
        // 与本映射引入该字段前逐字等价；> 0 时未注册分块执行体的 kind 由 L5
        // 分派面 fail-closed 拒绝（不在本映射面判定）。
        cpu_chunk_size: cfg.cpu_chunk_size,
        ..WorkflowPortConfig::default()
    };
    port.validate().map_err(|e| {
        ChimeraCliError::ConfigError(format!("workflow 配置校验失败(fail-closed): {e}"))
    })?;
    Ok(port)
}
