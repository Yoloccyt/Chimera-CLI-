//! Chimera CLI 配置类型定义 — 15 个顶层 section 的纯数据结构
//!
//! 对应架构层:L10 Interface(chimera-cli 自有模块);加载逻辑同在 chimera-cli
//! (`config.rs` 的 figment 合并 / omega.yaml 模板)
//!
//! ## 设计决策
//! - 子配置全部派生 `Default`,避免在 `ChimeraConfig::default` 中重复初始化
//! - `providers` 的 `capabilities` 用 `Vec<String>` 而非枚举,保持向前兼容(新能力不需改代码)
//! - `mcp.servers` 用统一 struct + `Option` 字段,兼容 stdio/http/db 三种传输
//!
//! ## 归属迁移史
//! - Phase IV F1:曾自 `chimera-cli/src/config.rs` 迁出纯数据类型到 L1 nexus-core
//! - B3/ADR-313(2026-11-15):迁回唯一真实消费者 chimera-cli——L2-L9 生产代码
//!   对该 30 个类型零消费(全仓 grep 实证),L1 层不应承载 CLI 域配置;
//!   `config.rs` 经 `pub use crate::config_types::*;` 保持旧路径,调用面零 diff
//! - `NexusConfig::default()` 的 `env!("CARGO_PKG_VERSION")` 现取 chimera-cli 版本,
//!   与 workspace.package.version 同值(workspace 继承),序列化输出无变化

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

// === 顶层配置结构 ===

/// Chimera CLI 顶层配置(对应 omega.yaml 根结构)
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct ChimeraConfig {
    /// Nexus 元信息
    pub nexus: NexusConfig,
    /// Quest 长期任务配置
    pub quest: QuestConfig,
    /// 思考切换治理(TTG)
    pub thinking_toggle: ThinkingToggleConfig,
    /// Repo Wiki 知识库
    pub repo_wiki: RepoWikiConfig,
    /// L5 工作流端口资源界（P1 配置面收敛；映射到 `WorkflowPortConfig`）
    pub workflow: WorkflowConfig,
    /// 模型路由器
    pub model_router: ModelRouterConfig,
    /// 全维稀疏架构(OSA)
    pub osa: OsaConfig,
    /// KV 块语义路由器(KVBSR)
    pub kvbsr: KvbsrConfig,
    /// 生产者-验证者循环(PVL)
    pub pvl: PvlConfig,
    /// 多步预测执行(MTPE)
    pub mtpe: MtpeConfig,
    /// 聚集执行协议(GQEP)
    pub gqep: GqepConfig,
    /// 安全核心(SecCore)
    pub seccore: SeccoreConfig,
    /// 工具运行时策略(F-01/ADR-246)——策略环声明式规则源
    pub tool_policy: ToolPolicyConfig,
    /// MCP 网格
    pub mcp: McpConfig,
    /// 在线进化(GSOE)
    pub evolution: EvolutionConfig,
    /// 监控(Prometheus/Grafana)
    pub monitoring: MonitoringConfig,
    /// 策略封顶守卫(推理悖论主动降级闭环,ADR-063)启用开关
    ///
    /// 默认 `false`(off):关闭时 `spawn_strategy_cap_subscriber` 不挂载,
    /// 行为与未引入本字段前完全一致;开启后 L8 StrategyCapGuard 消费
    /// `CoordinationRatioReported` ratio 反馈驱动审议策略封顶降档/升档,
    /// 封顶变更发布 `ParliamentStrategyCapChanged` 观测事件。
    #[serde(default)]
    pub enable_strategy_cap: bool,
    /// Hook 审计链(W-H / ADR-327:nexus-hook L9 复活面,修订 ADR-229 D5)
    ///
    /// 默认 `enabled=false`:零默认行为变化(组合根不注册 HookedToolProvider);
    /// `hooks` feature(--features hooks)门控执行面接线,数据段无条件存在
    /// (serde 形状跨 feature 稳定,G-69 对拍门单一形态)。
    #[serde(default)]
    pub hooks: HooksConfig,
}

/// Hook 审计链设置(W-H / ADR-327)
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct HooksConfig {
    /// 审计链开关(默认 false:组合根不注册 HookedToolProvider,零行为)
    pub enabled: bool,
    /// hook 挂载 TOML 路径(None = `~/.chimera/hooks.toml`,格式见
    /// nexus-hook `HookConfig::from_toml`:trust + [[pre_tool_use]]/[[post_tool_use]])
    pub config_path: Option<String>,
    /// 项目信任级别(trusted/ask/untrusted;nexus-hook 语义:仅 trusted 执行,
    /// ask=未确认不执行 fail-closed,untrusted=一律不执行)
    pub trust: String,
    /// PreToolUse 触发预算(ms;超时=放行+warn,审计面故障不拦截执行,ADR-327 D3)
    pub pre_timeout_ms: u64,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            config_path: None,
            trust: "ask".to_string(),
            pre_timeout_ms: 5_000,
        }
    }
}

/// Nexus 元信息
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct NexusConfig {
    /// 配置版本号(与 workspace.package.version 对齐)
    pub version: String,
}

impl Default for NexusConfig {
    fn default() -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Quest 长期任务配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct QuestConfig {
    /// 是否自动分解 Quest 为子任务
    pub auto_decompose: bool,
    /// 单个 Quest 最大任务数(防止无限分解)
    pub max_tasks_per_quest: u32,
    /// 默认截止时间(小时)
    pub default_deadline_hours: u32,
    /// 检查点间隔(操作次数，legacy：引擎不直接消费)
    pub checkpoint_interval_ops: u32,
    /// 检查点间隔(分钟，legacy：供宿主节流)
    pub checkpoint_interval_minutes: u32,
    /// 检查点间隔（任务数，显式映射到 quest-engine；None=引擎默认 3）
    #[serde(default)]
    pub checkpoint_interval_tasks: Option<u32>,
}

impl Default for QuestConfig {
    fn default() -> Self {
        Self {
            auto_decompose: true,
            max_tasks_per_quest: 20,
            default_deadline_hours: 168,
            checkpoint_interval_ops: 100,
            checkpoint_interval_minutes: 10,
            checkpoint_interval_tasks: None,
        }
    }
}

impl QuestConfig {
    /// 将 CLI 配置显式映射为 L9 引擎配置；legacy 字段非默认时告警（不静默 no-op）。
    #[must_use]
    pub fn to_engine(&self) -> quest_engine::QuestConfig {
        let defaults = Self::default();
        if self.checkpoint_interval_ops != defaults.checkpoint_interval_ops {
            tracing::warn!(
                value = self.checkpoint_interval_ops,
                "quest.checkpoint_interval_ops 为 legacy 字段，已被 checkpoint_interval_tasks 取代，未生效"
            );
        }
        if self.default_deadline_hours != defaults.default_deadline_hours {
            tracing::warn!(
                value = self.default_deadline_hours,
                "quest.default_deadline_hours 未接入 L9 引擎（保留解析）"
            );
        }
        if self.checkpoint_interval_minutes != defaults.checkpoint_interval_minutes {
            tracing::warn!(
                value = self.checkpoint_interval_minutes,
                "quest.checkpoint_interval_minutes 仅作宿主节流建议，不写入引擎"
            );
        }
        let default_interval = quest_engine::QuestConfig::default().checkpoint_interval;
        quest_engine::QuestConfig {
            max_tasks_per_quest: self.max_tasks_per_quest.clamp(1, 64),
            auto_decompose: self.auto_decompose,
            checkpoint_interval: self.checkpoint_interval_tasks.unwrap_or(default_interval),
            ..quest_engine::QuestConfig::default()
        }
    }
}

/// 思考切换治理(TTG)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct ThinkingToggleConfig {
    /// 默认思考模式:NonThinking / Lite / Deep / Max / Auto
    pub default_mode: String,
    /// Auto 模式下的自动切换阈值
    pub auto_thresholds: AutoThresholdsConfig,
}

