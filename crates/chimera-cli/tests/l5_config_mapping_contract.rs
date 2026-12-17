//! L5 配置面收敛契约 —— P1 / SubTask 1.1 **红灯**测试（先写失败测试，TDD 守恒）
//!
//! # 锁什么（4 组断言）
//!
//! | 组 | 断言 | 目标 |
//! |---|---|---|
//! | 1 | 旧 YAML/JSON（仅 4 个旧字段）反序列化成功 + 映射后与**重构前运行时默认**逐字段相等 | 旧配置不破坏 + 默认行为逐字等价 |
//! | 2 | 新字段生效（`repo_wiki.read_pool_size=8` / `repo_wiki.vector_dim=384` / `workflow.max_parallel=4`） | 配置面不再谎报 |
//! | 3 | `embedding_dim`（废弃旧键）与 `vector_dim` 同时出现且不等 ⇒ `ConfigError` | 不静默选任一维度 |
//! | 4 | 非法值 fail-closed（`read_pool_size=0`/超上界、`write_queue_capacity=0`/超上界、`vector_dim=0`） | 不静默 clamp |
//!
//! # 现状（SubTask 1.2 / 1.3 落地后）
//!
//! 本文件原为 **SubTask 1.1 红灯**测试，按 spec §5.2 的目标形态书写；L5 侧 API
//! （SubTask 1.2）与 L10 侧配置扩展 + 生产映射（SubTask 1.3）已落地，12 个用例
//! 全部转绿。下表「红灯预期」列保留为**判别基准**：若未来某项回退，对应的失败
//! 原因应落在该列描述的那一处，而不是测试写错。
//!
//! # 目标 API 契约面（SubTask 1.2 / 1.3 必须按此落地）
//!
//! ```text
//! // L10 —— crates/chimera-cli/src/config_types.rs（SubTask 1.3）
//! pub struct RepoWikiConfig {
//!     pub auto_generate: bool,
//!     pub db_path: String,
//!     pub vector_dim: u32,              // 【BREAKING 改名】原 embedding_dim；默认 512；
//!                                        //   **不加 alias**（口径 B：旧键不得复活）
//!     pub embedding_dim: Option<u32>,   // 死字段：只承接旧键，绝不参与映射
//!     pub auto_update_on_commit: bool,
//!     pub wal_enabled: bool,
//!     pub read_pool_size: usize,
//!     pub fts_enabled: bool,
//!     pub hnsw: RepoWikiHnswConfig,             // 线格式与 L5 HnswConfig 同构
//!     pub hybrid_search: RepoWikiHybridSearchConfig, // 线格式与 L5 HybridSearchConfig 同构
//!     pub write_queue_capacity: usize,
//! }
//! pub struct WorkflowConfig { /* 13 字段，见 spec §5.2.8；本契约只用映射到
//!                                 WorkflowPortConfig 的 10 个字段 */ }
//! // ChimeraConfig 新增段：`pub workflow: WorkflowConfig`
//!
//! // L5 —— crates/repo-wiki/src/config/mapping.rs（SubTask 1.2，纯函数，不含 L10 类型）
//! pub struct WikiConfigParts {
//!     pub db_path: std::path::PathBuf,
//!     pub vector_dim: usize,
//!     pub wal_enabled: bool,
//!     pub read_pool_size: usize,
//!     pub fts_enabled: bool,
//!     pub hnsw: HnswConfig,
//!     pub hybrid_search: HybridSearchConfig,
//!     pub write_queue_capacity: usize,
//! }
//! impl WikiConfig { pub fn from_parts(parts: WikiConfigParts) -> Result<WikiConfig, WikiError> }
//!
//! // L5 —— crates/repo-wiki/src/workflow/config.rs（SubTask 1.2）
//! impl WorkflowPortConfig { pub fn validate(&self) -> Result<(), WikiError> }
//! ```
//!
//! # WHY 用 parts 结构而非 8 个位置参数
//!
//! ① 8 位置参数会触发 `clippy::too_many_arguments`（默认阈值 7），而 SubTask 1.2
//! 的验收要求 `cargo clippy -p repo-wiki --all-targets -- -D warnings` 为 0；
//! ② 位置参数顺序错误在测试与实现之间是**静默**的语义错（`wal_enabled` 与
//! `fts_enabled` 同型），命名结构把顺序风险降到 0。
//!
//! # WHY `hnsw` / `hybrid_search` 走线格式转换而非 Rust 字段访问
//!
//! L10 新类型 `RepoWikiHnswConfig` / `RepoWikiHybridSearchConfig` 的 Rust 字段名
//! 不在 spec 中钉死；本契约只锁**必要**性质——它们的线格式与 L5 `HnswConfig` /
//! `HybridSearchConfig` 同构（配置段必须是 L5 结构的镜像）。这样测试不替 1.3
//! 发明 Rust API，同时仍能在 1.3 把字段名写错时红。
//!
//! # 映射接线（SubTask 1.3 落地后）
//!
//! 本文件的 `map_wiki_config` / `map_workflow_port_config` 替身已**删除**，改为直调
//! 生产映射出口 `chimera_cli::config_mapping::repo_wiki_config_to_wiki_config` /
//! `workflow_config_to_port_config`。契约因此测的是生产接线本身，而不是测试自己抄的
//! 副本（假绿）。断言语义逐字未动。
//!
//! # 维度冲突的检测位置（口径 B 修正）
//!
//! 组 3 要求「同时出现 `embedding_dim` 与 `vector_dim` 且不等 ⇒ 显式失败」。
//! 冲突检测落在**映射入口** `repo_wiki_config_to_wiki_config`（不是 serde 加载边界）：
//! 旧实现曾用 `#[serde(alias = "embedding_dim")]` 把旧键接到 `vector_dim` 上，后果是
//! **历史上从未被消费的死键复活** —— 真实用户 `omega.yaml` 里的 `embedding_dim: 256`
//! 会让生产改以 256 维开库，而既有 SQLite 库与夹具是 512 维 ⇒ `BLOB length mismatch`。
//! 口径 B 因此把旧键降级为独立死字段，并要求映射入口能区分「`vector_dim` 缺省」
//! 与「`vector_dim` 显式写出」（前者 + 旧键 ⇒ 忽略旧键取 512 + 告警；后者 + 旧键不等
//! ⇒ `ConfigError`）。
//!
//! # 解析方式说明
//!
//! 用 `serde_yaml` / `serde_json` 直接打 serde 边界（两者均为 `chimera-cli` 已有依赖：
//! `serde_json` 为生产依赖、`serde_yaml` 为 dev-dependency），**不**经
//! `chimera_cli::config::load`（Figment + `CHIMERA_*` env 合并），以避免进程级环境
//! 变量污染造成的假红/假绿（先例：`tests/config_defaults_equivalent.rs` 的串行锁）。
//! 生产加载路径与本契约共用同一套 `Deserialize` impl，故 serde 边界的结论对
//! `config::load` 同样成立。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)] // test-module idiom; E-5 lint 只针对生产码

