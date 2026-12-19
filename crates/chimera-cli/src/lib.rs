//! CRATE-CONTRACT BEGIN
//! LAYER:    L10
//! ROLE:     Chimera CLI — NEXUS-OMEGA AI 编码代理的命令行入口
//! BACKEND:  fs
//! PRODUCERS: 14 BudgetExceeded,ClaimIssued,ClaimRetracted,OperationTimedOut,ParentSelected…
//! CONSUMERS: 0 -
//! MATURITY: NOT-IMPL-CN
//! CRATE-CONTRACT END
//! Chimera CLI — NEXUS-OMEGA AI 编码代理的命令行入口
//!
//! 对应架构层:L10 Interface
//! 对应创新点:无(用户交互入口,但承载 Figment 多源配置合并)
//!
//! ## 模块组织
//! - [`cli`][]:Clap 子命令定义(`Cli`、`Commands`、`QuestAction`、`ConfigAction`)
//! - [`config`][]:Figment 配置加载(`ChimeraConfig` 及多源合并逻辑)
//! - [`commands`][]:各子命令的业务骨架(`run`/`tui`/`quest`/`config`/`wiki`/`parliament`)
//!
//! ## 配置优先级
//! Figment 合并顺序(后者覆盖前者):
//! 1. 内置默认值(`ChimeraConfig::default`)
//! 2. 配置文件(默认 `~/.chimera/omega.yaml`)
//! 3. 环境变量(前缀 `CHIMERA_`,嵌套用 `__` 分隔,如 `CHIMERA_QUEST__MAX_TASKS_PER_QUEST`)
//!
//! `--config` 只选择配置文件路径，不进入 Figment（CLI 参数不是第 4 源）。
//!
//! ## 热加载方案(注释说明,骨架暂不实现)
//! 配置热加载计划通过两种机制实现:
//! - **Unix**:捕获 `SIGHUP` 信号,触发 `ChimeraConfig::load` 重载
//! - **跨平台**:使用 `notify` crate 监听 `omega.yaml` 文件变更,debounce 500ms 后重载
//!
//!   重载后通过 `event-bus` 广播 `ConfigReloaded` 事件,各子系统订阅并应用新配置。
//!   当前 Week 8 已完成静态加载,热加载为未来增强项(优先级 P3)。
//!
//! ## 依赖面变更（ADR-367 / W-V7 D-17，2026-12-11）
//! 本 crate 新增**一条外部依赖边**:`prometheus-client = { workspace = true }`
//! —— 组合根需要 `&mut prometheus_client::registry::Registry` 才能把 L5 指标
//! (`repo_wiki::metrics::registry::register_l5_metrics`)注册进生产 registry。
//! 该外部 crate 早已由根 `Cargo.toml` 的 `[workspace.dependencies]` 声明(0.22)、
//! 且 `event-bus`/`repo-wiki` 早已依赖同版本,故本次**无新包、无 feature flag、
//! 无 crate 数变化**,仅新增一条 L10 → 外部 crate 依赖边。
//!
//! # 快速示例
//! WHY 选此示例:展示最常用路径 —— `Cli::parse_from` 解析参数 + `ChimeraConfig::default` 内置默认,
//! 覆盖 CLI 入口与配置加载两条核心 API,且无需 IO 可在 doctest 直接运行。
//! ```
//! use chimera_cli::{Cli, Commands, QuestAction, ChimeraConfig};
//! use clap::Parser;
//!
//! // Cli 实现 clap::Parser,可从字符串切片解析(便于测试与脚本调用)
//! let cli = Cli::parse_from(["chimera", "quest", "list"]);
//! // Quest 变体含子命令级 `json` flag(Task 1.7 引入,与全局 --json 兼容回退),
//! // matches! 模式用 `..` 忽略其他字段,保持 doctest 对字段扩展的健壮性
//! assert!(matches!(cli.command, Some(Commands::Quest { action: QuestAction::List, .. })));
//!
//! // ChimeraConfig 实现 Default,提供内置兜底配置(对应 omega.yaml 缺省值)
//! let _config = ChimeraConfig::default();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