impl Default for ThinkingToggleConfig {
    fn default() -> Self {
        Self {
            default_mode: "Auto".to_string(),
            auto_thresholds: AutoThresholdsConfig::default(),
        }
    }
}

/// Auto 模式阈值(复杂度 + 风险双维度)
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct AutoThresholdsConfig {
    /// 非思考模式阈值
    pub non_thinking: ThresholdEntry,
    /// 轻量思考阈值
    pub lite: ThresholdEntry,
    /// 深度思考阈值
    pub deep: ThresholdEntry,
    /// 最大思考阈值
    pub max: ThresholdEntry,
}

impl Default for AutoThresholdsConfig {
    fn default() -> Self {
        Self {
            non_thinking: ThresholdEntry {
                complexity: 0.1,
                risk: "Low".to_string(),
            },
            lite: ThresholdEntry {
                complexity: 0.4,
                risk: "Medium".to_string(),
            },
            deep: ThresholdEntry {
                complexity: 0.7,
                risk: "High".to_string(),
            },
            max: ThresholdEntry {
                complexity: 0.9,
                risk: "Critical".to_string(),
            },
        }
    }
}

/// 单个阈值条目
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct ThresholdEntry {
    /// 复杂度阈值(0.0-1.0)
    pub complexity: f64,
    /// 风险等级:Low / Medium / High / Critical
    pub risk: String,
}

/// `vector_dim` 的默认值（与 L5 `WikiConfig::default().vector_dim` 同值，与 CLV 512 维对齐）
///
/// WHY 提为具名常量而不是在两处写 `512`：映射入口的「仅旧键存在 ⇒ 取默认值」
/// 分支（见 `crate::config_mapping`）与本结构 `Default` 必须取同一个数，
/// 写字面量就是第二个真值源（本仓已有三次双源死：.sh/.ps1 谓词、
/// event_types 镜像、layer map）。
pub const DEFAULT_VECTOR_DIM: u32 = 512;

/// Repo Wiki 知识库配置（P1 配置面收敛：8 项 L5 存储面参数全部可调）
///
/// # WHY 从 4 字段扩到 11 字段
/// 重构前 L10 只有 `auto_generate` / `db_path` / `embedding_dim` /
/// `auto_update_on_commit` 四个键，而 L5 存储面真正决定行为的 8 项
/// （`vector_dim` / `wal_enabled` / `read_pool_size` / `fts_enabled` /
/// `hnsw` / `hybrid_search` / `write_queue_capacity`）全部锁死在
/// `WikiConfig::default()` 里 —— 用户改 `omega.yaml` 无效，属「配置面谎报」。
/// 本结构把它们提升为可配置项，经 `crate::config_mapping` 映射到 L5。
///
/// # 默认值口径
/// 每一项默认值都与 L5 `WikiConfig::default()` **同值**，使「配置面扩张」
/// 不改变任何未显式配置用户的运行时行为（契约测试组 1 逐字段锁定）。
///
/// # 维度双键（口径 B：旧键 `embedding_dim` 必须是**死字段**）
/// `embedding_dim` 历史上是**零消费者**死配置：重构前生产恒以
/// `WikiConfig::default().vector_dim = 512` 开库，写在 `omega.yaml` 里的
/// 256 从未生效。若把它 alias 到 `vector_dim`，这个死键会**复活**——
/// 既有 512 维 SQLite 库会被 256 维打开 ⇒ `BLOB length mismatch`，
/// 数据面直接不可用。故本结构**不给 `vector_dim` 加 alias**，旧键由独立死字段
/// [`RepoWikiConfig::embedding_dim`] 承接，仅用于冲突检测与废弃告警，
/// 判定规则全部落在映射入口（见 `crate::config_mapping`）。
///
/// # WHY 需要 `from = RepoWikiConfigWire`
/// 映射入口要区分「`vector_dim` 缺省」与「`vector_dim` 显式写出」：
/// 前者 + 旧键存在 ⇒ 必须忽略旧键取默认 512（与重构前逐字等价），
/// 后者 + 旧键不等 ⇒ 必须显式失败。派生 `Deserialize` 的容器级
/// `#[serde(default)]` 会把「缺省」与「等于默认值」压成同一个 `u32`，
/// 这条信息在加载边界就丢了，故由 Wire 以 `Option<u32>` 承接两个维度键。
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(from = "RepoWikiConfigWire")]
pub struct RepoWikiConfig {
    /// 是否自动生成 Wiki
    pub auto_generate: bool,
    /// Wiki 数据库路径
    pub db_path: String,
    /// 嵌入向量维度（默认 [`DEFAULT_VECTOR_DIM`]；**不**接受旧键 `embedding_dim`）
    pub vector_dim: u32,
    /// 已废弃的旧键 `embedding_dim`（**死字段**：只承接旧配置里的键，**绝不参与映射**）
    ///
    /// WHY `skip_serializing_if`：缺省时不得把 `null` 写进 `config show` 输出
    /// （一个从未被消费的键不值得在输出面占位）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding_dim: Option<u32>,
    /// 提交时自动更新
    pub auto_update_on_commit: bool,
    /// 是否启用 SQLite WAL 模式（默认 true）
    pub wal_enabled: bool,
    /// 只读连接池大小（默认 2；L5 `validate()` 裁决 `1..=MAX_READ_POOL_SIZE`）
    pub read_pool_size: usize,
    /// 是否启用 FTS5 全文索引（默认 true；false 强制走 LIKE 降级路径）
    pub fts_enabled: bool,
    /// HNSW 索引参数（线格式与 L5 `HnswConfig` 同构，映射是纯搬运）
    pub hnsw: RepoWikiHnswConfig,
    /// RAG 混合检索 RRF 融合参数（线格式与 L5 `HybridSearchConfig` 同构）
    pub hybrid_search: RepoWikiHybridSearchConfig,
    /// 有界写队列容量（默认 1024；L5 `validate()` 裁决 `1..=MAX_WRITE_QUEUE_CAPACITY`）
    pub write_queue_capacity: usize,
    /// `vector_dim` 是否由用户在配置里**显式写出**（仅维度冲突检测用）
    ///
    /// WHY 必须留痕：没有它就无法区分「仅旧键存在」（⇒ 忽略旧键 + 告警）
    /// 与「两键并存且不等」（⇒ 显式失败），两者的处置完全相反。
    /// `#[serde(skip)]`：它是加载边界的副产物，既不进配置文件也不进输出面。
    #[serde(skip)]
    vector_dim_explicit: bool,
}