use std::path::PathBuf;
use std::time::Duration;

use chimera_cli::config_mapping::{
    repo_wiki_config_to_wiki_config, workflow_config_to_port_config,
};
use chimera_cli::config_types::ChimeraConfig;
use chimera_cli::error::ChimeraCliError;
use nexus_compute::TaskKind;
use repo_wiki::search::HybridSearchConfig;
use repo_wiki::types::{HnswConfig, MAX_READ_POOL_SIZE, MAX_WRITE_QUEUE_CAPACITY};
use repo_wiki::WikiConfig;

// === serde 边界辅助（测的是反序列化本身，非映射） ===

/// 把 YAML 配置文本解析为 `ChimeraConfig`；失败一律归类为 `ConfigError`
/// （与生产 `main.rs` 把 `config::load` 失败包成 `ChimeraCliError::ConfigError`
/// → 退出码 1 的口径一致）。
fn parse_yaml(yaml: &str) -> Result<ChimeraConfig, ChimeraCliError> {
    serde_yaml::from_str::<ChimeraConfig>(yaml)
        .map_err(|e| ChimeraCliError::ConfigError(format!("加载配置失败:{e}")))
}

/// JSON 变体（JSON 是 YAML 子集；用于证明旧配置在两种写法下都不破坏）。
fn parse_json(json: &str) -> Result<ChimeraConfig, ChimeraCliError> {
    serde_json::from_str::<ChimeraConfig>(json)
        .map_err(|e| ChimeraCliError::ConfigError(format!("加载配置失败:{e}")))
}