/// Action 编排器(消费 TuiActionRequested,路由 quest.* 域到 QuestEngine 真实执行)
pub mod action_orchestrator;
/// 启动 banner 输出(品牌 ASCII art,可通过 `--no-banner` 关闭)
pub mod banner;
/// `/bench` 一期：build.rs 静态计数 provider（供 commands::tui 装配 BenchPanel）。
mod bench_provider;
/// 统一调用预算包装 — 超时 + CancellationToken 注入(M2,M1-方向5:
/// chat/quest 主路径 LLM/长操作的本层兜底防护,超时发 OperationTimedOut 事件)
pub mod call_budget;
/// Clap 子命令定义
pub mod cli;
/// 子命令业务骨架
pub mod commands;
/// 集中组合根 — AppContext/协议宿主真实装配（C12 + C1，评审波次 1）
pub mod composition;
/// Figment 多源配置加载
pub mod config;
/// L10 配置段 → L5 配置结构的生产映射出口（P1 配置面收敛，唯一映射边）
pub mod config_mapping;
/// 配置类型定义(B3/ADR-313:自 nexus-core 迁回,经 config.rs re-export 保持旧路径)
pub mod config_types;
/// 同步 DB 打开的同一出口(Phase 6A/§4.4 红线 2:rusqlite open 必走 blocking 池)
pub mod db_open;
/// CLI 错误类型(结构化错误码,Task 0.2 将据此映射 ExitCode 矩阵)
pub mod error;
/// `exec --plan` 工具执行内核接线（E1′：内置工具 + 四环链 + 三层超时 + Scc 回写）
pub mod exec_plan;
/// §16.1 经验卡片闭环组合根接线(Phase 10 审计修复 Wave 1:
/// ExperienceCardBus 主链 + L3 双流持久化 + L2/L6 消费 + 五维审计)
pub mod experience_loop;
/// TUI ↔ 编排器协议握手服务端(Concord W10,ADR-082:TuiHello 应答 + SEC-4 一次性)
pub mod handshake;
/// L10 知识端口装配器(GATED;当前无生产消费者)
pub mod knowledge_ports;
mod l9_adapters;
/// LLM 工具循环(Phase 7,ADR-232:模型 → 工具多轮闭环,默认关闭)
pub mod llm;
/// McpToolExecutor — `mcp.<server>.<tool>` 接入四环传输环(ADR-256:复合执行器
/// 前缀分派 + 组合根唯一装配;传输恒 InProcessClient 零网络副作用)
pub mod mcp_tool_executor;
/// 批量归因指标 Sink(W3/F-03/ADR-248 C-A:TelemetryBatchSink → BusLogger 计数器)
pub mod metrics_sink;
/// Quest 分解编排器(消费 TuiChatSubmitted,经 QuestEngine 真实分解并流式回发)
pub mod orchestrator;
/// P1 候选③（ADR-211 Accepted）：`agent spawn` 前 mas-sched claim 准入
/// （env 三态 `CHIMERA_SCHED_CLAIM`，off 默认逐位等价）
/// + `ClaimIssued`/`ClaimRetracted` 生产发出点（Normal/Parliament Topic）。
mod sched_claim;
// PROBE P3.2: 超窗兜底桥（kvbsr→repo-wiki→hcw 两级检索真实链路）
pub mod overwindow_bridge;
// PROBE P2.2: 选择器学习编排器（S4 → holder → window 注入链）
/// 统一输出 helper(Task 1.7 JSON / Task 1.12 彩色 + 表格 + 进度)
pub mod output;
/// Permission prompt 机制(Task 1.11)
pub mod permission;
/// Quest 执行面(Phase 5/ADR-231):任务级租约 + DAG 就绪队列 + 工具计划执行
pub mod quest_exec;
/// Quest 生命周期组件桥(Phase 10 审计修复 Wave 2:
/// LongTaskMap/SearchTreeManager/LongTermCreditAssigner 事件桥接装配)
pub mod quest_loop;
// Milestone C-3: rl-client 通道（HttpRlClient feature-gated，NoopRlClient 常驻）
pub mod rl_client;
pub mod selector_orchestrator;
/// 命令装配分类(编译期穷尽,决定是否装配 AppContext)
pub mod spec;
/// Tool execution plane 的 L10 provider 适配器 + env 配置（Phase 3）
pub mod tool_plane;
/// `WikiGenerator` 嵌入端口注入的迁移出口（W-V7 P4 依赖倒置；因本 crate 无
/// `nmc-encoder` 依赖而简化为不引用 L2 类型的便利函数）
pub mod wiki_compat;
/// W-V8 P3：`FitnessEvaluate` 的分块 CPU 执行体适配器（`ChunkedCpuTask` 属 L5
/// `repo-wiki`，本 crate 是 workspace 内唯一同时依赖 `repo-wiki` 与 `gsoe-evolution`
/// 的落点 ⇒ 零新增依赖）。仅 `r2_unfreeze` 编译（gsoe 的 `workflow_adapter` 同门）。
#[cfg(feature = "r2_unfreeze")]
pub mod workflow_chunked;

// === 公开 API 重导出 ===
pub use cli::{Cli, Commands, ConfigAction, QuestAction};
pub use config::{ChimeraConfig, LazyConfig};
pub use error::ChimeraCliError;

/// Crate 版本(从 workspace.package.version 派生)
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