/// `RepoWikiConfig` 的 serde 加载边界镜像（仅反序列化用，不导出）
///
/// # WHY 存在
/// 见 [`RepoWikiConfig`] 的「WHY 需要 `from = RepoWikiConfigWire`」：唯一职责是把
/// 「`vector_dim` 是否显式写出」这条信息从加载边界带到结构上，其余字段纯搬运。
///
/// # WHY 默认值委托给 `RepoWikiConfig::default()`
/// 镜像结构不得成为第二个默认值来源；`Default` 逐字段委托给
/// [`RepoWikiConfig::default()`]，任一默认值改动只需改一处。
#[derive(Deserialize)]
#[serde(default)]
struct RepoWikiConfigWire {
    auto_generate: bool,
    db_path: String,
    /// `None` = 配置里没写 `vector_dim`（≠ 写了 512）
    vector_dim: Option<u32>,
    /// `None` = 配置里没写旧键 `embedding_dim`
    embedding_dim: Option<u32>,
    auto_update_on_commit: bool,
    wal_enabled: bool,
    read_pool_size: usize,
    fts_enabled: bool,
    hnsw: RepoWikiHnswConfig,
    hybrid_search: RepoWikiHybridSearchConfig,
    write_queue_capacity: usize,
}

impl Default for RepoWikiConfigWire {
    fn default() -> Self {
        let base = RepoWikiConfig::default();
        Self {
            auto_generate: base.auto_generate,
            db_path: base.db_path,
            // 两个维度键的缺省语义都是「未写出」，不是「写出默认值」
            vector_dim: None,
            embedding_dim: None,
            auto_update_on_commit: base.auto_update_on_commit,
            wal_enabled: base.wal_enabled,
            read_pool_size: base.read_pool_size,
            fts_enabled: base.fts_enabled,
            hnsw: base.hnsw,
            hybrid_search: base.hybrid_search,
            write_queue_capacity: base.write_queue_capacity,
        }
    }
}

impl From<RepoWikiConfigWire> for RepoWikiConfig {
    fn from(wire: RepoWikiConfigWire) -> Self {
        Self {
            auto_generate: wire.auto_generate,
            db_path: wire.db_path,
            vector_dim: wire.vector_dim.unwrap_or(DEFAULT_VECTOR_DIM),
            embedding_dim: wire.embedding_dim,
            auto_update_on_commit: wire.auto_update_on_commit,
            wal_enabled: wire.wal_enabled,
            read_pool_size: wire.read_pool_size,
            fts_enabled: wire.fts_enabled,
            hnsw: wire.hnsw,
            hybrid_search: wire.hybrid_search,
            write_queue_capacity: wire.write_queue_capacity,
            vector_dim_explicit: wire.vector_dim.is_some(),
        }
    }
}

impl RepoWikiConfig {
    /// `vector_dim` 是否由用户在配置里显式写出（仅维度冲突检测用，不参与映射）
    #[must_use]
    pub(crate) fn vector_dim_is_explicit(&self) -> bool {
        self.vector_dim_explicit
    }
}

impl Default for RepoWikiConfig {
    fn default() -> Self {
        Self {
            auto_generate: true,
            db_path: "~/.aether/wiki.db".to_string(),
            // WHY 512 而非历史 256：重构前 `embedding_dim`(256) 是零消费者死配置，
            // 真实落库维度恒为 L5 `WikiConfig::default().vector_dim` = 512（与 CLV 对齐）。
            // 默认取 512 才能保证「配置面扩张不改运行时行为」。
            vector_dim: DEFAULT_VECTOR_DIM,
            // 死字段缺省为空：没有任何配置写出旧键时，映射面无冲突可判
            embedding_dim: None,
            auto_update_on_commit: true,
            wal_enabled: true,
            read_pool_size: 2,
            fts_enabled: true,
            hnsw: RepoWikiHnswConfig::default(),
            hybrid_search: RepoWikiHybridSearchConfig::default(),
            write_queue_capacity: 1024,
            vector_dim_explicit: false,
        }
    }
}

/// L10 侧 HNSW 参数段 —— 线格式与 L5 `repo_wiki::types::HnswConfig` 同构。
///
/// WHY 独立定义而非直接复用 L5 类型：依赖铁律禁止 L5 反向依赖 L10，但 L10→L5
/// 向下依赖合法；这里刻意保持「配置段 = L5 结构的镜像」，让映射退化为纯搬运，
/// 任何一侧字段漂移都会在映射/契约测试处立刻暴露。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct RepoWikiHnswConfig {
    /// 每层最大连接数（M 参数）
    pub max_nb_connection: usize,
    /// 预分配容量提示（非硬性限制，仅优化分配）
    pub max_elements: usize,
    /// 最大层级
    pub max_layer: usize,
    /// 构建时 ef 参数
    pub ef_construction: usize,
    /// 搜索时 ef 参数；`None` = 自适应模式（按索引规模定档），是合法语义
    #[serde(default)]
    pub ef_search: Option<usize>,
}

impl Default for RepoWikiHnswConfig {
    fn default() -> Self {
        // 与 L5 `HnswConfig::default()` 逐字段同值（契约测试组 1 锁定）
        Self {
            max_nb_connection: 16,
            max_elements: 10_000,
            max_layer: 16,
            ef_construction: 200,
            ef_search: None,
        }
    }
}