// === 夹具 ===

/// 旧配置（仅 4 个旧字段），维度键取 **512**。
///
/// WHY 取 512 而非历史默认 256：契约要求「映射后与重构前运行时默认逐字相等」，
/// 而旧键取值的口径（alias 读入 vs 保持死字段语义）由 SubTask 1.3 裁决。取 512
/// 使该断言在两种口径下都成立（口径 A：alias 读入 512 = L5 默认；口径 B：旧键被
/// 忽略 → 走新默认 512），从而把红灯原因锁定在「映射未实现」而非「口径分歧」。
/// 历史默认 256 的向后兼容由 [`group1_legacy_compat_and_default_equivalence::
/// legacy_yaml_with_historical_embedding_dim_still_loads`] 单独锁「不破坏」。
const LEGACY_FOUR_FIELD_YAML: &str = r#"
repo_wiki:
  auto_generate: true
  db_path: "~/.aether/wiki.db"
  embedding_dim: 512
  auto_update_on_commit: true
"#;

/// 同上夹具的 JSON 写法（JSON 是 YAML 子集）。
const LEGACY_FOUR_FIELD_JSON: &str = r#"{
  "repo_wiki": {
    "auto_generate": true,
    "db_path": "~/.aether/wiki.db",
    "embedding_dim": 512,
    "auto_update_on_commit": true
  }
}"#;

/// 旧配置（仅 4 个旧字段），维度键取**历史默认 256**（重构前该字段零消费者）。
const LEGACY_HISTORICAL_DIM_YAML: &str = r#"
repo_wiki:
  auto_generate: true
  db_path: "~/.aether/wiki.db"
  embedding_dim: 256
  auto_update_on_commit: true
"#;

/// 新字段夹具：`read_pool_size=8` / `vector_dim=384` / `workflow.max_parallel=4`。
const NEW_FIELDS_YAML: &str = r#"
repo_wiki:
  db_path: "/tmp/chimera-l5-contract.db"
  vector_dim: 384
  read_pool_size: 8
workflow:
  max_parallel: 4
"#;

/// 维度冲突夹具：alias 旧键 256 与新键 512 并存且不等。
const DIMENSION_CONFLICT_YAML: &str = r#"
repo_wiki:
  db_path: "/tmp/chimera-l5-contract.db"
  embedding_dim: 256
  vector_dim: 512
"#;

// === 组 1：旧 YAML 兼容 + 默认等价 ===

/// 组 1 —— 旧配置不破坏 + 映射后与重构前运行时默认逐字段相等。
mod group1_legacy_compat_and_default_equivalence {
    use super::*;

