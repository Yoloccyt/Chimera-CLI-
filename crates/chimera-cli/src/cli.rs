//! Clap 子命令定义 — NEXUS-OMEGA CLI 的命令行界面
//!
//! 命令树:
//! ```text
//! chimera
//!   ├── help [command]          # EXAMPLES 一级入口(Task 5 of spec)
//!   ├── run <prompt>          # 运行单次任务
//!   ├── chat                   # 流式 REPL 对话
//!   ├── tui                    # 启动 TUI 交互界面
//!   ├── quest <action>         # Quest 管理
//!   │     ├── list             # 列出所有 Quest
//!   │     ├── show <id>        # 查看 Quest 详情
//!   │     ├── cancel <id>      # 取消 Quest
//!   │     └── checkpoint <id>  # 创建检查点
//!   ├── config <action>        # 配置管理
//!   │     ├── init             # 生成默认 omega.yaml
//!   │     ├── list             # 列出当前配置
//!   │     ├── show             # 显示完整配置(JSON)
//!   │     └── path             # 显示配置文件路径
//!   ├── wiki <query>           # Wiki 查询
//!   ├── parliament <proposal>  # 议会审议
//!   ├── mcp <action>           # MCP 量子网格管理
//!   │     ├── list             # 列出所有 MCP 服务器
//!   │     ├── serve            # 启动 MCP 服务器
//!   │     ├── call <s> <t> [args]  # 调用 MCP 工具
//!   │     └── inspect <server> # 服务器详情
//!   ├── audit                  # 红队安全审计
//!   ├── agent <action>         # Agent 生命周期管理
//!   │     ├── list             # 列出所有 Agent
//!   │     ├── spawn --quadrant # 创建 Agent
//!   │     ├── inspect <id>     # Agent 详情
//!   │     └── cancel <id>      # 取消 Agent
//!   ├── doctor                 # 系统健康检查
//!   ├── completions <shell>    # 生成 shell 补全
//!   └── llm <action>           # LLM Provider 管理(Task 2 of spec)
//!         ├── list             # 列出已配置 Provider
//!         ├── show <name>      # Provider 详情
//!         ├── set-default <n>  # 设置默认 Provider
//!         ├── test [name]      # 探测连通性
//!         ├── channels         # 本地静态渠道表(Quality / Balanced / Cost / Speed)
//!         └── strategy [name]  # 显示/设置 model_router.strategy
//! ```

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// 顶层 CLI 解析结构
///
/// 使用 `Option<Commands>` 而非 `Commands`,使得无子命令时仍可显示帮助
/// (符合 §6 红线:避免暴力加载,无命令时不应执行任何重活)。
#[derive(Parser, Debug)]
#[command(
    name = "chimera",
    version,
    about = "NEXUS-OMEGA AI Coding Agent — 全维稀疏架构的下一代编码代理",
    long_about = "NEXUS-OMEGA AI Coding Agent — 全维稀疏架构的下一代编码代理\n\
\n\
基于 OMEGA 十一定律(Ω₁-Sparse / Ω₂-Compress / Ω₃-Evolve / Ω₄-Event / Ω₅-Credit / Ω₆-Reuse / Ω₇-Locate / Ω₈-Assess / Ω₉-Preserve / Ω₁₀-Card / Ω₁₁-Synthesize)构建,\n\
提供 Quest 长期任务管理、多模型议会审议、MCP 量子网格、红队安全审计等能力。\n\
默认启动 TUI 交互界面,也可通过子命令进行脚本化操作。",
    // Task 5 of spec: 禁用 clap 自动生成的 `help` 子命令,避免与我们的 `Help` 变体冲突
    // (我们的 `chimera help` 专门输出 EXAMPLES,而非 clap 默认的子命令帮助文本)。
    disable_help_subcommand = true,
    after_long_help = "EXAMPLES:\n  \
chimera run \"实现一个 hello world 函数\"      # 运行单次任务\n  \
chimera --json quest list                       # JSON 格式列出 Quest\n  \
chimera --yes agent cancel <agent-id>           # 取消 Agent(跳过确认)\n  \
chimera doctor                                  # 运行环境健康检查\n  \
chimera completions bash > /etc/bash_completion.d/chimera  # 生成补全脚本"
)]
pub struct Cli {
    /// 子命令(可选,缺省时启动 TUI 交互界面)
    #[command(subcommand)]
    pub command: Option<Commands>,

    /// 配置文件路径(默认 ~/.chimera/omega.yaml)
    ///
    /// 全局参数,可在任意子命令前使用,如 `chimera --config ./x.yaml run "hi"`
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// 启用详细日志(等价于 RUST_LOG=debug)
    #[arg(long, short = 'v', global = true)]
    pub verbose: bool,

    /// 兼容 v2.8.0-omega 退出码行为(所有错误统一返回 1,不区分错误类别)
    ///
    /// WHY:v2.9.0-omega 引入 ExitCode 矩阵(0-6)是 BREAKING 变更,
    /// 依赖 `$? -eq 1` 判断失败的 v2.8.0 脚本会因新的退出码 2-6 而误判成功。
    /// 兼容窗口已过期（原计划 v2.11.0-omega 移除，未执行）；当前保留，
    /// 待 ADR-060 治理裁决。类似 ADR-029 TUI v3.1 的 BREAKING 处理模式。
    #[arg(long, global = true, hide = true)]
    pub legacy_exit_code: bool,