/// L10 侧混合检索 RRF 参数段 —— 线格式与 L5 `repo_wiki::search::HybridSearchConfig` 同构。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(default)]
pub struct RepoWikiHybridSearchConfig {
    /// RRF 参数 k（默认 60；k 越大对低排名越宽容）
    pub rrf_k: usize,
    /// dense 检索权重（默认 1.0）
    pub dense_weight: f32,
    /// sparse 检索权重（默认 1.0）
    pub sparse_weight: f32,
}

impl Default for RepoWikiHybridSearchConfig {
    fn default() -> Self {
        // 与 L5 `HybridSearchConfig::default()` 逐字段同值（契约测试组 1 锁定）
        Self {
            rrf_k: 60,
            dense_weight: 1.0,
            sparse_weight: 1.0,
        }
    }
}

/// L5 工作流端口资源界配置（P1：把 `WorkflowPortConfig` 的 10 个字段提升为可配置）。
///
/// # WHY 只这 10 项 + `cpu_chunk_size`
/// 它们一一映射到 `repo_wiki::workflow::WorkflowPortConfig`；
/// `cpu_task_kind` 是计算面归因键（非用户可调项）不进配置段，保持 L5 默认
/// `TaskKind::Generic`。P5（B-3）的 `max_retry_budget` / `idempotency_enabled`
/// 仍未落地，本段**不**预留占位字段——空占位即死配置。
/// `cpu_chunk_size` 于 W-V8 P3（ADR-370）落地：它是唯一必须由 L10 暴露、才能让
/// 「分块执行体已注册」这件事真正可配的开关。
///
/// # 默认值口径
/// 与 L5 `WorkflowPortConfig::default()` 同值（启动间隔 `0` = 只限并发不限间隔、
/// `aging_tick_threshold = 256`），使「配置面收敛」不改变未显式配置用户的运行时行为。
///
/// # 例外：`run_timeout_ms` 默认 **900_000（900s）**，不是 L5 库默认 300_000
/// 重构前生产在 `composition.rs` 硬编码 `WORKFLOW_RUN_TIMEOUT = 900s`（等待上限
/// `WORKFLOW_WAIT_TIMEOUT = 900s + 30s 宽限 = 930s`）。若默认取 L5 库值 300s，
/// CI 评估（`chimera evolve` 跑 `cargo test`）的运行级 deadline 会从 900s 缩到
/// 300s —— 一次静默的行为回归。故本段默认钉住**生产基线**，契约测试组 1 亦按
/// 生产基线断言（而非与 `WorkflowPortConfig::default()` 对拍）。
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct WorkflowConfig {
    /// 有界 RunRegistry 容量（满载拒绝新提交 = 显式背压）
    pub max_runs: usize,
    /// 全局在飞节点窗口上限
    pub max_parallel: usize,
    /// 运行级绝对 deadline（毫秒；默认 900_000 = 重构前生产硬编码的 900s）
    pub run_timeout_ms: u64,
    /// DbRead 并发上限
    pub db_read_concurrency: usize,
    /// Cpu 并发上限
    pub cpu_concurrency: usize,
    /// Io 并发上限
    pub io_concurrency: usize,
    /// Subprocess 并发上限
    pub subprocess_concurrency: usize,
    /// Io 相邻启动最小间隔（毫秒；`0` = 只限并发、不限启动间隔）
    pub io_start_interval_ms: u64,
    /// Subprocess 相邻启动最小间隔（毫秒；`0` = 只限并发、不限启动间隔）
    pub subprocess_start_interval_ms: u64,
    /// 优先级就绪队列防饥饿阈值（调度循环轮数；`0` = 关闭）
    pub aging_tick_threshold: u64,
    /// CPU 节点分块的工作单元上限（**默认 `0` = 不分块**，W-V8 P3 / ADR-370）
    ///
    /// # WHY 默认 0
    /// `0` 时 L5 driver 走**单闭包**路径，与本字段引入前逐字等价（零行为变更）。
    /// `> 0` 时该 kind 必须已注册分块执行体，否则 L5 分派面 fail-closed 拒绝
    /// （稳定前缀 `CHUNKED_HANDLER_MISSING_PREFIX`）——不静默回退单闭包。
    ///
    /// # 旧配置兼容
    /// 结构体级 `#[serde(default)]` 已覆盖缺省字段，旧 `omega.yaml` 缺本键时取 0；
    /// 字段级 `#[serde(default)]` 显式再钉一次，避免未来去掉容器级属性时静默变成
    /// 「缺键即反序列化失败」。
    #[serde(default)]
    pub cpu_chunk_size: usize,
}

impl Default for WorkflowConfig {
    fn default() -> Self {
        // 与 L5 `WorkflowPortConfig::default()` 逐字段同值，**唯一例外**是
        // `run_timeout_ms`：生产基线是重构前 `composition.rs` 的
        // `WORKFLOW_RUN_TIMEOUT = 900s`，不是 L5 库默认 300s（见结构体文档）。
        Self {
            max_runs: 64,
            max_parallel: 8,
            run_timeout_ms: 900_000,
            db_read_concurrency: 8,
            cpu_concurrency: 8,
            io_concurrency: 8,
            subprocess_concurrency: 4,
            io_start_interval_ms: 0,
            subprocess_start_interval_ms: 0,
            aging_tick_threshold: 256,
            // 0 = 不分块：默认配置与本字段引入前逐字等价（单闭包路径）
            cpu_chunk_size: 0,
        }
    }
}

/// 模型路由器配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct ModelRouterConfig {
    /// 路由策略:CostOptimized / SpeedOptimized / QualityOptimized / Auto / Failover
    pub strategy: String,
    /// 预算控制
    pub budget: BudgetConfig,
    /// 模型提供商列表
    pub providers: Vec<ProviderConfig>,
    /// WI-D1：进程内异构对抗审查启用开关（跨厂商辩论 cross_vendor_debate）
    ///
    /// 默认 `false`（off）：`chimera parliament` 命令装配的 `Parliament` 保持
    /// `cross_vendor_debate: None`，行为与本字段引入前完全一致（主干恒绿、向后兼容）。
    /// 开启后组合根从 `providers` 取去重后的前两个互异通道注入 `CrossVendorDebate`，
    /// 使 Skeptic 与 Producer 走异厂商通道，修复同源相关失败（病理 D3 / ADR-067 P7）。
    /// 去重后 provider 不足 2 时按 fail-safe 不激活（仅告警）。
    #[serde(default)]
    pub cross_vendor_debate: bool,
}

impl Default for ModelRouterConfig {
    fn default() -> Self {
        Self {
            strategy: "Auto".to_string(),
            budget: BudgetConfig::default(),
            providers: default_providers(),
            cross_vendor_debate: false,
        }
    }
}