    /// 测：仅含 4 个旧字段的 YAML（维度键 = 512）必须能反序列化，且映射出的
    /// `WikiConfig` 与 `WikiConfig { db_path, ..Default::default() }` **逐字段相等**。
    ///
    /// WHY：P1 的核心承诺是「新增能力默认等价」——L10 配置面扩张后，旧用户的
    /// `omega.yaml` 既不能加载失败，也不能让 L5 存储面偏离重构前的运行时默认值
    /// （`store.rs` 的 `WikiStore::open` = `WikiConfig { db_path, ..Default::default() }`）。
    ///
    /// 红灯预期：`RepoWikiConfig` 无 `vector_dim`/`wal_enabled`/`read_pool_size`/
    /// `fts_enabled`/`hnsw`/`hybrid_search`/`write_queue_capacity` 字段，且
    /// `WikiConfig::from_parts` / `WikiConfigParts` 不存在 ⇒ 编译期红。
    #[test]
    fn legacy_yaml_maps_to_pre_refactor_wiki_defaults() {
        let cfg = parse_yaml(LEGACY_FOUR_FIELD_YAML)
            .expect("仅含 4 个旧字段的 YAML 必须能反序列化（旧配置不破坏）");
        let expected = WikiConfig {
            db_path: PathBuf::from(cfg.repo_wiki.db_path.as_str()),
            ..WikiConfig::default()
        };

        let mapped = repo_wiki_config_to_wiki_config(&cfg.repo_wiki)
            .expect("旧配置映射到 WikiConfig 必须成功（默认等价，不得 fail-closed 误伤）");

        assert_eq!(
            mapped.db_path, expected.db_path,
            "字段 db_path 映射后应为 {:?}（L10 repo_wiki.db_path 原样落地）",
            expected.db_path
        );
        assert_eq!(
            mapped.vector_dim, expected.vector_dim,
            "字段 vector_dim 映射后应为 {}（与重构前运行时默认逐字相等）",
            expected.vector_dim
        );
        assert_eq!(
            mapped.wal_enabled, expected.wal_enabled,
            "字段 wal_enabled 映射后应为 {}（与重构前运行时默认逐字相等）",
            expected.wal_enabled
        );
        assert_eq!(
            mapped.read_pool_size, expected.read_pool_size,
            "字段 read_pool_size 映射后应为 {}（与重构前运行时默认逐字相等）",
            expected.read_pool_size
        );
        assert_eq!(
            mapped.fts_enabled, expected.fts_enabled,
            "字段 fts_enabled 映射后应为 {}（与重构前运行时默认逐字相等）",
            expected.fts_enabled
        );
        assert_eq!(
            mapped.hnsw, expected.hnsw,
            "字段 hnsw 映射后应等于 HnswConfig::default()（L10 段线格式须与 L5 同构）"
        );
        assert_eq!(
            mapped.hybrid_search, expected.hybrid_search,
            "字段 hybrid_search 映射后应等于 HybridSearchConfig::default()（L10 段线格式须与 L5 同构）"
        );
        assert_eq!(
            mapped.write_queue_capacity, expected.write_queue_capacity,
            "字段 write_queue_capacity 映射后应为 {}（与重构前运行时默认逐字相等）",
            expected.write_queue_capacity
        );

        // 逐字钉住重构前默认值（防止 `WikiConfig::default()` 与 L10 默认段同时漂移）
        assert_eq!(
            mapped.vector_dim, 512,
            "vector_dim 必须为 512（L5 默认，与 CLV 对齐）"
        );
        assert!(mapped.wal_enabled, "wal_enabled 必须为 true（L5 默认）");
        assert_eq!(
            mapped.read_pool_size, 2,
            "read_pool_size 必须为 2（L5 默认）"
        );
        assert!(mapped.fts_enabled, "fts_enabled 必须为 true（L5 默认）");
        assert_eq!(
            mapped.hnsw,
            HnswConfig::default(),
            "hnsw 必须为 HnswConfig::default()"
        );
        assert_eq!(
            mapped.hybrid_search,
            HybridSearchConfig::default(),
            "hybrid_search 必须为 HybridSearchConfig::default()"
        );
        assert_eq!(
            mapped.write_queue_capacity, 1024,
            "write_queue_capacity 必须为 1024（L5 默认）"
        );
    }