    // === v2.9.0-omega 全局 flag ===
    /// 以 JSON 格式输出命令结果
    ///
    /// 启用后,命令输出遵循 envelope schema:
    /// - 成功:`{ "status": "ok", "data": <payload> }`
    /// - 错误(stderr):`{ "status": "error", "error": { "kind", "message" }, "exit_code": <N> }`
    ///
    /// 便于脚本程序化消费(`chimera quest list --json | jq`),详见 `output.rs` schema 文档。
    #[arg(long, global = true)]
    pub json: bool,

    /// 自动确认所有 permission prompt
    ///
    /// 跳过 `quest cancel` / `agent cancel` / `mcp call` 等破坏性命令的交互式确认,
    /// 适合熟练用户快速操作。语义上假设用户已知晓操作影响并主动确认。
    #[arg(long, global = true)]
    pub yes: bool,

    /// 自动允许所有操作,不弹 permission prompt
    ///
    /// CI 友好的 fail-open 模式:假设运行环境无交互能力(无 TTY),
    /// 自动允许所有操作。与 `--yes` 的区别:`--no-permission` 假设无 TTY,
    /// 未来可触发更详细的审计日志(当前实现效果与 `--yes` 相同)。
    #[arg(long = "no-permission", global = true)]
    pub no_permission: bool,

    /// 禁用 ANSI 颜色输出
    ///
    /// 启用后,所有彩色输出 helper(`print_success` / `print_error` 等)
    /// 仅输出纯文本前缀(`✓` / `✗` / `⚠` / `ℹ`),不包含 ANSI 颜色码。
    /// 等价于设置 `NO_COLOR=1` 环境变量(遵循 https://no-color.org 规范)。
    /// CI 友好:避免日志解析器被 ANSI 转义序列干扰。
    #[arg(long = "no-color", global = true)]
    pub no_color: bool,

    /// 关闭启动 banner(品牌 ASCII art)
    ///
    /// 启用后,CLI 启动时不再向 stderr 打印 `banner::print()` 输出的彩条标题。
    /// 适用于 CI 日志截屏、自动化测试断言 stdout 纯数据等场景。
    /// 与 `--no-color` / `--no-permission` 命名风格保持一致(否定语义 kebab-case)。
    #[arg(long = "no-banner", global = true)]
    pub no_banner: bool,

    /// 预览模式:只输出操作预览不实际执行
    ///
    /// 启用后,破坏性命令(`quest cancel` / `agent cancel` / `mcp call`)
    /// 只输出 `[dry-run] 将执行 X 操作,不执行` 预览到 stderr,不调用真实 API。
    /// 便于 CI 中验证命令参数正确性而不产生副作用,也可用于训练脚本预演。
    ///
    /// WHY 全局 flag 而非子命令级:与 `--yes` / `--no-permission` 一致,
    /// 用户可在任意破坏性命令前组合使用(如 `chimera --dry-run --yes quest cancel <id>`)。
    /// dry-run 检查在 permission prompt 之后,确保预览前仍经过权限确认。
    #[arg(long = "dry-run", global = true)]
    pub dry_run: bool,
}

/// 技能查询后的生命周期结果。
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SkillOutcome {
    /// 技能执行成功。
    Success,
    /// 技能执行失败。
    Failure,
}