/// 预算配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct BudgetConfig {
    /// 每日预算(美元)
    pub daily_usd: f64,
    /// 每月预算(美元)
    pub monthly_usd: f64,
    /// 告警阈值(0.0-1.0,占预算比例)
    pub alert_threshold: f64,
}

impl Default for BudgetConfig {
    fn default() -> Self {
        Self {
            daily_usd: 50.0,
            monthly_usd: 1000.0,
            alert_threshold: 0.8,
        }
    }
}

/// 单个模型提供商配置
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct ProviderConfig {
    /// 提供商 ID(唯一标识)
    pub id: String,
    /// 显示名称
    pub name: String,
    /// API 端点
    pub endpoint: String,
    /// 上下文窗口大小(tokens)
    pub context_window: u32,
    /// 能力列表(用 String 保持向前兼容)
    pub capabilities: Vec<String>,
    /// 层级:premium / efficient / lite
    pub tier: String,
    /// 每 1k 输入 token 成本(美元)
    pub input_cost_per_1k: f64,
    /// 每 1k 输出 token 成本(美元)
    pub output_cost_per_1k: f64,
}

/// 默认提供商列表(对齐 §10.2 模板的 5 个模型)
pub fn default_providers() -> Vec<ProviderConfig> {
    vec![
        ProviderConfig {
            id: "claude-opus".to_string(),
            name: "Claude Opus 4.8".to_string(),
            endpoint: "https://api.anthropic.com".to_string(),
            context_window: 200_000,
            capabilities: vec![
                "CodeGeneration".into(),
                "ArchitectureDesign".into(),
                "SecurityAudit".into(),
                "Reasoning".into(),
            ],
            tier: "premium".into(),
            input_cost_per_1k: 15.0,
            output_cost_per_1k: 75.0,
        },
        ProviderConfig {
            id: "gpt-4o".to_string(),
            name: "GPT-4o".to_string(),
            endpoint: "https://api.openai.com".to_string(),
            context_window: 128_000,
            capabilities: vec![
                "CodeGeneration".into(),
                "CodeReview".into(),
                "ToolUse".into(),
            ],
            tier: "efficient".into(),
            input_cost_per_1k: 2.5,
            output_cost_per_1k: 10.0,
        },
        ProviderConfig {
            id: "qwen-coder".to_string(),
            name: "Qwen Coder".to_string(),
            endpoint: "https://dashscope.aliyuncs.com".to_string(),
            context_window: 128_000,
            capabilities: vec![
                "CodeGeneration".into(),
                "LongContext".into(),
                "Multilingual".into(),
            ],
            tier: "lite".into(),
            input_cost_per_1k: 0.5,
            output_cost_per_1k: 2.0,
        },
        ProviderConfig {
            id: "minimax-m3".to_string(),
            name: "Minimax M3".to_string(),
            endpoint: "https://api.minimax.chat".to_string(),
            context_window: 1_000_000,
            capabilities: vec![
                "CodeGeneration".into(),
                "LongContext".into(),
                "Multimodal".into(),
            ],
            tier: "efficient".into(),
            input_cost_per_1k: 0.3,
            // 注:§10.2 模板原文为 output_cost_per_k,此处修正为 output_cost_per_1k 以保持字段一致
            output_cost_per_1k: 1.2,
        },
        ProviderConfig {
            id: "glm-5.2".to_string(),
            name: "GLM 5.2".to_string(),
            endpoint: "https://api.zhipu.ai".to_string(),
            context_window: 1_000_000,
            capabilities: vec![
                "CodeGeneration".into(),
                "LongContext".into(),
                "Reasoning".into(),
            ],
            tier: "premium".into(),
            input_cost_per_1k: 1.0,
            output_cost_per_1k: 4.0,
        },
    ]
}

/// 全维稀疏架构(OSA)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct OsaConfig {
    /// 稀疏化维度:routing / context / memory / audit / budget
    pub dimensions: Vec<String>,
    /// 基础稀疏度(0.0-1.0,越高越稀疏)
    pub sparsity_base: f64,
    /// 是否根据复杂度动态调整
    pub complexity_adjustment: bool,
}

impl Default for OsaConfig {
    fn default() -> Self {
        Self {
            dimensions: vec![
                "routing".into(),
                "context".into(),
                "memory".into(),
                "audit".into(),
                "budget".into(),
            ],
            sparsity_base: 0.8,
            complexity_adjustment: true,
        }
    }
}

/// KV 块语义路由器(KVBSR)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct KvbsrConfig {
    /// 最大块数
    pub max_blocks: u32,
    /// 每块工具数
    pub tools_per_block: u32,
    /// 自动重平衡阈值
    pub auto_rebalance_threshold: u32,
    /// 最小一致性阈值
    pub coherence_min: f64,
}

impl Default for KvbsrConfig {
    fn default() -> Self {
        Self {
            max_blocks: 20,
            tools_per_block: 15,
            auto_rebalance_threshold: 100,
            coherence_min: 0.7,
        }
    }
}

/// 生产者-验证者循环(PVL)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct PvlConfig {
    /// 生产者超时(毫秒)
    pub producer_timeout_ms: u64,
    /// 验证者超时(毫秒)
    pub verifier_timeout_ms: u64,
    /// 反馈通道容量
    pub feedback_channel_size: u32,
    /// 最大重试次数
    pub max_retry: u32,
}

impl Default for PvlConfig {
    fn default() -> Self {
        Self {
            producer_timeout_ms: 5000,
            verifier_timeout_ms: 3000,
            feedback_channel_size: 100,
            max_retry: 3,
        }
    }
}

/// 多步预测执行(MTPE)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct MtpeConfig {
    /// 默认预测深度
    pub default_prediction_depth: u32,
    /// 最大预测深度
    pub max_prediction_depth: u32,
    /// 是否启用自适应深度
    pub adapt_depth_enabled: bool,
    /// 是否批量验证
    pub batch_verify: bool,
}

impl Default for MtpeConfig {
    fn default() -> Self {
        Self {
            default_prediction_depth: 3,
            max_prediction_depth: 10,
            adapt_depth_enabled: true,
            batch_verify: true,
        }
    }
}

/// 聚集执行协议(GQEP)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct GqepConfig {
    /// 批量大小
    pub batch_size: u32,
    /// 资源类型:FileSystem / Network / Git / Docker / Database
    pub resource_types: Vec<String>,
    /// 连接池大小
    pub connection_pool_size: u32,
}

impl Default for GqepConfig {
    fn default() -> Self {
        Self {
            batch_size: 10,
            resource_types: vec![
                "FileSystem".into(),
                "Network".into(),
                "Git".into(),
                "Docker".into(),
                "Database".into(),
            ],
            connection_pool_size: 5,
        }
    }
}