    /// 测：旧配置缺 `workflow` 段时，映射出的 `WorkflowPortConfig` 逐字段等于
    /// **生产基线**。
    ///
    /// WHY 不用 `WorkflowPortConfig::default()` 做比较对象（口径修正）：
    /// 该断言原本写成「映射结果与 `WorkflowPortConfig::default()` 逐字段相等」，
    /// 但 **L5 库默认 `run_timeout` 是 300s，而生产基线是 900s** —— 重构前
    /// `composition.rs` 硬编码 `WORKFLOW_RUN_TIMEOUT = 900s`（等待上限
    /// `WORKFLOW_WAIT_TIMEOUT = 900s + 30s 宽限 = 930s`）。若默认段取 L5 库值，
    /// CI 评估（`chimera evolve` 跑 `cargo test`）的运行级 deadline 会从 900s
    /// 静默缩到 300s。故本契约**显式钉住生产基线**而非库默认；其余 10 项生产基线
    /// 与 L5 库默认同值，不受影响。
    ///
    /// 红灯预期：`ChimeraConfig` 无 `workflow` 段（`WorkflowConfig` 类型不存在），
    /// 且 `WorkflowPortConfig::validate()` 不存在 ⇒ 编译期红。
    #[test]
    fn legacy_yaml_maps_to_pre_refactor_workflow_port_defaults() {
        let cfg = parse_yaml(LEGACY_FOUR_FIELD_YAML)
            .expect("仅含 4 个旧字段的 YAML 必须能反序列化（旧配置不破坏）");

        let mapped = workflow_config_to_port_config(&cfg.workflow)
            .expect("旧配置映射到 WorkflowPortConfig 必须成功（默认等价，不得 fail-closed 误伤）");

        // 逐字钉住生产基线（不与 `WorkflowPortConfig::default()` 对拍，见本用例 doc）
        assert_eq!(mapped.max_runs, 64, "max_runs 必须为 64");
        assert_eq!(mapped.max_parallel, 8, "max_parallel 必须为 8");
        assert_eq!(
            mapped.run_timeout,
            Duration::from_secs(900),
            "run_timeout 必须为 900s（生产基线 = 重构前 WORKFLOW_RUN_TIMEOUT 硬编码；L5 库默认是 300s）"
        );
        assert_eq!(
            mapped.db_read_concurrency, 8,
            "db_read_concurrency 必须为 8"
        );
        assert_eq!(mapped.cpu_concurrency, 8, "cpu_concurrency 必须为 8");
        assert_eq!(mapped.io_concurrency, 8, "io_concurrency 必须为 8");
        assert_eq!(
            mapped.subprocess_concurrency, 4,
            "subprocess_concurrency 必须为 4"
        );
        assert_eq!(
            mapped.io_start_interval,
            Duration::ZERO,
            "io_start_interval 必须为 ZERO（只限并发，不限启动间隔）"
        );
        assert_eq!(
            mapped.subprocess_start_interval,
            Duration::ZERO,
            "subprocess_start_interval 必须为 ZERO（只限并发，不限启动间隔）"
        );
        assert_eq!(
            mapped.aging_tick_threshold, 256,
            "aging_tick_threshold 必须为 256"
        );
        assert_eq!(
            mapped.cpu_task_kind,
            TaskKind::Generic,
            "cpu_task_kind 必须为 TaskKind::Generic（L10 段不覆盖计算面归因键）"
        );
    }

    /// 测：仅含 4 个旧字段的 **JSON** 写法同样反序列化成功并映射出默认等价配置。
    ///
    /// WHY：配置面同时经 YAML（`omega.yaml`）与 JSON（工具链/脚本产出）进入，
    /// 旧键兼容不能只在 YAML 下成立。
    ///
    /// 红灯预期：同 [`legacy_yaml_maps_to_pre_refactor_wiki_defaults`]（字段/映射 API 未实现）。
    #[test]
    fn legacy_json_deserializes_and_maps_to_defaults() {
        let cfg = parse_json(LEGACY_FOUR_FIELD_JSON)
            .expect("仅含 4 个旧字段的 JSON 必须能反序列化（旧配置不破坏）");
        let mapped = repo_wiki_config_to_wiki_config(&cfg.repo_wiki)
            .expect("JSON 旧配置映射到 WikiConfig 必须成功（默认等价）");

        assert_eq!(
            mapped.vector_dim, 512,
            "JSON 旧配置映射后 vector_dim 应为 512（与重构前运行时默认逐字相等）"
        );
        assert_eq!(
            mapped.read_pool_size, 2,
            "JSON 旧配置映射后 read_pool_size 应为 2（与重构前运行时默认逐字相等）"
        );
        assert_eq!(
            mapped.write_queue_capacity, 1024,
            "JSON 旧配置映射后 write_queue_capacity 应为 1024（与重构前运行时默认逐字相等）"
        );
    }