/// 一级子命令枚举
#[derive(Subcommand, Debug)]
pub enum Commands {
    /// 显示 EXAMPLES(默认从顶层 after_long_help 派生)
    #[command(
        long_about = "显示 EXAMPLES(默认从顶层 after_long_help 派生)\n\
\n\
`chimera help` 无参时显示 5 个顶级 EXAMPLES;\n\
`chimera help <command>` 显示子命令的 EXAMPLES。",
        after_long_help = "EXAMPLES:\n  \
chimera help                                 # 5 个顶级 EXAMPLES\n  \
chimera help quest                           # quest 子命令 EXAMPLES\n  \
chimera help llm                             # llm 子命令 EXAMPLES"
    )]
    Help {
        /// 可选子命令名(如 "quest" / "llm");不传则输出顶级
        command: Option<String>,
    },
    /// 运行单次任务（不进入 Quest 长期任务流程）
    #[command(
        long_about = "将用户提示词经 QuestEngine 分解为 Quest，流式输出回复到 stdout。\n\
适合一次性代码生成/问答场景;长期任务管理请用 `chimera quest` 或 `chimera tui`。",
        after_long_help = "EXAMPLES:\n  \
chimera run \"实现一个 hello world 函数\"       # 运行单次代码生成任务\n  \
chimera --json run \"重构核心模块\"             # JSON 格式输出(便于脚本消费)\n  \
CHIMERA_RUN_CHUNK_DELAY_MS=0 chimera run \"test\"  # 禁用流式延迟加速测试\n  \
chimera run --execute \"部署变更\"                 # 申请执行(当前被沙箱派发链门禁拒绝)"
    )]
    Run {
        /// 任务提示词(用户意图的原始文本)
        prompt: String,
        /// 执行计划（默认关闭：仅展示计划与流式回复；开启前需沙箱派发链端到端验证）
        #[arg(long)]
        execute: bool,
        /// 走 LLM 工具循环（Phase 7，ADR-232）
        ///
        /// WHY 单次旗而非全局：`run` 的旧语义（Quest 分解 + 打字机输出）是既有契约，
        /// 循环是另一条产出路径；用显式旗让用户逐次选择，而不是改默认行为。
        /// 未传本旗时 `CHIMERA_LLM_LOOP=apply` 仍会让 chat / TUI 走循环。
        #[arg(long)]
        llm: bool,
    },
    /// 启动 chat REPL（非 TUI 流式对话，支持 slash 命令）
    ///
    /// 与 `chimera tui` 的区别:`chat` 是纯文本流式 REPL,无 ratatui 渲染,
    /// 适合无 TTY 环境或管道消费(`chimera chat | tee log.txt`)。
    /// 支持 6 个 slash 命令(/help / /clear / /model / /llm / /quest / /exit),
    /// 详见 `/help` 输出。
    #[command(
        long_about = "纯文本流式 REPL，无 ratatui 渲染，适合无 TTY 环境或管道消费。\n\
支持 6 个 slash 命令（/help / /clear / /model / /llm / /quest / /exit）。",
        after_long_help = "EXAMPLES:\n  \
chimera chat                                   # 启动交互式对话\n  \
chimera --no-permission chat                   # 自动允许所有 tool 调用(CI 友好)\n  \
chimera chat | tee log.txt                     # 管道消费对话输出"
    )]
    Chat,
    /// 启动 TUI 交互界面（对应 `chimera-tui` crate）
    ///
    /// v3-engine M2(ADR-061):自研渲染路径默认启用,如需回退到 ratatui 路径
    /// 用于验证或排查渲染问题,可传入 `--no-v3-engine` flag(等价于设置
    /// `CHIMERA_NO_V3_ENGINE=1` 环境变量)。兼容窗口已过期，当前保留(ADR-061 未修订)。
    #[command(
        long_about = "v3-engine M2（ADR-061）:自研渲染路径默认启用，如需回退到 ratatui 路径\n\
用于验证或排查渲染问题，可传入 `--no-v3-engine` flag（等价于设置\n\
`CHIMERA_NO_V3_ENGINE=1` 环境变量）。兼容窗口已过期，当前保留（ADR-061 未修订）。",
        after_long_help = "EXAMPLES:\n  \
chimera tui                                    # 启动 TUI(默认启用 v3-engine)\n  \
chimera tui --no-v3-engine                     # 回退到 ratatui 渲染路径\n  \
chimera                                        # 无子命令时默认启动 TUI"
    )]
    Tui {
        /// 禁用 v3-engine 自研渲染路径,回退到 ratatui(M2 切换后 2 个版本周期兼容)
        #[arg(long = "no-v3-engine")]
        no_v3_engine: bool,
        /// WI-01 协议模式: TUI 数据层经 AppOp/AppEvent 协议面与核心交互
        /// (Quest 生命周期走协议面,核心-表面分离 dogfooding;A1 双跑窗口)
        #[arg(long)]
        protocol: bool,
    },
    /// Quest 管理（长期任务的创建/查询/取消/检查点/执行）
    #[command(
        long_about = "Quest 是 NEXUS-OMEGA 的长期任务单元，经 QuestEngine 分解为多个子任务。\n\
支持 list/show/cancel/checkpoint/execute 5 个子动作。\n\
注:进程内 ephemeral 引擎不跨进程持久化，真实 Quest 管理请用 `chimera tui`。\n\
execute 默认关闭，需 CHIMERA_QUEST_EXEC=apply（多根并行另需 CHIMERA_QUEST_DAG=multi_root）。",
        after_long_help = "EXAMPLES:\n  \
chimera quest list                             # 列出所有 Quest\n  \
chimera --json quest show <quest-id>           # 查看 Quest 详情(JSON 格式)\n  \
chimera --yes quest cancel <quest-id>          # 取消 Quest(跳过确认)\n  \
CHIMERA_QUEST_EXEC=apply chimera --yes quest execute \\\n    \
--prompt \"拉取数据。生成报告。\" --plans plans.json   # 执行任务计划"
    )]
    Quest {
        /// Quest 子命令动作
        #[command(subcommand)]
        action: QuestAction,
        /// 输出 JSON 格式(兼容保留；正确位置:`chimera quest --json list`)
        ///
        /// WHY 保留:嵌套子命令 `list` 之后的 `--json` 不被 clap 接受,
        /// 本 flag 是 `quest <action>` 层唯一的结构化输出开关。
        /// 推荐新脚本使用全局位置:`chimera --json quest list`。
        #[arg(long)]
        json: bool,
    },
    /// 配置管理（初始化/查看/列出）
    #[command(
        long_about = "管理 omega.yaml 配置文件。支持 init/list/show/path 4 个子动作。\n\
配置优先级（后者覆盖前者）：defaults < 配置文件 < 环境变量；--config 仅选择配置文件路径。",
        after_long_help = "EXAMPLES:\n  \
chimera config init                            # 生成默认 omega.yaml\n  \
chimera config list                            # 列出当前生效配置项\n  \
chimera --json config show                     # 显示完整配置(JSON)"
    )]
    Config {
        /// 配置子命令动作
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Wiki 查询（对应 `repo-wiki` crate 的语义检索）
    #[command(
        long_about = "基于 FTS5 全文检索 + HNSW 向量近似最近邻搜索的混合查询。\n\
默认输出 Top-10 结果（标题 + 相似度分数 + 摘要）。",
        after_long_help = "EXAMPLES:\n  \
chimera wiki \"Quest 分解机制\"                 # 语义检索\n  \
chimera wiki --limit 20 \"OMEGA 九定律\"        # 限制返回 20 条\n  \
chimera --json wiki \"EventBus\"               # JSON 输出"
    )]
    Wiki {
        /// 查询语句(自然语言;与 --ingest/--anchors 互斥)
        #[arg(required_unless_present_any = ["ingest", "anchors", "skills"], conflicts_with_all = ["ingest", "anchors", "skills"])]
        query: Option<String>,
        /// 从 Quest JSON 生成并沉淀 Wiki 条目,同时建立 ISCM 锚点
        #[arg(long, value_name = "QUEST_JSON", conflicts_with_all = ["query", "anchors", "skills"])]
        ingest: Option<PathBuf>,
        /// 查询指定知识实体的 ISCM 锚点
        #[arg(long, value_name = "ENTITY", conflicts_with_all = ["query", "ingest", "skills"])]
        anchors: Option<String>,
        /// 按任务描述渐进加载技能索引与正文
        #[arg(long, value_name = "QUERY", allow_hyphen_values = true, conflicts_with_all = ["query", "ingest", "anchors"])]
        skills: Option<String>,
        /// 记录本次技能执行结果并驱动生命周期状态转移
        #[arg(long, value_enum, requires = "skills")]
        skill_outcome: Option<SkillOutcome>,
        /// 技能正文最大加载数量(默认 1)
        #[arg(long, default_value_t = 1, requires = "skills")]
        full_load: usize,
        /// 输出 JSON 格式(兼容保留；推荐全局位置 `chimera --json wiki ...`)
        #[arg(long)]
        json: bool,
        /// 限制返回结果数量(默认 10)
        ///
        /// WHY 默认 10:与 spec "默认输出 Top-10 结果" 对齐,
        /// 用户可通过 `--limit 20` 扩大或 `--limit 1` 缩小。
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// R2 解冻进化编排(仅 r2_unfreeze 构建)
    #[cfg(feature = "r2_unfreeze")]
    #[command(
        long_about = "执行候选谱系、AEGIS、自我改进、EPTS、RTL Shadow 与严格形式化门。",
        after_long_help = "EXAMPLES:\n  \
chimera evolve --request evolve-request.json          # 按 JSON 请求执行\n  \
chimera --json evolve --request evolve-request.json   # JSON 输出阶段摘要"
    )]
    Evolve {
        /// 进化请求 JSON 文件
        #[arg(long, value_name = "REQUEST_JSON")]
        request: PathBuf,
    },
    /// Agent Grep — 双通道检索知识库与代码行为定位（Milestone B-5）
    #[command(
        long_about = "双通道检索：知识通道（FTS5 全文 + LIKE 降级）+ 代码通道（BGPD 三级披露）。\n\
适合快速定位「哪个模块实现了某行为」与「知识库中相关条目」。",
        after_long_help = "EXAMPLES:\n  \
chimera grep 事件总线                          # 双通道检索\n  \
chimera --json grep 沙箱                      # JSON 输出结构化报告"
    )]
    Grep {
        /// 检索模式（自然语言或关键词）
        pattern: String,
        /// 输出 JSON 格式(兼容保留；推荐全局位置 `chimera --json grep ...`)
        #[arg(long)]
        json: bool,
    },
    /// 议会审议（对应 `parliament` crate，提交提案供多模型议会表决）
    #[command(
        long_about = "5 角色对抗性审议（Architect/Implementer/Skeptic/Optimizer/Reviewer），\n\
Skeptic 拥有否决权（红队防线），加权投票决定共识三态（达成/拒绝/否决）。",
        after_long_help = "EXAMPLES:\n  \
chimera parliament \"重构核心模块提升性能\"      # 提交提案审议\n  \
chimera --json parliament \"新增 Agent 协同\"   # JSON 输出审议记录\n  \
chimera parliament \"修改依赖方向\"             # 查看审议过程(stderr)+ 共识结果(stdout)"
    )]
    Parliament {
        /// 提案内容(需审议的决策描述)
        proposal: String,
        /// 输出 JSON 格式(兼容保留；推荐全局位置 `chimera --json parliament ...`)
        #[arg(long)]
        json: bool,
    },
    /// MCP 量子网格管理
    ///
    /// 管理 MCP 服务器注册表、启动服务器、调用工具、检查服务器详情。
    /// 对应 `mcp-mesh` crate(L10 Interface 层),CLI 直接调用进程内 ephemeral mesh。
    #[command(
        long_about = "管理 MCP 服务器注册表、启动服务器、调用工具、检查服务器详情。\n\
对应 `mcp-mesh` crate（L10 Interface 层），CLI 直接调用进程内 ephemeral mesh。",
        after_long_help = "EXAMPLES:\n  \
chimera mcp list                               # 列出所有 MCP 服务器\n  \
chimera --yes mcp call <server> <tool> [args]  # 调用 MCP 工具(跳过确认)\n  \
chimera mcp inspect <server>                   # 检查服务器详情"
    )]
    Mcp {
        /// MCP 子命令动作(list/serve/call/inspect)
        #[command(subcommand)]
        action: McpAction,
    },
    /// 工具执行面 — 列出/调用/执行 ToolPlan（默认关闭）
    #[command(
        long_about = "工具执行面:列出已注册工具、调用单个工具、执行 ToolPlan DAG。\n\
默认关闭;需 CHIMERA_TOOL_PLANE=observe|apply。proc.exec 需要 --yes 或交互确认。",
        after_long_help = "EXAMPLES:\n  \
chimera tool list                              # 列出已注册工具\n  \
CHIMERA_TOOL_PLANE=apply chimera tool call echo.echo --args '{\"x\":1}'  # 调用工具\n  \
CHIMERA_TOOL_PLANE=apply chimera tool plan --file plan.json  # 执行 DAG"
    )]
    Tool {
        /// Tool 子命令动作(list/call/plan)
        #[command(subcommand)]
        action: ToolAction,
    },
    /// 红队安全审计
    ///
    /// 调用 `parliament::ahirt::AhirtRedTeam` 执行 4 类攻击向量探测
    /// (PromptInjection / CommandInjection / PrivilegeEscalation / SandboxEscape),
    /// 输出漏洞清单与修复建议。`--severity` 可过滤严重度级别。
    #[command(
        long_about = "调用 `parliament::ahirt::AhirtRedTeam` 执行 4 类攻击向量探测\n\
（PromptInjection / CommandInjection / PrivilegeEscalation / SandboxEscape），\n\
输出漏洞清单与修复建议。`--severity` 可过滤严重度级别。",
        after_long_help = "EXAMPLES:\n  \
chimera audit                                  # 执行全量红队审计\n  \
chimera --json audit                           # JSON 输出审计报告\n  \
chimera audit --severity high                  # 过滤 high 严重度漏洞"
    )]
    Audit {
        /// 输出 JSON 格式(兼容保留；推荐全局位置 `chimera --json audit ...`)
        #[arg(long)]
        json: bool,
        /// 过滤严重度级别(如 "critical" / "high" / "medium" / "low")
        ///
        /// WHY 可选:默认输出全部严重度;指定级别时仅显示该级别及以上的漏洞。
        #[arg(long)]
        severity: Option<String>,
    },
    /// Agent 生命周期管理
    ///
    /// 对应 `chimera-mas` crate(L9 Quest 层),提供多 Agent 协同子系统的 CLI 入口。
    /// 支持 list/spawn/inspect/cancel 4 个子动作,`--parallel` 启用并行派发模式。
    #[command(
        long_about = "对应 `chimera-mas` crate（L9 Quest 层），提供多 Agent 协同子系统的 CLI 入口。\n\
支持 list/spawn/inspect/cancel 4 个子动作，`--parallel` 启用并行派发模式。",
        after_long_help = "EXAMPLES:\n  \
chimera agent list                             # 列出所有 Agent\n  \
chimera agent spawn --quadrant Q1 --task \"实现 hello\"  # 在 Q1 象限创建 Agent\n  \
chimera agent --parallel spawn --quadrant Q2 --task \"集成测试\"  # 并行派发 2 个 Agent\n  \
chimera --yes agent cancel <agent-id>          # 取消 Agent(跳过确认)"
    )]
    Agent {
        /// Agent 子命令动作(list/spawn/inspect/cancel)
        #[command(subcommand)]
        action: AgentAction,
        /// 并行派发多 Agent(参考 Kimi Code CLI 三 Agent 并行模式)
        ///
        /// WHY flag 而非子参数:并行模式影响 spawn/inspect 的执行语义,
        /// 作为 flag 可与任意子动作组合(如 `agent spawn --parallel --quadrant Q1`)。
        #[arg(long)]
        parallel: bool,
    },
    /// 系统健康检查
    ///
    /// 执行 11 维度健康检查:
    /// 1. 配置文件路径与有效性
    /// 2. Cargo.lock 依赖完整性
    /// 3. SQLite 数据库可读写
    /// 4. MCP 网格连通性
    /// 5. EventBus 订阅者活跃数
    /// 6. LLM Provider 健康度(Wave 2 Task 4)
    /// 7. 认证密钥环境变量(WI-02)
    /// 8. SecCore 沙箱可用性(WI-02)
    /// 9. SCC 推测上下文缓存(M13 重路由)
    /// 10. L3 存储三后端(WI-G12)
    /// 11. 模型资产面 NMC 多模态(W5-1 R-2 / ADR-196 V6)
    ///
    /// `--fix` 自动修复可修复项(如缺失配置文件)。
    #[command(
        long_about = "执行 11 维度健康检查:\n\
1. 配置文件路径与有效性\n\
2. Cargo.lock 依赖完整性\n\
3. SQLite 数据库可读写\n\
4. MCP 网格连通性\n\
5. EventBus 订阅者活跃数\n\
6. LLM Provider 健康度(Wave 2 Task 4)\n\
7. 认证密钥环境变量(WI-02)\n\
8. SecCore 沙箱可用性(WI-02)\n\
9. SCC 推测上下文缓存(M13 重路由)\n\
10. L3 存储三后端(WI-G12)\n\
11. 模型资产面 NMC 多模态(W5-1 R-2)\n\
\n\
`--fix` 自动修复可修复项（如缺失配置文件）。",
        after_long_help = "EXAMPLES:\n  \
chimera doctor                                 # 执行 11 维度健康检查\n  \
chimera --json doctor                          # JSON 输出健康报告\n  \
chimera doctor --fix                           # 自动修复可修复项"
    )]
    Doctor {
        /// 输出 JSON 格式(兼容保留；推荐全局位置 `chimera --json doctor ...`)
        #[arg(long)]
        json: bool,
        /// 自动修复可修复项(如缺失配置文件)
        #[arg(long)]
        fix: bool,
    },
    /// 生成 shell 补全脚本
    ///
    /// 支持 bash / zsh / fish / powershell / elvish 5 种 shell。
    /// 生成的脚本写入 stdout,可重定向到 shell 补全目录:
    /// `chimera completions bash > /etc/bash_completion.d/chimera`
    #[command(
        long_about = "支持 bash / zsh / fish / powershell / elvish 5 种 shell。\n\
生成的脚本写入 stdout，可重定向到 shell 补全目录。",
        after_long_help = "EXAMPLES:\n  \
chimera completions bash > /etc/bash_completion.d/chimera  # 生成 bash 补全\n  \
chimera completions zsh > ~/.zsh/completions/_chimera      # 生成 zsh 补全\n  \
chimera completions powershell >> $PROFILE                 # 生成 PowerShell 补全"
    )]
    Completions {
        /// 目标 shell(bash/zsh/fish/powershell/elvish)
        shell: clap_complete::Shell,
    },
    /// LLM Provider 管理(统一入口,封装 mca-gateway / `model_router` 配置节)
    #[command(
        long_about = "LLM Provider 管理(统一入口,封装 mca-gateway / `model_router` 配置节)\n\
\n\
管理 Provider / Channel / Strategy,支持连通性测试与持久化配置。\n\
`test` 与 `strategy set` 为 mock 骨架,待 mca-gateway 接线后替换;无独立路由 crate。",
        after_long_help = "EXAMPLES:\n  \
chimera llm list                              # 列出已配置 Provider\n  \
chimera llm test deepseek                     # 探测连通性\n  \
chimera llm set-default deepseek              # 设置默认 Provider\n  \
chimera llm strategy CostOptimized            # 切换路由策略"
    )]
    Llm {
        /// LLM 子命令动作
        #[command(subcommand)]
        action: LlmAction,
    },
    /// exec 非交互契约（WI-02）— CI/管道一等公民
    ///
    /// 执行单次任务并保证 stdout 纪律：默认 stdout 仅最终结果；
    /// `--json` 时 stdout = JSONL（每行一 AppEvent）；日志/进度全走 stderr。
    /// 退出码语义化: 0 成功 / 2 审批拒否 / 3 预算耗尽 / 4 工具失败。
    #[command(
        long_about = "非交互执行单次任务（WI-02 exec 契约）:\n\
默认 stdout 仅最终结果; `--json` 时 stdout = JSONL（每行一 AppEvent）;\n\
日志/进度全走 stderr。退出码: 0 成功 / 2 审批拒否 / 3 预算耗尽 / 4 工具失败。",
        after_long_help = "EXAMPLES:\n  \
chimera exec '修复编译错误'                  # 非交互执行,stdout 仅最终结果\n  \
chimera exec --json '列出文件'               # JSONL 事件流(每行一 AppEvent)\n  \
chimera exec 'x' ; echo $?                  # 退出码四类语义(0/2/3/4)"
    )]
    Exec {
        /// 任务提示词（未传 `--plan` 时必填；传 `--plan` 时可省略）
        #[arg(required_unless_present = "plan")]
        prompt: Option<String>,
        /// 声明式 ToolPlan 文件路径（`-` 表示从 stdin 读取）
        #[arg(long, value_name = "PATH")]
        plan: Option<std::path::PathBuf>,
        /// ToolPlan 只读层并发上限（默认 8）
        #[arg(long, default_value_t = 8, value_name = "N")]
        plan_concurrency: usize,
        /// 单操作超时（毫秒，缺省沿用 `GqepConfig::default_timeout_ms` = 5000）
        ///
        /// 实际生效值 = min(本项或默认 5000, 计划级, `gather_deadline_ms`)；
        /// 其中 `gather_deadline_ms` 是 **GQEP 全局 gather 截止**（默认 5000ms，
        /// `0` = 关闭），保护的是整个批量而非单个操作 ⇒ 单操作不可能比它更长。
        /// 因此**全局截止比计划级更紧**属正常：默认配置下生效值为 5000ms，
        /// 而非 30000ms。想放宽必须同时改配置（CLI 只能收紧，不能越过全局）。
        ///
        /// `0`/负数在解析期拒绝（退出码 2）；超上限由 `exec::resolve_timeouts`
        /// 报 `EngineError`（退出码 3），不静默截断。
        #[arg(long, value_name = "MS", value_parser = clap::value_parser!(u64).range(1..))]
        op_timeout_ms: Option<u64>,
        /// 计划级超时（毫秒，缺省沿用 `PlanGuards::default().timeout_ms` = 30000）
        ///
        /// 与 `--op-timeout-ms` 的关系：单操作只能**收紧**到 ≤ 计划级；
        /// 全局 `gather_deadline_ms > 0` 时再对单操作取 min（`0` 表示关闭全局截止）。
        #[arg(long, value_name = "MS", value_parser = clap::value_parser!(u64).range(1..))]
        plan_timeout_ms: Option<u64>,
        /// 严格模式：计划被截断（计划级超时或回填预算超限）时以退出码 4 失败
        ///
        /// 默认关闭 ⇒ `status` 与退出码与既有行为逐字一致（加性优先，ADR-268）。
        /// 开启后截断计划的 `status` 变为 `"truncated"` 并复用 `IoError` 的稳定映射
        /// 返回 4；未截断时行为不变。
        #[arg(long)]
        plan_strict: bool,
        /// 只读投影：拒绝任何非只读节点（Plan 模式）
        #[arg(long)]
        plan_readonly: bool,
        /// 计划步数上界覆写（只能**收紧**到 ≤ 默认 64）
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u64).range(1..))]
        plan_max_steps: Option<u64>,
        /// 回填预算覆写（字节，只能**收紧**到 ≤ 默认 65536）
        #[arg(long, value_name = "BYTES", value_parser = clap::value_parser!(u64).range(1..))]
        plan_budget_bytes: Option<u64>,
    },
    /// 协议宿主服务（WI-01 serve 形态）— JSON-RPC v1 over stdio
    ///
    /// 启动 AppServer 事件循环：stdin 读 `app.op` 请求帧，stdout 写
    /// `app.event` 推送帧（NDJSON）。任意宿主（TUI/IDE/脚本）经协议接入。
    #[command(
        long_about = "协议宿主服务（WI-01 serve 形态）:\n\
AppServer + stdio 传输事件循环——stdin 读 JSON-RPC v1 请求帧（app.op），\n\
stdout 写事件推送帧（app.event, NDJSON）。核心-表面分离的协议面入口。",
        after_long_help = "EXAMPLES:\n  \
chimera serve                                 # 启动协议宿主(等待 stdin 请求帧)\n  \
printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"app.op\",\"params\":{...}}' | chimera serve"
    )]
    Serve,
    /// Agent Client Protocol 桥（P2-T9,WI-11）— ACP JSON-RPC 2.0 over stdio
    ///
    /// 转译层：ACP 方法（session/new、session/prompt）→ AppOp → AppServer →
    /// AppEvent → ACP 通知。桥层隔离，停用子命令即可回退。
    #[command(
        long_about = "ACP 桥（WI-11）:\n\
Zed/JetBrains 等 IDE 面板经 Agent Client Protocol（JSON-RPC 2.0 over stdio）\n\
接入 Chimera。方法转译层隔离在 commands::acp,App 协议面复用 serve 形态。",
        after_long_help = "EXAMPLES:\n  \
chimera acp                                    # 启动 ACP 桥(等待 stdin 帧)\n  \
printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/new\",\"params\":{}}' | chimera acp"
    )]
    Acp,
    /// 统一价格向量可见性（价格向量一期）— 只读展示各模型 token 单价与最便宜模型
    ///
    /// 把 `model_router.providers` 的 USD/1k 单价归一为 L0 `PriceVector`（micro USD/1k）
    /// 并展示；纯只读、无副作用，空配置优雅降级“成本不可见”。成本感知路由属二期（Wave 4）。
    #[command(
        long_about = "统一价格向量可见性（价格向量一期）:\n\
将 model_router.providers 各模型单价(USD/1k)归一为 micro USD/1k 的统一向量,\
展示逐模型 in/out 单价、最便宜模型与样例成本估算。只读、无副作用。",
        after_long_help = "EXAMPLES:\n  \
chimera cost                                   # 人类可读价格向量\n  \
chimera --json cost                            # JSON envelope(供脚本消费)"
    )]
    Cost,
    /// 查看 Prometheus 文本指标（N9）：读取 CHIMERA_METRICS_DUMP_PATH 落盘快照并打印。
    /// 只读、无副作用；未配置时给出启用指引。
    Metrics,
}