/// 安全核心(SecCore)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct SeccoreConfig {
    /// 沙箱类型:gvisor / none
    pub sandbox: String,
    /// 是否启用 seccomp
    pub seccomp: bool,
    /// 命令插值策略:forbidden / allowed
    pub command_interpolation: String,
    /// 红队配置
    pub red_team: RedTeamConfig,
    /// 能力衰减配置
    pub capability_decay: CapabilityDecayConfig,
}

impl Default for SeccoreConfig {
    fn default() -> Self {
        Self {
            sandbox: "gvisor".to_string(),
            seccomp: true,
            command_interpolation: "forbidden".to_string(),
            red_team: RedTeamConfig::default(),
            capability_decay: CapabilityDecayConfig::default(),
        }
    }
}

/// 红队(AHIRT)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct RedTeamConfig {
    /// 是否启用红队
    pub enabled: bool,
    /// 审计频率(0.0-1.0,每次操作被审计的概率)
    pub audit_frequency: f64,
    /// 主动探测间隔(小时)
    pub active_probe_interval_hours: u32,
}

impl Default for RedTeamConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            audit_frequency: 0.1,
            active_probe_interval_hours: 24,
        }
    }
}

/// 能力衰减配置(对应 DecayEngine)
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct CapabilityDecayConfig {
    /// 初始能力值
    pub initial: f64,
    /// 高风险衰减率
    pub high_risk_decay: f64,
    /// 中风险衰减率
    pub medium_risk_decay: f64,
    /// 低风险衰减率
    pub low_risk_decay: f64,
    /// 恢复率
    pub recovery_rate: f64,
    /// 恢复间隔(分钟)
    pub recovery_interval_minutes: u32,
}

impl Default for CapabilityDecayConfig {
    fn default() -> Self {
        Self {
            initial: 1.0,
            high_risk_decay: 0.2,
            medium_risk_decay: 0.1,
            low_risk_decay: 0.02,
            recovery_rate: 0.05,
            recovery_interval_minutes: 10,
        }
    }
}

/// 工具运行时策略段(F-01/ADR-246)——策略环的声明式规则源
///
/// 缺省等价于 ADR-240 时代的硬编码空集 `(vec![], Allow)`:无声明即无拦截,
/// 零信任场景须显式声明 `default_action: deny`。装配期一次读取,**无热加载**
/// (运行期切换策略属安全能力开关,ADR-242 §3.5 明确不提供)。
///
/// WHY 类型名以 `Config` 结尾:全仓 section 命名惯例,且
/// `check_config_sample_parity.py` 以「类型名是否以 Config 结尾」区分段与
/// 标量——段漏写样例判红,标量漏写只 NOTE。以 `Section` 结尾会被误判标量,
/// 门强度静默降级。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(default)]
pub struct ToolPolicyConfig {
    /// 无规则命中时的默认动作(缺省 Allow 保持既有行为,ADR-240 D2 先例)
    pub default_action: ToolPolicyAction,
    /// 规则表,声明顺序即优先序(先命中先裁决)
    #[serde(default)]
    pub rules: Vec<ToolPolicyRuleDef>,
    /// 跨执行面预算仲裁面总池(ADR-333 D2):Some(t) 且 t>0 = 装配期注入
    /// `BudgetArbiter`(全局在飞预算总池,fail-open,不做拒绝判定);
    /// None 或 0 = 禁用 = 现状零行为变化。装配期能力面,非运行时开关
    /// (ADR-034 灰度=能力场精神)。
    #[serde(default)]
    pub arbiter_total: Option<usize>,
    /// 共享预算模式；缺省 Observe，保持旧 arbiter_total 配置 fail-open。
    #[serde(default)]
    pub arbiter_mode: ToolBudgetMode,
}

/// 共享执行预算的装配模式。
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolBudgetMode {
    /// 不装配、不计数、不拒绝。
    Off,
    /// 装配并计数；饱和放行，保持旧行为。
    #[default]
    Observe,
    /// 装配并计数；饱和显式 Overloaded，不无限排队。
    Apply,
}

impl Default for ToolPolicyConfig {
    fn default() -> Self {
        Self {
            default_action: ToolPolicyAction::Allow,
            rules: Vec::new(),
            arbiter_total: None,
            arbiter_mode: ToolBudgetMode::Observe,
        }
    }
}

/// 策略动作三态(镜像 `seccore::execpolicy::PolicyAction`)
///
/// WHY 独立定义而非直接复用 L4 类型:依赖铁律 L(N)→L(N-1) 禁止 L10 组合根
/// 之外的消费方反向耦合 seccore;映射到 seccore 侧的职责在 L10 组合根
/// (`composition::tool_runtime_policy`)。serde `alias` 兼容首字母大写写法
/// (`Allow`/`Ask`/`Deny`),YAML 与 env 覆盖同权;非法值在加载边界硬失败。
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolPolicyAction {
    /// 放行(缺省)
    #[default]
    #[serde(alias = "Allow")]
    Allow,
    /// 触发审批(由上层审批流决定最终执行)
    #[serde(alias = "Ask")]
    Ask,
    /// 拒绝
    #[serde(alias = "Deny")]
    Deny,
}

/// 单条工具策略规则
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ToolPolicyRuleDef {
    /// 匹配模式,语法 `"<program> [args_glob]"`:
    /// 首段为工具名(`RulePattern` 精确匹配,大小写不敏感),可选第二段对整段
    /// 参数 JSON 做 shell 风格通配;省略第二段等价 `*`(任意参数,含无参调用)。
    /// 例:`"text.echo"`、`"git push"`、`"rm *"`(第二段 `*` 与省略等价)。
    pub pattern: String,
    /// 命中后的动作
    pub action: ToolPolicyAction,
}

impl ToolPolicyRuleDef {
    /// 拆分 [`Self::pattern`] 为 `(program, args_glob)`。
    ///
    /// program 为空/全空白时返回 `None`(调用方应跳过该规则并告警——
    /// fail-soft per-rule:一条笔误不拖垮整份策略,也不静默吞掉其余规则)。
    #[must_use]
    pub fn pattern_parts(&self) -> Option<(&str, &str)> {
        let trimmed = self.pattern.trim();
        let (program, rest) = match trimmed.split_once(' ') {
            Some((p, r)) => (p, r.trim()),
            None => (trimmed, ""),
        };
        if program.is_empty() {
            return None;
        }
        let args_glob = if rest.is_empty() { "*" } else { rest };
        Some((program, args_glob))
    }
}