    /// 测：带**历史默认 `embedding_dim: 256`** 的旧配置必须仍能加载（不破坏）。
    ///
    /// WHY：重构前 `embedding_dim`（默认 256）是零消费者死配置，真实用户 `omega.yaml`
    /// 里普遍留着这个键。BREAKING 改名不得让这些配置加载失败。
    ///
    /// 本用例**不**断言 alias 读入后的维度取值：口径（alias 读入 vs 保持死字段语义）
    /// 由 SubTask 1.3 裁决，两种实现都必须满足「旧键存在不导致加载失败」；
    /// 「两键并存且不等必须显式失败」由组 3 单独锁。
    ///
    /// 红灯预期：`RepoWikiConfig` 无 `vector_dim` 字段（映射替身引用它）⇒ 编译期红。
    #[test]
    fn legacy_yaml_with_historical_embedding_dim_still_loads() {
        let cfg = parse_yaml(LEGACY_HISTORICAL_DIM_YAML).expect(
            "含历史 embedding_dim: 256 的旧配置必须仍能反序列化（BREAKING 改名不得破坏旧配置）",
        );

        assert!(
            cfg.repo_wiki.auto_generate,
            "旧键 auto_generate 必须仍可读（默认 true）"
        );
        assert_eq!(
            cfg.repo_wiki.db_path, "~/.aether/wiki.db",
            "旧键 db_path 必须仍可读且原值保留"
        );
        assert!(
            cfg.repo_wiki.auto_update_on_commit,
            "旧键 auto_update_on_commit 必须仍可读（默认 true）"
        );
    }
}

// === 组 2：新字段生效 ===

/// 组 2 —— 新字段必须真正生效（配置面不再谎报）。
mod group2_new_fields_take_effect {
    use super::*;

    /// 测：`repo_wiki.read_pool_size = 8` 与 `repo_wiki.vector_dim = 384` 映射后
    /// 对应 `WikiConfig` 字段等于设定值。
    ///
    /// WHY：今天 L5 其余 7 项全部锁死在默认值（`store.rs` 的
    /// `WikiConfig { db_path, ..Default::default() }`），用户改 `omega.yaml` 无效
    /// ——这是 P0 取证的「配置谎报」。P1 必须让配置面真正可调。
    ///
    /// 红灯预期：`RepoWikiConfig` 无 `vector_dim` / `read_pool_size` 字段，
    /// `WikiConfig::from_parts` / `WikiConfigParts` 不存在 ⇒ 编译期红。
    #[test]
    fn new_repo_wiki_fields_are_honored() {
        let cfg = parse_yaml(NEW_FIELDS_YAML).expect("新字段夹具必须能反序列化");

        assert_eq!(
            cfg.repo_wiki.read_pool_size, 8,
            "L10 配置面必须承载 repo_wiki.read_pool_size = 8（当前该字段不存在）"
        );
        assert_eq!(
            cfg.repo_wiki.vector_dim, 384,
            "L10 配置面必须承载 repo_wiki.vector_dim = 384（当前该字段不存在）"
        );

        let mapped = repo_wiki_config_to_wiki_config(&cfg.repo_wiki)
            .expect("区间内的新字段值必须映射成功（fail-closed 不得误伤合法值）");

        assert_eq!(
            mapped.read_pool_size, 8,
            "字段 read_pool_size 映射后应为 8（用户设定值必须生效，不得回落到默认 2）"
        );
        assert_eq!(
            mapped.vector_dim, 384,
            "字段 vector_dim 映射后应为 384（用户设定值必须生效，不得回落到默认 512）"
        );
    }