/// Quest 子命令动作
#[derive(Subcommand, Debug)]
pub enum QuestAction {
    /// 列出所有 Quest(含进行中/已完成/已取消)
    List,
    /// 查看 Quest 详情
    Show {
        /// Quest ID
        id: String,
    },
    /// 取消 Quest(会触发检查点保存)
    Cancel {
        /// Quest ID
        id: String,
    },
    /// 为 Quest 创建检查点(对应 LHQP 长期持久化)
    Checkpoint {
        /// Quest ID
        id: String,
    },
    /// 执行 Quest 的任务计划(Phase 5;默认关闭,CHIMERA_QUEST_EXEC=apply 才生效)
    Execute {
        /// 计划文件:`task_id -> ToolPlan` 的 JSON
        #[arg(long)]
        plans: String,
        /// 执行进程内已存在的 Quest(与 --prompt 二选一)
        #[arg(long)]
        id: Option<String>,
        /// 由提示词新建 Quest 后立即执行(与 --id 二选一)
        #[arg(long)]
        prompt: Option<String>,
        /// 有任务缺计划即报错(默认跳过该任务并级联跳过其后继)
        #[arg(long)]
        strict: bool,
    },
}

/// Config 子命令动作
#[derive(Subcommand, Debug)]
pub enum ConfigAction {
    /// 生成默认 omega.yaml 到指定路径(默认 ~/.chimera/omega.yaml)
    Init,
    /// 列出当前生效的配置项(键值对形式)
    List,
    /// 显示完整配置(JSON 格式,便于脚本消费)
    Show,
    /// 显示配置文件路径(实际加载的文件)
    Path,
}