/// MCP 网格配置
///
/// WHY 无 `mesh` 子段(ADR-255):原 `McpMeshConfig`(transports/entanglement)
/// 全仓零消费,且 `transports: [stdio, http]` 与实现矛盾(mcp-mesh 仅为
/// 自定义 TCP 帧协议,无 stdio/HTTP 传输),属"有 schema 零消费"的死配置,
/// 2026-11-07 随配置诚实化批次移除;旧配置文件中的 `mesh:` 键因容器
/// `#[serde(default)]` 且无 `deny_unknown_fields` 被静默忽略,读取兼容。
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct McpConfig {
    /// MCP 服务器列表
    pub servers: Vec<McpServerConfig>,
    /// 工具副作用声明集（R10 WP-T1：capability_of 语义化的配置供给面）
    ///
    /// WHY:执行器 `capability_of` 恒 None（ADR-256 D2 诚实声明）导致计划层
    /// 把全部 mcp 工具按「未知 ⇒ 可能写」保守串行（并行封顶点）；本段让
    /// 用户在配置文件显式声明只读工具（如 `mcp.github.search`），计划层
    /// 经 `declared_side_effects` 查表解锁 readonly 并行。未声明的工具
    /// 仍按可能写处理（fail-closed 不扩散）。
    /// `#[serde(default)]`:旧配置文件无此段时为空集，行为与既有逐位一致。
    pub declared_side_effects: Vec<DeclaredSideEffectEntry>,
}

/// 单条工具副作用声明（完整工具名 → 副作用类别）
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DeclaredSideEffectEntry {
    /// 完整工具名（`mcp.<server>.<tool>`，与执行器命名解析一致）
    pub tool: String,
    /// 副作用类别（snake_case：`readonly` / `write`；L0 SideEffectDecl）
    pub effect: nexus_contracts::SideEffectDecl,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            servers: default_mcp_servers(),
            declared_side_effects: Vec::new(), // 缺省空集:未知工具按可能写保守处理
        }
    }
}

/// 单个 MCP 服务器配置
///
/// WHY 保留 `command`/`args`(ADR-235 stdio 链路):ADR-255 曾按"schema 零消费"
/// 收口移除 stdio 三字段,但 tool plane 的 MCP 发现(`StdioTransport::spawn`)
/// 是它们的真实消费者 —— 该前提已不成立,故 `command`/`args` 随 stdio 能力保留;
/// 未配置时 `None`(HTTP/URL 型走既有 `url` 路径),旧配置读取兼容。
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct McpServerConfig {
    /// 服务器 ID
    pub id: String,
    /// 服务端点(URL;须公网可达,loopback/保留段在注册阶段即被 SSRF 校验拒绝)
    pub url: Option<String>,
    /// stdio 模式:启动命令
    pub command: Option<String>,
    /// stdio 模式:命令参数
    pub args: Option<Vec<String>>,
    /// 认证方式:oauth / password / none
    pub auth: Option<String>,
    /// stdio 模式:显式注入的环境变量(在安全白名单之外,见 ADR-235 S4)
    pub env: std::collections::BTreeMap<String, String>,
    /// 单请求超时(毫秒);0 = 默认 30s
    pub timeout_ms: u64,
    /// 是否采信该服务器自报的 `readOnlyHint`(默认 false:hint 不可信,ADR-235 D1)
    pub trust_readonly_hints: bool,
    /// 是否启用该服务器(默认 false:本波不默认连任何 MCP,ADR-235 D2)
    pub enabled: bool,
}

/// 默认 MCP 服务器列表
///
/// WHY 空列表(ADR-255):历史默认三条(filesystem=stdio / github /
/// postgres=postgresql://localhost)**无一可真实调用**——stdio 不被注册端
/// 支持、localhost 被 SSRF 拒绝、`api.github.com/mcp` 实测 404 且 mesh 无
/// 认证能力;分发注定不可用的默认条目是"配置撒谎"。需要 MCP 服务器的
/// 用户在 `~/.chimera/omega.yaml` 显式声明(模板含注释化示例)。
pub fn default_mcp_servers() -> Vec<McpServerConfig> {
    Vec::new()
}

/// 在线进化(GSOE)配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct EvolutionConfig {
    /// 是否启用进化
    pub enabled: bool,
    /// 变异池路径
    pub mutation_pool_path: String,
    /// 适应度函数表达式
    pub fitness_function: String,
    /// A/B 测试配置
    pub ab_test: AbTestConfig,
    /// 在线学习配置
    pub online_learning: OnlineLearningConfig,
}

impl Default for EvolutionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mutation_pool_path: "~/.aether/evolution/mutations/".to_string(),
            fitness_function:
                "(success_rate * 0.4) + (speed * 0.3) + (token_efficiency * 0.2) + (safety * 0.1)"
                    .to_string(),
            ab_test: AbTestConfig::default(),
            online_learning: OnlineLearningConfig::default(),
        }
    }
}

/// A/B 测试配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct AbTestConfig {
    /// 是否启用 A/B 测试
    pub enabled: bool,
    /// 最小样本数(统计显著性)
    pub min_samples: u32,
    /// 显著性阈值
    pub significance_threshold: f64,
}

impl Default for AbTestConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_samples: 30,
            significance_threshold: 1.5,
        }
    }
}

/// 在线学习配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct OnlineLearningConfig {
    /// 是否启用在线学习
    pub enabled: bool,
    /// 更新频率(每 N 次任务更新一次)
    pub update_frequency: u32,
    /// 学习率
    pub learning_rate: f64,
}

impl Default for OnlineLearningConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            update_frequency: 10,
            learning_rate: 0.01,
        }
    }
}

/// 监控配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct MonitoringConfig {
    /// Prometheus 配置
    pub prometheus: PrometheusConfig,
    /// Grafana 配置
    pub grafana: GrafanaConfig,
    /// 告警规则
    pub alerts: Vec<AlertConfig>,
}

impl Default for MonitoringConfig {
    fn default() -> Self {
        Self {
            prometheus: PrometheusConfig::default(),
            grafana: GrafanaConfig::default(),
            alerts: default_alerts(),
        }
    }
}

/// Prometheus 配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct PrometheusConfig {
    /// 是否启用
    pub enabled: bool,
    /// 端口
    pub port: u16,
}

impl Default for PrometheusConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 9090,
        }
    }
}

/// Grafana 配置
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct GrafanaConfig {
    /// 是否启用
    pub enabled: bool,
    /// Dashboard 路径
    pub dashboard_path: String,
}

impl Default for GrafanaConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dashboard_path: "./monitoring/grafana-dashboard.json".to_string(),
        }
    }
}

/// 告警规则配置
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
#[serde(default)]
pub struct AlertConfig {
    /// 告警名称
    pub name: String,
    /// PromQL 表达式
    pub expr: String,
    /// 持续时间
    pub r#for: String,
}