    /// 测：`workflow.max_parallel = 4` 映射后 `WorkflowPortConfig.max_parallel` 等于设定值。
    ///
    /// WHY：生产装配面今天只覆盖 `run_timeout`（`composition.rs` 的
    /// `WORKFLOW_RUN_TIMEOUT = 900s`），DAG 在飞窗口恒为默认 8，用户无法调优。
    ///
    /// 红灯预期：`ChimeraConfig` 无 `workflow` 段 + `WorkflowPortConfig::validate()`
    /// 不存在 ⇒ 编译期红。
    #[test]
    fn new_workflow_fields_are_honored() {
        let cfg = parse_yaml(NEW_FIELDS_YAML).expect("新字段夹具必须能反序列化");

        assert_eq!(
            cfg.workflow.max_parallel, 4,
            "L10 配置面必须承载 workflow.max_parallel = 4（当前 workflow 段不存在）"
        );

        let mapped = workflow_config_to_port_config(&cfg.workflow)
            .expect("区间内的新字段值必须映射成功（fail-closed 不得误伤合法值）");

        assert_eq!(
            mapped.max_parallel, 4,
            "字段 max_parallel 映射后应为 4（用户设定值必须生效，不得回落到默认 8）"
        );
    }
}

// === 组 3：维度冲突显式失败 ===

/// 组 3 —— `embedding_dim`(alias) 与 `vector_dim` 并存且不等 ⇒ 显式 `ConfigError`。
mod group3_dimension_conflict_fails_explicitly {
    use super::*;

    /// 测：配置同时含 `embedding_dim: 256`（alias）与 `vector_dim: 512` 且不相等时，
    /// 整条「加载 → 映射 → 校验」管线必须返回 `ConfigError`，**不得**静默选任一维度。
    ///
    /// WHY：spec B-1 / R-03 —— 静默选维会让 HNSW 索引维度与条目嵌入维度错配，
    /// 表现为运行期 `EmbeddingDimensionMismatch`（远晚于配置加载，定位成本高）；
    /// 也可能让用户以为改的是新键、实际生效的是旧键。配置冲突必须在加载边界显式失败。
    ///
    /// 红灯预期：今天 `RepoWikiConfig` 只有 `embedding_dim`，`vector_dim` 是未知键被
    /// 静默忽略 ⇒ 管线会成功并静默产出 256 ⇒ 断言失败（红）；同时 `vector_dim` 字段
    /// 与 `from_parts` 未实现 ⇒ 编译期红。
    #[test]
    fn both_dimension_keys_with_different_values_must_fail() {
        let outcome = parse_yaml(DIMENSION_CONFLICT_YAML)
            .and_then(|cfg| repo_wiki_config_to_wiki_config(&cfg.repo_wiki));

        match outcome {
            Err(error) => assert_eq!(
                error.kind(),
                "ConfigError",
                "维度冲突必须以 ConfigError 显式失败（退出码 1 口径），实得错误类别：{error:?}"
            ),
            Ok(config) => panic!(
                "维度冲突（embedding_dim=256 与 vector_dim=512 并存且不等）必须显式失败，\
                 不得静默选任一维度；实得静默映射结果 vector_dim = {}",
                config.vector_dim
            ),
        }
    }
}

// === 组 4：非法值 fail-closed ===

/// 组 4 —— 非法值必须显式失败（映射阶段或 `validate()` 阶段均可），不得静默 clamp。
mod group4_illegal_values_fail_closed {
    use super::*;

    /// 越界读池探针：恰在上界之上（当前常量下 = 65）。
    ///
    /// WHY 取「上界 + 1」而非天文数字：不会先造成文件句柄耗尽，断言失败因此能稳定
    /// 归因于「缺少上界校验」；上界真值源是 L5 生产常量，禁止在测试里重复字面量。
    const OVER_LIMIT_READ_POOL_SIZE: usize = MAX_READ_POOL_SIZE + 1;
    /// 越界写队列探针：恰在上界之上（当前常量下 = 65_537）。
    const OVER_LIMIT_WRITE_QUEUE_CAPACITY: usize = MAX_WRITE_QUEUE_CAPACITY + 1;

    /// 断言「加载成功（配置面接受该键）+ 映射/校验显式失败 + 不得静默 clamp」。
    fn assert_fail_closed(yaml: &str, what: &str) {
        let cfg = parse_yaml(yaml)
            .unwrap_or_else(|e| panic!("{what}：非法值配置必须能被 L10 配置面接受（失败点在映射/校验，而非加载），实得加载失败：{e}"));

        match repo_wiki_config_to_wiki_config(&cfg.repo_wiki) {
            Err(error) => assert_eq!(
                error.kind(),
                "ConfigError",
                "{what}：必须以 ConfigError 显式失败（fail-closed），实得错误类别：{error:?}"
            ),
            Ok(config) => panic!(
                "{what}：非法值必须显式失败，不得静默 clamp；\
                 实得静默映射结果 read_pool_size = {} / write_queue_capacity = {} / vector_dim = {}",
                config.read_pool_size, config.write_queue_capacity, config.vector_dim
            ),
        }
    }