/// MCP 子命令动作
#[derive(Subcommand, Debug)]
pub enum McpAction {
    /// 列出所有已注册的 MCP 服务器
    List,
    /// 启动 MCP 服务器(暴露 L10 mcp-mesh 入口)
    ///
    /// WHY 当前为 NotImplemented:真实服务器启动需要绑定网络端口、
    /// 加载 TLS 证书等配置,不适合 CLI 一次性启动。
    /// 生产环境请使用 `chimera tui` 或独立部署 mcp-mesh 服务。
    Serve,
    /// 调用指定 MCP 服务器的工具
    ///
    /// 触发 permission prompt(除非 `--yes` / `--no-permission`),
    /// 确认后通过 `McpMesh::execute_transaction` 调用工具。
    Call {
        /// 服务器 ID
        server: String,
        /// 工具名称
        tool: String,
        /// 工具参数(可变参数,JSON 字符串形式)
        #[arg(num_args = 0..)]
        args: Vec<String>,
        /// 启用真实 TCP 传输（默认 InProcess 客户端，**无网络副作用**）
        ///
        /// 显式开启后经 `TcpParticipantClient` 连接服务器 endpoint，
        /// 会**真实发起网络请求**（远端或本机监听端口）。测试/门禁不得开启。
        #[arg(long)]
        network: bool,
        /// 服务器端点(v2 单调用需要,如 "203.0.113.1:8080")
        #[arg(long)]
        endpoint: Option<String>,
    },
    /// 检查 MCP 服务器详情(注册时间 / 心跳 / 支持工具清单)
    Inspect {
        /// 服务器 ID
        server: String,
    },
    /// 超位置查询 — 同一查询并发扇出多服务器并聚合结果（WP-H/ADR-284 转正）
    ///
    /// 查询语义由各 MCP 服务器自行解释；任一服务器失败不阻断其他（结果标记
    /// `success=false`），deadline 超时返回已收集的部分结果（best-effort）。
    /// fanout 并发受 mcp-mesh `DEFAULT_MAX_QUERY_FANOUT` 上界钳制（排队语义）。
    Query {
        /// 查询语句
        query: String,
        /// 目标服务器 ID 列表（逗号分隔，如 `--servers s1,s2`）
        #[arg(long, value_delimiter = ',')]
        servers: Vec<String>,
        /// 整体查询截止时间（毫秒），超时返回已收集的部分结果
        #[arg(long, default_value_t = 500)]
        deadline_ms: u64,
        /// 启用真实 TCP 传输（默认 InProcess 客户端，**无网络副作用**）
        ///
        /// 与 `mcp call --network` 同口径：显式开启后经 `TcpParticipantClient`
        /// 连接服务器 endpoint 发送 `QueryRequest` 帧。
        #[arg(long)]
        network: bool,
    },
}