/// 默认告警规则(对齐 §10.2 模板)
pub fn default_alerts() -> Vec<AlertConfig> {
    vec![
        AlertConfig {
            name: "CapabilityDepleted".to_string(),
            expr: "aether_capability_current < 0.1".to_string(),
            r#for: "1m".to_string(),
        },
        AlertConfig {
            name: "HighOrphanRate".to_string(),
            expr: "rate(aether_orphan_calls_total[5m]) > 0".to_string(),
            r#for: "1m".to_string(),
        },
        AlertConfig {
            name: "BudgetAlert".to_string(),
            expr: "aether_daily_cost / aether_daily_budget > 0.8".to_string(),
            r#for: "5m".to_string(),
        },
        AlertConfig {
            name: "RedTeamVulnerability".to_string(),
            expr: "aether_red_team_vulnerabilities > 0".to_string(),
            r#for: "1m".to_string(),
        },
    ]
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;

    /// 验证全部 15 个顶层 section + 嵌套子类型可从本模块导入,
    /// 且 Default impl 可用。(ADR-255:McpMeshConfig 已随死配置收口移除;
    /// ADR-246:新增 tool_policy 段;B3/ADR-313:归属 chimera-cli)
    #[test]
    fn test_config_types_in_chimera_cli() {
        use crate::config_types::{
            AbTestConfig, AlertConfig, AutoThresholdsConfig, BudgetConfig, CapabilityDecayConfig,
            ChimeraConfig, EvolutionConfig, GqepConfig, GrafanaConfig, KvbsrConfig, McpConfig,
            McpServerConfig, ModelRouterConfig, MonitoringConfig, MtpeConfig, NexusConfig,
            OnlineLearningConfig, OsaConfig, PrometheusConfig, ProviderConfig, PvlConfig,
            QuestConfig, RedTeamConfig, RepoWikiConfig, SeccoreConfig, ThinkingToggleConfig,
            ThresholdEntry, ToolPolicyAction, ToolPolicyConfig,
        };

        // 编译期验证:上述 27 个类型均存在且可导入
        // 运行期验证:构造默认配置,间接验证所有 section 的 Default impl 可用
        let cfg = ChimeraConfig::default();

        // 14 个顶层 section 全部可访问且非空/非零
        assert!(!cfg.nexus.version.is_empty(), "nexus.version 非空");
        assert!(cfg.quest.auto_decompose, "quest.auto_decompose = true");
        assert!(
            !cfg.thinking_toggle.default_mode.is_empty(),
            "thinking_toggle.default_mode 非空"
        );
        assert!(
            cfg.repo_wiki.auto_generate,
            "repo_wiki.auto_generate = true"
        );
        assert!(
            !cfg.model_router.providers.is_empty(),
            "model_router.providers 非空"
        );
        assert!(!cfg.osa.dimensions.is_empty(), "osa.dimensions 非空");
        assert!(cfg.kvbsr.max_blocks > 0, "kvbsr.max_blocks > 0");
        assert!(cfg.pvl.max_retry > 0, "pvl.max_retry > 0");
        assert!(
            cfg.mtpe.default_prediction_depth > 0,
            "mtpe.default_prediction_depth > 0"
        );
        assert!(cfg.gqep.batch_size > 0, "gqep.batch_size > 0");
        assert!(!cfg.seccore.sandbox.is_empty(), "seccore.sandbox 非空");
        // ADR-255:默认 servers 为空(历史默认三条无一可真实调用,不再分发)
        assert!(cfg.mcp.servers.is_empty(), "mcp.servers 默认应为空");
        // ADR-246:tool_policy 缺省等价硬编码时代空集 (vec![], Allow)
        assert_eq!(
            cfg.tool_policy.default_action,
            ToolPolicyAction::Allow,
            "tool_policy.default_action 缺省必须 Allow"
        );
        assert!(
            cfg.tool_policy.rules.is_empty(),
            "tool_policy.rules 缺省必须为空"
        );
        // ADR-333 D2:仲裁面默认禁用(opt-in),缺省 None = 现状零行为变化
        assert!(
            cfg.tool_policy.arbiter_total.is_none(),
            "tool_policy.arbiter_total 缺省必须为 None"
        );
        assert!(cfg.evolution.enabled, "evolution.enabled = true");
        assert!(
            cfg.monitoring.prometheus.enabled,
            "monitoring.prometheus.enabled = true"
        );

        // 抑制未使用导入警告(类型仅在 use 语句中引用,编译期验证已足够)
        let _ = (
            AbTestConfig::default(),
            AlertConfig::default(),
            AutoThresholdsConfig::default(),
            BudgetConfig::default(),
            CapabilityDecayConfig::default(),
            EvolutionConfig::default(),
            GrafanaConfig::default(),
            GqepConfig::default(),
            KvbsrConfig::default(),
            McpConfig::default(),
            McpServerConfig::default(),
            ModelRouterConfig::default(),
            MonitoringConfig::default(),
            MtpeConfig::default(),
            NexusConfig::default(),
            OnlineLearningConfig::default(),
            OsaConfig::default(),
            PrometheusConfig::default(),
            ProviderConfig::default(),
            PvlConfig::default(),
            QuestConfig::default(),
            RedTeamConfig::default(),
            RepoWikiConfig::default(),
            SeccoreConfig::default(),
            ThinkingToggleConfig::default(),
            ThresholdEntry::default(),
            ToolPolicyConfig::default(),
        );
    }

    /// 验证默认配置非空(Phase IV F1 迁移前的原有测试)
    #[test]
    fn test_default_config_non_empty() {
        let cfg = ChimeraConfig::default();
        assert!(!cfg.nexus.version.is_empty());
        assert!(!cfg.quest.auto_decompose.to_string().is_empty());
        assert!(!cfg.model_router.providers.is_empty());
    }

    /// 验证 ChimeraConfig::default() 的 serde 序列化/反序列化往返一致。
    ///
    /// 采用 JSON 字符串比对策略:序列化 → 反序列化 → 再序列化,
    /// 两次 JSON 字符串应完全一致。这无需为 struct 派生 PartialEq,
    /// 即可验证往返无损。
    #[test]
    fn test_default_config_roundtrip() {
        let cfg = ChimeraConfig::default();

        let json1 = serde_json::to_string(&cfg).expect("序列化 ChimeraConfig 失败");
        let cfg2: ChimeraConfig =
            serde_json::from_str(&json1).expect("反序列化 ChimeraConfig 失败");
        let json2 = serde_json::to_string(&cfg2).expect("二次序列化 ChimeraConfig 失败");

        assert_eq!(
            json1, json2,
            "serde 往返不一致:默认配置序列化后应可无损还原"
        );
    }
}