    /// 测：`read_pool_size = 0` ⇒ 显式失败（读池为 0 会让读路径无连接可用）。
    ///
    /// 红灯预期：`RepoWikiConfig` 无 `read_pool_size` 字段 + `from_parts` 不存在 ⇒ 编译期红。
    #[test]
    fn zero_read_pool_size_fails_closed() {
        assert_fail_closed(
            r#"
repo_wiki:
  db_path: "/tmp/chimera-l5-contract.db"
  read_pool_size: 0
"#,
            "read_pool_size = 0",
        );
    }

    /// 测：`read_pool_size` 超上界（当前 = 65）⇒ 显式失败（防连接句柄耗尽）。
    ///
    /// 红灯预期：同上（字段 + 映射 API 未实现）；实现后若只 clamp 到 64 亦判红。
    #[test]
    fn over_limit_read_pool_size_fails_closed() {
        assert_fail_closed(
            &format!(
                r#"
repo_wiki:
  db_path: "/tmp/chimera-l5-contract.db"
  read_pool_size: {OVER_LIMIT_READ_POOL_SIZE}
"#
            ),
            &format!("read_pool_size = {OVER_LIMIT_READ_POOL_SIZE}（上界 {MAX_READ_POOL_SIZE}）"),
        );
    }

    /// 测：`write_queue_capacity = 0` ⇒ 显式失败（tokio mpsc 退化为 rendezvous）。
    ///
    /// 红灯预期：`RepoWikiConfig` 无 `write_queue_capacity` 字段 + `from_parts` 不存在
    /// ⇒ 编译期红。
    #[test]
    fn zero_write_queue_capacity_fails_closed() {
        assert_fail_closed(
            r#"
repo_wiki:
  db_path: "/tmp/chimera-l5-contract.db"
  write_queue_capacity: 0
"#,
            "write_queue_capacity = 0",
        );
    }

    /// 测：`write_queue_capacity` 超上界（当前 = 65_537）⇒ 显式失败（防队列预分配 OOM）。
    ///
    /// 红灯预期：同上；实现后若只 clamp 到 65_536 亦判红。
    #[test]
    fn over_limit_write_queue_capacity_fails_closed() {
        assert_fail_closed(
            &format!(
                r#"
repo_wiki:
  db_path: "/tmp/chimera-l5-contract.db"
  write_queue_capacity: {OVER_LIMIT_WRITE_QUEUE_CAPACITY}
"#
            ),
            &format!(
                "write_queue_capacity = {OVER_LIMIT_WRITE_QUEUE_CAPACITY}（上界 {MAX_WRITE_QUEUE_CAPACITY}）"
            ),
        );
    }

    /// 测：`vector_dim = 0` ⇒ 显式失败（0 维向量会让 HNSW 建图/相似度计算失效）。
    ///
    /// WHY 单独锁：L5 现有 `validate()` 只校验 `read_pool_size` 与
    /// `write_queue_capacity`，`vector_dim` 无任何边界 —— SubTask 1.2 必须补
    /// `1..=MAX_VECTOR_DIM`（spec §P1-2）。
    ///
    /// 红灯预期：`RepoWikiConfig` 无 `vector_dim` 字段 + `from_parts` 不存在 ⇒ 编译期红；
    /// 实现后若 `validate()` 仍不校验 `vector_dim`，本用例将以「静默映射结果
    /// vector_dim = 0」判红。
    #[test]
    fn zero_vector_dim_fails_closed() {
        assert_fail_closed(
            r#"
repo_wiki:
  db_path: "/tmp/chimera-l5-contract.db"
  vector_dim: 0
"#,
            "vector_dim = 0",
        );
    }
}