/// Tool 子命令动作（Phase 3）
#[derive(Subcommand, Debug)]
pub enum ToolAction {
    /// 列出已注册工具
    List,
    /// 调用单个工具
    Call {
        /// 工具名（provider.tool）
        tool: String,
        /// 参数 JSON（默认 {}）
        #[arg(long, default_value = "{}")]
        args: String,
        /// 超时（ms；覆盖 provider 默认）
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// 执行 ToolPlan JSON 文件
    Plan {
        /// 计划文件路径
        #[arg(long)]
        file: String,
        /// 层内最大并发（默认取 CHIMERA_TOOL_MAX_PARALLEL_PLAN）
        #[arg(long)]
        max_parallel: Option<usize>,
    },
}

/// Agent 子命令动作
#[derive(Subcommand, Debug)]
pub enum AgentAction {
    /// 列出所有 Agent(四象限分工 + 状态 + 当前任务)
    List,
    /// 在指定象限创建 Agent(调用 `chimera-mas::RootOrchestrator::delegate`)
    ///
    /// `--quadrant` 接受 Q1/Q2/Q3/Q4 或 Implementation/Integration/Verification/Hardening
    Spawn {
        /// 四象限分工(Q1/Q2/Q3/Q4 或完整名称)
        #[arg(long)]
        quadrant: String,
        /// 任务描述
        #[arg(long)]
        task: String,
    },
    /// 检查 Agent 详情(编制 / 当前任务 / 上下文预算 / 历史决策)
    Inspect {
        /// Agent ID
        id: String,
    },
    /// 取消 Agent 任务(触发 permission prompt,除非 `--yes`)
    Cancel {
        /// Agent ID
        id: String,
    },
}

/// LLM 子命令动作(Task 2 of spec)
#[derive(Subcommand, Debug)]
pub enum LlmAction {
    /// 列出已配置 Provider
    List,
    /// 显示 Provider 详情(endpoint / 协议 / 配额)
    Show {
        /// Provider 名称(如 deepseek / zhipu)
        name: String,
    },
    /// 设置默认 Provider(触发 permission prompt,除非 `--yes`)
    SetDefault {
        /// Provider 名称
        name: String,
    },
    /// 探测 Provider 连通性(发送最小化 prompt "ping")
    Test {
        /// Provider 名称(默认使用 default_provider)
        name: Option<String>,
    },
    /// 列出本地静态渠道表(Quality / Balanced / Cost / Speed,共 4 个)
    Channels,
    /// 显示/设置 model_router.strategy（设置当前仅打印，未持久化）
    Strategy {
        /// 策略名(CostOptimized / SpeedOptimized / QualityOptimized / Auto / Failover)
        strategy: Option<String>,
    },
}
