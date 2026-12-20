# Chimera CLI Code Wiki — NEXUS-OMEGA

> **版本**: v2.9.30-omega (Code Wiki · v2.9.30-omega 发布同步，2026-12-19)
> **基线代码版本**（注：本行是**历史迭代链叙事**，叙到 v2.28.0 时点为止；**现行基线以行 9 的「三方一致性」行与 `Cargo.toml:84` 为准**；两者若不平，以 `Cargo.toml` 为准）: v2.28.0-omega 在途 (迭代链 v2.0.0-omega `chimera-mas` 多 Agent 协同子系统 → v2.4.0-omega P5 进化闭环 37 crate → v2.14.0~~v2.19.0 P2 Sprint 14 项任务全量交付 → v2.20.0-omega PROBE HCW-Sparse 深度优化完整闭环 P-1~~P3 38 crate(PROBE 阶段基线起点) → v2.21.0-omega CLI LLM 统一入口 → v2.22.0-omega MCA token 效率深度优化 38 个 crate 第 38 个 `mca-gateway` 落地 → v2.24.0-omega Phase 9 三环循环元架构重组收尾 P9-T12 + RUSTSEC-2026-0217/0222/0223 修复 → v2.25.0-omega Milestone B 全部交付 B-1~~B-6(Milestone B 终态) → v2.26.0-omega Concord TUI 重构 W0~~W11 全部收尾 (SlashCommandRegistry 53 命令注册 + `/` 一级整合 + Chat/Quest 双轨会话模式 + ApprovalMode 动态 Shift+Tab + i18n 中英门户 + 10 份 ADR-074~~083 落档) → ~~**~~v2.27.0-omega Phase 10 §16 跨层协同闭环审计修复正式发布~~**~~(W1-W7 全波次闭环：经验卡片闭环组合根 + Quest 生命周期桥 + 卡片生成触发点 + 事件协议补齐 + mpsc 双清单对齐 + 合成闭环 + 奖励缺口) →~~ **~~v2.27.1-omega GPG 签名补发 + MCA E2E 超时加固~~**~~(无功能性变更) →~~ **~~v2.28.0-omega(发布提交 af62e44 已落 2026-09-02,tag 待推)Phase 1-5 Ch12 W1-W26 收尾~~**~~(ComputeBridge/ShardedBus/CBMR/CausalGraph + 5 新 crate 至 43 + ADR-095~~160 + ADR-160 可达性棘轮/event\_types 镜像退役);types.rs 单表 (metadata() 分类)**155 NexusEvent 变体**（2026-11-19 现取，权威源 crates/nexus-events/src/types/；154 为 ADR-223 D2 时点，152 为 ADR-197 时点）) > **最后更新**: 2026-09-19 (Phase 1-7 执行总结:auto-dpo 退役 + 8 个冻结孤岛偿还 + crate_reachability_freeze.txt 清理;reachable=31 frozen=1 new_gaps=0;41 crates·146 NexusEvent·ADR-001~185·覆盖率引擎 cargo-llvm-cov;上一已发 tag v2.28.0-omega → 94499b4(2026-09-06))
> **最后更新**: 2026-09-21(文档审查批次:§3 可达性现状改为 41 = 32 生产可达 + 9 GATED + 0 冻结孤岛；ADR-001 行改为"Linux 生产路径已实现"；crate/事件/测试计数改为引用权威源。历史:2026-09-17 M13 decb-scc 重路由偿还批次(decb-governor 经 efficiency-monitor 生产边转正(L9→L8 向下非内环,RuntimeAuditor 第 6 维 budget_discipline 消费 get_stats)+ scc-cache 经 chimera-cli 组合根转正(ADR-161 路径①,doctor 第 9 探针消费 stats()),冻结孤岛 11→9、生产可达 30→32;消费者决策论证与 D1/D2 决策记录见 §3.11 M13 批次注记,ADR-186 物理文件留待 tower 合并侧补录【2026-10-07 补录完成（W4-0 T0-5/GAP-2）：docs/architecture/ADR-186-dec-scc-rerouting-m13.md】;M12 wave 3c 接线批次:gea-activator/gqep-executor/qeep-protocol 三岛链全量偿还转正——mas→gea 生产边桥接 + chimera-cli→gqep doctor 并行 gather + ADR-048 收编;M10 批次:acb-governor 按 ADR-182 退役删除、lsct-tiering 经 cmt 生产边转正;decb/scc-cache M10 经 parliament/hcw-window 转正被依赖铁律驳回后本轮按重路由候选偿还;crate 数与可达性口径以 `Cargo.toml` members + `check_crate_reachability.sh` 输出为准(本行为 2026-09-17 M13 时点记录,已被 2026-09-19/20 复核段取代) · NexusEvent 变体数以 `crates/event-bus/src/types.rs` 为准 · ADR-001\~185 · 覆盖率引擎 cargo-llvm-cov;上一已发 tag v2.28.0-omega → 94499b4(2026-09-06))
> **权威源**: 本文件是架构决策、模块职责、核心类型的唯一权威参考
> **生成方式**: 8 位资深专家虚拟团队分布式源码深度分析 + 实证验证(Cargo.toml 比对 + `cargo check --workspace` 全 members 全绿)
> **专家签名**: E01 首席架构师 · E02 安全架构师 · E03 记忆系统专家 · E04 路由算法专家 · E05 生产系统专家 · E06 认知科学专家 · E07 任务调度专家 · E08 前端交互专家
> **三方一致性** (2026-12-19 复核；**crate 数部分已被 ADR-222（2026-10-20）取代：现取 46 members，本行旧值不得当现势引用；行 9 末尾有现行指针**): `Cargo.toml` workspace.package.version = `2.9.30-omega`(代码实况,**39 members**;原 43 - auto-dpo/model-router + router-traits,再经 ADR-193 两批次整并 `router-traits` 退役与 `lsct-tiering` 并入 `cmt-tiering`) ⇔ `CHANGELOG.md` 最新条目 = `[2.9.30-omega] 2026-12-19 发布` ⇔ 本文档 = **39 crates(30 生产可达 + 9 GATED + 0 冻结孤岛;2026-10-02 棘轮实测 `reachable=30 frozen=0 new_gaps=0`;历史:M13 decb/scc 重路由 11→9,M12 三岛链 14→11,P0-P3 批次剩余孤岛经 r2_island_repayment feature 全部偿还)· 155 NexusEvent 变体(ADR-322 后权威在 `crates/nexus-events/src/types/` 分组文件,仍是单一枚举;旧述 `types.rs单表` 为迁移前形态;分布 22/11/123,三层锁同步（ADR-290 R9 后现取;旧分布 20/11/123 为 ADR-223 D2 时点）;event\_types.rs 镜像已退役)· 测试规模不登记动态 passed(时点链 11587 = 2026-09-02 全量重测,出处 `docs/reports/redundancy-R9-disposition_2026-09-02.md`;→ 11794 = 2026-09-17 M13 提交态全量回归实测终值,回写提交 `d3840ba`;架构减法/三层锁变更后待重测,两值均不得当现势;静态两尺 11232 strict / 11276 loose = 2026-09-22 现取,旧"差值 = doctest + 宏展开"解释已被否证,见 `docs/reports/DOC-AUDIT-FACTS_2026-09-20.md §24`)**
> **三方一致性・crate 数现行值（2026-11-18 现取）**：`workspace.members` = **48**（46 为 ADR-222 时点值，47 为 ADR-309 时点值，39 为 2026-10-02 时点快照）——ADR-222 拆 `nexus-contracts` 为 1+6 + 新建 `nexus-telemetry`；**ADR-309（2026-11-15 W4-1）新建 `nexus-compute`**（`nexus-core/src/compute/` 迁出，nexus-core 留 shim）；**ADR-322（2026-11-18）新建 `nexus-events`**（事件目录 `NexusEvent` 155 变体 + payload + registry 自 `event-bus` 迁出，event-bus 留 compat-2x 纯路径 re-export 一个发布周期）；事件面 **155 变体 / 三层锁 22-11-122 未变**（变体数、序数、severity 分布逐字不变，本波零变体增删）。可达性口径仍以 `scripts/check_crate_reachability.sh` 实时输出为准（拆 crate 后未重测，见报告 §7 R8-3）。
> **基线变更触发**: 任何 workspace.member / NexusEvent 变体 / `#[test]` 函数增删必须同步更新本文档的"§1.1 身份标识"与"§3 Crate 索引",并触发 `scripts/check_doc_consistency.ps1` 巡检

***

## 目录

1. [项目概览](#1-项目概览)
2. [十层架构详解](#2-十层架构详解)
3. [48 Crate 完整索引](#3-48-crate-完整索引)
4. [核心领域类型](#4-核心领域类型)
5. [事件系统](#5-事件系统)
6. [依赖关系铁律](#6-依赖关系铁律)
7. [端到端数据流](#7-端到端数据流)
8. [关键设计模式](#8-关键设计模式)
9. [工程红线与实战教训](#9-工程红线与实战教训)
10. [构建、测试与运行](#10-构建测试与运行)
11. [架构决策记录 (ADR)](#11-架构决策记录-adr)
12. [目录结构索引](#12-目录结构索引)

***

## 1. 项目概览

### 1.1 身份标识

| 字段 | 值 |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 项目名 | Chimera CLI |
| 代号 | NEXUS-OMEGA (Omni-Model Engineering Generative Architecture) |
| 根目录 | `D:\Chimera CLI` |
| 技术栈 | Rust 2021 edition · Tokio async · Workspace × **48 crates**（2026-11-18 现取 = `Cargo.toml` `workspace.members`；ADR-222 时点 46、ADR-309 时点 47、39 为拆分前旧值） (38 基线 + v2.28 新增 L10 `nexus-app-server` / L3 `session-store` / L9 `mas-sched`·`nexus-hook` / L7 `nexus-subagent`;v2.29 架构减法:删 auto-dpo/model-router + 新增 L6 `router-traits`;ADR-193 两批次:退役 `router-traits`、整并 `lsct-tiering` 入 `cmt-tiering`,41→39;ADR-222 边界重裁 39→46;ADR-309 46→47;ADR-322 47→48) |
| 核心哲学 | OMEGA 十一定律: Ω₁-Sparse · Ω₂-Compress · Ω₃-Evolve · Ω₄-Event · Ω₅-Credit · Ω₆-Reuse · Ω₇-Locate · Ω₈-Assess · Ω₉-Preserve · Ω₁₀-Card · Ω₁₁-Synthesize |
| 设计来源 | Claude Code 尸检 + Hermes 基因 + Qoder 骨骼 + 五大模型灵魂 |
| **当前版本** | `v2.9.30-omega` (**2026-12-19 发布**,收口 L9 Quest 层深度重构与运行时加固（ADR-400/401）+ SchedulerStats 接入 /metrics 与 TUI;上一发布 = v2.29.0-omega(2026-09-27 发布,收口四维深审运行期质量批次 + 架构减法 A/B/P0 治理 + mlc L2 分层检索（ADR-192）;再早 v2.28.2-omega(2026-09-08 发布 / tag a1b4616 2026-09-14 落在 release 支线，main 未含该 merge;⚠ 双支线历史待治理，见 `docs/reports/arch-quality-deep-review-2026-09-25.md` §5.51);再早 v2.28.0-omega → 94499b4(2026-09-06);v2.28.2 收口 09-05 治理批次 + TUI 四维评估三轮修复,高严重度问题 5→0;Phase 1-5 Ch12 波次 W1-W26 全部收尾 + 5 新 crate 落地 + ADR-095~160 治理 + 多轮冗余收敛(R1~R4→R9/R11);迭代链 v2.8.0 polish-v2.7 → v2.9.0~v2.13.0 L8/L10/MCA → v2.14.0\~v2.19.0 P3 Sprint → v2.20.0 PROBE → v2.21.0 CLI LLM → v2.22.0 MCA token → v2.24.0 Phase 9 → v2.25.0 Milestone B → v2.26.0 Concord TUI → v2.27.0 Phase 10 → v2.27.1 GPG 补发 → v2.28.0 Phase 1-5 治理 + 可达性棘轮 → v2.28.2 TUI 修复收口) |
| 测试规模 | **动态 passed 数不在此登记**（权威源 `docs/reports/` 最新回归报告）；**已登记时点链** v2.26.0 9954 → v2.27.0 10836 → v2.28.0 11522 → 11564 → 11587（2026-09-02 全量重测,43 crates / 485 test target,出处 `docs/reports/redundancy-R9-disposition_2026-09-02.md`）→ **11794（2026-09-17 M13 提交态全量回归实测终值,回写提交 `d3840ba`）**；架构减法批次 `38c72e6`（43→41 crates）改动测试面 ⇒ **现势值待重测,两数均不得当现势**。静态口径两尺 11232（strict）/ 11276（loose）系 2026-09-22 现取,连同旧"差值 = doctest + 宏展开"解释的**否证**一并见 `docs/reports/DOC-AUDIT-FACTS_2026-09-20.md §24`。**测试面构成**：Concord TUI 29 面板(REGISTERED\_FOCUS\_ORDER 代码实测 29,PanelId enum 30 变体;v2.3 §(b.6) 新增 /bench + 审查队列 + 黑板浏览入焦点环) + 54 slash commands(slash\_registry 生产注册 54 条,2026-10-07 /bench 接线后;规模以该文件注册表与内嵌断言现取) + 双轨会话 + Phase 10 跨层闭环 + Phase 12 Ch12 波次 1-5 + 5 新 crate + doctest |

### 1.2 OMEGA 十一定律(Ω₁~Ω₉ 基座 + Ω₁₀/Ω₁₁ 扩展;权威定义源:`docs/architecture/CODE_WIKI.md` §1.2（本节即定律权威表；旧引「`Chimera CLI 十层架构深度打磨与优化方案 最新版.md` §3」经 2026-09-21 全库检索确认**该文件不在盘**，根目录同名近亲文件 `Chimera CLI Agent 架构与算法深度打磨优化计划`（无扩展名）内 **Ω 记号 0 命中**，不可作定律权威源）;Ω₁₀/Ω₁₁ 见 `Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范_二十三篇论文融合权威版.md` §3.1,收录于 ADR-170)

> ★ Insight: 四定律→九定律→十一定律演进,Ω₁~Ω₄ 架构基座 + Ω₅~Ω₉ v2.x 学习/进化体系补齐 + Ω₁₀/Ω₁₁ 经验卡片与按需记忆合成扩展。全部十一定律已有代码落地与 E2E 验证(2026-08-11 全库核验 Ω₁~Ω₉,2026-09-02 ADR-170 收录 Ω₁₀/Ω₁₁)。

| 定律 | 符号 | 工程实现 | 落地 crate |
| -------------- | -- | -------------------------------------------- | ------------------------------------------------ |
| **Ω-Sparse** | Ω₁ | 全维稀疏掩码 + 按需激活(工具/上下文/记忆/审计/预算) | `osa-coordinator` + `sesa-router` |
| **Ω-Compress** | Ω₂ | 四级窗口 + Mem-π 生成式记忆(4K/32K/128K/1M) | `hcw-window` + `mlc-engine` |
| **Ω-Evolve** | Ω₃ | AEGIS 四阶段引擎 + GRPO 风格进化 + 变体隔离 | `gsoe-evolution` + `chimera-mas` |
| **Ω-Event** | Ω₄ | 事件驱动架构(broadcast + Critical mpsc 双通道,变体清单见 `types.rs`) | `event-bus` |
| **Ω-Credit** | Ω₅ | 信用分配:SHARP Shapley 值精确归因(**模块与 E2E 已落地，但生产零消费者 ⇒ 离线研究面**：`MAPPO`/`SHARP` 全仓仅在 `parliament/tests/mappo_sharp_e2e_test.rs` 被构造，`lib.rs` 模块注释自陈为“规则式 Actor/Critic 占位实现”；接线需 L8→L6 新边，属 ADR 域) | `parliament/sharp.rs` + `mappo.rs` |
| **Ω-Reuse** | Ω₆ | 复用率优先:奖励函数优化技能复用率 | `repo-wiki/skill_graph.rs` + `csn-substitutor` |
| **Ω-Locate** | Ω₇ | 行为定位:L1→L2→L3 自动导航代码修改点 | `parliament/critical_path.rs` |
| **Ω-Assess** | Ω₈ | 自我评估:Runtime Auditor 五维度证据纪律 | `efficiency-monitor/auditor.rs` |
| **Ω-Preserve** | Ω₉ | 保留历史最佳:变体隔离 + 停止策略 | `parliament/src/variant_pool.rs`(变体隔离,ADR-051 决策「不新建 crate」)+ `gsoe-evolution`(停止策略,`checkpoint_preserver.rs`)+ `chimera-mas`(INV-8 归档单调 / INV-9 委托无环) |
| **Ω-Card** | Ω₁₀ | 经验卡片数据结构:不可变 + 版本化 + append-only 事件流 | `event-bus/experience_card_bus.rs` + `nexus-contracts/experience_card.rs` + `mlc-engine/experience_card_system.rs` + `cmt-tiering/experience_card_storage.rs` |
| **Ω-Synthesize** | Ω₁₁ | 按需记忆合成算法:懒加载合成 + 非阻塞主流程 + Debug→同错误签名兄弟定向检索 | `mlc-engine/on_demand_synthesizer.rs` + `event-bus` |

### 1.3 核心术语速查

| 缩写 | 全称 | 对应 crate |
| -------- | -------------------------------------------- | ----------------- |
| Ω-Sparse | 全维稀疏(工具/上下文/记忆/审计/预算) | `osa-coordinator` |
| Ω-Card | 经验卡片数据结构(不可变 + 版本化 + append-only 事件流) | `event-bus` + `mlc-engine` |
| Ω-Synthesize | 按需记忆合成算法(懒加载 + 非阻塞 + 错误签名定向检索) | `mlc-engine` |
| CLV | Context Latent Vector (512-dim 潜在语言) | `nexus-core` |
| MLC | Multi-Level Context (四级神经形态记忆) | `mlc-engine` |
| HCW | Hierarchical Context Window (4K/32K/128K/1M) | `hcw-window` |
| CMT | Capability Memory Tiering (热/温/冷/冰) | `cmt-tiering` |
| OSA | Omni-Sparse Architecture (全维稀疏协调器) | `osa-coordinator` |
| KVBSR | KV-Block Semantic Router (两级块路由) | `kvbsr-router` |
| FaaE | Function-as-Expert (工具即专家,语义路由) | `faae-router` |
| PVL | Producer-Verifier Loop (并行流式生成验证) | `pvl-layer` |
| MTPE | Multi-Token Prediction Execution (多步预测执行) | `mtpe-executor` |
| GQEP | Gather-Query Execution Protocol (聚集执行) | `gqep-executor` |
| QEEP | Quantum-Entangled Execution Protocol (量子纠缠) | `qeep-protocol` |
| TTG | Thinking Toggle Governance (三级思考切换) | `quest-engine` |
| SSRA | Slime-Style Rapid Adaptation (黏液式适配) | `ssra-fusion` |
| ISCM | Inter-Shared Cross Module (跨层共享索引) | `repo-wiki` |
| SCC | Speculative Context Cache (推测缓存) | `scc-cache` |
| LHQP | Long-Horizon Quest Persistence (检查点持久化) | `quest-engine` |
| GSOE | Guided Self-Organizing Evolution (在线进化) | `gsoe-evolution` |
| AHIRT | Anti-Hack Intelligent Red Team (反黑客红队) | `parliament` |
| CHTC | Cross-Harness Tool Compatibility (跨平台适配) | `chtc-bridge` |

***

## 2. 十层架构详解

> **图与派生物（禁手改）**：本章的机器可读版图在 `docs/architecture/views/`——`architecture.svg`（层带 × crate 胶囊 × 域色带 × 域间边矩阵，给人看）、
> `dependency.dot`（完整非可选内部依赖图，向上边标红）、`layers.txt` / `domains.txt` / `layer_contracts.txt`（逐 crate BACKEND/PROD/CONS/MATURITY）。
> 这些派生物与本节同源（`LAYER_MAP` + `cargo metadata`），由 `scripts/emit_architecture_views.py --write` 生成、`--verify` 逐字节门禁（G-70）；如本节与派生物不一致，以派生物为准并修本节。

### 2.1 分层映射 (L1→L10)

> **ADR-222 (2026-10-20 追加)**：crate 数曾为 **46 crates**（+ L0-B `nexus-telemetry`，+ L0-A 6 个 sibling 契约 crate：core / sparse / safety / seams / mca / memory）；**ADR-309 (2026-11-15 W4-1) 追加**：+ L0-B `nexus-compute`，现值以 `Cargo.toml` workspace.members 现取 **47**。L0 = L0-A（0A 纯契约，7 crate）+ L0-B（0B 核心基础面，4 crate——ADR-309 起为 nexus-core/event-bus/nexus-telemetry/nexus-compute），机器层号 0/1 不重排。下文历史段落的 39 为 2026-10-11 前时点值，保留留痕。

```
L0   Contracts ── nexus-contracts · nexus-contracts-core · nexus-contracts-sparse · nexus-contracts-safety · nexus-contracts-seams · nexus-contracts-mca · nexus-contracts-memory [ADR-033 纯类型零依赖契约层；ADR-222：L0 = L0-A(0A) + L0-B(0B)，机器层号 0/1 不重排；D2: core_domain 已拆为 sibling]
L10  Interface ── chimera-cli · chimera-tui · chtc-bridge · mcp-mesh · csn-substitutor · mca-gateway · nexus-app-server [ADR-065 MCA 网关 + WI-01 宿主协议门面]
L9   Quest ───── quest-engine · gea-activator · efficiency-monitor · chimera-mas · mas-sched · nexus-hook [ADR-145 调度控制面 + ADR-146 生命周期 Hook]
L8   Parliament ─ parliament · decb-governor
L7   Execution ── pvl-layer · gqep-executor · mtpe-executor · ssra-fusion · nexus-subagent [ADR-148 类型化子代理 + Task Auction]
L6   Router ───── osa-coordinator · kvbsr-router · faae-router · sesa-router · omega-learner [ADR-031 Bandit 学习]
L5   Knowledge ── repo-wiki · gsoe-evolution
L4   Security ─── seccore · qeep-protocol · decay-engine
L3   Storage ──── scc-cache · cmt-tiering · session-store [ADR-141 append-only 会话事件流]
L2   Memory ───── nmc-encoder · hcw-window · mlc-engine
L1   Core ─────── nexus-core · event-bus · nexus-events · nexus-telemetry · nexus-compute [ADR-222：L0-B 核心基础面；ADR-309：compute/ 迁出为 nexus-compute；ADR-322：事件目录迁出为 nexus-events]
```

> **本层图与依赖门之间的历史分歧（2026-09-22 逐层对拍登记；2026-09-24 已按 ADR-189 收口为 L10，以下保留登记时的原状描述）**：`csn-substitutor` 在本文档 §2.1 与 §3.11、目录树、E08 专家映射
> 一律记 **L10 Interface**；而机器权威
> `scripts/check_dependency_rules.sh:86`（`.ps1:93` 同步）把它记成 **L7 Execution**，
> 且 `crates/csn-substitutor/src/lib.rs:2` 的自述头 `//! LAYER: L7` **与门一致**（2026-09-24 实测校正：本句旧版误记为"`:3` 自述头一律记 L10"——`:3` 是 `ROLE:` 行，头实际在 `:2` 且写 L7）。
> 该分歧早在 `docs/architecture/_blueprints/three-ring-reorg/Phase0_评估报告_v2.20.md:109` 就以
> 「按根 Cargo.toml 归 L7；与 §2.1 冲突」登记过，但没有裁决记录 ⇒ 后果是**门按 L7 放行、文档按 L10 约束**，
> csn 若新增指向 L8/L9 的向上依赖边，`check_dependency_rules.sh` 不会报警。修法二选一待治理裁决
> （2026-09-24 代价结构校正：**自述头不是可独立改的一处**——`scripts/crate_contract.py`(G-58/G-59) 的 LAYER 字段就是按 `layer_of()` **派生**再比对，
> 把头改成 L10 会当场令 G-59 红；故真选项只有"改 4 处散文归 L7"（零铁律变化）或"改 `layer_of()` 2 处归 L10"（放松铁律，须 ADR；
> 实测 csn 非 optional 依赖仅 `nexus-contracts`/`event-bus`/`nexus-core` ⇒ 抬层现状不放行任何新边，但会失去对未来 L8/L9 边的拦截）。
> 其余 38 个 crate 在 6 份权威/派生文档与本表逐层一致（每份覆盖率 39/39，无幽灵名、无重复、无缺项）。
> ✅ **2026-09-24 收口（ADR-189）**：采"改 `layer_of()` 归 L10"一支，双源 + 契约头 + 根 manifest 行内标注 + 4 份派生视图同批改；
> 该 crate 非 optional 内部依赖仅 `nexus-contracts`/`event-bus`/`nexus-core` ⇒ 抬层不放行任何现存边。
> 上文"抬层会失去对未来 L8/L9 边的拦截"**只对了一半**：植入 `csn→parliament` 探针边实测——依赖铁律 0 提及，
> 但 `check_dep_edge_freeze.py`(G-33，边集 only-decrease 棘轮) 判红并点名该边 ⇒ 拦截换门未丢；
> 如实记录：G-33 当前因 8 条既存未登记边为红，故这是"机制仍拦"而非"门禁全绿"。回归 `csn-substitutor` 136 passed / 0 failed。


> **v2.4.0-omega 变更** (v5.0 P2 + P4):
>
> 1. **L0 Contracts** 新增: `nexus-contracts` 纯类型零依赖契约层(ADR-033;该"零逻辑"总括词后经 ADR-033 追加节 2026-10-09 量体订正为"受控纯逻辑",见 §3.0),含 `OmniSparseMasks` / `HarnessSpec` / `TemporalMeta` / `NamespaceQuota` / `SelectorPolicy` 五类共享类型;依赖铁律扩展为 `L(N) → L(0)` 恒允许
> 2. **L6 Router** 新增: `omega-learner` LinUCB Bandit 学习层(ADR-031),异步下发 `SelectorPolicy::Learned` 给调用方,本地 fallback 保证可用性
> 3. 总数 35 → **37 crate**(+1 L0 +1 L6)
>
> **MCA M0 变更** (ADR-065,PANTHEON 计划):
> L10 新增 `mca-gateway` 多通道亲和网关(三协议 Codec + spec 驱动适配器,
> 仅依赖 L0/L1,与 chtc-bridge 同构),总数 37 → **38 crate**
>
> **v2.28.0-omega 变更** (Phase 1-5 Ch12 治理,ADR-141/145/146/148 + WI-01):
> 38 → **43 crate**,新增 5 个生产 crate——L10 `nexus-app-server`(第 39,WI-01 宿主层协议门面,核心-表面分离,JSON-RPC v1 + 每 Thread 一 actor)、L3 `session-store`(第 40,ADR-141,append-only 会话事件流 + CBMR 微批写)、L9 `mas-sched`(第 41,ADR-145,从 chimera-mas strangler 拆出的多代理调度控制面)、L9 `nexus-hook`(第 42,ADR-146,13+ 生命周期 Hook + seccore 沙箱)、L7 `nexus-subagent`(第 43,ADR-148,类型化子代理运行时 + Task Auction,Swarm 上限 8)。**可达性**:ADR-160 棘轮裁定(M13 decb-scc 重路由批次后)32 个生产可达 + 9 个冻结孤岛 + 1 个 GATED(mca-gateway 经 ADR-177 重分类;decb 经 efficiency-monitor 生产边转正、scc-cache 经 chimera-cli 组合根转正,见 §3.11 M13 批次注记;gea/gqep/qeep 三岛链已于 M12 转正,见 §3.11 与 ADR-185,`scripts/crate_reachability_freeze.txt`),dev-dep 不计入装配面。

### 2.2 各层职责概述

| 层级 | 名称 | 核心职责 |
| ----------------- | --- | ------------------------------ |
| **L1 Core** | 核心层 | 定义全局共享领域类型、事件总线契约、模型路由策略 |
| **L2 Memory** | 记忆层 | 多模态编码、分层上下文窗口、四级神经形态记忆 |
| **L3 Storage** | 存储层 | 推测缓存、存储层级协调、能力内存分层 |
| **L4 Security** | 安全层 | 零信任沙箱、量子纠缠协议(零孤儿调用)、能力衰减引擎 |
| **L5 Knowledge** | 知识层 | 代码知识库、自进化引擎、偏好优化 |
| **L6 Router** | 路由层 | 全维稀疏协调、KV块语义路由、工具即专家路由、子专家稀疏激活 |
| **L7 Execution** | 执行层 | 生产验证循环、聚集执行、多步预测、黏液式融合 |
| **L8 Parliament** | 议会层 | 多角色辩论表决、自适应预算治理、动态紧急预算治理 |
| **L9 Quest** | 任务层 | 长期任务引擎、门控专家激活、效率监控仪表盘 |
| **L10 Interface** | 接口层 | CLI入口、TUI仪表盘、跨IDE适配、MCP网格、降级链 |

***

## 3. 48 Crate 完整索引

> 标题计数为 **2026-10-20 现取**（= `Cargo.toml` `workspace.members`），ADR-222 前为 39；下表逐时点演进见本节变更注。**现值永远以 `workspace.members` 为准，不以本标题为准。**

> **三方一致性原则**: 本节每个 crate 的"层归属"必须与 §2.1 分层映射图严格一致;
> "主要依赖"必须与各 crate 的 `Cargo.toml` 实证一致;任何增删触发 `scripts/check_doc_consistency.ps1` 巡检。
> **v2.4.0-omega 变更**: 35 → 37 crate,新增 L0 `nexus-contracts` (ADR-033) + L6 `omega-learner` (ADR-031)。
> **MCA M0 变更**: 37 → 38 crate,新增 L10 `mca-gateway` (ADR-065)。
> **v2.28.0-omega 变更**: 38 → 43 crate,新增 L10 `nexus-app-server`(WI-01)、L3 `session-store`(ADR-141)、L9 `mas-sched`(ADR-145)、L9 `nexus-hook`(ADR-146)、L7 `nexus-subagent`(ADR-148)。
> **ADR-193 架构减法**: 43 → 41 → 39（批次 A 物理删除 `auto-dpo`/`model-router`；其后整 crate 退役 `router-traits`、`lsct-tiering` 整并入 `cmt-tiering`）。被删实体唯一登记表见 §3.12。
> **ADR-222 边界重裁变更（2026-10-20）**: 39 → **46 crate**，新增 **1 个 L0-B crate** `nexus-telemetry`（计算面遥测纯判定 + `SaturationSource` 契约 + 上报编排，从 `nexus-core/compute/telemetry.rs` 抽出）与 **6 个 L0-A sibling 契约 crate** `nexus-contracts-{core,sparse,safety,seams,mca,memory}`（umbrella 作 facade 重导出，两条旧路径逐字不变）。**ADR-309 边界变更（2026-11-15，W4-1）**: 46 → **47 crate**，新增 **1 个 L0-B crate** `nexus-compute`（`nexus-core/src/compute/` 整体迁出，nexus-core 保留 `pub mod compute` shim 一个版本窗，旧路径与类型同一性编译期锁定，消费方零 diff）。**层号 0/1 不重排**：L0-A/L0-B 是层名亚层，机器判据仍由 `layer_of()` + 新 `sublayer_of()` 双源给出（G-125/G-126）；本节 §3.0 列 L0-A 七 crate，§3.1 列 L0-B 四 crate（ADR-309 起；其中 `nexus-telemetry`/`nexus-compute` 机器层号为 1）。
> **可达性现状（2026-10-25 棘轮现测）**: **46** crate = **38 生产可达 + 8 GATED + 0 冻结孤岛**（`scripts/check_crate_reachability.sh` 输出 `[R] workspace members: 46, production reachable from chimera-cli: 38, unreachable: 0` 与 `[OK] reachable=38 frozen=0 new_gaps=0`；时点值以脚本现取为准）。GATED（仅 `--features` 编译、不入默认二进制）名单 = `chtc-bridge` · `csn-substitutor` · `mca-gateway` · `mtpe-executor` · `nexus-hook` · `omega-learner` · `sesa-router` · `ssra-fusion`；其中 `nexus-hook` 是经 `crates/chimera-cli/Cargo.toml r2_island_repayment` 转为可达（freeze 清单 2026-09-20 `[ROTATE]` 留痕），故"冻结孤岛"这一类**已清零**，剩余 8 个是**有意 feature 门控**而非欠债。`mas-sched` 原在该 GATED 名单（41-member 时点 9 GATED），已于 2026-10-12 经 ADR-211 §7.1 翻生产边（组合根 `spawn_agent()` claim 准入接线，`dep_edge_freeze.txt:185` CONNECTED 留痕）退出 GATED。
> **可达性历史标注(ADR-160 + ADR-177 + M10/M12/M13 批次)**: **M13 时点(2026-09-17)** 42 crate = 32 生产可达 + 9 冻结孤岛 + 1 GATED(mca-gateway;M13 批次 2026-09-17:decb-governor 经 efficiency-monitor 生产边转正(L9→L8 向下非内环,RuntimeAuditor 第 6 维 budget_discipline 消费 get_stats)+ scc-cache 经 chimera-cli 组合根转正(ADR-161 路径①,doctor 第 9 探针消费 stats()),冻结 11→9、可达 30→32,棘轮实测 reachable=32/frozen=9/new_gaps=0,消费者决策论证与 D1/D2 决策见 §3.11 M13 批次注记;M12 批次 2026-09-16:gea-activator/gqep-executor/qeep-protocol 三岛链经 wave 3c 接线全量转正——mas→gea 生产边(L9→L9)+ chimera-cli→gqep 生产边(L10→L7)+ qeep 传递转正(ADR-048 收编),冻结 14→11、可达 27→30,ADR-185;M10 批次 2026-09-16:acb-governor 退役删除 + lsct-tiering 转正,冻结 16→14;decb/scc-cache M10 经 parliament/hcw-window 转正被依赖铁律驳回后于 M13 按重路由候选偿还);孤岛完整清单(含阻塞依赖/解除条件)集中见本节末尾 **§3.11 冻结孤岛清单**,权威源为 `scripts/crate_reachability_freeze.txt`(由 `scripts/check_crate_reachability.sh` 生成,dev-dep 不计入装配面)。

### 3.0 L0-A 纯契约 (7 crates，ADR-033 + ADR-222 D2)

#### [nexus-contracts](file:///d:/Chimera%20CLI/crates/nexus-contracts)

| 项 | 说明 |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L0 Contracts |
| **核心职责** | 纯类型 + **受控纯逻辑** + 零外部业务依赖契约层（口径出处：`ADR-033` 追加节 2026-10-09——旧口径“零逻辑”已被量体证伪于 `harness_spec`（`validate` 143 行）与 `capability_token`（EWMA 灰度状态机），而 `vector.rs` 上仍成立；逐模块登记于 `nexus-contracts/src/lib.rs` 顶部例外表 1-5）;承载跨层共享的语义不变量类型(`OmniSparseMasks` / `HarnessSpec` / `TemporalMeta` / `NamespaceQuota` / `SelectorPolicy`,MCA M0 新增 `affinity` 模块:`ProviderId` / `CapabilitySet` / `ModelAffinitySpec`,ADR-065),P9 新增 `budget_tier` / `command_validation` / `domain` / `event_payload` 模块(`BudgetTier` / `Command` / `CommandPolicy` / `AttackType` / `ThinkingMode` / `MultimodalInput` / `UserIntent` / `Quest` / `Task` / `EventSeverity` / `TaskPriority` / `AgentStatus`,ADR-054 决策 3/6,P9-T3/T4/T7 上提/下沉),依赖铁律扩展为 `L(N) → L(0)` 恒允许；**ADR-215（2026-10-15）：56 个 pub 类型经 G-115 台账 `#[non_exhaustive]` 开档（open=56 / closed=171，D-23），零消费符号 12 项逐个裁决（D-24），档 2 收口** |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nexus-contracts/src/lib.rs)（模块级 re-export 面 + `l0_surface!` 宏调用）；[facade_surface.rs](file:///d:/Chimera%20CLI/crates/nexus-contracts/src/facade_surface.rs)（L0-A 值级面单源声明宏，顶层 `pub use` 与 `prelude` 由同一份符号声明生成）；[faces.rs](file:///d:/Chimera%20CLI/crates/nexus-contracts/src/faces.rs)（L0-C 域导向聚合面 `domain`/`execution`/`governance`/`learning`，additive 便捷再导出，不改既有路径） |
| **关键类型** | `OmniSparseMasks` · `HarnessSpec` · `TemporalMeta` · `NamespaceQuota` · `SelectorPolicy` · `BudgetTier` · `Command` · `CommandPolicy` · `AttackType` · `ThinkingMode` · `MultimodalInput` · `UserIntent` · `Quest` · `Task` · `EventSeverity` · `TaskPriority` · `AgentStatus` |
| **关键函数** | 类型派生(`Serialize`/`Deserialize`/`Clone`/`Debug`/`PartialEq`);`util` 模块七个共享工具函数（**五个**为无副作用纯函数，另两个是测量旋钮）:`xts_top_k_by`(Top-K,O(n) `select_nth_unstable_by`)、`xts_top_k`(序元素 Top-K,同 O(n) 内核)、`sigmoid`、`percentile_sorted<T: Copy>`(已排序切片分位,O(1))、`cosine_similarity_slices`(逐位一致余弦相似度,供检索/分层评分复用)、`perf_scale` 与 `perf_scale_ms`(测量尺度因子,读 `CHIMERA_PERF_SCALE`,仅供基准放宽阈值)。**订正记录(2026-10-08 / v3.5 W6-2)**:本行原写“三个”仅列 `xts_top_k_by`/`sigmoid`/`percentile_sorted`,与 `crates/nexus-contracts/src/vector_math/util.rs` 现测 7 个 `pub fn` 不符(余 4 个为后续批次新增且未同步本文)。其中**五个**(`xts_top_k`/`xts_top_k_by`/`sigmoid`/`percentile_sorted`/`cosine_similarity_slices`)属 ADR-033"纯类型+受控纯逻辑"约束的**受控例外**(旧口径"零逻辑"已于 ADR-033 2026-10-09 追加节量体订正;与 `test_scale::scaled_timeout!` 同源),保持零分配/零 I/O/零全局状态;而 `perf_scale`/`perf_scale_ms` **不是纯函数**(每次调用读进程环境变量),其定位是测试/CI 侧阈值缩放,本体注释自陈"仅适用于测试/CI 路径;生产代码不得依赖本函数做业务决策",失败安全为非法值回退 1.0(不因旋钮写错而静默放松红线) |
| **性能证据** | `benches/util_micro.rs`(criterion,含 `CountingAlloc` 零堆分配硬断言):`sigmoid scalar` 33.2 ns / `sigmoid map 1024` 33.73 µs / `percentile_sorted p95` 6.5 ns(n=100 与 n=10000 等价 → 实证 O(1));CI 门槛见 `bench_check.yml` |
| **主要依赖** | **workspace 外部仅 `serde`**（无其他业务 crate）；**ADR-222 D2/D4 后本 umbrella 额外依赖 6 个 L0-A sibling**（`nexus-contracts-{core,sparse,safety,seams,mca,memory}`）作 facade 重导出，且**方向单向**（sibling 不得反向依赖 umbrella，否则即 crate 环）；旧口径「零 workspace 内部依赖」已随拆分订正（权威源 `crates/nexus-contracts/Cargo.toml`） |
| **设计模式** | Pure Data · 零运行时 · 编译期契约 · **facade 重导出（ADR-222 D4）** · **值级面单源宏 `l0_surface!`（L0-A）** · **域聚合面 `faces`（L0-C）** |
| **ADR 来源** | ADR-033 (L0 nexus-contracts) · ADR-212 (单 crate 边界 + G-99) · ADR-218 (受控逻辑量门 G-119) · **ADR-222** (1+6 拆分与 L0-A/L0-B 双层，部分 supersede ADR-212 D1/D2) |

#### L0-A sibling 索引（ADR-222 D2；每个 sibling **保留原组目录**，所以消费方旧路径不变）

| crate | 组目录（即原 `nexus-contracts/src/<组>/`） | `src/*.rs` | 承载 | sibling 依赖 |
|---|---|---|---|---|
| [nexus-contracts-core](file:///d:/Chimera%20CLI/crates/nexus-contracts-core) | `core_domain/` | 10 | `UserIntent`/`Quest`/`Task`/`TaskStatus`/`Checkpoint`/`TemporalMeta`/`MultimodalInput`/`ThinkingMode`（`domain.rs`）+ `EventMetadata`/`EventMetadataV2`/`DynamicEvent`/`GraphIdentity` + `EventSeverity`/`TaskPriority`/`AgentStatus`（`event_payload.rs`） | 无（只 serde/chrono/uuid） |
| [nexus-contracts-sparse](file:///d:/Chimera%20CLI/crates/nexus-contracts-sparse) | `sparse/` | 5 | `OmniSparseMasks` / `SparseMask<T>` / 五个 Id 新类型 + `id_newtype!` 镜像宏 | 无 |
| [nexus-contracts-safety](file:///d:/Chimera%20CLI/crates/nexus-contracts-safety) | `safety/` | 8 | `BudgetTier`；`Command`/`CommandPolicy`/`AttackType`/`CommandValidator`；裁决类型 `EpistemicType`/`CertifyVerdict`/`FailureRecord`；敏感扫描 `SensitiveKind`/`ScanPolicy`；校准类型 `CalibrationSample`/`EvalRecord`；`errors.rs` 里的 `NexusError`/`ErrorLayer`/`Recoverable`（thiserror） | 无 |
| [nexus-contracts-seams](file:///d:/Chimera%20CLI/crates/nexus-contracts-seams) | `seams/` | 14 | S1-S9 接缝策略契约（`SelectorPolicy`/`DensityPolicy`/`MemoryStrategy`/`Prefetch*`/`ParliamentPolicy`/`DecayProfile`/`CapabilityToken`/RL 钩子与 `reward` 政策表） | 无 |
| [nexus-contracts-mca](file:///d:/Chimera%20CLI/crates/nexus-contracts-mca) | `mca/` | 5 | `ProviderId`/`CapabilitySet`/`ModelAffinitySpec`/`OmniMessage`/`PriceVector`（ADR-065 族） | 无 |
| [nexus-contracts-memory](file:///d:/Chimera%20CLI/crates/nexus-contracts-memory) | `memory/` | 8 | Ω₁₀ 经验卡片 / `NamespaceQuota` / `TokenLedgerEntry` / 归档单调性 / 技能生命周期 | core + mca + seams |

> 分区依据是实测组间依赖 DAG（**量纲订正 2026-10-20**：拆分新增的**跨 crate 边 = 11 条**，与 `scripts/dep_edge_freeze.txt` 本波登记的 11 行同集；crate 级 L0 内部边现取 **17 条**（G-125 自报 2026-11-15：ADR-309 新增 `nexus-core->nexus-compute`、`nexus-compute->event-bus`、`nexus-compute->nexus-telemetry` 三条，14→17；含 L0-B 的 `nexus-core->event-bus` 等）；模块级展开边另见 `docs/reports/L0-boundary-readjudication_2026-10-19.md` §5.2——该报告原标「实测 15 条边」无可复现口径，已在 §5.2 标题就地订正）；上述七个 crate 的生产依赖白名单恒为 `{serde, chrono, uuid, thiserror}` + 已拆出的 sibling（G-99），方向铁律由 G-125 守护（L0-A 不得指向 L0-B）。
> **本索引不洗白一件事**：六个 sibling 的装配面多为“仅被 umbrella 消费”（CONSUMERS=1~2，见 `docs/architecture/views/layer_contracts.txt`），这是拆分的已知代价而不是收益，登记于 ADR-222 §3 与报告待裁 R8-3。

### 3.1 L1 Core (5 crates)

#### [nexus-compute](file:///d:/Chimera%20CLI/crates/nexus-compute)（ADR-309，2026-11-15）

| 项 | 说明 |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L1 Core（**机器层号 1**）—— ADR-222 D1 层名为 **L0-B 核心基础面**；ADR-309（W4-1）自 `nexus-core/src/compute/` 整体迁出（`git mv`，9 源文件，模块声明零变化），L0-B 第四成员 |
| **核心职责** | CPU 卸载计算面：`ComputeBridge`（L-a 全局 rayon 池 + L-f 三态路由）· HTS 动态阈值表 + 序贯检验 + cgroup 校正 · DetReduce 双模式归约 · Clock/Rng/Fs/Net 缝合点（Ω₇）· CPU 利用率双探针 · `ComputeTelemetry` 遥测适配器（实现 `nexus-telemetry::SaturationSource`）· 按 TaskKind 归因计数器 · 阈值校准闭环（ADR-198） |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nexus-compute/src/lib.rs) · [bridge.rs](file:///d:/Chimera%20CLI/crates/nexus-compute/src/bridge.rs) · [hts/](file:///d:/Chimera%20CLI/crates/nexus-compute/src/hts) · [reduce.rs](file:///d:/Chimera%20CLI/crates/nexus-compute/src/reduce.rs) · [seam.rs](file:///d:/Chimera%20CLI/crates/nexus-compute/src/seam.rs) · [utilization.rs](file:///d:/Chimera%20CLI/crates/nexus-compute/src/utilization.rs) · [telemetry.rs](file:///d:/Chimera%20CLI/crates/nexus-compute/src/telemetry.rs) |
| **关键类型** | `ComputeBridge` · `ComputeError` · `DispatchPlan`/`TaskKind` · `HtsTable`/`ThresholdSource`/`SequentialTest` · `ReduceMode` · `UtilizationSampler`/`RayonProbe`/`TokioProbe` · `KindCounters`/`KindStat` · `CalibrationMode` |
| **主要依赖** | event-bus · nexus-telemetry · arc-swap · rand · rayon · thiserror · tokio · tracing（**不依赖 `nexus-core`**——反向即 crate 环；ADR-309 时消费面经 `nexus-core` 的 `pub mod compute` shim 一个版本窗、类型同一性由其 `tests/compute_shim.rs` 编译期锁定；**B1/ADR-311 窗口到期已摘除**（shim 与守卫测试均删，消费方直连本 crate）） |
| **设计模式** | 依赖倒置消费者（`SaturationSource` 端口在 `nexus-telemetry`，适配器在本 crate）· bench 三件套随迁（`bridge_bench`/`hts_bench`/`reduce_bench`，`reduce_bench` 保持 registered 四联同步） |
| **ADR 来源** | ADR-102/103/106（DetReduce/HTS）· ADR-196/197/198（计算面治理与饱和观测）· **ADR-309**（compute/ 迁出为独立 crate） |

#### [nexus-core](file:///d:/Chimera%20CLI/crates/nexus-core)

| 项 | 说明 |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L1 Core |
| **核心职责** | CLV 向量（512-dim 潜在语言）、`NexusState` 全局运行时状态、库层错误类型、ID newtype 体系（`ids.rs` + `id_newtype!` 宏）、跨平台路径工具、共享衰减公式、存储 trait 抽象与后端无关 schema 迁移框架——**领域类型权威在 L0 `nexus-contracts`**（B4d/ADR-311：`types.rs` 纯 re-export 汇聚点已退役，消费方直连 L0；2026-11-16 R7-docs 按磁盘现态重写本行旧口径） |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/lib.rs) · [clv.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/clv.rs) · [state.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/state.rs) · [error.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/error.rs) · [ids.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/ids.rs) · [newtype.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/newtype.rs) · [path_util.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/path_util.rs) · [decay.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/decay.rs) · [storage_traits.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/storage_traits.rs) · [schema_migration.rs](file:///d:/Chimera%20CLI/crates/nexus-core/src/schema_migration.rs) |
| **关键类型** | `CLV` · `NexusState`（本 crate 权威归属；其余领域类型 `UserIntent`/`Quest`/`Task`/`TaskStatus`/`Checkpoint`/`ThinkingMode`/`MultimodalInput` 权威归属 L0 `nexus-contracts`——本 crate 已**不再设 re-export 汇聚面**（B4d/ADR-311 `types.rs` 已退役），见 §3.0 L0 行与 agents.md §5.1，ADR-215 D-25 订正本行旧口径） |
| **关键函数** | `CLV::basis()` · `CLV::cosine_similarity()` · `cosine_similarity_slices()`(定义已下沉 L0 `nexus-contracts::util`,此处 `pub use` 重导出,调用路径不变) · `run_migrations()` |
| **主要依赖** | ndarray · serde · serde_json · thiserror · sha2 · hex · event-bus · tracing · nexus-contracts（2026-11-16 现取 `crates/nexus-core/Cargo.toml`：9 个生产依赖；tokio/chrono 已随 L1-R1/B2 摘除——chrono 降 dev 面，commit 66cad462。旧记「chrono · uuid」不成立：uuid 从来不是本 crate 依赖） |

#### [nexus-events](file:///d:/Chimera%20CLI/crates/nexus-events)（ADR-322，2026-11-18）

| 项 | 说明 |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L1 Core（**机器层号 1**）—— ADR-222 D1 层名为 **L0-B 核心基础面**；ADR-322 自 `event-bus` 迁出事件目录，L0-B 第五成员 |
| **核心职责** | 事件目录：`NexusEvent` 全量变体（计数以 `crates/event-bus/tests/variant_count_test.rs` 的 `VARIANT_COUNT_LOCK` 为权威）· 结构化载荷（payloads 六域）· `EventTopic` 十类主题 · `define_event_registry!` 定级注册表（`severity()`/`type_name()`/`topic()`/`metadata()` 四个无通配符 match）。**零 IO 零运行时**：无广播通道、无编解码、无遥测 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nexus-events/src/lib.rs) · [types/mod.rs](file:///d:/Chimera%20CLI/crates/nexus-events/src/types/mod.rs) · [types/](file:///d:/Chimera%20CLI/crates/nexus-events/src/types)（7 个变体分组文件）· [payloads/](file:///d:/Chimera%20CLI/crates/nexus-events/src/payloads) · [registry.rs](file:///d:/Chimera%20CLI/crates/nexus-events/src/registry.rs) · [topic.rs](file:///d:/Chimera%20CLI/crates/nexus-events/src/topic.rs) |
| **关键类型** | `NexusEvent` · `EventMetadata` · `EventSeverity` · `EventTopic` · `BudgetMetricsPayload`/`RouterStatsPayload`/`ClvSummary` · `QuestStatus`/`VoteValue`/`ChatStatus`/`ActionSource` |
| **主要依赖** | serde · chrono · nexus-contracts（2026-11-18 现取 `crates/nexus-events/Cargo.toml`；**零 tokio/arc-swap/dashmap/crossbeam-queue/tracing/rayon**，G-131 台账锁死只减不增） |
| **设计模式** | 纯类型契约层 · 声明序宏装配（变体按域分 7 文件、由 `types/mod.rs` 的令牌累加链落成单一枚举）· compat-2x 纯路径 re-export（`event-bus` 侧，v2.31.0-omega 退役） |
| **ADR 来源** | **ADR-322**（事件目录迁出为独立 crate；破例 ADR-049「0 新增 crate」，precedent ADR-222/ADR-309） |

#### [event-bus](file:///d:/Chimera%20CLI/crates/event-bus)

| 项 | 说明 |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L1 Core（L0-B 运行时面） |
| **核心职责** | 跨层通信唯一通道，基于Tokio broadcast + mpsc双通道，背压控制；**事件契约本身已迁 `nexus-events`**（ADR-322），本 crate 只留运行时面 + compat-2x 路径 re-export |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/event-bus/src/lib.rs) · [bus/](file:///d:/Chimera%20CLI/crates/event-bus/src/bus) · [types.rs](file:///d:/Chimera%20CLI/crates/event-bus/src/types.rs)（compat-2x 别名）· [backpressure.rs](file:///d:/Chimera%20CLI/crates/event-bus/src/backpressure.rs) |
| **关键类型** | `EventBus` · `EventReceiver` · `FilteredSubscriber`（`NexusEvent`/`EventMetadata`/`EventSeverity` 经 re-export 仍可从此处取用） |
| **关键方法** | `EventBus::publish()` · `EventBus::subscribe()` · `EventBus::publish_critical()` |
| **主要依赖** | tokio · serde · chrono · uuid · tracing · nexus-contracts · nexus-events |
| **设计模式** | 发布 - 订阅 · 双通道保障 (Normal→broadcast, Critical→mpsc) |

#### [nexus-telemetry](file:///d:/Chimera%20CLI/crates/nexus-telemetry)

| 项 | 说明 |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L1 Core（**机器层号 1**）—— ADR-222 D1 层名为 **L0-B 核心基础面**（层名与层号分离，0/1 不重排） |
| **核心职责** | 计算面饱和观测的**纯判定 + 契约 + 上报编排**：`SaturationMode` 三态处置策略（Observe/Degrade/Strict）、bp 阈值解析与 fail-safe 回退、`report_needed` 去抖判定、`SaturationSource` 依赖倒置契约、`reporter_tick`/`spawn_saturation_reporter` 周期驱动。从 `nexus-core/src/compute/telemetry.rs` 抽出（ADR-197 Phase A 的可观测闭环，ADR-222 D3 只改落点不改语义） |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nexus-telemetry/src/lib.rs) · [mode.rs](file:///d:/Chimera%20CLI/crates/nexus-telemetry/src/mode.rs) · [threshold.rs](file:///d:/Chimera%20CLI/crates/nexus-telemetry/src/threshold.rs) · [source.rs](file:///d:/Chimera%20CLI/crates/nexus-telemetry/src/source.rs) · [report.rs](file:///d:/Chimera%20CLI/crates/nexus-telemetry/src/report.rs) · [tests/contract.rs](file:///d:/Chimera%20CLI/crates/nexus-telemetry/tests/contract.rs) |
| **关键类型** | `SaturationMode` · `SaturationSource`（trait，对象安全，由 L0-B 的 `nexus-compute` 实现——ADR-309 随迁，原 `nexus-core` 实现体已随 compute/ 迁出） · `CalibrationEvidence`（纯 DTO，枚举字段字符串化以免 crate 环） · `TickReport` |
| **关键函数** | `saturation_ratio_bp`（u64 大数百分比经 f64 中间值，项目红线）、`parse_saturation_mode`、`parse_threshold_bp`、`threshold_bp`/`saturation_mode`（env 一次性读取）、`report_needed`、`clamped_period`（周期下界 1s）、`reporter_tick`、`spawn_saturation_reporter(bus, period_secs, Arc<dyn SaturationSource>)` |
| **主要依赖** | event-bus · tokio · tracing（**三件，不依赖 `nexus-core`**——反向即 crate 环，由 G-125 `[PURITY-LEAK]` 拦；也不依赖 `nexus-contracts`，抽取代码不引用任何 L0 类型，按字面加声明会撞 G-31「声明未用即红」） |
| **设计模式** | 依赖倒置（端口在 L0-B、适配与有状态实体自 ADR-309 起在 `nexus-compute`） · facade 薄包装（旧签名 `spawn_saturation_reporter(bus, secs)` 保留 ⇒ 3 处装配点零改动） |
| **测试面** | 13 测：6 单元（纯函数表驱动）+ 7 集成契约测（外部视角：`clamped_period(0)→1s`、`reporter_tick` 三阶段各调一次且顺序为 sample→flush→evidence、`TickReport` 透传、周期任务真驱动 tick） |
| **ADR 来源** | ADR-197（双口径饱和事件）· ADR-198（B1 校准写表）· **ADR-222 D3**（上提为 L0-B 并抽契约） |

***

### 3.2 L2 Memory (3 crates)

#### [nmc-encoder](file:///d:/Chimera%20CLI/crates/nmc-encoder)

| 项 | 说明 |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L2 Memory |
| **核心职责** | 神经多模态编码(NMC)，Text/Image/Video/Audio/Desktop感知器 → 512维CLV融合；Image/Video/Audio 通过 tract-onnx 加载预训练模型(CLIP/VideoMAE/Whisper)实现语义级嵌入推理 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nmc-encoder/src/lib.rs) · [fusion.rs](file:///d:/Chimera%20CLI/crates/nmc-encoder/src/fusion.rs) · [perceptors/](file:///d:/Chimera%20CLI/crates/nmc-encoder/src/perceptors) · [perceptors/onnx\_backend.rs](file:///d:/Chimera%20CLI/crates/nmc-encoder/src/perceptors/onnx_backend.rs) · [config.rs](file:///d:/Chimera%20CLI/crates/nmc-encoder/src/config.rs) |
| **关键类型** | `NmcEncoder` · `TextPerceptor` · `ImagePerceptor` · `AudioPerceptor` · `VideoPerceptor` · `DesktopPerceptor` · `OnnxBackend` · `ModelType` |
| **关键方法** | `NmcEncoder::perceive()`(`crates/nmc-encoder/src/fusion.rs:211`) · `OnnxBackend::load()` · `OnnxBackend::run()` |
| **主要依赖** | tokio · ndarray · serde · tract-onnx · image · sha2 · nexus-core · event-bus |
| **ONNX 说明** | P1-1 (2026-07-28): ImagePerceptor/VideoPerceptor/AudioPerceptor 从占位升级为 tract-onnx 推理，模型加载失败时 fallback 返回 `EncodingFailed`（向后兼容）；模型文件通过 `NmcConfig::model_dir` 配置，详见 `docs/onnx-models.md` |

#### [hcw-window](file:///d:/Chimera%20CLI/crates/hcw-window)

| 项 | 说明 |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L2 Memory |
| **核心职责** | 分层上下文窗口(4K/32K/128K/1M)，配合OSA稀疏掩码实现1M等效上下文(实际仅加载128K) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/hcw-window/src/lib.rs) · [window.rs](file:///d:/Chimera%20CLI/crates/hcw-window/src/window.rs) · [selector.rs](file:///d:/Chimera%20CLI/crates/hcw-window/src/selector.rs) · [compressor.rs](file:///d:/Chimera%20CLI/crates/hcw-window/src/compressor.rs) |
| **关键类型** | `HierarchicalWindow` · `WindowSelector` · `WindowTier` |
| **关键方法** | `WindowSelector::select()` · `HcwWindow::apply_sparse_mask()` · `HcwWindow::current_selector_policy()` |
| **主要依赖** | tokio · serde · ndarray · dashmap · nexus-core |

#### [mlc-engine](file:///d:/Chimera%20CLI/crates/mlc-engine)

| 项 | 说明 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L2 Memory |
| **核心职责** | 四级神经形态记忆(L0工作/L1情景/L2语义/L3程序)，自动冷热迁移；L2 语义检索为**分层实现**（条目数 < `HNSW_MIN_ENTRIES=4096` 走线性扫描精确层、≥ 阈值走 `hnsw_rs` 近似层 + 候选精确重算，ADR-192；`CHIMERA_NO_HNSW_MLC` 可一键关闭） |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/mlc-engine/src/lib.rs) · [engine.rs](file:///d:/Chimera%20CLI/crates/mlc-engine/src/engine.rs) · [l0\_working.rs](file:///d:/Chimera%20CLI/crates/mlc-engine/src/l0_working.rs) · [l1\_episodic.rs](file:///d:/Chimera%20CLI/crates/mlc-engine/src/l1_episodic.rs) · [l2\_semantic.rs](file:///d:/Chimera%20CLI/crates/mlc-engine/src/l2_semantic.rs) · [l3\_procedural.rs](file:///d:/Chimera%20CLI/crates/mlc-engine/src/l3_procedural.rs) |
| **关键类型** | `MlcEngine` · `WorkingMemory` · `EpisodicMemory` · `SemanticMemory` · `ProceduralMemory` · `MemoryTier` |
| **关键方法** | `MlcEngine::store()` · `MlcEngine::recall()` · `MlcEngine::promote()` · `MlcEngine::demote()` |
| **主要依赖** | tokio · serde · ndarray · rusqlite · dashmap · chrono · uuid · hnsw_rs · nexus-core · nexus-contracts · event-bus |

***

### 3.3 L3 Storage (3 crates + 1 退役注记,v2.28 新增 session-store)

#### [scc-cache](file:///d:/Chimera%20CLI/crates/scc-cache)

> **架构减法注记(2026-11-20,ADR-328 W2-3/W4-4/W4-5)**:原 WAL 持久化面(1,105 行)
> 已整体退场,契约头 BACKEND=memory(rusqlite 依赖一并摘除);预取自 W4-4 起为
> 同步预热并返回 (predicted, warmed) 二元组;语义缓存自 W4-5 起带 CLV 维度入口校验。

| 项 | 说明 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **架构层** | L3 Storage |
| **核心职责** | 推测上下文缓存(SCC)，一阶马尔可夫链推测性预取(同步预热) + Arc引用保护LRU + 语义响应缓存(512 维 CLV 余弦检索,维度校验入口) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/scc-cache/src/lib.rs) · [cache.rs](file:///d:/Chimera%20CLI/crates/scc-cache/src/cache.rs) · [lru.rs](file:///d:/Chimera%20CLI/crates/scc-cache/src/lru.rs) · [prefetch.rs](file:///d:/Chimera%20CLI/crates/scc-cache/src/prefetch.rs) · [semantic_cache.rs](file:///d:/Chimera%20CLI/crates/scc-cache/src/semantic_cache.rs) |
| **关键类型** | `SccCache` · `CachedResponse` · `PrefetchLearnerHolder` · `SemanticEntry` · `SemanticResponseCache` · `SemanticCacheError` |
| **关键方法** | `SccCache::get_or_prefetch()` · `AccessPatternLearner::prefetch()` · `SemanticResponseCache::try_insert()` |
| **主要依赖** | tokio · serde · dashmap · chrono · thiserror · tracing · nexus-core · nexus-contracts · event-bus · nexus-events |

#### lsct-tiering(能力面已随 ADR-328 整体退场)

> **退役注记(2026-11-20,ADR-328 W2-1/W2-2)**:`lsct-tiering` 原为独立 crate
> (ADR-193 批次二整并入 `cmt-tiering`),其 LSCT 策略面(能力分层/晋升/降级/画像/配置)
> 经现取复核**跨 crate 生产消费者为 0**——`LsctCoordinator`/`LsctPromoter`/
> `LsctDemoter`/`LsctConfig`/`LsctError` 在生产代码中零命中,真实调用只存在于测试面
> ⇒ 按减法优先序(删除 > 合并 > 下沉 > 抽象 > 新增)整体退场
> (`crates/cmt-tiering/src/lsct/` 整目录 + `lsct_policy.rs` 随之删除)。
>
> **无现存载体**(该能力本就未接线,退场不丢功能)。已退场清单与裁决见
> `docs/architecture/ADR-328-l3-storage-refactor-and-io-scheduling.md`
> (D2/DP-1 与 D6c)及本节 §3.12 的 `lsct-tiering` 行;`cmt-tiering` 的存活面见其下条目。

| 项 | 说明 |
| -------- | ------------------------------------------------------------------- |
| **架构层** | L3 Storage(已退场) |
| **核心职责** | 延迟敏感存储分层(LSCT)——**能力面已退场,无现存载体** |
| **关键文件** | 无(`crates/cmt-tiering/src/lsct/` 与 `lsct_policy.rs` 已随 ADR-328 W2-1/W2-2 删除) |
| **关键类型** | 无(LSCT 的协调器 / 配置 / 错误三类类型随面退场;此处不复述已删符号名,避免在表格行内形成对已不存在符号的主张) |
| **主要依赖** | 无(原 tokio · serde · dashmap · chrono · tracing · event-bus 依赖集随面退场) |

#### [cmt-tiering](file:///d:/Chimera%20CLI/crates/cmt-tiering)

| 项 | 说明 |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L3 Storage |
| **核心职责** | 经验卡片持久化(Ω₁₀-Card):SQLite 五复合索引 + 热缓存 + 三因子检索 + 错误签名检索 + 训练证据落盘 + 完整性审计;另含条目优先级衰减计算(`DecayCalculator`,外部消费者为 chimera-mas L9 的 PDCA 归档面) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/cmt-tiering/src/lib.rs) · [experience_card_storage.rs](file:///d:/Chimera%20CLI/crates/cmt-tiering/src/experience_card_storage.rs) · [types.rs](file:///d:/Chimera%20CLI/crates/cmt-tiering/src/types.rs) · [decay.rs](file:///d:/Chimera%20CLI/crates/cmt-tiering/src/decay.rs) · [error.rs](file:///d:/Chimera%20CLI/crates/cmt-tiering/src/error.rs) · [storage_impl.rs](file:///d:/Chimera%20CLI/crates/cmt-tiering/src/storage_impl.rs) |
| **关键类型** | `ExperienceCardStorage` · `CapabilityEntry` · `CapabilityId` · `Tier`(= L0 `nexus_contracts::ArchiveTier` 别名,ADR-328 D7) · `DecayCalculator` |
| **关键方法** | `ExperienceCardStorage::store()` · `ExperienceCardStorage::query_by_three_factor()` · `ExperienceCardStorage::query_by_error_signature()` · `ExperienceCardStorage::integrity_check()` · `DecayCalculator::compute_priority()` |
| **主要依赖** | tokio · serde · serde_json · rmp-serde · rusqlite · dashmap · chrono · thiserror · tracing · event-bus · nexus-core · nexus-contracts |
| **架构减法** | ADR-328 W2-1/W2-2:四级能力内存(Hot/Warm/Cold/Ice)+ 自动迁移 + LSCT 策略 + 分层回放池 + 金字塔映射 + SQLite 连接池整体退场(实测生产零消费者)⇒ src 8,598 行 / 28 文件 → 1,849 行 / 6 文件;裁决与退场清单见 ADR-328 D2/DP-1 与 D6c |

#### [session-store](file:///d:/Chimera%20CLI/crates/session-store)

| 项 | 说明 |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L3 Storage(v2.28 新增,workspace 第 40 个 crate) |
| **核心职责** | 会话事件流存储:把会话持久化从「Checkpoint 线性全量快照」升级为「append-only 事件流 + CBMR 微批写」;JSONL 段文件(每 Thread 一段,长度前缀 WAL 意向,`append` 返回 Ok 前 fsync)+ SQLite 树索引(segments/events 单事务批量);Offset 双键 `{seq 全局单调, row 段内行号}` 供 k-way 归并回放;`fork(session, offset)` 前缀段元数据零拷贝复制 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/session-store/src/lib.rs) · [segment.rs](file:///d:/Chimera%20CLI/crates/session-store/src/segment.rs) · [writer.rs](file:///d:/Chimera%20CLI/crates/session-store/src/writer.rs) · [tree.rs](file:///d:/Chimera%20CLI/crates/session-store/src/tree.rs) · [schema_migration.rs](file:///d:/Chimera%20CLI/crates/session-store/src/schema_migration.rs) · [replay.rs](file:///d:/Chimera%20CLI/crates/session-store/src/replay.rs) · [model\_view.rs](file:///d:/Chimera%20CLI/crates/session-store/src/model_view.rs) · [error.rs](file:///d:/Chimera%20CLI/crates/session-store/src/error.rs) |
| **关键类型** | `SegmentOffset{seq,row}` · `CbmrWriter` |
| **关键方法** | `append(ev)`(攒批→spawn\_blocking flush) · `read_events()`(SQLite 树索引,与写并发 WAL) · `fork(session, offset)` · `SESSION_STORE_MIGRATIONS`(L1 迁移框架) |
| **主要依赖** | tokio · serde · serde\_json · rusqlite(spawn\_blocking 包装) · thiserror · nexus-contracts |
| **设计模式** | append-only 段 · CBMR 微批写(N 次直写降为 ceil(N/64) 次) · Write-Ahead 长度前缀 · 崩溃尾部截断 |
| **模型视图面** | `model_view` 白名单投影 + **投影时映射**（`MODEL_VISIBLE_MAPPING`,ADR-201 D1）;生产消费者 = `AppServer::model_visible_context`（首个真实消费方,ADR-201 D2 / WI-G11,2026-10-07 接线） |
| **ADR 来源** | ADR-141(CSC 会话存储契约)/ ADR-108(CBMR 微批写)/ ADR-109(Offset 双键归并);对应 v4.0 WI-18、九源手册 W9 T-07 |

***

### 3.4 L4 Security (3 crates)

#### [seccore](file:///d:/Chimera%20CLI/crates/seccore)

| 项 | 说明 |
| --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L4 Security |
| **核心职责** | 安全核心，零信任沙箱(gVisor内核级隔离/进程隔离)、Merkle审计链、ASA自适应安全审计 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/seccore/src/lib.rs) · [sandbox.rs](file:///d:/Chimera%20CLI/crates/seccore/src/sandbox.rs) · [audit.rs](file:///d:/Chimera%20CLI/crates/seccore/src/audit.rs) · [asa.rs](file:///d:/Chimera%20CLI/crates/seccore/src/asa.rs) · [policy.rs](file:///d:/Chimera%20CLI/crates/seccore/src/policy.rs) · [gvisor.rs](file:///d:/Chimera%20CLI/crates/seccore/src/gvisor.rs) · [types.rs](file:///d:/Chimera%20CLI/crates/seccore/src/types.rs) |
| **关键类型** | `Sandbox` · `AsaAuditor` · `RiskLevel` · `GvisorRuntime` · `GvisorConfig` |
| **关键方法** | `Sandbox::audit_and_execute()` · `AsaAuditor::audit()` · `GvisorRuntime::detect()` · `GvisorRuntime::spawn()` · `compute_error_hash()` / `extract()`（错误签名自由函数面——W3-B 退役 `ErrorSignatureCollector` 状态机后保留，pvl-layer 生产消费 `compute_error_hash`） |
| **主要依赖** | tokio · serde · sha2 · hex · chrono · uuid · tracing · thiserror · event-bus |
| **gVisor 说明** | P2-9 (2026-07-28): `Sandbox` 新增 `use_gvisor` + `gvisor_runtime` 字段，`execute_in_sandbox()` 在 Linux + runsc 可用时通过 gVisor 内核级隔离执行命令，否则降级为 `tokio::process::Command`；`GvisorRuntime` 封装 runsc 检测与子进程启动；详见 `docs/gvisor-deployment.md` |
| **装配态** | 用户命令派发唯一执行终点 = `Sandbox::audit_and_execute`（ADR-330 W-B 接线，生产调用 = chimera-cli tool_plane process.rs 一处）；escalation Parliament 注入面 `with_escalation_handler` 生产默认不注入（fail-closed 设计意图：DefaultEscalationHandler 恒拒 risk∈[71,90]，注入属组合根决策，ADR-331 W-L4-4 登记）；`GvisorRuntime` 生产恒 None（gVisor 路径 Linux-only）；ADR-331 W-L4-3 已退役 merkle.rs spec 校验面（审计链能力在 audit.rs 不受影响） |
| **FormalVerifier L4** | ADR-047(Proposed, 2026-07-27):L4 形式化验证器层级跃迁路线图,嵌入 seccore 而非新建独立 crate(决策 1);三阶段渐进式实施 M0 骨架(2026-08-15)/ M1 集成(2026-09-15)/ M2 完整(2026-10-15);属性语言采用 Rust 类型系统 + proptest + clippy 三层组合(决策 3,非 SMT-LIB/Lean);复用 `sandbox.rs` 资源限制 + `chimera-mas/invariants.rs` InvariantChecker 模式(决策 4);对齐 ADR-042 R2 解冻前置条件判定标准 2(ADR 落档);落地路径(ADR-047 原计划,未采用)seccore 内 `formal_verifier.rs` + 4 子模块(append-only)。**实测核对（2026-09-22，本审计 P109）**：本行前半句的 seccore 落点**未被采用**——`crates/seccore/src/` 现 22 个文件中无任何 formal* 文件，全 `crates/` 内唯一 `FormalVerifier*` 命名类型是 `FormalVerifierGate`（`crates/gsoe-evolution/src/formal_gate.rs:84`）；验证器族实际分散落地于 `parliament/src/formal/`、`gsoe-evolution/src/formal_gate.rs`、`nexus-contracts/src/spec/formal_props.rs`、`decay-engine/src/formal.rs`、`event-bus/src/formal.rs`、`omega-learner/src/formal.rs` 六处⇒ ADR-047 决策 1「嵌入 seccore 而非新建独立 crate」与实现不符，且该 ADR 状态仍为 Proposed；「M0/M1/M2 全部落地、L4 跃迁完成」的能力主张成立（E2E target `formal_verifier_e2e`/`_m1_`/`_m2_`/`_gate_` 均在 `Cargo.toml` `[[test]]` 注册），但**落点描述不可作为施工位置依据**。待裁决：补 superseding ADR 或改写 ADR-047 决策 1。 |

#### [decay-engine](file:///d:/Chimera%20CLI/crates/decay-engine)

| 项 | 说明 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L4 Security |
| **核心职责** | 能力衰减引擎，基于连续权限流体模型，能力随时间/风险动态衰减；A6 起承载 L4 FormalVerifier hub 与 R2 解冻范围/统一决策闸门 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/decay-engine/src/lib.rs) · [engine.rs](file:///d:/Chimera%20CLI/crates/decay-engine/src/engine.rs) · [formal/mod.rs](file:///d:/Chimera%20CLI/crates/decay-engine/src/formal/mod.rs) · [r2_governance/mod.rs](file:///d:/Chimera%20CLI/crates/decay-engine/src/r2_governance/mod.rs) |
| **关键类型** | `DecayEngine` · `CapabilityToken` · `DecayProfile` · `CriticMonotonicityChecker` · `LineageChecker` · `InvariantClosureChecker` · `UnfreezeScope` · `UnfreezeGovernor` |
| **关键方法** | `DecayEngine::decay()` · `DecayEngine::decay_with_policy()` · `DecayEngine::freeze()` · `LineageChecker::verify_dag_property()` · `InvariantClosureChecker::verify_dependency_acyclic()` · `UnfreezeGovernor::decide()` |
| **主要依赖** | tokio · serde · dashmap · chrono · tracing · nexus-core · nexus-compute · event-bus · nexus-events · nexus-contracts（L0 formal/R2 DTO） |
| **装配态** | 生产装配面 = `ShadowModeCircuitBreaker` 单面（消费方 gsoe-evolution engine.rs / chimera-mas shadow/* / chimera-cli r2_unfreeze GATED）；`DecayEngine`/`CapabilityTokenRegistry`/`DecayLearnerHolder` 三主类型为 RL/R2 解冻域保留面，生产构造 0（ADR-331 W-L4-4 诚实登记，处置待 RL 解冻裁决）。**A6**：三个 formal 验证器与 unfreeze scope/governor 从 L5 迁入，图/裁决纯 DTO 归 L0；实现不依赖 L5 GSOE |

#### [qeep-protocol](file:///d:/Chimera%20CLI/crates/qeep-protocol)

| 项 | 说明 |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L4 Security |
| **核心职责** | 量子纠缠执行协议(QEEP)，保证所有异步操作都有聚集/超时处理(零孤儿调用) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/qeep-protocol/src/lib.rs) · [protocol.rs](file:///d:/Chimera%20CLI/crates/qeep-protocol/src/protocol.rs) · [detector.rs](file:///d:/Chimera%20CLI/crates/qeep-protocol/src/detector.rs) |
| **关键类型** | `QeepProtocol` · `OrphanDetector` · `CallState` · `EntangledCallId` · `OrphanReport` · `QeepError`（3 变体:Timeout/Orphaned/SerializationError，第二波 W3-A 由 7 收敛） |
| **关键方法** | `QeepProtocol::entangle()` · `OrphanDetector::detect_orphans()` · `QeepProtocol::call_acknowledged_at()` |
| **主要依赖** | tokio · serde · dashmap · uuid · chrono · tracing · thiserror |
| **装配态** | 唯一生产消费方 = `gqep-executor`（CRATE-CONTRACT CONSUMERS=1，gatherer 映射同步）；**L4 第二波 W3-A 协议面收缩**（2026-11-22）：pub use 面收敛为本行 6 项，关键方法行同步为更名后口径，泛型三元组删除 |

***

### 3.5 L5 Knowledge (2 crates)

#### [repo-wiki](file:///d:/Chimera%20CLI/crates/repo-wiki)

| 项 | 说明 |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L5 Knowledge |
| **核心职责** | 知识条目持久化、时间状态、Current-only FTS/HNSW 混合检索；HNSW 通用实现归 L0-B `nexus-compute`，本 crate 只拥有索引生命周期 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/repo-wiki/src/lib.rs) · [store.rs](file:///d:/Chimera%20CLI/crates/repo-wiki/src/store.rs) · [fts.rs](file:///d:/Chimera%20CLI/crates/repo-wiki/src/fts.rs) · [knowledge_ports.rs](file:///d:/Chimera%20CLI/crates/repo-wiki/src/knowledge_ports.rs) · [row.rs](file:///d:/Chimera%20CLI/crates/repo-wiki/src/row.rs) · [schema_migration.rs](file:///d:/Chimera%20CLI/crates/repo-wiki/src/schema_migration.rs) · [metrics.rs](file:///d:/Chimera%20CLI/crates/repo-wiki/src/metrics.rs) |
| **关键类型** | `WikiStore` · L0 `WikiEntry`/`WikiEntryId`/`SearchLimit` · `WikiMetrics` · `nexus_compute::HnswStore`（旧路径 re-export） |
| **关键方法** | `WikiStore::{upsert_current,archive,search,get_many,count}()`；UPSERT 带 `IdempotencyKey` 与事务回执；默认只召回 Current，Historical 仅精确读取/审计 |
| **主要依赖** | tokio · serde · serde\_json · rusqlite · sha2 · chrono · nexus-contracts · nexus-compute · nexus-events · event-bus |
| **配置面（P1，ADR-360）** | 存储面 `WikiConfig` 8 字段（`db_path` / `vector_dim` / `wal_enabled` / `read_pool_size` / `fts_enabled` / `hnsw` / `hybrid_search` / `write_queue_capacity`，`crates/repo-wiki/src/types.rs:79`）与端口资源界 `WorkflowPortConfig` 11 字段（`crates/repo-wiki/src/workflow/config.rs:10`）全部由 L10 `config_mapping` 映射注入，**不再锁死在默认值**。边界 fail-closed：`read_pool_size ∈ 1..=64`、`write_queue_capacity ∈ 1..=65_536`（ADR-357）、`vector_dim ∈ 1..=MAX_VECTOR_DIM`（`crates/repo-wiki/src/types.rs:48`，上界 4096 = 8 × CLV）、`hnsw.max_nb_connection ∈ 1..=64` / `hnsw.max_layer ∈ 1..=64` / `hnsw.ef_construction ∈ 1..=4096` / `hnsw.ef_search = Some(n) 时 n ∈ 1..=4096`（`None` = 自适应模式，合法不校验）；**不给 `hnsw.max_elements` 加界**（语义为预分配容量提示）。校验入口 `WikiConfig::validate()`（`crates/repo-wiki/src/types.rs:254`）零静默 clamp |
| **配置映射面（P1，ADR-360）** | `crates/repo-wiki/src/config/mapping.rs:34` 的 `WikiConfigParts`（纯数据、零 L10 类型、零 IO）+ `WikiConfig::from_parts`（`:68`，**先构造后 `validate()`**，映射点自身即 fail-closed）；`WorkflowPortConfig` 只加 inherent `validate()`（`crates/repo-wiki/src/workflow/config.rs:121`），**未移动结构体**。L5 不反向依赖 L10，映射由 L10 侧具名出口调用 |
| **错误面（P3，ADR-361）** | `WikiError`（**24 变体**，`crates/repo-wiki/src/error.rs:12`）实现 L0 `ClassifiedError`（`crates/repo-wiki/src/error.rs:267`）：`retry_class()`（`:268`）给出**调度重试建议**，`error_code()`（`:298`）给出逐变体 `&'static str` 稳定码（`wiki.*`，零 `format!`，编译期固定）。**分类基线以改动前的既有信封与既有测试为权威**（最初基线是臆断、与既有语义在 7 组变体上互斥，已纠错）：`HnswRebuildExhausted` → `RetryClass::Permanent`（变体 doc `:57` 明写有界重试耗尽且索引从未成功构建；`handler.rs` 既有断言「重建 fail-closed 是闸门拒绝，不是背压」）；`DatabaseError`（**全部**，含忙/锁）/ `VectorIndexError` / `IoError` / `EventBusError` / `BlockingJoinError` / `WorkflowStorage` → `Transient`（**不**按 `is_sqlite_busy` 分流 —— 分流会把非忙/锁的 SQLite 失败从改动前的 `Transient` 翻成 `Permanent`，属语义变更）；`WriteQueueFull` → `Backpressure`（写线程仍在消费）；其余 `Permanent`。`is_sqlite_busy`（`:217`，按类型化 `ErrorCode::DatabaseBusy` / `DatabaseLocked` 判定、覆盖扩展码）**保留 + `#[allow(dead_code)]`**，留待独立 ADR 下恢复分流时复用 |
| **信封映射面（P3，ADR-361）** | `crates/repo-wiki/src/workflow/error_map.rs:64` 的 `wiki_error_to_workflow` 是 `WikiError` → L0 `WorkflowError` 的**信封映射唯一真值源**（`handler.rs` 四处 `map_err` 改调它）。**与 `retry_class()` 是两个面**：`retry_class()` 只提供调度重试建议，**不得**用它反推信封 —— `RetryClass` 五分类在类型上无法产出 `WorkflowError::InvalidInput`，而 `InvalidInput` / `SearchInputTooLong` / `SearchLimitExceeded` / `EmbeddingDimensionMismatch` 四变体的既有信封正是 `InvalidInput`，统一派发会把「提交方输入缺陷」降格成 `Permanent`（可观察语义变更）⇒ 逐变体保留旧信封。**无通配臂**：新增变体漏分类即编译失败（旧实现的 `other => Transient(..)` 兜底曾把确定性失败判成可重试，ADR-359 D-15）。零行为变更由 `crates/repo-wiki/tests/workflow_error_map_parity.rs` 钉住（旧实现**逐字副本**作 oracle + 无通配臂 `expected_tag` + 26 条样本逐条对拍变体类别与 payload） |
| **审计错误码与遥测（P3，ADR-361）** | 节点审计 `NodeRecord` 增 `error_code: Option<String>`（`crates/repo-wiki/src/workflow/audit.rs:97`）；`WORKFLOW_MIGRATIONS` **追加** v2（`crates/repo-wiki/src/schema_migration.rs:333`）以 `has_column` 条件 DDL 执行 `ALTER TABLE workflow_node_audit ADD COLUMN error_code TEXT`（`:364`），`workflow_schema_version` **1→2**；旧行 `NULL`、旧库无损升级、旧二进制容忍多余列。传播链走 task-local `NODE_ERROR_CODE`（`crates/repo-wiki/src/workflow/driver.rs:39`）+ `record_error_code()`（`:63`，W-V8 H11 拆分后同步，2026-12-13），handler 侧 `record_and_map` **先记码再原样委托**信封映射（`error_map.rs` 一个字节未改）；每跳新建槽防重试环串码，`try_with` 静默降级为「无码」而非 panic，非 `WikiError` 归因（取消/超时/内核终止/未派发节点）一律 `None`、**不伪造码**。遥测新增 `node_errors_by_code`（`crates/repo-wiki/src/workflow/telemetry.rs:35`，标签 `error_code`），注册名 `wiki_workflow_node_errors_by_code`（`:58`，**注册名口径、不带 `_total`**），并同步进 `L5_METRIC_NAMES`（`crates/repo-wiki/src/metrics/registry.rs:81`） |
| **端口面（P4，ADR-362）** | 新增 L5 自有端口模块 `ports`（`crates/repo-wiki/src/lib.rs:206`），承载 `WikiWritePort`（写面 10 方法，`crates/repo-wiki/src/ports/write.rs:32`）/ `WikiLifecyclePort`（生命周期 + 运维 6 方法，`crates/repo-wiki/src/ports/lifecycle.rs:17`）/ `IndexState`（`epoch` / `built_epoch` / `built` 三字段快照，不含内部 `Arc`，`crates/repo-wiki/src/ports/lifecycle.rs:46`）；异步面用 `BoxFuture`（`crates/repo-wiki/src/ports/write.rs:25`）而非 trait 内 `async fn` —— 端口须对象安全才能以 `Arc<dyn WikiWritePort>` 进 L10 组合根，而 `async-trait` 会把额外依赖带进 L5。**与 `knowledge_ports` 并存不合并**：后者是「实现 L0 已定义契约」的适配面（类型归 L0，ADR-344），前者是「暴露 L5 自有契约」的所有者面。**WHY 落 L5 内部而非上提 L0**：写面语义是 L5 领域概念（`ArchiveReason` / `WriteReceipt` / `IscmAnchor` / `Layer` / `IngestSummary` / `ContradictionResult` 全是本 crate 自有领域类型），上提会把领域模型泄漏进契约层、违反 ADR-033；L10→L5 属向下依赖，在 §2.2 内合法。两个 impl 落 `src/store/ports_impl.rs`（`crates/repo-wiki/src/store/ports_impl.rs:30` / `:94`），即 `store` 子模块而非 `ports/` —— `hnsw_epoch` / `hnsw` / `bus` 三个模块私有字段**可见性零放宽**；转发一律显式 `WikiStore::method(self, ...)` 钉死固有实现。**4 处签名以真实签名为准（模板被修正）**：`insert_with_contradiction_check` 返回 `ContradictionResult`（模板的 `Vec<EntryRelation>` 会丢 `inserted` 字段）、`archive` 为 `(WikiEntryId, ArchiveReason) → WriteReceipt`、`create_anchor` 为 `(Layer, String, String) → IscmAnchor`（固有方法内部生成 UUIDv7 + 时间戳，端口收 `IscmAnchor` 入参会静默丢弃调用方的 `anchor_id`）、`ingest_quest` 为 `&'a Quest`（装箱 future 生命周期须与 `&'a self` 同界）。零逻辑转发由 `crates/repo-wiki/tests/l5_port_contract.rs` 双独立库对拍（错误面同时比 `Debug` + `Display`，仅剔除按设计不可复现字段）。**`with_event_bus` 双版本**：新增 `pub(crate) fn set_event_bus(&self, bus)`（`crates/repo-wiki/src/store/open.rs:154`）作端口面底座（L10 持 `Arc<dyn Port>` 时无法按值消费 self）；消费版 `with_event_bus(self, bus) -> Self`（`crates/repo-wiki/src/store/open.rs:166`）签名与语义完全不变、body 改委托，既有链式构造点零改动（W-V8 P7 拆分后同步，2026-12-13） |
| **读端口面（P2，ADR-369）** | 新增 L5 内部读面端口 `WikiReadPort`（**单 trait 11 方法**，`crates/repo-wiki/src/ports/read.rs`）：`journal_mode` / `get` / `list_by_tag` / `list_by_tag_bounded` / `list_by_tag_current` / `search_fulltext_ids` / `list_all` / `list_all_page` / `list_all_current` / `list_anchors_by_entity` / `list_anchors_by_layer`；实现落 `crates/repo-wiki/src/store/ports_impl.rs`（**纯转发零逻辑**，签名与固有方法逐字一致，异步面复用 `BoxFuture`）。**WHY 单 trait 而非按语义分面**：既有端口面按**变更频率 / 权限**分面（写面 = 每次调用都改存储状态；生命周期面 = 低频运维 + 只读观测），读面 11 方法**全部**是无存储副作用的查询，变更频率、权限与失败处置同质，拆三面只让 L10 多持两个 `Arc<dyn>` 而获得不到隔离收益。**WHY 不并入 L0 `KnowledgeSearchPort`**：后者语义是**检索**（查询 + 可选嵌入 → 按相关度排序的 `KnowledgeHit`），本端口覆盖**列举 / 锚点 / 能力查询**；合并会让其由 3 方法膨胀到 14 方法且语义混杂，更会把 L5 自有领域类型（`IscmAnchor` / `Layer`）拖进 L0 —— 与 ADR-344 的所有权划分冲突。**WHY 落 L5 内部而非上提 L0**：锚点方法返回 `IscmAnchor`、入参是 `Layer`（均 L5 类型），上提须先把两者一起上提（领域模型泄漏 + `l0_pubfn_freeze` 棘轮）；L10→L5 属向下依赖，在 §2.2 内合法。**可观察行为变更（DEC-L5-81）**：`list_anchors_by_entity` 自本波次起施加 `DEFAULT_LIST_LIMIT` 上限（此前**无上限**），与 `list_by_tag` / `list_all` 的 D-13 有界物化同口径，`created_at ASC` 顺序不变；**已知不对称（登记，本波次不改）**：`list_anchors_by_layer` 仍无上限（施加属另一项可观察行为变更，超出本波次授权范围）。等价性由 `crates/repo-wiki/tests/l5_contract/read_port.rs` 逐方法对拍（11 方法序列等价 + 结构相等 + 边界逐字一致含错误类型 + proptest 随机参数 + 上限行为变更单独断言）。**`with_read_conn_sync` 刻意排除（DEC-L5-82）**：同步连接级逃生舱（接收 `&Connection` 闭包，ADR-351 只读边界），端口面一旦纳入即退化为 `&Connection` 的转发器，任何 SQL 都能绕过端口面执行，依赖倒置在该方法上完全失效；且它返回同步 `Result`，与端口的 `BoxFuture` 异步面不同构。L10 两处直读已改走端口（`crates/chimera-cli/src/commands/wiki.rs` 的 `skills()` / `anchors()`），旧直读路径以 `#[deprecated]` 辅助函数保留一个发布周期；`crates/chimera-cli/src/commands/grep.rs` **不变**（唯一剩余缺口）。criterion 对拍见 `crates/repo-wiki/benches/store_bench.rs` 的 `read_port_vs_direct` 组（dev-only，阈值待校准，**不得**写入 `scripts/perf_thresholds.toml`） |
| **CPU 分块生产接线（P3，ADR-370）** | `ChunkedCpuTask`（`crates/repo-wiki/src/workflow/chunked.rs`，L5 **本地** trait，自 ADR-365 DEC-L5-66 起存在）自 W-V8 P3 起**由「生产零消费者」改判 LIVE**：生产消费者 = L10 `chimera-cli` 的 `FitnessEvaluateChunked`（`crates/chimera-cli/src/workflow_chunked.rs`，`r2_unfreeze` 门），经 `WorkflowPlane::get` 在 `WikiWorkflowPort::open` 之后 `register_chunked_cpu_handler` 注册（**注册失败 fail-closed 上抛**）。**依赖路径 = L10 适配器（零新增依赖）**：`gsoe-evolution` 无 `repo-wiki` 依赖且本波次禁止新增依赖，`chimera-cli` 是 workspace 内唯一同时依赖两者的 crate；领域逻辑仍归 L5 —— `gsoe-evolution/src/workflow_adapter.rs` 导出三个 **additive `pub`** 入口 `check_entry` / `parse_fitness_rollouts` / `summarize_fitness_reports`，整体路径 `run_cpu` 与分块 `merge` 调用**同一段** digest/mean 代码（**等价性三项 = 硬门**：① `sinks.fitness` 顺序+内容 ② `output_digest` ③ `metrics` 逐项相等）。L10 `WorkflowConfig` 新增 `cpu_chunk_size`（`#[serde(default)]`，**默认 0**）经 `config_mapping` 映射到 `WorkflowPortConfig.cpu_chunk_size`；**默认 0 ⇒ driver 分块分派面不进入，运行时仍逐字走单闭包 `run_cpu_via_bridge`（零行为变更）**。`SpecValidateTask` **不可切分、刻意不注册**（输入是单个 `HarnessSpec` 对象；未注册时 driver 的 fail-closed `Permanent` 是**预期行为**，不静默回退）。criterion 对拍见 `crates/repo-wiki/benches/workflow_scheduler.rs` 的 `workflow_scheduler_chunked` 组（dev-only，阈值待校准，**不得**写入 `scripts/perf_thresholds.toml`） |
| **嵌入双路径与依赖倒置（P4，ADR-362，BREAKING）** | `WikiGenerator` 字段由 L2 具体编码器倒置为 `Option<Arc<dyn TextEmbeddingPort>>`（`crates/repo-wiki/src/generator.rs:51`）；**`with_text_encoder` 已移除**，新增 `with_embedder`（`:93`，取 `self` 以保留链式构造中已设置的 `vector_dim`）与 `embed_async`（`:218`）。**同步 `embed()`（`:198`）恒走 SHA-256 占位、输出逐位不变** —— 倒置前 `with_text_encoder` 全仓零生产调用方，生产恒为无编码器分支。**WHY 禁止 `block_on`**：L0 `TextEmbeddingPort::embed` 是异步方法，而同步 `embed()` 被 `generate_from_quest` / `generate_ingest_entries` / `knowledge_ports::WikiTextEmbedder`（经 `spawn_blocking`）调用；同步方法内 `block_on` 会阻塞当前 runtime 线程、而端口 future 恰恰需要该线程推进 ⇒ async 上下文**死锁**。`embed_async()` 未注入端口时回退到与同步面逐位一致的占位；**端口失败以 `EmbeddingError` 显式上抛、不 fail-open**（吞掉会让调用方误以为拿到语义向量、把故障藏进知识库），降级只保留「端口可用但输出维度与 `with_vector_dim` 错配」这一情形（回退同维度占位 + `tracing::warn!`，避免静默破坏 `WikiConfig.vector_dim` 契约）。L10 迁移出口 `wiki_generator_with_embedder`（`crates/chimera-cli/src/wiki_compat.rs:34`）只包 `new()`，**不提供** `with_text_encoder` 兼容层（`chimera-cli` 的 `[dependencies]` 无 `nmc-encoder`，本波次不得新增任何其它依赖） |
| **依赖面变化（P4，ADR-362）** | `nmc-encoder`（L2）自 W-V7 P4 起由 `repo-wiki` 的 `[dependencies]` 降级为 **`[dev-dependencies]`**（`crates/repo-wiki/Cargo.toml:70`）—— 生产 `src/` 零引用，仅 `generator.rs` 的 `#[cfg(test)]` 端口适配器用它验证端口语义路径的既有断言（维度 / 确定性 / 可区分 / 维度不符回退占位）；`Cargo.lock` 零变化。生产装配面因此少一条 L5→L2 边（`scripts/dep_edge_freeze.txt` 同批摘除 `repo-wiki\|nmc-encoder`）。**`nmc-encoder` 自此在 `chimera-cli` 默认生产图中不再可达，已按 ADR-362 登记为冻结孤岛**（`scripts/crate_reachability_freeze.txt`；能力保留于 dev 面与 `mtpe-executor` 的 optional / GATED 路径，详见 §3.11） |
| **装配态** | CLI 经 L0 `KnowledgeSearchPort` 生产消费；未提供 embedding 时如实为 sparse-only。`wiki --ingest/--anchors/--skills` 已生产消费 generator、矛盾关系、ISCM 与 skills 三链路；MAS 检索仍 GATED（ADR-347）。`WikiUpdated` 事件的**投递面**已 LIVE：生产装配面**已注入** EventBus（`crates/chimera-cli/src/db_open.rs:59` 的 `open_wiki_store_with_bus` 与 `crates/chimera-cli/src/db_open.rs:102` 的 `open_wiki_store_with_bus_and_config` 均 `with_event_bus(bus)`，后者由 `crates/chimera-cli/src/commands/wiki.rs:158` 与 `crates/chimera-cli/src/composition.rs:914` 调用），变体在 `publish_wiki_updated` 真实投递（详见 §14.1）。**口径更正（2026-12-12，W-V8 P1）**：原「零注入 / 变体被构造但不投递」为 2026-12-03 对拍快照，已被 `crates/repo-wiki/src/lib.rs` 契约头的 LIVE 改判取代；历史计数行不改写 |

#### [gsoe-evolution](file:///d:/Chimera%20CLI/crates/gsoe-evolution)

| 项 | 说明 |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L5 Knowledge |
| **核心职责** | 进化候选、算子与父本选择、候选 CI 门、受控提交；正式验证器与 R2 治理归 L4，本 crate 只消费绑定证据 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/gsoe-evolution/src/lib.rs) · [engine.rs](file:///d:/Chimera%20CLI/crates/gsoe-evolution/src/engine.rs) · [formal_gate.rs](file:///d:/Chimera%20CLI/crates/gsoe-evolution/src/formal_gate.rs) · [ci_gate.rs](file:///d:/Chimera%20CLI/crates/gsoe-evolution/src/ci_gate.rs) · [spec_registry.rs](file:///d:/Chimera%20CLI/crates/gsoe-evolution/src/spec_registry.rs) · [operators/mod.rs](file:///d:/Chimera%20CLI/crates/gsoe-evolution/src/operators/mod.rs) |
| **关键类型** | `GsoeEvolutionEngine` · `EvolutionProposal` · `FormalEvidence` · `EvolutionOperatorRouter` · `SpecRegistry` |
| **关键方法** | `propose()` → collector `collect()` → `commit()`；`evolve_once()` 为无 formal 门的裸进化路径；三因子评分纯、选择有状态、RNG 可注入 |
| **主要依赖** | tokio · serde · sha2 · toml · async-trait · rand · tracing · nexus-contracts · nexus-compute · nexus-events · event-bus · **decay-engine**（L4 唯一 formal/R2 实现；L5→L4 向下依赖） |
| **形式化证据与状态** | `FormalEvidence` 绑定 proposal/digest/base generation/signal counts，Strict 七属性由 L0 `validate_strict` 单点裁决；breaker 先 observe 再 gate；Violated 否决并跳闸。生产 collector 对缺少真实观测的属性返回 Skipped，Strict 提交 fail-closed；`r2_unfreeze` 默认关闭。成功事件的生产者主张已删除，不新增零消费者事件（ADR-342/347） |
| **错误面（P3，ADR-361）** | `GsoeError`（**13 变体**，`crates/gsoe-evolution/src/error.rs:10`）与 `GsoeStateError`（4 变体，`crates/gsoe-evolution/src/state/store/error.rs:6`）实现 L0 `ClassifiedError`（`crates/gsoe-evolution/src/error.rs:171` / `crates/gsoe-evolution/src/state/store/error.rs:62`）。`GsoeError` **仅** `CiGateExecutionFailed` → `RetryClass::Transient`（cargo 子进程不可达/超时属执行面抖动），其余 12 个变体都是**裁决结果**而非执行面故障（熔断永久跳闸 / 绑定校验失败 / 形式化门否决 / 参数越界），对同一候选重放必然同一结论 ⇒ `Permanent`；`GsoeStateError` 的 `Unavailable` / `RevisionConflict` → `Transient`（并发与存储抖动），`BudgetExceeded` / `FutureSchema` → `Permanent`（确定性拒绝且绝不静默截断谱系 / 旧二进制不打开新文件是回滚安全设计）。`error_code()` 全部逐变体 `&'static str` 字面量（`gsoe.*` / `gsoe_state.*`，零 `format!`）。工作流适配面两处散落 `map_err` 收敛为模块级 `materialize_error_to_workflow`（`crates/gsoe-evolution/src/workflow_adapter.rs:75`）与 `ci_execute_error_to_workflow`（`:90`），**不经 `retry_class()` 派生**（`CiGateError` 不在契约实现面，且 `to_workflow_message` 无法产出 `WorkflowError::InvalidInput`）；等价性由 `centralized_ci_gate_error_map_matches_legacy`（`:468`）以旧闭包副本对拍（6 变体 × 两面） |
| **模块面（P6，ADR-363，零语义变更）** | `ci_gate` 由单文件 `crates/gsoe-evolution/src/ci_gate.rs` 拆为**模块入口 + 6 个私有子模块** `crates/gsoe-evolution/src/ci_gate/{cargo,gate,inv9,materialize,mock,supervise}.rs`。入口文件**必须继续存在**（`tests/e2e/r2_freeze_violation_e2e.rs` 以 `read_crate_source("gsoe-evolution", "ci_gate.rs")` 做字符串级断言：必须含 `R2 冻结声明(ADR-042)` 与 `R2 路径在 FormalVerifier 落地前完全冻结`），**不得改成 `ci_gate/mod.rs`**。`gsoe_evolution::ci_gate::*` 全部既有公开路径与签名逐字不变（公开项集合 48 条零增减，仅出现 `pub(super)` / `pub(crate)` 收窄与新增 `pub use`）；子模块一律**私有 `mod`** 声明，不新增任何公开模块路径。`spec_registry.rs` / `spec_loader.rs` / `engine.rs` 本波次**不拆**（Q-10 裁决：`engine.rs` 有 e2e 字符串级断言，另两者为可选项） |

***

### 3.6 L6 Router (5 crates,ADR-031 新增 omega-learner)

> **L6 星型耦合已解耦**（ADR-033）：kvbsr-router、faae-router、sesa-router 通过 L0 \[`nexus-contracts`] 共享 `ToolId` 等类型，不再依赖 `osa-coordinator`。`osa-coordinator` 保持为 L6 Router 的协调器，但并非其他路由器的依赖。

#### router-traits(已退役,ADR-193 批次一)

> **退役注记(2026-10-07)**:`router-traits` crate 已按 ADR-193 批次一整 crate 退役并从
> workspace 物理移除。本表保留其能力描述以维持 L6 层图完整性,但**不再有 crate 载体**;
> 下方指针不得再写回 `crates/router-traits/**`——那会让 `scripts/check_doc_pointer_integrity.py`
> 报 dead-file 并阻塞 CI。

| 项 | 说明 |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L6 Router(退役前) |
| **核心职责** | 路由层 trait 契约层(纯抽象,零运行时逻辑):SparseMaskProvider 稀疏掩码提供者接口 + RouterConfig 路由配置契约 + RouterId 身份枚举;星型耦合消除的依赖倒置扩展点 |
| **关键类型** | `SparseMaskProvider` · `RouterConfig` · `RouterId` · `SparseMaskError` |
| **实现方** | osa-coordinator(`impl SparseMaskProvider/RouterConfig for OmniSparseCoordinator`,fallback 返回五维空掩码) |
| **主要依赖** | nexus-contracts (L0) · thiserror——收缩后零 event-bus 依赖(v2.29 收缩:security 模块因前提证伪删除,见 lib.rs 收缩记录) |
| **治理状态** | 已退役(ADR-193 批次一,2026-10-02 减法批次)——退役前实现方已接线生产可达,消费方为零 |

#### [osa-coordinator](file:///d:/Chimera%20CLI/crates/osa-coordinator)

| 项 | 说明 |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L6 Router |
| **核心职责** | 全维稀疏架构协调器(OSA)，五维度稀疏掩码(路由/上下文/记忆/审计/预算)计算 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/osa-coordinator/src/lib.rs) · [coordinator.rs](file:///d:/Chimera%20CLI/crates/osa-coordinator/src/coordinator.rs) · [masks.rs](file:///d:/Chimera%20CLI/crates/osa-coordinator/src/masks.rs)(17 行 re-export 垫片;类型定义在 `crates/nexus-contracts-sparse/src/sparse/masks.rs:53`) |
| **关键类型** | `OmniSparseCoordinator` · `OmniSparseMasks`(`crates/nexus-contracts-sparse/src/sparse/omni_masks.rs:46`) · `SparseMask<T>`(`crates/nexus-contracts-sparse/src/sparse/masks.rs:53`) · 五维字段 `routing`/`context`/`memory`/`audit`/`budget`(`crates/nexus-contracts-sparse/src/sparse/omni_masks.rs:48-56`) |
| **关键方法** | `OmniSparseCoordinator::compute_all_masks()` → `OmniSparseMasks`(`crates/osa-coordinator/src/coordinator.rs:322`,async) · `compute_all_masks_batch()`(`crates/osa-coordinator/src/coordinator.rs:458`) |
| **主要依赖** | nexus-contracts · nexus-core · event-bus · serde · serde\_json · thiserror · sha2 · hex · tracing |

#### [kvbsr-router](file:///d:/Chimera%20CLI/crates/kvbsr-router)

| 项 | 说明 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L6 Router |
| **核心职责** | KV块语义路由器(KVBSR)，两级块路由 + 语义块管理 + 自动再平衡 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/kvbsr-router/src/lib.rs) · [router.rs](file:///d:/Chimera%20CLI/crates/kvbsr-router/src/router.rs) · [blocks.rs](file:///d:/Chimera%20CLI/crates/kvbsr-router/src/blocks.rs) · [rebalancer.rs](file:///d:/Chimera%20CLI/crates/kvbsr-router/src/rebalancer.rs) |
| **关键类型** | `SemanticBlock` · `RoutingResult` · `KVBlockSemanticRouter` |
| **关键方法** | `KVBlockSemanticRouter::route()` · `KVBlockSemanticRouter::auto_rebalance()` · `KVBlockSemanticRouter::block_count()` |
| **主要依赖** | tokio · serde · ndarray · dashmap · uuid · tracing · nexus-core · event-bus · nexus-contracts · thiserror |

#### [faae-router](file:///d:/Chimera%20CLI/crates/faae-router)

| 项 | 说明 |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L6 Router |
| **核心职责** | 工具即专家路由器(FaaE)，专家注册/匹配/路由、EDSB概率均衡 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/faae-router/src/lib.rs) · [router.rs](file:///d:/Chimera%20CLI/crates/faae-router/src/router.rs) · [expert.rs](file:///d:/Chimera%20CLI/crates/faae-router/src/expert.rs) · [edsb.rs](file:///d:/Chimera%20CLI/crates/faae-router/src/edsb.rs) |
| **关键类型** | `FaaeRouter` · `Expert` · `ExpertRegistry` |
| **关键方法** | `FaaeRouter::route()` · `FaaeRouter::register_expert()` |
| **主要依赖** | tokio · serde · rand · uuid · chrono · tracing · nexus-core · nexus-compute · event-bus · nexus-events · nexus-contracts · thiserror |
| **装配态** | **GATED**：专家路由能力保留，但原 chimera-cli 依赖为零引用幽灵边，A9 删除后无生产消费者（ADR-340）；不得据此宣称 LIVE |

#### [sesa-router](file:///d:/Chimera%20CLI/crates/sesa-router)

| 项 | 说明 |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L6 Router |
| **核心职责** | 子专家稀疏激活(SESA)，三层路由(前置条件→掩码→稀疏度→激活) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/sesa-router/src/lib.rs) · [sparsity.rs](file:///d:/Chimera%20CLI/crates/sesa-router/src/sparsity.rs) · [prerequisite.rs](file:///d:/Chimera%20CLI/crates/sesa-router/src/prerequisite.rs) · [mask.rs](file:///d:/Chimera%20CLI/crates/sesa-router/src/mask.rs) · [activation.rs](file:///d:/Chimera%20CLI/crates/sesa-router/src/activation.rs) |
| **关键类型** | `SesaRouter` · `PrerequisiteChecker` · `ActivationResult` |
| **关键方法** | `SesaRouter::activate()` · `SesaMask::clear_bit()` · `SesaMask::from_indices()` |
| **主要依赖** | tokio · serde · anyhow · thiserror · dashmap · tracing · nexus-core · event-bus |

#### [omega-learner](file:///d:/Chimera%20CLI/crates/omega-learner)

| 项 | 说明 |
| ---------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L6 Router |
| **核心职责** | LinUCB Bandit 学习层;嫁接 gsoe-evolution 的 RHI-CG 通道(auto-dpo 已按架构减法批次退役删除);异步下发 `SelectorPolicy::Learned` 给调用方,本地 fallback 保证可用性;R1 召回配额影子模式(CQL/IQL),R2 形式化验证器落地前冻结 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/omega-learner/src/lib.rs) · [linucb.rs](file:///d:/Chimera%20CLI/crates/omega-learner/src/linucb.rs) · [s4_selector.rs](file:///d:/Chimera%20CLI/crates/omega-learner/src/s4_selector.rs) · [shadow_mode.rs](file:///d:/Chimera%20CLI/crates/omega-learner/src/shadow_mode.rs) |
| **关键类型** | `OmegaLearner` · `LinUCB` · `SelectorPolicy::{Static,Learned,Hybrid}` · `RewardSignal` |
| **关键方法** | `LinUCB::update()` · `LinUCB::alpha()` · `LinUCB::arm_id_of()` |
| **主要依赖** | tokio · serde · ndarray · rand · tracing · **nexus-contracts** (L0) · **event-bus** (L1) |
| **依赖铁律** | L6 → L0(ADR-033 扩展恒允许) + L6 → L1(原铁律允许);**不依赖 L7+**(符合 §2.2 铁律) |
| **设计模式** | Bandit · 影子模式(Shadow Mode)· 异步下发 + 本地 fallback |
| **ADR 来源** | ADR-031 (Harness-as-Spec + omega-learner 边界) · ADR-043 (R1 影子模式) |

***

### 3.7 L7 Execution (5 crates,v2.28 新增 nexus-subagent)

#### [pvl-layer](file:///d:/Chimera%20CLI/crates/pvl-layer)

| 项 | 说明 |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L7 Execution |
| **核心职责** | 生产者-验证者循环(PVL)，并行流式生成与验证，反馈闭环 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/pvl-layer/src/lib.rs) · [producer.rs](file:///d:/Chimera%20CLI/crates/pvl-layer/src/producer.rs) · [verifier.rs](file:///d:/Chimera%20CLI/crates/pvl-layer/src/verifier.rs) · [feedback.rs](file:///d:/Chimera%20CLI/crates/pvl-layer/src/feedback.rs) |
| **关键类型** | `Producer` · `Verifier` · `FeedbackChannel` |
| **关键方法** | `Verifier::from_seccore()` · `Verifier::rejected_count()` · `Verifier::run()` |
| **主要依赖** | tokio · serde · dashmap · futures · rand · chrono · uuid · tracing · nexus-core · event-bus |

#### [gqep-executor](file:///d:/Chimera%20CLI/crates/gqep-executor)

| 项 | 说明 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L7 Execution |
| **核心职责** | 聚集-查询执行协议(GQEP)，异步操作聚集、超时处理、批量执行；**工具执行面(ADR-229)**：`tool_plane/` 承载 `ToolProvider` 契约 + `ToolRegistry`(注册名唯一、全有或全无) + `BoundedToolScheduler`(双车道 + per-provider 许可 + waiter 上限) + `ToolRuntime`(绝对 deadline、取消级联、payload UTF-8 边界截断、`invoke_batch` **保序**；`ToolRuntime` 短名即本侧类型,S3 改名后全仓唯一) + `ToolMetrics`；`tool_runtime/` 承载四环强制派发链 `SandBoxedDispatchChain`(policy→sandbox→route→transport,`DispatcherBuilder` 唯一组装入口)。**L4 第二波(2026-11-22)**:S3 四环链由原 `ToolRuntime` 更名 `SandBoxedDispatchChain` 消歧;S4 `streaming_dispatch` 流式面退役(`dispatch.rs` 留 tombstone 锚点,WI-17 恢复锚=本批 git 历史);S2' 增量 = `seed_provider_caps`(装配期 provider 容量注册期确定性化)+ `gather_cancellable`(调用方取消令牌聚集,ADR-325 D4 降级版)+ `permit_wait_hist`(per-provider 许可等待 8 桶直方图,配 `wait_us_total`) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/gqep-executor/src/lib.rs) · [gatherer.rs](file:///d:/Chimera%20CLI/crates/gqep-executor/src/gatherer.rs) · [timeout.rs](file:///d:/Chimera%20CLI/crates/gqep-executor/src/timeout.rs) · [batch.rs](file:///d:/Chimera%20CLI/crates/gqep-executor/src/batch.rs) · [tool_runtime/](file:///d:/Chimera%20CLI/crates/gqep-executor/src/tool_runtime) (dispatch/chain/runtime/batch/inproc/sandbox_gate) · [tool_plane/](file:///d:/Chimera%20CLI/crates/gqep-executor/src/tool_plane) (types/registry/scheduler/runtime/metrics) · [toolplan_runner.rs](file:///d:/Chimera%20CLI/crates/gqep-executor/src/toolplan_runner.rs) |
| **关键类型** | `GqepExecutor` · `GatherResult` · `ToolDescriptor` / `ToolInvocation` / `ToolError` / `ToolProvider` / `ToolRegistry` / `ToolScheduler` / `BoundedToolScheduler` / `tool_plane::ToolRuntime` / `ToolRuntimeConfig` · `SandBoxedDispatchChain`(四环派发链,S3 更名消歧) · `InProcDispatcher` · `ToolDispatcher` · `BatchLimits` · `BatchOutcome` |
| **关键方法** | `GqepExecutor::gather()` · `GqepExecutor::completed_count()` · `GqepExecutor::entangle_spawn()` · `SandBoxedDispatchChain::dispatch()` · `SandBoxedDispatchChain::execute_batch()` · `tool_plane::ToolRuntime::invoke()` · `tool_plane::ToolRuntime::invoke_batch()`(保序) · `BoundedToolScheduler::acquire()` |
| **主要依赖** | 现取(2026-10-31，以 `crates/gqep-executor/Cargo.toml` `[dependencies]` 为准)：nexus-contracts · seccore · nexus-core · event-bus · qeep-protocol · tokio · **tokio-util**(ADR-229 `CancellationToken` 注入) · serde · serde_json · thiserror · tracing · futures · async-trait · criterion(dev) —— 旧记「dashmap · rand · chrono · uuid」在本 crate 已不存在，属过期行 |
| **依赖方向** | **L7 不依赖任何 L8-L10 成员**——工具的具体 provider(`EchoToolProvider` / `ProcessToolProvider` / `McpToolProvider`)实现于 L10 `chimera-cli::tool_plane`，L7 只持 `dyn ToolProvider`(ADR-229 D2 三层倒置：契约 L0 `nexus-contracts::spec::tool_plan` → trait L7 → 适配器 L10) |
| **架构例外** | 无 —— 原「跨层渗透例外(ADR-048 Accepted)」已于 wave 3c / ADR-185 D4 **收编**:`gqep-executor`(L7)→`qeep-protocol`(L4) 是**合法向下边**,治理脚本 `scripts/check_dependency_rules.sh:217` 不再为其保留豁免条目;「推迟至三环重组根治」一项亦已完成(Phase 9 P9-T1~T12, v2.24.0) |

#### [mtpe-executor](file:///d:/Chimera%20CLI/crates/mtpe-executor)

| 项 | 说明 |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L7 Execution |
| **核心职责** | 多Token预测执行(MTPE)，伪预测加速、回退策略 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/mtpe-executor/src/lib.rs) · [predictor.rs](file:///d:/Chimera%20CLI/crates/mtpe-executor/src/predictor.rs) · [fallback.rs](file:///d:/Chimera%20CLI/crates/mtpe-executor/src/fallback.rs) |
| **关键类型** | `MtpeExecutor` · `FallbackStrategy` · `PredictionResult` |
| **关键方法** | `MtpeExecutor::predict()` · `MtpeExecutor::get_success_rate()` · `MtpeExecutor::model()` |
| **主要依赖** | tokio · serde · dashmap · rand · tracing · event-bus · nmc-encoder |

#### [ssra-fusion](file:///d:/Chimera%20CLI/crates/ssra-fusion)

| 项 | 说明 |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L7 Execution |
| **核心职责** | 黏液式快速适配(SSRA)，多策略融合引擎、模板系统 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/ssra-fusion/src/lib.rs) · [fusion/engine.rs](file:///d:/Chimera%20CLI/crates/ssra-fusion/src/fusion/engine.rs) · [templates.rs](file:///d:/Chimera%20CLI/crates/ssra-fusion/src/templates.rs) |
| **关键类型** | `FusionStrategy` · `TemplateRegistry` · `FusionResult` |
| **关键方法** | `SlimeFusionEngine::fuse()` · `SlimeFusionEngine::registry()` · `SlimeFusionEngine::start_defensive_adapter()` |
| **主要依赖** | tokio · serde · serde\_json · rand · dashmap · chrono · uuid · tracing · event-bus · nexus-contracts |

#### [nexus-subagent](file:///d:/Chimera%20CLI/crates/nexus-subagent)

| 项 | 说明 |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L7 Execution(v2.28 新增,workspace 第 43 个 crate;ADR-148 裁决层归属定案——执行层,同一引擎换参数) |
| **核心职责** | 类型化 SubAgent 运行时 + Task Auction 市场:coder/explore/plan 三类子代理(同一执行引擎换模型/工具集/权限/worktree 参数);Arena 竞争 + 竞价(bid → `min_by(cost/match)` 择胜);**禁嵌套**(`NestedSubAgentForbidden` L0 契约,编译期+运行期双断言,Swarm 规模上限 8);取消经 `CancellationToken` 四因传播(用户取消/超时/配额耗尽/父级撤销);与 mas-sched 分工:Auction 管短任务派发,Claim 管长任务租约 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nexus-subagent/src/lib.rs) · [runtime.rs](file:///d:/Chimera%20CLI/crates/nexus-subagent/src/runtime.rs) · [auction.rs](file:///d:/Chimera%20CLI/crates/nexus-subagent/src/auction.rs) · [cancel.rs](file:///d:/Chimera%20CLI/crates/nexus-subagent/src/cancel.rs) · [types.rs](file:///d:/Chimera%20CLI/crates/nexus-subagent/src/types.rs) |
| **关键类型** | `SubAgentRuntime` · `SubAgentHandle` · `SubAgentKind`(coder/explore/plan) · `SubAgentSpec`/`SubAgentProfile` · `TaskAuction` · `TaskOffer` · `Bid` · `CancellationToken`/`CancelReason` · `SWARM_LIMIT=8` |
| **关键方法** | `SubAgentRuntime::spawn()` · `CancellationToken::cancel()` · `SubAgentError::as_message()` |
| **主要依赖** | tokio · serde · thiserror · async-trait · nexus-contracts |
| **设计模式** | 类型化子代理(引擎复用+参数化) · Task Auction 市场 · CancellationToken 协作式取消 · 嵌套禁止双断言 |
| **ADR 来源** | ADR-148(层归属 D-P5 定案);对应 v4.0 WI-25、九源手册 W17-18、Phase 3 T9 |

***

### 3.8 L8 Parliament (2 crates)

#### [parliament](file:///d:/Chimera%20CLI/crates/parliament)

| 项 | 说明 |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L8 Parliament |
| **核心职责** | 多模型议会，角色注册(Skeptic/Security/Execution)、辩论、投票、否决权、AHIRT红队;v2.10.0+ 协调度量全路径埋点 + StrategyCapGuard 推理悖论风控;v2.11.0+ 多维共识质量(`ConsensusQualityMetrics` 赞成/弃权/分歧/裕度/Skeptic 立场)+ override 度量盲区修复 + Arc 共享优化 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/parliament/src/lib.rs) · [debate/mod.rs](file:///d:/Chimera%20CLI/crates/parliament/src/debate/mod.rs) · [debate/dpo.rs](file:///d:/Chimera%20CLI/crates/parliament/src/debate/dpo.rs) · [debate/ops.rs](file:///d:/Chimera%20CLI/crates/parliament/src/debate/ops.rs)(原 `debate.rs` 3,901 行于 2026-09-24 B5 拆分,模块路径 `crate::debate` 不变) · [voting.rs](file:///d:/Chimera%20CLI/crates/parliament/src/voting.rs) · [veto.rs](file:///d:/Chimera%20CLI/crates/parliament/src/veto.rs) · [roles.rs](file:///d:/Chimera%20CLI/crates/parliament/src/roles.rs) · [ahirt.rs](file:///d:/Chimera%20CLI/crates/parliament/src/ahirt.rs) · [strategy\_cap.rs](file:///d:/Chimera%20CLI/crates/parliament/src/strategy_cap.rs)(v2.10.0+) |
| **关键类型** | `Parliament` · `DebateResult` · `VoteCounter` · `VetoReason` · `RoleRegistry` · `AhirtRedTeam` · `AgentRole` · `Vote`(adjudicator) · `VoteResult`(voting) · `ParliamentObservability`(Round1) · `ParliamentErrorKind`(Round1) · `ConsensusQualityMetrics`(v2.11.0+) · `StrategyCapGuard`(v2.10.0+) |
| **关键方法** | `Parliament::deliberate()`(`crates/parliament/src/debate/mod.rs:414`,async) · `Parliament::deliberate_with_policy()`(`crates/parliament/src/debate/mod.rs:469`,v2.10.0+ 全路径埋点) · `Parliament::deliberate_with_override()`(`crates/parliament/src/debate/mod.rs:845`,v2.11.0+ 度量盲区修复) · `Parliament::try_new()`(`debate/mod.rs:252`,Round1 校验) · `Parliament::with_strategy_cap()`(`:261`) · `Parliament::observability_snapshot()`(`:283`) · `VoteCounter::count_votes_with_threshold()`(`crates/parliament/src/voting.rs:138`) · `Skeptic::exercise_veto()`(`crates/parliament/src/veto.rs:553`) · `QualityTrendAnalyzer::consensus_health_score()`(`crates/parliament/src/quality_trend.rs:158`,v2.11.0+ 多维质量派生) · `StrategyCapGuard::set_max_strategy()`(配 `update_hysteresis_params()`,v2.10.0+ 滞后带状态机) |
| **主要依赖** | tokio · serde · thiserror · tracing · futures · uuid · sha2 · hex · nexus-core · nexus-contracts · event-bus · nexus-events（dev：seccore · gsoe-evolution · quest-engine · decb-governor · criterion · proptest · serde_json · tracing-test；生产/构建图自 R2-T8 起零 `async-trait`） |
| **v2.10.0-omega 关键变化** | (1) `deliberate_with_policy` 全路径 wall-clock 埋点(含 Vetoed 短路),`weighted_approval_rate`/`participation_rate` 随 `DebateCompleted` 事件上报;(2) `StrategyCapGuard` 消费 `CoordinationRatioReported`,滞后带(连续 3 次越阈降档 / 5 次回落升档 / 带内双清零),生效策略 = min(学习策略, 封顶) |
| **v2.11.0-omega 关键变化** | (1) 否决覆盖路径三返回路径全覆盖(`deliberate_with_override`@`debate/mod.rs:941`/`reopen_veto`@`debate/mod.rs:1162`;原 `override.rs` 条目系幽灵引用,该文件从未入仓,覆盖逻辑内嵌于 `debate/mod.rs`);(2) `VoteCounter::compute_quality()`(voting.rs:225-294) 派生 5 指标(分歧度 = 熵基 `-Σ p·log2 p` 归一化);(3) `collect_opinions_filtered` 零拷贝借用扇出(直接借用 `&Quest`/`&Proposal`/`Option<&CrossVendorAssignment>`,消除 O(R×T) 深拷贝与 `Arc` 分配,50 任务基准归档);(4) 原 delegation 内核已随 A-18 删除（`delegation.rs`/`event_pipeline.rs`/`scheduler.rs` 零消费者退役，2026-12-17） |
| **关联 ADR** | ADR-046 (ImmuneSystem facade) · ADR-063 (L8 协调度量接线闭环) · ADR-064 (L8 Parliament 深度优化第二轮) |

#### [acb-governor](file:///d:/Chimera%20CLI/crates/acb-governor) — 已退役(ADR-182,M10 2026-09-16)

> **退役注记**:crate 已删除(`git rm crates/acb-governor/`,约 2200 LOC)。退役时为零生产消费者(连 dev-dep 入边都没有,唯一源码提及是 quest-engine/src/arbitration.rs:48-49 的历史注释)。L8 Parliament 现存 `parliament` 与 `decb-governor`。本节保留为历史档案,字段描述不再维护。

| 项 | 说明(退役前快照) |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L8 Parliament |
| **核心职责** | 自适应预算治理器(ACB)，根据历史使用模式动态调整预算分配 |
| **关键类型** | `AcbGovernor` · `BudgetAllocation` · `UsagePattern` |

#### [decb-governor](file:///d:/Chimera%20CLI/crates/decb-governor)

| 项 | 说明 |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L8 Parliament |
| **核心职责** | 动态紧急预算治理器(DECB)，预算超限检测、溢出处理、紧急预算调整 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/decb-governor/src/lib.rs) · [governor.rs](file:///d:/Chimera%20CLI/crates/decb-governor/src/governor.rs) · [overflow.rs](file:///d:/Chimera%20CLI/crates/decb-governor/src/overflow.rs) |
| **关键类型** | `DecbGovernor` · `OverflowDetector` · `BudgetConsumption`（`DecbCostCallback` 已按 Q-R2-4 删除；成本记账唯一入口 `spawn_cost_subscriber` + `from_session_micro`） |
| **关键方法** | `DecbGovernor::compute_budget()` · `DecbGovernor::current_tier()` · `DecbGovernor::determine_tier()` |
| **主要依赖** | tokio · serde · thiserror · chrono · tracing · event-bus · nexus-contracts · nexus-events（dev：serde_json · criterion · proptest） |

> **🔴 红线**: `BudgetExceeded` 事件的 `severity()` 必须返回 `EventSeverity::Critical`，强制走mpsc通道确保送达。

#### L8 Parliament Round 1 收口（2026-12-17 · ADR-385~393）

| 项 | 说明 |
|---|---|
| **契约/错误/观测** | A-04 `ParliamentErrorKind`(8)+`kind()` / `DecbErrorKind`(4)+`kind()`；A-05 `ParliamentObservability` 13 原子计数 + `observability_snapshot()`；A-06 毒锁 `into_inner` 自愈；A-12 `spawn_cost_subscriber`（订阅 `StreamSessionCompleted`，`÷ MICRO_PER_CENT=10_000` 记美分） |
| **管线与策略** | A-14 审议单内核 `debate/pipeline.rs` + `debate/fanout.rs::collect_n`（槽位定序/超时取消）；A-15 缓存内容摘要 + Skeptic 先于缓存 + override 不读写缓存；A-17 override 统一 finalize；A-07 `try_new`/`with_strategy_cap`/`with_learner_holder`；A-08 两级 cap（`hysteresis_cap` + `dashboard_cap`）与 `tighten_dashboard`/`clear_dashboard_cap`/`last_ratio`；A-10 `select_with_signals`/`try_probe`；A-11 dashboard 等级变化计数；A-16 `try_publish_*` 6 个 + `event_publish_failures` 计数（公开 `publish_*` 签名不变） |
| **装配与生命周期** | A-09 `AppContext.{strategy_cap, background_tasks}` + `build_strategy_cap_guard`（`enable_strategy_cap=true` 才创建；默认 None 零行为变化）；A-13 三订阅循环 `SlowConsumerDropped→continue` + `ImmuneSystem` 句柄收容/Drop abort + `assess_paradox_risk` 100ms deadline 槽位 |
| **死码减法（BREAKING）** | A-18 删除 `delegation.rs`/`event_pipeline.rs`/`scheduler.rs`（零消费者）与 `crossbeam-deque`（ADR-388） |
| **测试/台账** | A-19 `VariantPool::best_by_perf` 线性 `max_by` + topk 台账行删除 + `impl_maturity_baseline`：`parliament.PLACEHOLDER-CN 11→10`（ROTATE）、`parliament.SIMPLIFIED-CN` 行退役；A-20 `tests/l8_refactor_test.rs`(7) + `tests/pipeline_equivalence.rs`(3) + immune/voting 单测；`cargo test -p parliament` 739 passed / 5 ignored |
| **工具链（部分落码）** | A-25 govd 资源语义（`[resources]`/内存磁盘准入/wrapper cargo 互斥/`--jobs auto`）；A-26 `G-12~G-15` needs/priority/timeout_s；A-27 ci 去 `--jobs 4`；A-28 `release.yml` 门序；A-29 fuzz/deny 错峰 + concurrency |
| **未提交（L7 round2 交织）** | `experience_loop.rs` / `commands/tui.rs` 的 L8 hunk 与 L7 同签名交织未暂存（工作树落盘）；`composition.rs`/`gate_manifest.toml` 的 L7 残部保留未暂存 |

#### L8 Parliament Round 2 收口（2026-12-17 · ADR-394~397）

> 本小节为**纯追加**，上文 §3.8 既有行仅同步方法行号、移除已退役 `async-trait` 依赖与零拷贝扇出表述；完整追踪矩阵与 bench 对照见 `docs/reports/l8-round2-closure-report.md`。

| 项 | 说明 |
|---|---|
| **DECB 预算与成本（ADR-394）** | 仅临界降级豁免 `tier_switch_lag_ms` 冷却；`commit_tier_transition`/`publish_tier_transition` 同步后台单源化（真实系数 + `ResourceRecovered` 配对）；`OverflowLatch` 边沿触发 `BudgetExceeded`；`BudgetConsumption::from_session_micro`（`÷ MICRO_PER_CENT=10_000`）统一 callback/subscriber 记账并剥离 `ttft_ms`（`23d7a885`/`1128df24`/`1115bba4`） |
| **审议否决、升档与悖论信号（ADR-395）** | Layer-1 投票期 `Consensus::Vetoed` 补齐 `SkepticVeto`→`CapabilityFrozen*` 事件链与统一冻结集；`min(max(policy, escalation_floor), cap)` 单次合成；权重/位置/风险分非有限 fail-closed + `RATE_EPSILON`；`ParadoxSignals` 接 `last_ratio()` + 20 槽否决滑窗，`ParadoxRiskAlert` 真实触发字段带 `#[serde(default)]`（`54160150`/`cf1e40c8`/`7c9b9e46`/`b4d53e6d`/`040f11be`） |
| **变体安全与研究面契约（ADR-396）** | `SmokeResults.security_concerns` + 非有限分数 + 回归三类 Security 一票否决；私有签发 `VariantAdmissionTicket` + `register_reviewed`；`MAPPO::new`/`ActorNetwork::predict`/`SHARP::set_coalition_value` fallible（研究面 BREAKING，R2 冻结不引训练）（`13f43a6a`） |
| **状态/并发卫生与依赖减法（ADR-397）** | 膜厚收敛 `MembraneController` 单原子 CAS + Critical 膜过滤非关键 Normal（放行 `CapabilityFrozen`）；单调 `Instant` 原点 + `fetch_max` 防乱序；`DeliberationTrace` 接入生产（新增 `FastPathResolved` 与 `Voting→Vetoed`）；`DeliberationCache` `VecDeque` 同提案替换 + 零拷贝借用扇出（`deliberate_full_50tasks` -38.8%）；手写 boxed future 移除 `async-trait`（`9b4f395b`/`acee19e7`） |
| **长函数拆分与门禁转正（ADR-394~397 / G-175）** | T9（`f7a3c0e7`）拆分 `generate_opinion`/`run_deliberation`/`default_rules` 并补纳 `deliberate_with_policy`(130→97)/`deliberate_with_override`(167→92)，生产面 **>100 行函数 = 0**；G-175 `check_l8_governance_invariants.py` C1~C5 真树 rc=0、selftest **35/35**（C2 非 UTF-8 显式退 2，C3 排除 helper 定义误判）；T0~T8 评审 Minor 全清零 |
| **终态测试（2026-12-17 实测）** | `parliament` **807 passed / 0 failed / 5 ignored**（lib 635 + 集成 163 + doctest 9）；`decb-governor` **133 passed / 0 failed / 3 ignored**；根 E2E `week5_event_flow` **4/4**；clippy `-D warnings` / fmt / manifest schema(172) / 依赖铁律 / 外内环棘轮(5=5) 全 rc=0；`parliament` 成熟度计数不变（`NOT-IMPL-CN=3`、`PLACEHOLDER-CN=10`） |
| **未提交与待办边界** | `scripts/gate_manifest.toml` 的 G-175 块因含 L7 未提交 G-173 块保留工作树未提交；`CHANGELOG.md` 按仓规仅落盘不入库；Q-R2-1~5、TUI `ratio=` 硬编码标签、Critical mpsc+broadcast 双通道镜像计数留待后续批次 |

#### L8 Parliament Round 3 收口（2026-12-17 · ADR-398/399）

> 纯追加；完整追踪矩阵与 bench 对照见 `docs/reports/l8-round3-closure-report.md`。

| 项 | 说明 |
|---|---|
| **死 API 减法与门禁（ADR-399 D1/D5）** | 删除零生产构造的 `DecbCostCallback`/`cost_callback.rs`（BREAKING，Q-R2-4）；成本记账唯一入口 `spawn_cost_subscriber` → `BudgetConsumption::from_session_micro`（`÷ MICRO_PER_CENT=10_000`）；`serde_json` 移至 dev-deps；对拍测试改写为 `tests/cost_accounting.rs`；G-175 C2 改为「单路径 + 禁重引入」（`cost_callback.rs` 缺失为预期态，重现或生产码残留即 rc=1），selftest 35/35 |
| **Critical 双通道去重（ADR-399 D2）** | `ImmuneSystem` 双通道消费任务共享 `EventIdDedup`（容量 4096 对齐 `CRITICAL_CHANNEL_CAPACITY`，按 `EventMetadata.event_id` 去重），同一 Critical 事件经 mpsc+broadcast 只记一次；`StabilityMirror::update_from_event` 独立语义不变 |
| **非规范 position 熵桶（ADR-399 D3）** | `VoteCounter::compute_quality` 对非弃权意见按 `position > 0.5` 分侧入熵桶（0.25/0.75 不再漏出，canonical `{0,0.5,1}` 不变，NaN 落 w0 fail-closed） |
| **公开类型消歧（ADR-399 D4）** | `ImmuneProbeType` / `ParadoxSeverity` / `ParadoxDashboardReport`；旧名 `ProbeType` / `Severity` / `ParadoxRiskReport` 仅作模块内 deprecated 类型别名保留（下一 major 移除），根导出不变，枚举变体集/`#[non_exhaustive]` 不变 |
| **边界契约（ADR-398）** | 固定 L8 职责/非职责与 L0/L1 依赖边界；Q-R2-1/2/3、T-15 研究面、事件契约与 v3.4.0 历史蓝图处置逐条裁决（跨层本轮不改） |
| **终态测试（2026-12-17 实测）** | `parliament` **814 passed / 0 failed / 5 ignored**（lib 642 + 集成 163 + doctest 9）；`decb-governor` **132 passed / 0 failed / 3 ignored**（lib 107 + 集成 24 + doctest 1）；`chimera-mas immune_system_facade_test` 7/7；clippy `-D warnings` / fmt / G-175 / 依赖铁律 / manifest schema 全 rc=0 |
| **bench（单轮 pre/post，待校准）** | `l8-r3-pre` → `l8-r3-post`：`debate` 最高 27.704 µs（`deliberate_concurrent_10`）< 100 µs CI 门；`deliberate_low_risk +2.34%`；`full_50tasks -2.62%`；`deliberate_veto_path +13.85%`、`compute_budget/urgent +5.15%` 等标 `[待校准]`（单轮跨时段，非交错 A/B，未改阈值/冻结表） |
| **待办** | Q-R3-1 bench 升格（待 L6/L7 收口）、Q-R3-2 跨层 Q-R2-1/2/3、Q-R3-3 auditor 注释、`budget_compute`/`variant_route` 仍 dev-only |

***

### 3.9 L9 Quest (6 crates,v2.28 新增 mas-sched · nexus-hook)

#### [quest-engine](file:///d:/Chimera%20CLI/crates/quest-engine)

| 项 | 说明 |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L9 Quest |
| **核心职责** | 长期任务引擎，Quest DAG管理、检查点持久化(LHQP)、TTG三级思考切换、仲裁层;v2.10.0+ L8 协调度量接线闭环(`metrics_sync` 订阅合并 + 多维共识质量消费) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/quest-engine/src/lib.rs) · [engine.rs](file:///d:/Chimera%20CLI/crates/quest-engine/src/engine.rs) · [dag.rs](file:///d:/Chimera%20CLI/crates/quest-engine/src/dag.rs) · [checkpoint.rs](file:///d:/Chimera%20CLI/crates/quest-engine/src/checkpoint.rs) · [ttg.rs](file:///d:/Chimera%20CLI/crates/quest-engine/src/ttg.rs) · [arbitration.rs](file:///d:/Chimera%20CLI/crates/quest-engine/src/arbitration.rs) · [control.rs](file:///d:/Chimera%20CLI/crates/quest-engine/src/control.rs) · [metrics\_sync.rs](file:///d:/Chimera%20CLI/crates/quest-engine/src/metrics_sync.rs)(v2.10.0+) |
| **关键类型** | `QuestEngine` · `LongTaskMap` · `CheckpointManager` · `TtgGovernor` · `ArbitrationLayer` · `PendingCoordSample`(v2.10.0+) |
| **关键方法** | `QuestEngine::create_quest()` · `CheckpointManager::save()` · `TtgGovernor::select_mode()` |
| **主要依赖** | tokio · serde · serde_json · rmp-serde · dashmap · sha2 · hex · chrono · uuid · tracing · thiserror · nexus-core · nexus-contracts · event-bus · nexus-events（以 `crates/quest-engine/Cargo.toml` 为准；无 rusqlite 生产依赖） |
| **v2.10.0-omega 关键变化** | (1) `complete_quest` 经既有 builder 填充 `parliament_debate_latency_ms` / `delegation_overhead_ms` / `consensus_quality`;(2) `cancel_quest` 清理 `PendingCoordSample` 防泄漏;(3) 修复 TTG 切换延迟硬编码 0.0 缺口;(4) 修复 `with_metrics_config` 静默断开 EventBus 绑定的缺陷 |
| **v2.11.0-omega 关键变化** | (1) `PendingCoordSample` 同步消费 `ConsensusQualityMetrics` 多维字段(divergence / abstention\_rate / consensus\_margin),仅观测不影响 `InferenceGainSample` 主 proxy 口径 |

#### [gea-activator](file:///d:/Chimera%20CLI/crates/gea-activator)

| 项 | 说明 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L9 Quest |
| **核心职责** | 门控专家激活(GEA)，冲突检测、门控计算、CSA上下文开关激活 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/gea-activator/src/lib.rs) · [activator.rs](file:///d:/Chimera%20CLI/crates/gea-activator/src/activator.rs) · [gating.rs](file:///d:/Chimera%20CLI/crates/gea-activator/src/gating.rs) · [conflict.rs](file:///d:/Chimera%20CLI/crates/gea-activator/src/conflict.rs) |
| **关键类型** | `GeaActivator` |
| **关键方法** | `GeaActivator::activate()` · `GeaActivator::cache_hit_rate()` · `GeaActivator::cache_len()` |
| **主要依赖** | tokio · serde · ndarray · dashmap · rand · tracing · nexus-core · event-bus · nexus-contracts |

#### [efficiency-monitor](file:///d:/Chimera%20CLI/crates/efficiency-monitor)

| 项 | 说明 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L9 Quest |
| **核心职责** | 效率监控，指标收集、告警、仪表盘数据聚合 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/efficiency-monitor/src/lib.rs) · [collectors.rs](file:///d:/Chimera%20CLI/crates/efficiency-monitor/src/collectors.rs) · [alerts.rs](file:///d:/Chimera%20CLI/crates/efficiency-monitor/src/alerts.rs) · [dashboard.rs](file:///d:/Chimera%20CLI/crates/efficiency-monitor/src/dashboard.rs) |
| **关键类型** | `EfficiencyMonitor` · `MonitorRuntime` · `MonitorConfig` · `BudgetMetrics` · `AffinityMetrics` |
| **关键方法** | `EfficiencyMonitor::observe()` · `record_event()` · `evaluate_alerts()` · `check_alerts()` · `MonitorRuntime::shutdown_and_wait()` · `render_metrics()` |
| **主要依赖** | tokio · serde · serde_json · thiserror · tracing · chrono · dashmap · event-bus · nexus-contracts · decb-governor(M13 重路由生产消费:RuntimeAuditor 第 6 维 budget_discipline 消费 get_stats) |

#### [chimera-mas](file:///d:/Chimera%20CLI/crates/chimera-mas)

| 项 | 说明 |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L9 Quest |
| **核心职责** | 多 Agent 协同工作子系统(MAS),层级化递归委托编排、独立上下文隔离、Agent 生命周期管理、孙代理四象限稳定分工、WSJF 优先级调度、精英专家团队编制、Part II 闭环能力(上下文预算/分块调度/三级归档/知识协同/稳定闭环/PDCA 基准/INV-7/INV-8 不变量) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/lib.rs) · [orchestrator.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/orchestrator.rs) · [quadrant.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/quadrant.rs) · [scheduler.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/scheduler.rs) · [experts.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/experts.rs) · [agent/meta.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/agent/meta.rs) · [delegation.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/delegation.rs) · [context/budget\_model.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/context/budget_model.rs) · [chunker.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/chunker.rs) · [archive/mod.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/archive/mod.rs) · [knowledge/mod.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/knowledge/mod.rs) · [stability.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/stability.rs) · [pdca.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/pdca.rs) · [invariants.rs](file:///d:/Chimera%20CLI/crates/chimera-mas/src/invariants.rs) |
| **关键类型** | `RootOrchestrator` · `AgentMeta` · `AgentType` · `AgentContext` · `AgentTask` · `TaskComplexity` · `Quadrant` · `QuadrantPlan` · `PriorityScheduler` · `ExpertRegistry` · `MasError` · `MemoryBudgetModel`(§15) · `AdmissionGate`(§15/INV-7) · `TaskChunker`(§16) · `BatchExecutor`(§16) · `ArchiveTier`(§17/INV-8) · `ExpertConsultant`(§18) · `MutualInquirer`(§18) · `WikiRetriever`(§18) · `StabilityGuard`(§19) · `CircuitBreaker`(§19) · `DegradationChain`(§19) · `PdcaLoop`(§20) · `PdcaMetrics`(§20) · `InvariantChecker`(§21) |
| **关键方法** | `RootOrchestrator::delegate()` · `RootOrchestrator::delegate_quadrants()` · `AgentContext::build_prompt()` · `AdmissionGate::check()` · `TaskChunker::chunk()` · `InvariantChecker::check_inv8_archive_monotonicity()` · `WikiRetriever::search()` · `PdcaLoop::check()` · `act()` · `plan_reflux()` |
| **主要依赖** | tokio · serde · thiserror · chrono · uuid · tracing · futures · regex · nexus-core · event-bus · hcw-window · osa-coordinator · repo-wiki · parliament · mlc-engine〔仅测试边〕 · cmt-tiering〔仅测试边〕 · decay-engine（L4 formal/R2/breaker 唯一实现） · gsoe-evolution〔仅测试边：INV-9 双实现对账〕 · gea-activator · nexus-contracts · nmc-encoder · pvl-layer |
| **设计模式** | 层级递归委托 · 四象限稳定分工(INV-3/4) · WSJF 优先级调度 · 包装模式(AgentTask wrapper) · 独立上下文隔离 · 上下文预算 + 派生准入闸(INV-7) · 任务复杂度分块调度 · 三级归档单调性(INV-8) · 专家咨询/互询/Wiki 检索知识协同 · 稳定闭环降级链 + CircuitBreaker · PDCA 端到端闭环 + criterion 基准 · 不变量编码(InvariantChecker) |
| **v2.10.0-omega 关键变化** | (1) `AgentTask` 新增 `quest_id` 归因字段(`#[serde(default)]` 兼容)+ `with_quest()` builder;(2) 委托批次 wall-clock 聚合(非 duration 求和,并行不重复计费);(3) `DelegationCompleted` 事件携带真实开销,`quest-engine::metrics_sync` 消费合并到 `delegation_overhead_ms` 字段 |
| **v2.11.0-omega 关键变化** | (1) `execute_delegation`/`execute_batch_delegation` 去重:`run_delegation_batch` 私有内核(仅 agent\_id 中缀/文案参数化),公开 API 零变更;(2) `chimera-mas/benches/delegation_bench` 新增 fan-out 1/4/16 三档基准 |
| **相关 ADR** | [ADR-026](file:///d:/Chimera%20CLI/docs/architecture/ADR-026-chimera-mas-subsystem.md) · [ADR-027](file:///d:/Chimera%20CLI/docs/architecture/ADR-027-chimera-mas-quadrant.md) · [ADR-028](file:///d:/Chimera%20CLI/docs/architecture/ADR-028-chimera-mas-part2-closure.md) · [ADR-063](file:///d:/Chimera%20CLI/docs/architecture/ADR-063-l8-coordination-metrics-closure.md) · [ADR-064](file:///d:/Chimera%20CLI/docs/architecture/ADR-064-l8-parliament-deep-polish-round2.md) |

**Part II §15-§21 子模块清单(ADR-028)**:

| 子模块 | 章节 | 核心类型 | 职责 |
| ------------------------- | --- | ----------------------------------------------------------------------------------------------------------------- | -------------------------------------- |
| `context/budget_model.rs` | §15 | `MemoryBudgetModel` · `AdmissionGate` · `TokenBudget` | 上下文预算 + HCW 稀疏化 + INV-7 派生准入闸 |
| `chunker.rs` | §16 | `TaskChunker` · `BatchExecutor` · `BatchConfig` · `ChunkOutput` | 任务复杂度分块 + 分批调度 |
| `archive/` | §17 | `ArchiveTier` · `compressor.rs` · `scheduler.rs` · `tier.rs` | Agent 记忆三级归档(1mo/3mo/6mo)+ INV-8 单调性 |
| `knowledge/` | §18 | `ExpertConsultant` · `MutualInquirer` · `WikiRetriever` · `KnowledgeChain` | 知识协同:专家咨询 + 同僚互询 + Wiki FTS5/KNN 检索 |
| `stability.rs` | §19 | `StabilityGuard` · `CircuitBreaker` · `DegradationChain` · `DegradationStep` · `PressureSource` · `TerminalState` | 稳定闭环 + 三类压力源降级链 + 熔断器(零孤儿) |
| `pdca.rs` | §20 | `PdcaLoop` · `PdcaMetrics` · `PdcaAdjustments` · `PlanReflux` · `PdcaAlert` · `AlertThresholds` | PDCA 端到端闭环强化 + 4 条告警规则 + criterion 基准 |
| `invariants.rs` | §21 | `InvariantChecker` · `ArchiveTier` · `MEMORY_BUDGET_MB` · `MEMORY_BUDGET_UTILIZATION` | INV-7/INV-8 不变量编码 + 1000 次 proptest 验证 |

**criterion 基准(5 项,§20)**: `window_select`(< 1ms) · `mlc_l2_knn_top10@4096`(< 5ms) · `wiki_knn@1000`(< 10ms) · `wiki_knn@10`(< 1ms) · `decay_compute`(< 1μs) · `50agent_mem_peak`(≤ 130MB)

#### [mas-sched](file:///d:/Chimera%20CLI/crates/mas-sched)

| 项 | 说明 |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **架构层** | L9 Quest(v2.28 新增,workspace 第 41 个 crate;ADR-145 裁决从 chimera-mas strangler 拆出,控制面/执行面分离) |
| **核心职责** | 多代理调度器**控制面**(纯调度,不碰工具执行):`PeerScheduler` trait 四原语 claim/renew\_lease/handoff/should\_run;`SimplePeerScheduler` 内存实现(租约表+配额+优先级);`ShadowScheduler` 影子包装(只决策不执行,良构序列可回放;旧日志缺完整输入计入 `ReplayReport::unreplayable` 并置 `replayable=false`,非良构决策计入 `mismatched` 显式暴露);与 nexus-subagent 分工:Claim 管长任务租约(TodoClaim/Lease/Quota/Handoff),Auction 管短任务派发;`plan` 模块提供控制面纯工具调用 DAG 校验/拓扑波次/重试裁决 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/mas-sched/src/lib.rs) · [scheduler.rs](file:///d:/Chimera%20CLI/crates/mas-sched/src/scheduler.rs) · [shadow.rs](file:///d:/Chimera%20CLI/crates/mas-sched/src/shadow.rs) · [types.rs](file:///d:/Chimera%20CLI/crates/mas-sched/src/types.rs) · [error.rs](file:///d:/Chimera%20CLI/crates/mas-sched/src/error.rs) |
| **关键类型** | `PeerScheduler`(trait) · `SimplePeerScheduler` · `ShadowScheduler`/`ShadowLog` · `TodoClaim` · `Lease` · `Quota` · `Handoff` |
| **关键方法** | `claim()` · `renew_lease()` · `handoff()` · `should_run()` · `ShadowLog::replay()` · `SimplePeerScheduler::stats_snapshot()` · `SimplePeerScheduler::with_peer_capacity()`（R3-W2 声明表容量，默认 1024） |
| **主要依赖** | nexus-contracts · thiserror · serde · serde_json（生产仅 L0；dev：proptest · tokio；以 `crates/mas-sched/Cargo.toml` 为准） |
| **设计模式** | strangler 拆分 · 控制面/执行面分离 · 影子模式可回放 · 无自旋(Instant 时间戳非忙等) · 禁 feature 标志 |
| **ADR 来源** | ADR-145(层归属 D-P3 定案);对应 v4.0 WI-29、九源手册 W16、Phase 3 T2 |

#### [nexus-hook](file:///d:/Chimera%20CLI/crates/nexus-hook)

| 项 | 说明 |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L9 Quest(v2.28 新增,workspace 第 42 个 crate;ADR-146 裁决挂靠 Quest 生命周期) |
| **核心职责** | 用户可编程生命周期 Hook 系统:13+ `LifecycleEvent`(PreToolUse/PostToolUse/PreQuestTurn/PostQuestTurn 等);TOML 配置挂载声明式 argv 命令（直接 exec，非 shell）+ 最小环境白名单与 `$TOOL\_NAME/$SESSION\_ID/$GOAL\_ID`;PreToolUse 类 hook 超时、spawn 失败、信任拒绝与策略拒绝均 fail-closed;命令执行前经 seccore `ProcessFence` 静态校验(注意：非 OS 沙箱) + 项目信任提示(TrustLevel);每条触发记有界 `HookAudit`（默认 4096，含 dropped 计数；生产注入 `TracingAuditSink`） |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nexus-hook/src/lib.rs) · [lifecycle.rs](file:///d:/Chimera%20CLI/crates/nexus-hook/src/lifecycle.rs) · [config.rs](file:///d:/Chimera%20CLI/crates/nexus-hook/src/config.rs) · [executor.rs](file:///d:/Chimera%20CLI/crates/nexus-hook/src/executor.rs) · [audit.rs](file:///d:/Chimera%20CLI/crates/nexus-hook/src/audit.rs) · [event\_bridge.rs](file:///d:/Chimera%20CLI/crates/nexus-hook/src/event_bridge.rs)(P4-T3 hook.\* 双轨注册,WI-21 联动) |
| **关键类型** | `LifecycleEvent`(13+) · `HookConfig` · `HookExecutor` · `HookAudit` · `TrustLevel` · `HookEventBridge` |
| **关键方法** | `HookExecutor::trigger()`(`crates/nexus-hook/src/executor.rs:110`,async) · `HookEventBridge::register_all()` |
| **主要依赖** | tokio · serde · toml · thiserror · nexus-contracts · event-bus · seccore(ProcessFence 沙箱) |
| **设计模式** | 生命周期挂载点 · 声明式 argv 直接 exec（非 shell） · ProcessFence 静态校验 + 信任分级 + Pre 超时 fail-closed · 有界审计 |
| **ADR 来源** | ADR-146(层归属 D-P4 定案);对应 v4.0 WI-24、九源手册 W16、Phase 3 T3 |
| **装配态（v3.5 C-48 订正，2026-10-10；L9 批复核 2026-12-19）** | 上表能力面**已在 crate 内实装并有测**。生产宿主面为 `chimera-cli` 的 `hooks` feature：经 `tool_plane/hooked_provider.rs` 在 GATED feature 下构造并调用 Hook 执行链；默认构建该 feature 关闭，生产默认二进制仍不启用。审计缓冲有界 4096，`with_config` 默认注入 `TracingAuditSink`（结构化日志，不再静默 Noop）。`gated_wiring_baseline.txt` 仍登记 GATED，任何默认开启变更需安全评审与独立 ADR。 |

#### L9 Round 3 收口（2026-12-20，ADR-402 / ADR-403）

- **运行时所有权（R3-W1）**：`AppContext::ensure_quest_runtime(engine, config, ports)` 持有进程内唯一 `QuestRuntime`（`OnceLock<Arc<QuestRuntime>>`，幂等共享/首次配置生效）；`chimera-cli` 的 `run` / TUI（普通+协议）/ `build_app_server` 统一经此取用；`nexus-app-server` 新增 `QuestBackend::with_engine_and_shared_runtime(engine, bus, runtime)` 注入共享运行时（`with_engine_and_ports` 退回独立宿主用法）；G-176 新增命令层/组合根直启 `QuestRuntime` 守卫。
- **调度容量（R3-W2）**：`mas-sched` 的 `peer_limits` 声明表硬容量上限 `DEFAULT_PEER_CAPACITY = 1024`（`with_peer_capacity`，0 钳到 1）；满表时新 peer 以既有 `DenyReason::QuotaExceeded` 拒绝（L0 闭枚举不新增变体）并单计 `denied_peer_capacity` / `nexus_mas_sched_denied_peer_capacity_total`；既有 peer 重声明不受限；不淘汰已声明条目（handoff 配额声明不变量保持）。
- **注释纠漂（R3-W3）**：`efficiency-monitor/src/auditor.rs`（移除已删 `DecbCostCallback` 引用，改指 `record_consumption`/`spawn_cost_subscriber` 现状）、`quest-engine/src/error.rs`（`WalError` 标注 WAL 已按 ADR-400 D3 退役）、`quest-engine/src/engine.rs`（桥归属注释改指 `quest-engine::runtime`）。
- **量化验收与证据**：见 `docs/reports/l9-round3-closure-report-2026-12-20.md`；跨层延期项与双 L9 分支收敛裁决见 ADR-402。

***

### 3.10 L10 Interface (7 crates,v2.28 新增 nexus-app-server)

#### [mca-gateway](file:///d:/Chimera%20CLI/crates/mca-gateway)

| 项 | 说明 |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **架构层** | L10 Interface |
| **核心职责** | MCA 多通道亲和网关(ADR-065,PANTHEON 计划)：三协议 Codec(OpenAI Chat/Anthropic Messages/OpenAI Responses)、spec 驱动通用厂商适配器、SSE 流式归一、能力协商取代名字嗅探(P1) |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/mca-gateway/src/lib.rs) · [gateway.rs](file:///d:/Chimera%20CLI/crates/mca-gateway/src/gateway.rs) · [error.rs](file:///d:/Chimera%20CLI/crates/mca-gateway/src/error.rs) |
| **关键类型** | `McaGateway` · `McaGatewayConfig` · `AffinityError`(5 变体) |
| **关键方法** | `McaGateway::register_spec()` · `McaGateway::lookup_spec()`(ArcSwap RCU 无锁读) · `VendorAdapter::invoke()`(非流式全周期) |
| **主要依赖** | tokio · serde · thiserror · toml · arc-swap · dashmap · reqwest(rustls) · rusqlite · nexus-contracts · event-bus |
| **M4 状态** | 全量落地:三协议 Codec + 七厂商 12 模型 spec 卡(affinity.d)+ SSE 归一器 + transport(熔断/限流/域名白名单)+ session 状态守恒(VerbatimThinking C9)+ 健康探针 EWMA + 能力协商引擎(三态降级);体验对等验收 6 测全绿;配额切换 E2E 3 测全绿 |
| **ADR 来源** | ADR-065 (MCA 总纲与 L10 网关) · ADR-066 (能力协商与三态降级) |

#### [mcp-mesh](file:///d:/Chimera%20CLI/crates/mcp-mesh)

| 项 | 说明 |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **架构层** | L10 Interface |
| **核心职责** | MCP(Model Context Protocol)量子网格，服务器注册、量子纠缠/叠加/事务、SSRF防护 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/mcp-mesh/src/lib.rs) · [mesh.rs](file:///d:/Chimera%20CLI/crates/mcp-mesh/src/mesh.rs) · [server\_registry.rs](file:///d:/Chimera%20CLI/crates/mcp-mesh/src/server_registry.rs) · [quantum/entanglement.rs](file:///d:/Chimera%20CLI/crates/mcp-mesh/src/quantum/entanglement.rs) · [quantum/superposition.rs](file:///d:/Chimera%20CLI/crates/mcp-mesh/src/quantum/superposition.rs) · [quantum/transaction.rs](file:///d:/Chimera%20CLI/crates/mcp-mesh/src/quantum/transaction.rs) |
| **关键类型** | `McpMesh` · `ServerRegistry` · `QuantumTransaction` |
| **关键方法** | `McpMesh::register_server()` · `McpMesh::execute_transaction()` · `McpMesh::pending_compensation_count()` |
| **主要依赖** | tokio · serde · anyhow · thiserror · tracing · uuid · chrono · dashmap · event-bus |
| **降级说明** | HTTP 传输未启用(无 reqwest/axum 依赖,实际为进程内消息网格 + 事件总线);SSRF 防护为本地白名单而非网络出口拦截 |

#### [csn-substitutor](file:///d:/Chimera%20CLI/crates/csn-substitutor)

| 项 | 说明 |
| -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L10 Interface |
| **核心职责** | 能力替代网络(CSN)，降级链构建、相似度匹配、优雅降级 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/csn-substitutor/src/lib.rs) · [substitutor.rs](file:///d:/Chimera%20CLI/crates/csn-substitutor/src/substitutor.rs) · [degradation\_chain.rs](file:///d:/Chimera%20CLI/crates/csn-substitutor/src/degradation_chain.rs) · [similarity.rs](file:///d:/Chimera%20CLI/crates/csn-substitutor/src/similarity.rs) |
| **关键类型** | `CsnSubstitutor` · `DegradationChain` |
| **关键方法** | `CsnSubstitutor::find_substitutes()` · `DegradationChain::next_level()` · `DegradationChain::chain_id()` |
| **主要依赖** | tokio · serde · ndarray · dashmap · rand · tracing · nexus-core · event-bus |

#### [chtc-bridge](file:///d:/Chimera%20CLI/crates/chtc-bridge)

| 项 | 说明 |
| -------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L10 Interface |
| **核心职责** | 跨IDE工具兼容桥(CHTC)，VSCode/Vim/Emacs/IntelliJ/Zed适配器，枚举分发而非trait object |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/chtc-bridge/src/lib.rs) · [bridge.rs](file:///d:/Chimera%20CLI/crates/chtc-bridge/src/bridge.rs) · [protocol.rs](file:///d:/Chimera%20CLI/crates/chtc-bridge/src/protocol.rs) · [adapters/vscode.rs](file:///d:/Chimera%20CLI/crates/chtc-bridge/src/adapters/vscode.rs) · [adapters/vim.rs](file:///d:/Chimera%20CLI/crates/chtc-bridge/src/adapters/vim.rs) · [adapters/emacs.rs](file:///d:/Chimera%20CLI/crates/chtc-bridge/src/adapters/emacs.rs) · [adapters/intellij.rs](file:///d:/Chimera%20CLI/crates/chtc-bridge/src/adapters/intellij.rs) · [adapters/zed.rs](file:///d:/Chimera%20CLI/crates/chtc-bridge/src/adapters/zed.rs) |
| **关键类型** | `ChtcBridge` · `IdeAdapter`(enum) · `ProtocolConverter` |
| **关键方法** | `ProtocolConverter::from_emacs_format()` · `ProtocolConverter::from_intellij_format()` · `ProtocolConverter::from_vim_format()` |
| **主要依赖** | tokio · serde · serde\_json · dashmap · uuid · tracing · nexus-core · event-bus |

#### [chimera-tui](file:///d:/Chimera%20CLI/crates/chimera-tui)

| 项 | 说明 |
| ------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L10 Interface |
| **核心职责** | 终端仪表盘(29 面板循环 = PanelId::REGISTERED_FOCUS_ORDER 长度, 30 PanelId 枚举, 未注册 1（InjectionStrategy 经 FC-05 下线；v2.3 §(b.6) 新增 /bench + 审查队列 + 黑板浏览面板已入焦点环）),基于 ratatui 的实时监控与双向控制;含设计手册权威源 `NEXUS_OMEGA_TUI_DESIGN_BIBLE.md` |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/chimera-tui/src/lib.rs) · [app/](file:///d:/Chimera%20CLI/crates/chimera-tui/src/app) · [render.rs](file:///d:/Chimera%20CLI/crates/chimera-tui/src/render.rs) · [subscriber.rs](file:///d:/Chimera%20CLI/crates/chimera-tui/src/subscriber.rs) · [command\_palette.rs](file:///d:/Chimera%20CLI/crates/chimera-tui/src/command_palette.rs) · [panels/](file:///d:/Chimera%20CLI/crates/chimera-tui/src/panels) (20 个面板) · [viz/](file:///d:/Chimera%20CLI/crates/chimera-tui/src/viz) (5 个可视化组件) · [data/resource\_history.rs](file:///d:/Chimera%20CLI/crates/chimera-tui/src/data/resource_history.rs) · [data/metrics\_history.rs](file:///d:/Chimera%20CLI/crates/chimera-tui/src/data/metrics_history.rs) · [config/tui\_bible.rs](file:///d:/Chimera%20CLI/crates/chimera-tui/src/config/tui_bible.rs) |
| **关键类型** | `TuiApp` · `TuiDataSource` · `Panel`(trait) · `DataPipeline` · `EventSubscriber` · `TuiCommand` · `QuestAction` · `SortMode` · `TuiBible` · `LayoutTemplate` · `KeyBinding` · `VizChartKind` · `VizWidget` · `ResourceHistory` · `MetricSample` · `ThresholdLevel` · `gradient_color` · `MetricsHistory` |
| **关键面板** | Quest · Parliament · Router · Memory · Security · Budget · Decay · MCP Nodes · CHTC · Health · Event Stream · Log · Help · **ResourceMonitor**(v1.7+) · **Timeline**(v1.7+) · **Sysinfo**(v1.8 新增) · **MetricsDashboard**(v1.8 新增) · **TaskManager**(v1.8 新增,`PanelId` 复用 Quest 共享数据源) · **OsaSparse**(v1.7+,ClvVector 关联) |
| **v1.8 新增模块** | `data/resource_history.rs`(滑动窗口+中位数滤波) · `data/metrics_history.rs`(SQLite 历史持久化) · `config/tui_bible.rs`(Figment 4 源配置加载器) · `viz/`(`line_chart`/`heatmap`/`bar_chart`/`gauge`/`histogram`) |
| **🆕 v3.1 引擎骨架** (ADR-029, M0) | `engine/{buffer,diff,style,writer,rect,compat}.rs`(双缓冲 diff + StylePool + DiffEngine + proptest 幂等) · `engine/layout/{presets,flex,constraint,node,engine}.rs`(Flexbox + 四模式 Ide/Chat/VimSplit/Focus) · `actions/{registry,descriptor,codegen,panel_menu}.rs` + `actions/domains/{quest,task,export,view,system,config}.rs`(Registry 单一事实源 + 六域分包 + MAX\_ACTIONS=40 熔断) · `input/router.rs`(5 态 RouterMode + 22 RouteTarget + 14 D 类快照测试) · `i18n/{mod,zh,en}.rs`(AtomicU8 运行时 + t! 宏 + Ctrl+L + zh 120 keys) · `components/{mod,traits}.rs`(L5 组件骨架 LayoutNode 树) · `v3-engine` feature flag(Cargo.toml:10-12,默认 off)（ADR-061 起已默认启用） |
| **主要依赖** | tokio · serde · serde\_yaml · ratatui · crossterm · dashmap · chrono · futures · sysinfo · rusqlite · figment · tracing · nexus-core · event-bus |
| **测试规模** | 426 lib 单元测试 + 30+ 集成测试(`color_gradient_test` 11/`task_manager_test` 10/`sysinfo_panel_test` 4/`tui_bible_config_test` 3/`metrics_history_persistence_test` 3/`viz_components_test` 5/`metrics_dashboard_test` 3/`trend_charts_test` 9/`resource_monitor_panel_test` 4) |

#### [chimera-cli](file:///d:/Chimera%20CLI/crates/chimera-cli)

| 项 | 说明 |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L10 Interface |
| **核心职责** | CLI主入口，命令解析、配置加载、子命令分发；**组合根装配面**：`tool_plane/`（L10 侧 provider 适配器：echo/proc/mcp + 三态开关 `CHIMERA_TOOL_PLANE`，ADR-229 D2）、`llm/`（LLM 工具循环：客户端契约、审批三档、四重上限，ADR-232）、`quest_exec.rs`（Quest DAG 执行编排 + `TaskPlanner` 接缝，ADR-231 D1）、`db_open.rs`（把 SQLite 打开移出 async 运行时，ADR-229 D7）、`composition.rs`（`build_tool_runtime` / `build_llm_client`） |
| **关键文件** | [main.rs](file:///d:/Chimera%20CLI/crates/chimera-cli/src/main.rs) · [lib.rs](file:///d:/Chimera%20CLI/crates/chimera-cli/src/lib.rs) · [cli.rs](file:///d:/Chimera%20CLI/crates/chimera-cli/src/cli.rs) · [config.rs](file:///d:/Chimera%20CLI/crates/chimera-cli/src/config.rs) · [composition.rs](file:///d:/Chimera%20CLI/crates/chimera-cli/src/composition.rs) · [exec_plan.rs](file:///d:/Chimera%20CLI/crates/chimera-cli/src/exec_plan.rs)（exec 工具执行内核：`BuiltinToolExecutor` / `RuntimeToolExecutor` 四环委托 / 单操作+计划级双层超时 / SccCache 单点回写） · [tool_plane/](file:///d:/Chimera%20CLI/crates/chimera-cli/src/tool_plane) · [llm/](file:///d:/Chimera%20CLI/crates/chimera-cli/src/llm) · [quest_exec.rs](file:///d:/Chimera%20CLI/crates/chimera-cli/src/quest_exec.rs) · [db_open.rs](file:///d:/Chimera%20CLI/crates/chimera-cli/src/db_open.rs) · [commands/](file:///d:/Chimera%20CLI/crates/chimera-cli/src/commands) |
| **关键类型** | `Cli` · `Commands`(enum) · `ChimeraConfig` · `ToolPlaneConfig`/`ToolPlaneMode`(off/observe/apply) · `LlmClient`/`LlmToolLoop`/`LlmToolLoopConfig`/`ToolApproval` · `QuestExecConfig`/`QuestExecutor`/`TaskPlanner` |
| **子命令** | `run` · `tui` · `chat` · `quest`(list/show/cancel/checkpoint/**execute**) · `config`(init/list/show/path) · `wiki` · `grep` · `parliament` · `mcp`(list/serve/call/inspect) · `tool`(list/call/plan) · `audit` · `agent`(list/spawn/inspect/cancel) · `doctor` · `completions` · `help` · `llm`(list/show/set-default/test/channels/strategy) · `exec` · `serve` · `acp` · `cost`（20 个，2026-10-31 现取，与 `cli.rs` 的 `Commands` enum 逐项一致；**本行不锁计数**——旧行「18 个」既漏了 `cost` 也未随 `tool` 更新，正是"把计数抄进散文"的必然腐烂，权威源是 enum 本身） |
| **关键方法** | `commands::dispatch()` · `config::load()` · `exec_plan::run_plan_with_failures()`（`exec --plan <PATH 或 ->`（PATH 或 stdin）经 policy→sandbox→route→transport 四环真实执行；`--plan-concurrency` 默认 8，只读层有界并发、Write/未声明层整层串行） · `mcp::register_configured_servers()`（消费 `ChimeraConfig.mcp.servers`，url 型注册、stdio 型显式 warn） · `composition::build_tool_runtime()` · `composition::build_llm_client()` |
| **机器接口** | `--json` envelope：成功 `{"status":"ok","data":<payload>}`、错误 `{"status":"error","error":{"kind","message"},"exit_code":<0-6>}`（`crates/chimera-cli/src/output.rs:14-32`）；退出码由 `ChimeraCliError::exit_code_value()`（`crates/chimera-cli/src/error.rs:84-94`）给出，`kind` 取 `error.rs:103-112` 的 7 个稳定标识符；矩阵语义见 ADR-060（0=success/1=user_error/2=not_implemented/3=system_error/4=user_cancelled/5=permission_denied/6=timeout） |
| **L5 配置面（P1，ADR-360）** | `RepoWikiConfig` 扩到 11 字段（`crates/chimera-cli/src/config_types.rs:254`）：新增 `vector_dim`（默认 `DEFAULT_VECTOR_DIM` = 512，`:221`）+ `wal_enabled` / `read_pool_size` / `fts_enabled` / `hnsw`（`RepoWikiHnswConfig`，`:394`）/ `hybrid_search`（`RepoWikiHybridSearchConfig`，`:424`）/ `write_queue_capacity`；新增 `WorkflowConfig` 段（`:464`）挂 `ChimeraConfig.workflow`。映射出口 `crates/chimera-cli/src/config_mapping.rs:61` / `:76` / `:175`（三条具名函数，两条 wiki 出口共用 `resolve_vector_dim`），经 `WikiConfig::from_parts` fail-closed 落地 |
| **旧键 `embedding_dim` 语义（口径 B，ADR-360）** | `repo_wiki.embedding_dim` **已废弃且不再生效**（历史上从未被消费的零消费者死配置）。`vector_dim` **不加 `#[serde(alias)]`**（原 alias 方案被实施期实测否决：本机 `omega.yaml` 的 `embedding_dim: 256` 会使生产改以 256 维开库，与既有 512 维 SQLite 数据 `BLOB length mismatch`，属数据级不兼容）；旧键由独立死字段 `embedding_dim: Option<u32>`（`crates/chimera-cli/src/config_types.rs:266`）承接，**绝不参与映射**。判定规则唯一实现 `resolve_vector_dim`（`crates/chimera-cli/src/config_mapping.rs:130`）：① 两键并存且不等 ⇒ `ConfigError`；② **仅**旧键存在 ⇒ 忽略旧键取 512 + `tracing::warn!` 一次（与重构前逐字等价）；③ 仅新键 ⇒ 生效；④ 都缺省 ⇒ 512。「缺省」与「显式写出 512」由 `#[serde(from = "RepoWikiConfigWire")]` + 私有 `vector_dim_explicit`（`:287`）区分 ⇒ **存量用户零行为变化** |
| **生产打开点统一（P1，ADR-360）** | 5 个生产 `WikiStore` 打开点全部改走配置化入口 `crates/chimera-cli/src/db_open.rs:85` / `:102`：`commands/wiki.rs:158`（检索，带 bus）/ `:301`（技能索引）/ `:494`（锚点）、`commands/grep.rs:35`、`composition.rs:807`（`WorkflowPlane::get` + 新增 `WorkflowPlaneEnv` 聚合 bus 与两段配置，`:725`）。旧入口 `open_wiki_store` / `open_wiki_store_with_bus` **签名零改动保留、生产零调用方**。`workflow.run_timeout_ms` 默认 **900_000**（钉生产基线，非 L5 库默认 300_000，否则 CI 评估 deadline 静默从 900s 缩到 300s）；`examples/config.sample.yaml` 由 `scripts/check_config_sample_parity.py --write` 派生（禁止手抄） |
| **主要依赖** | 不在本行抄清单（手抄必漂）；权威源 `crates/chimera-cli/Cargo.toml` 的 `[dependencies]`，2026-10-31 现取 54 条，其中 11 条 `optional`（feature 门控；`mca-gateway` 经 ADR-177 长期 GATED）。执行面批次（ADR-229/230/231/232）对依赖边的实际改动只有两条：`async-trait` 由 dev-only **升为生产依赖**（L10 侧 provider 适配器要实现 L7 的 `ToolProvider`），`futures` 新增为生产依赖（`FuturesUnordered` 流式收集，§4.1 口径）。`gqep-executor`/`mas-sched`/`nexus-hook`/`mcp-mesh` 早已在册（M12/M13/ADR-211 接线批次），本批是让它们**第一次被真正消费**——"零 Stub"不等于"已装配"，反过来说"已登记边"也不等于"已有调用点"。**2026-12-11 新增第 55 条 `prometheus-client = { workspace = true }`（ADR-367 / W-V7 D-17）**：组合根需要 `&mut prometheus_client::registry::Registry` 才能把 L5 指标注册进生产 registry；该外部 crate 由根 `Cargo.toml` `[workspace.dependencies]` 早已声明（0.22）且 `event-bus`/`repo-wiki` 早已依赖同版本 ⇒ **无新包、无 feature flag、无 crate 数变化**，仅新增一条 L10 → 外部 crate 依赖边 |
| **L5 指标组合根接线（W-V7 D-17，ADR-367）** | `composition.rs::wire_l5_metrics`（唯一生产注册出口，fail-closed：重复注册 / 编码失败显式上抛，**不得** `let _ =` 静默吞掉）经 `WorkflowPlane::get()` 在 **store 与 port 都已构造**的时刻把 `register_l5_metrics` 的 34 个注册名注册进 `WikiWorkflowPlane.l5_registry`（生产 registry，常驻平面）。**WHY 独立 registry 而非 `BusLogger` 的那份**：`BusLogger` 在组合根已被 `EventBus::set_logger` 以 `Arc` 收编（此后仅可不可变借用），而 L5 平面是惰性 `OnceLock` 打开的 ⇒ store/port 出生时总线侧已无 `&mut Registry` 通道。L1 新增 `BusLogger::registry_mut()`（装配期注册面，与 `register_counter` 同时序约束）；L5 新增 `WikiStore::metrics_arc()`（与 `metrics()` 同一份 `Arc<WikiMetrics>`）。**残留缺口（如实登记）**：当前无 HTTP 抓取端点，`l5_registry` 只能由未来抓取端编码 |

#### [nexus-app-server](file:///d:/Chimera%20CLI/crates/nexus-app-server)

| 项 | 说明 |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **架构层** | L10 Interface(v2.28 新增,workspace 第 39 个 crate;WI-01 核心-表面分离,预算 48/53) |
| **核心职责** | 宿主层协议门面:对外提供稳定外部协议(**JSON-RPC v1**,协议冻结 ≥3 个月,扩展走 `extras` 逃逸舱),对内以 `AppOp`→`CoreBackend` 单向驱动核心(注释仍沿用设计称谓 `CoreOp`/`CoreEvent`);**NexusEvent 永不进外部协议**(内闭:内部事件走 EventBus;外开:外部只经 `AppOp`/`AppEvent`,转译在 server 层);每 Thread 一 `SessionActor`(会话状态归 actor 独占,`server.rs:193`,外界只经 `AppServer` 公开方法);断线恢复(客户端持 last\_item\_id 重连回放增量,Item 为最小 I/O 单元,状态机 started→in\_progress→completed/failed);设计源对标 Codex CLI app-server / OpenCode serve-attach / DSH headless 五形态 |
| **关键文件** | [lib.rs](file:///d:/Chimera%20CLI/crates/nexus-app-server/src/lib.rs) · [server.rs](file:///d:/Chimera%20CLI/crates/nexus-app-server/src/server.rs) · [protocol.rs](file:///d:/Chimera%20CLI/crates/nexus-app-server/src/protocol.rs) · [transport.rs](file:///d:/Chimera%20CLI/crates/nexus-app-server/src/transport.rs) · [sse.rs](file:///d:/Chimera%20CLI/crates/nexus-app-server/src/sse.rs) · [backend.rs](file:///d:/Chimera%20CLI/crates/nexus-app-server/src/backend.rs) · [approval.rs](file:///d:/Chimera%20CLI/crates/nexus-app-server/src/approval.rs) · [subagent\_engine.rs](file:///d:/Chimera%20CLI/crates/nexus-app-server/src/subagent_engine.rs) |
| **关键类型** | **实测存在**:服务面 `AppServer`(`server.rs:236`)、`AppServerConfig`(`:160`)、`SessionSnapshot`(`:178`)、crate 私有 actor `SessionActor`(`:193`);后端抽象 `CoreBackend` trait(`:102`) 及两实现 `InMemoryBackend`(`:120`)/`QuestBackend`(`backend.rs:24`);JSON-RPC 面 `RpcRequest`/`RpcResponse`/`RpcNotification`/`RpcCodec`/`JsonRpcError`/`ProtocolError`(`protocol.rs:120,133,148,159,77,29`);SSE 面 `SseServer`/`SseConnection`(`sse.rs:47,86`);传输抽象 `AppTransport`+`IoTransport`(`transport.rs:62,108`);审批 `ApprovalArbiter`+`VoteOutcome`(`approval.rs:41,19`);子代理 `SubAgentQuestEngine`(`subagent_engine.rs:27`);协议类型在 L0:`AppOp`/`AppEvent`/`Item`/`Thread`(`nexus-contracts/src/protocol/app.rs:329,403,156,129`)。**旧版此处所列六个名称是 v4.0 设计称谓,实现已改名**(按旧名 grep `crates/*/src` 零命中):`CoreOp`/`CoreEvent`→`AppOp`/`AppEvent`(旧名仅存于注释 `server.rs:97`·`backend.rs:23`·`app.rs:327`)、`ThreadActor`→`SessionActor`、`SseTransport`→`SseServer`+`AppTransport`、`ApprovalGate`→`ApprovalArbiter`(`ApprovalGate` 一名现由在役的 `chimera_tui::approval_gate::ApprovalGate` 占用——那是 TUI 写工具弹窗审批通道,与本 crate 无关,勿顺名找过来)、`SubAgentEngine`→`SubAgentQuestEngine`;扩展时以上列实测名为准 |
| **关键方法** | `AppServer::new()`(`server.rs:264`) · `with_backend()`(`:275`) · `with_session_store()`(`:291`,灰度双写落盘) · `handle_op(&AppOp)`(`:315`,唯一核心驱动入口) · `replay_since(thread_id, last_item_id)`(`:332`,断线增量回放) · `snapshot()`(`:344`) · `pending_approvals()`(`:349`) · `persist_turn()`(`:367`) · `inject_approval_request()`(`:399`) · SSE 接入 `SseServer::bind()`/`accept()`(`sse.rs:54,74`) |
| **协议线格式（2026-09-22 现测，补「可指导开发」缺口）** | 全协议只有 **2 个 JSON-RPC method**：请求侧 `app.op`（`protocol.rs:171` 编码、`:225` 解码守卫，非该值即回 -32601 method not found）、推送侧 `app.event`（`:214` 编码、`:151` 通知帧）。**`AppOp` 6 变体**是语义入口（`crates/nexus-contracts/src/protocol/app.rs` 的 `:331 ThreadStart` / `:333 TurnSubmit` / `:340 TurnInterrupt` / `:345 ApprovalRespond` / `:352 ThreadFork` / `:359 ModeSet`）；**`AppEvent` 5 变体**（`:405 ThreadStarted` / `:410 ItemChanged` / `:415 ApprovalRequested` / `:420 TurnCompleted` / `:427 Error`）⇒ 扩展新操作 = 加 `AppOp` 变体 + `handle_op` 分支，**不得新增 method 名**（JSON-RPC v1 冻结）。**错误码实际只实现 3 个**：-32700(`protocol.rs:104`) / -32600(`:109`) / -32601(`:114`)；而 `JsonRpcError` 的文档注释(`:78`)另列 -32602 无效参数，全 crate 无对应构造点（代码侧待决，登记账本 §114） |
| **主要依赖** | 内部 6(`crates/nexus-app-server/Cargo.toml`):`nexus-contracts:12`(L0) · `event-bus:14` · `nexus-core:16`(L1) · `session-store:29`(L3 灰度双写) · `quest-engine:32`(L9) · `nexus-subagent:34`(L7);外部 8:`tokio/serde/serde_json/thiserror/tracing/async-trait/dashmap/uuid`(`:17-36`)。**旧版所记 `axum`/`tokio-stream`/`mas-sched` 在本 crate `Cargo.toml` 零命中,从未引入** ——SSE 走 tokio `TcpListener` + 手写极简 HTTP 头解析(`sse.rs:12`「零新依赖」设计约束) |
| **设计模式** | 核心-表面分离(内闭外开) · Actor 模型(每 Thread 一 `SessionActor`,crate 私有) · 协议版本冻结 + extras 逃逸舱 · 断线增量回放 · 双写灰度(`store: Option<CbmrWriter>`,构造参数而非 feature 标志) · SSE 零新依赖(std 级 tokio TcpListener) |
| **ADR 来源** | WI-01(v4.0 §6.1/§6.2/§13)、九源手册 W1;L0 `app.rs` 契约(ADR-054 P9 上提) |

### 3.11 生产可达性与冻结孤岛清单(ADR-160,2026-08-29 棘轮)

> **口径**:从 `chimera-cli` 生产依赖图反向可达(**dev-dependencies 与 feature-gated/optional 边不计入**)。46 crate = **38 生产可达 + 8 GATED(feature 门控)+ 0 冻结孤岛**（2026-10-25 棘轮实测 `reachable=38 frozen=0 new_gaps=0`,以 `scripts/check_crate_reachability.sh` 实时输出为准;成员数演进:43 - 架构减法批次删除 auto-dpo/model-router + 新增 router-traits,再经 ADR-193 两批次退役 router-traits、整并 lsct-tiering 入 cmt-tiering,41→39,后经 ADR-222 L0 双亚层拆分 +6 契约 sibling +1 telemetry → 46。原"拆 crate 后装配面是否变化属新轴"待裁项 R8-3 已由 ADR-223 D3 关闭——sibling 装配面棘轮 G-129/G-130 落地收口,不另立待裁)。登记为孤岛 = 承认其为"可见技术债",不阻塞合并;新出现的未登记不可达 crate 会让 `scripts/check_crate_reachability.sh` 非零退出。三条偿还路径:① 接入组合根 `chimera-cli/Cargo.toml`;② 在消费方声明 `optional=true` + cargo feature(先例 ADR-065 决策 6 + `--features mca` CI job);③ 保持不接线但在 ADR 记录理由(shadow-first/迁移)。权威清单以 `scripts/crate_reachability_freeze.txt` 为准。
>
> **M10 偿还批次(2026-09-16,island-batch-promotion-a):冻结孤岛 16 → 14**。有效两岛:`acb-governor` 退役删除(ADR-182,零生产消费者,~2200 LOC);`lsct-tiering` 经 cmt-tiering 生产边转正(`src/lsct_policy.rs` 策略装配闭环,L3→L3 同层;lsct 自持 Tier 类型解除 cmt↔lsct 依赖环,ADR-179 真实生产调用路径)。
>
> **M12 偿还批次(2026-09-16,wave 3c gea-gqep-qeep 接线,ADR-185):冻结孤岛 14 → 11、生产可达 27 → 30**。三岛一条链全量偿还:`gea-activator` 经 chimera-mas 生产边转正(L9→L9 同层;`gea_bridge` 64 维 one-hot 桥接词表 + orchestrator 委托前激活 + delegation 结果回填 + feedback 转发闭环,ADR-179 真实调用路径,兑现 feedback.rs:7-12 书面设计);`gqep-executor` 经 chimera-cli 生产边转正(L10→L7 向下;doctor 并行 gather,`gather_collected<T>` 泛型带值聚集,报告输出内容零变化);`qeep-protocol` 经 gqep 既有生产边传递转正,ADR-048 例外同步收编(Check B 只 flag 向上依赖,L7→L4 向下无豁免天然合法,is_adr_exception 双门移除后仍绿=可执行证据)。freeze REMOVED 注记 + 棘轮 reachable=30/frozen=11/new_gaps=0 实测。
>
> **M13 偿还批次(2026-09-17,decb-scc 重路由):冻结孤岛 11 → 9、生产可达 30 → 32**。M10 被依赖铁律驳回的两岛按重路由候选全量偿还,消费者决策论证(ADR-179 非空转判据)与决策全文如下——
> **D1 decb 消费者 = efficiency-monitor::RuntimeAuditor(第 6 维 budget_discipline)**:efficiency-monitor 新增 decb-governor 生产依赖(L9→L8 向下、非内环,Check A/B 双绿)。RuntimeAuditor 是 chimera-cli 生产域唯一已接线 efficiency-monitor 组件(experience_loop 组合根装配,60s 周期 generate_report),故为唯一真实调用路径;每次报告经 `DecbGovernor::get_stats()` 采样预算快照,维度分 = 1 − 利用率(预算头寸健康度),未注入时中性 0.5(证据纪律同口径);`HarnessReportGenerated`/`AssessmentUpdated` 事件面分毫不动,该批未新增变体(其时 145；现数以 `types.rs` 枚举与 `check_doc_drift.sh` 自报为准);chimera-cli experience_loop 构造共享 DecbGovernor 注入(`with_decb_governor`),DECB 零消耗不发布事件,装配本身零行为变化。
> **D2 scc 消费者 = chimera-cli 组合根 AppContext.scc + doctor 第 9 探针**:按 ADR-161 路径①组合根装配 `SccCache`(SccConfig::default 容量 256,零 IO 轻构造,与 bus 同生命周期);doctor 新增 `scc_cache` 探针(索引 8,尾部追加)每次运行真实消费装配实例 `stats()` 只读快照(非探针内 ephemeral 自建——那不构成对装配面的真实消费);否决备选 chat REPL 上下文缓存(缓存无人真实读 = 制造需求,CacheHit/Miss 事件侵入用户面)。探针数 8→9 为唯一对外可见变化(doctor 输出尾部追加一行,既有 8 探针内容/顺序/状态零变化;cli.rs/help.rs 陈旧"6 维度"文案顺带订正为 9)。freeze REMOVED 注记 + 棘轮 reachable=32/frozen=9/new_gaps=0 实测;ADR-186 物理文件留待 tower 合并侧补录(本批次决策以本节注记为权威记录,同 M10 先例)。 **【2026-10-07 补录完成】**：物理文件已落盘（`docs/architecture/ADR-186-dec-scc-rerouting-m13.md`，编号落位补录，权威记录仍以本节注记为准）。
> **2026-10-07 追加（W4-4 批 D 行为变更同步）**：① **doctor 探针 9→10**——新增 `storage_health`（L3 存储三后端聚合：scc 共享句柄 `stats()` / cmt 经验库目录 / session-store 段目录；`StorageHealth` 纯类型，双就绪 Ok / 缺席 Warn——缺席=未初始化非故障；索引 9 尾部追加，既有 9 探针内容/顺序/状态零变化；`共 10 项` 与 `"total": 10` 断言同步，WI-G12）。② **session-store model_view 生产消费者接线**（ADR-201 D1/D2，WI-G11）：`MODEL_VISIBLE_MAPPING`（`turn.submit→model.request` 投影时映射，显式常量+测试锁）+ `AppServer::model_visible_context`（read_events→白名单投影出口；「model-visible means logged」不变量首次具生产出口；append-only 权威源零改动）。探针 9 的 scc_cache 内容与读数在本批零变化（“零变化”仅限当时批；2026-10-10 的状态语义变更见下一段）。
>
> **v3.5 W6-4 诚实降级（2026-10-10）**：第 9 探针 `scc_cache` 不再“恒 Ok + ✓ 在役”。判定抽为纯函数 `scc_probe_verdict(entries, accesses, hit_rate)`：**条目与访问均为 0 ⇒ WARN**，文案写“已装配但零数据流——生产链尚无写入方，属设计态而非故障”；有任一访问/条目 ⇒ OK 并报真实命中率。依据：ADR-161 路径① 只把 `SccCache` **装配**进 `AppContext`，全库反查确认没有任何生产写入方（chat REPL 缓存方案当时已被否决，见上 D2），故“命中率会随访问自然上升”不成立。同时第 10 探针文案由“scc 在役”改为“scc 已装配”（计数不当事健康判据）。本变更**不改探针数（仍 11）**、不改任何生产数据流；它只把一行报告从“看起来健康”改成与现实等长（与 D2 的“非空转”论证不矛盾：探针依旧消费组合根实例，只是不再拿消费本身证明接线）。
>
> **被依赖铁律驳回两岛(M10 回登记,已于 M13 按重路由候选偿还)**:M10 时 `decb-governor` 原计划经 parliament 转正——parliament 属内环 9 crate 白名单,decb 不在白名单亦非 L0/L1 基座(Check A 违规,M7"同层允许"裁定遗漏内环保守规则);`scc-cache` 原计划经 hcw-window 转正——hcw 同属内环,且 L2→L3 为向上依赖(Check B 违规,"L2→L3 向下合法"系方向误判)。M11 wiring 决策报告给出重路由候选方向(decb → efficiency-monitor;scc → chimera-cli 组合根,ADR-161 路径①),M13 完成消费者决策论证与接线,见上 M13 批次注记。

| feature 门控 crate | 层 | 门控类别 | 说明 | 依据 |
| ----------------- | --- | ---------- | ----------------------------------------------------------------------------------- | ------- |
| `nexus-hook` | L9 | feature 接线 | r2_island_repayment feature 可达(空配置 = 现状回退安全) | ADR-146 |
| `mca-gateway` | L10 | feature 门控 | 仅根 `mca` feature + ci mca job 编译;ADR-065 决策 6 装配期注入chimera-cli optional 边 | ADR-065 |
| `csn-substitutor` | L10 | feature 接线 | 能力降级链,r2_island_repayment feature 编译(默认 binary 不含) | ADR-160 |
| `sesa-router` | L6 | feature 接线 | 子专家稀疏激活,r2_island_repayment feature 编译 | ADR-160 |
| `chtc-bridge` | L10 | feature 接线 | 5 IDE 适配器,chimera-cli optional=true 接线(batch-P2) | ADR-160 |
| `mtpe-executor` | L7 | feature 接线 | 多步预测执行,r2_island_repayment feature 编译 | ADR-160 |
| `ssra-fusion` | L7 | feature 接线 | 黏液式适配,r2_island_repayment feature 编译(Phase 6 W0 层归属更正为 L7) | ADR-160 |
| `omega-learner` | L6 | feature 门控 | LinUCB 学习层,R2 冻结期仅 feature 路径编译 | ADR-031 |

> ★ Insight:**"零 Stub / 全部实现" ≠ "已装配"**。原 9 个冻结孤岛已经 P0-P3 偿还批次全部转为 feature 接线可达(棘轮 frozen=0),单测与 E2E 全绿、代码完整——但默认二进制当时仍不含这 9 个 crate([GATED] 口径),这是"实现完成度"与"装配可达性"两个正交维度。ADR-160 用棘轮把这一差异显式化,避免文档把"写了"误报成"上线了"。**GATED 注记同步(2026-10-25)**:上述"9 个"为 41-member 时点读数;`mas-sched` 已于 2026-10-12 经 ADR-211 §7.1 翻生产边(组合根 `spawn_agent()` claim 准入,`chimera-cli/Cargo.toml` 非 optional),不再属 feature 门控——GATED 现值 8,以 `check_crate_reachability.sh` 现取为准。另:架构减法批次(v2.29.0-omega 在途)物理删除 `auto-dpo`(零生产消费者)与 `model-router`(ADR-172 退役,入边仅孤岛+dev-dep),members 43 → 41。
>
> 已偿还/处置(自本表移除):**ADR-211 §7.1(2026-10-12,mas-sched 接线)**:`mas-sched`(chimera-cli 生产边 L10→L9 转正,组合根 `spawn_agent()` delegate 前 claim 准入,`chimera-cli/Cargo.toml` 非 optional,dep_edge_freeze.txt:185 ★2026-10-12 CONNECTED 留痕,开关为运行期 env `CHIMERA_SCHED_CLAIM` 非 feature);**M13 2026-09-17(decb-scc 重路由)**:`decb-governor`(efficiency-monitor 生产边 L9→L8 转正,RuntimeAuditor 第 6 维 budget_discipline 消费 get_stats,experience_loop 组合根装配共享实例)、`scc-cache`(chimera-cli 组合根生产边 L10→L3 转正,ADR-161 路径①,doctor 第 9 探针 scc_cache 消费 stats());**M12 2026-09-16(wave 3c,ADR-185)**:`gea-activator`(chimera-mas 生产边 L9→L9 转正,gea_bridge 桥接闭环)、`gqep-executor`(chimera-cli 生产边 L10→L7 转正,doctor 并行 gather)、`qeep-protocol`(gqep 传递转正,ADR-048 例外收编);**M10 2026-09-16**:`acb-governor`(退役删除,见 §3.8 退役注记)、`lsct-tiering`(cmt-tiering 生产边转正)。历史快照见 git 历史与 freeze 文件 REMOVED 注记。

#### 冻结孤岛(生产图不可达,已在 `scripts/crate_reachability_freeze.txt` 登记)

> **口径**:上表是 **feature 门控(GATED)** 面;本表是**冻结孤岛**面 —— 二者不同:门控 crate 仍被消费方以 `optional = true` + cargo feature 声明,孤岛则在 `chimera-cli` 默认生产依赖图中**完全不可达**。上方「口径」行写的「0 冻结孤岛」是 2026-10-25 时点读数,**不改写历史行**;现势计数一律以 `scripts/check_crate_reachability.sh` 实时输出为准(该脚本同时自报 `reachable` / `frozen` / `new_gaps`)。登记 = 承认「可见技术债」,不阻塞合并;**未登记**的新不可达 crate 会让该脚本非零退出(ADR-160 路径 ③)。

| 冻结孤岛 crate | 层 | 说明 | 依据 |
| -------------- | --- | ---- | ---- |
| `nmc-encoder` | L2 | **W-V7 P4 依赖倒置的刻意后果**(2026-12-10):`repo-wiki` 的 `WikiGenerator` 由 L2 具体编码器倒置为 L0 `TextEmbeddingPort`,`with_text_encoder` 移除、`nmc-encoder` 降级为 `[dev-dependencies]` ⇒ 该 crate 不再被 L5 生产消费。**能力并未消失**:① `repo-wiki` dev 面(`generator.rs` 的 `#[cfg(test)]` 端口适配器)仍真实使用;② `mtpe-executor` 的 optional / GATED 路径仍声明该边;③ 任何 L10/L9 宿主 crate 都可自行实现 `TextEmbeddingPort` 把它接回生产图,届时按 shrink-only 规则**删除该冻结行** | ADR-362 |

***

### 3.11a L2 工具执行面（Round-2 统一内核收口，ADR-325/326/327；2026-11-19）

> W-H/W7 批次（ADR-325 伞）收口后的工具执行面权威快照。历史演进见 `docs/reports/l2-tool-plane-refactor-plan-2026-11-17.md`（Round-1，本地）与 `ADR-325`（Round-2 伞）。

| 面 | 权威载体 | 状态 |
|---|---|---|
| **调度内核（唯一）** | gqep `toolplan_runner.rs::dispatch_kernel`（依赖就绪派发 + 写屏障独占 + 单点提交） | ✅ W-U1/ADR-326：`run`(软截止+拓扑终端聚合) 与 `run_with`(硬契约+terminals 字典) 为薄包装；legacy 分层屏障 = `run_legacy_segmented` 逃生门（`CHIMERA_PLAN_KERNEL=legacy`，一版本窗） |
| **typed 终点** | L0 `tool_result.rs`(ToolExecResult/ToolExecStatus 8 变体 + `From<DispatchError>`) | ✅ W4b：PlanRunner 双消费点 + InProc typed 桥接 + 四环/RuntimeExecutor/ExecPolicy/装饰器链全 typed；`execute/execute_node` deprecated 一版本窗 |
| **批准入** | L0 `tool_admission.rs`(BatchPlan/BatchPolicy/BatchReport 四段守恒) | ✅ W-U2：tool_loop dispatch 消费（turn 层额度载体；三层额度=BatchPolicy/scheduler 双 Semaphore/PlanGuards，禁第四层） |
| **副作用真值源** | L0 `tool_effects.rs`(三级/四级 resolver) | ✅ W3b/W-S：PlanRunner+LLM 面(双格式归一)+streaming 注入面三消费点全接（机械守卫 G-170） |
| **MCP 真执行** | `tool_plane/unified_adapter.rs`(六职责) | ✅ Round-1 W2；typed 链端到端（mcp_unified_execution 三契约） |
| **hook 审计链** | L10 `tool_plane/hooked_provider.rs`(HookedToolProvider/HookChain) | ✅ W-H/ADR-327：`hooks` feature 门控默认 off；Pre 拒否 fail-closed/基建故障放行/Post fire-and-forget；计数 `hook_audit_stats()` |
| **max_concurrency** | `tool_plane/scheduler.rs`(lane+provider 双 Semaphore) | ✅ W5a 治理翻转（min(config, descriptor)） |
| **机械守卫** | G-169(tool_name parity)/G-170(resolver wiring)/G-171(hook wiring) | ✅ W7 新门（tool-plane 组，纯文本校验零编译） |

> 已退役面：legacy 分层屏障（W-U1 后仅逃生门可达）；2PC 模拟面（Round-1 W2 deprecated，`McpToolExecutor` 零生产装配）；`from_legacy_err` 前缀解析脚手架（typed 全覆盖后随下一版本窗退役）。2PC feature 门化**否决**（ADR-325 D7 实施期改判：superposition 生产化后 quantum 非纯死面）。

***

### 3.12 已物理删除的 crate（唯一登记处；其他文档一律引用本节，勿各自复述）

> 2026-09-22 由文档审计批次建立。判据：`git log --diff-filter=D --name-only -- 'crates/*/Cargo.toml'`
> 穷举得 **恰好 5 个**（下表），并以 `[ -d crates/<name> ]` 复核"目录确实不在盘"。
> **2026-10-14 回灌**：本表原记 3 个，那是 2026-09-22 建节时的穷举结果。`lsct-tiering`（`bd3b10a`）与
> `router-traits`（`1ead632`）于 **2026-09-28**（ADR-193 批次一/批次二）被删，晚于建节 6 天，触发器 T1/T6
> 未回灌本节 ⇒ 判据原样复跑现得 5。已补录下表两行；判据不变，**每次 crate 删除须重跑判据并回灌本节**。
> ⚠ **本节的存在理由**：`从零搭建完全指南` / `从零搭建终极文档_v3` / `模块级系统性优化分析报告`
> 这三份"如何搭/如何优化"主参考里仍有大量指向下列 crate 的落点与代码示例，
> 新开发者照做会打开不存在的目录。**引用某 crate 前，先 `ls crates/` 或查 `Cargo.toml` members。**

| 已删 crate | 删除提交 | 依据 | 原能力的现存载体（已核实） |
|---|---|---|---|
| `acb-governor`（L8 ACB 能力预算治理器） | `697b6c2`（2026-09-16） | ADR-182（生产孤岛退役执行，十步删除清单） | 预算/成本治理落在 `decb-governor`（其 `src/config.rs:12`/`:69` 仍按 CACR 美分单位对齐成本参数） |
| `model-router`（L1 CACR 成本感知模型路由） | `38c72e6`（2026-09-20，架构减法批次 A+B） | 同上批次 | 渠道亲和/成本面落在 `mca-gateway`（`src/adapters.rs`、`src/capability.rs`、`src/cost_guard.rs`）；类型契约落在 `nexus-contracts-mca/src/mca/affinity.rs`（`ProviderId:68` / `CacheSupport:162` 等） |
| `auto-dpo`（L5 DPO 偏好数据生成与优化） | `38c72e6`（同上） | 同上批次 | **无 1:1 继承者**。仅事件契约留存：`DpoPairGenerated`（`crates/nexus-events/src/types/`、定级 `crates/nexus-events/src/registry.rs`），其构造点在 `crates/*/src` **零命中**（仅 `event-bus/tests/filtered_subscriber_test.rs:577` 与 TUI 覆盖测试构造）⇒ 该事件属"已定义未接线"，勿当作可用链路 |
| `router-traits`（L6 路由纯 trait 抽象层） | `1ead632`（2026-09-28，ADR-193 批次一，41→40） | 过早抽象（YAGNI）：长期只有唯一实现、无第二 provider 落地，独立 crate 无收益却增依赖面与可达性维护成本 | **无载体——trait 面随 crate 整体删除**。其 `RouterConfig`/`RouterId`/`SparseMaskProvider`/`SparseMaskError` 在 `crates/**/*.rs` 实测 **0 命中**（唯一 `RouterConfig` 子串命中是无关的 `nexus-core::ModelRouterConfig`）；唯一实现块 `impl SparseMaskProvider for OmniSparseCoordinator` 随提交自 `crates/osa-coordinator/src/lib.rs` 一并移除（−38 行）。掩码能力面仍由 L0 `nexus-contracts` 的 `SparseMask<T>`（`src/sparse/masks.rs:53`）与 `OmniSparseMasks` 承载，**未受影响** |
| `lsct-tiering`（L3 分层调度） | `bd3b10a`（2026-09-28，ADR-193 批次二，40→39）；**载体再退场 `0ebd2bd0`（2026-11-20，ADR-328 W2-1/W2-2）** | **整 crate 并入 `cmt-tiering`**（2026-09-28，能力未删，属载体搬迁）→ **LSCT 能力面随 ADR-328 整体退场**（生产消费者实测为 0，删除不丢功能） | **无现存载体**（2026-11-20 更新，原「整并后能力未删」的表述已失效）：`crates/cmt-tiering/src/lsct/` 整目录与 `lsct_policy.rs` 已随 W2-1/W2-2 删除，LSCT 的协调器 / 配置 / 错误 / 晋升器 / 降级器五类实体随面退场（不复述已删符号名，避免在表格行内形成对已不存在符号的主张）。裁决与退场清单见 `docs/architecture/ADR-328-l3-storage-refactor-and-io-scheduling.md` D2/DP-1 与 D6c；`cmt-tiering` 的存活面见 §3 的 cmt-tiering 条目 |

> 连带后果与治理缺口（集中登记以免遗漏）：
> ① **层图夹具曾借用生产名**（已修）：`model-router`/`auto-dpo` 的层号条目曾为 mock 夹具保留，使已删 crate 钉在层图里；
>    B0-6（2026-09-20）已出表并改借现存 crate，见 `scripts/check_dependency_rules.sh:105`（出表说明）与 `:213`（GAP-B 夹具改借）。
> ② `docs/governance/RK-P_risk_register.md` 的 RK-P22 权威出处 `model-router/src/provider_drift.rs:13` 已改标"待重定位"；
> ③ `docs/superpowers/plans/2026-08-01-p1-4-*` 的落点全指 `auto-dpo`/`model-router`，其"已完成"横幅已加"产物不在当前代码库"注记；
> ④ **★ 治理缺口（待实现）：ADR-172 的否决被实施推翻，但无 superseding ADR。**
>    ADR-172 决策 1（`docs/architecture/ADR-172-…-llm-channel.md:23`）明文"**不删除 crate**（保留其契约源码与孤岛 E2E）"，
>    而 v2.29 批次 A（`38c72e6`）将其与 `auto-dpo` **物理删除**；该 ADR 自身在 `:30-33` 已注记此现状并写明
>    "截至本注记，没有任何 ADR 记录本项否决被推翻"⇒ **决策记录与其执行结果不一致，且缺口无人补录**。
>    处置选项（须治理侧择一，本审计不代作决定）：补一份 ADR 宣布 ADR-172 决策 1 被 superseded，或在 ADR-172 追加"已执行删除"终裁段。
>    **【2026-11-30 订正（L5 W-V1 终验对账）：本缺口已于 2026-10-07 闭合】**——ADR-172 文末「附：退役执行追认与 supersedes 决议（2026-10-07 追加）」（`ADR-172-model-router-retirement-and-llm-channel.md:53-59`）已补齐 model-router 删除的 supersedes 声明与 auto-dpo 退役追认，并声明 `adr_index.md` 顶部「待实现」随之闭合；本附注④「缺口无人补录」表述自此过期，保留作历史痕迹。实证：追认决议 2 明文 auto-dpo「自本注记起获得正式退役记录」，追认决议 3 明文「`adr_index.md` 顶部注记的『待实现：补一份 ADR 或追加 supersedes 决议』随之闭合」。
> ⑤ **措辞偏差（2026-10-14 实测，勿据 ADR-193 该句去使用方找 trait）**：ADR-193 批次一称 `router-traits` 的
>    "trait/类型下沉至实际使用方"，但 `git show --stat 1ead632` 为 **332 删 / 11 增**且无接收方文件，
>    上表四个符号在 `crates/**/*.rs` 全库 0 命中 ⇒ 实际处置是**随抽象层一并删除**（无消费者即无下沉对象）。

---

## 4. 核心领域类型

> 权威源: L0 `nexus-contracts` —— `UserIntent`/`Quest`/`Checkpoint` 见 `crates/nexus-contracts-core/src/core_domain/domain.rs`，`OmniSparseMasks` 见 `crates/nexus-contracts-sparse/src/sparse/omni_masks.rs`（B4d/ADR-311：`nexus-core/src/types.rs` 汇聚点已退役，2026-11-16 R7-docs 改指 L0）

### 4.1 UserIntent — 用户意图

```rust
pub struct UserIntent {
    pub intent_id: String,           // UUIDv7
    pub raw_text: String,            // 用户输入原始文本
    pub multimodal_inputs: Vec<MultimodalInput>,
    pub risk_level: u8,              // 0-100 风险等级
}
```

**风险等级语义**:

* 0-30: 低风险，只读操作

* 31-70: 中风险，有副作用但可控

* 71-100: 高风险，需Parliament审议

### 4.2 Quest — 长期任务

```rust
pub struct Quest {
    pub quest_id: String,            // UUIDv7
    pub title: String,               // 人类可读标题
    pub tasks: Vec<Task>,            // DAG任务列表
    pub thinking_mode: ThinkingMode, // Fast/Standard/Deep
    pub checkpoint_id: Option<String>,
}
```

### 4.3 Task — 任务节点

```rust
pub struct Task {
    pub task_id: String,
    pub description: String,
    pub status: TaskStatus,          // Pending/Running/Completed/Failed
    pub dependencies: Vec<String>,   // 前置Task ID(DAG)
}
```

### 4.4 Checkpoint — 检查点

```rust
pub struct Checkpoint {
    pub quest_id: String,
    pub checkpoint_id: String,
    pub memory_snapshot_hash: String, // SHA-256 hex
    pub serialized_state: Vec<u8>,    // MessagePack序列化
    pub created_at: DateTime<Utc>,
}
```

**WHY MessagePack而非直接存Quest**: 支持版本演进，字段增减不破坏旧检查点。

### 4.5 CLV — 上下文潜在向量

```rust
pub struct CLV(Array1<f32>);  // 固定512维
```

**关键方法**:

* `CLV::zero()` → 零向量

* `CLV::from_vec(v: Vec<f32>)` → Result\<CLV, NexusError>

* `CLV::basis(index: usize)` → Option\<CLV>（one-hot 基向量 e(index);越界返回 None 而非 panic）

* `CLV::cosine_similarity(&self, other: &CLV)` → f32

* `cosine_similarity_slices(a: &[f32], b: &[f32])` → f32（**定义位于 L0** `nexus_contracts::util`，L1 以 `pub use` 重导出，`use nexus_core::cosine_similarity_slices` 路径不变）

**数值边界（统一 fail-safe：恒不返回 NaN）**: 零向量任一侧、以及分量溢出导致归一化结果非有限时，均返回 0.0 而非 NaN；`f32::clamp` 对 NaN 会原样放行，故溢出必须显式降级，否则 NaN 会泄进下游 Top-K 排序使顺序不确定。不等长输入取 `min(len)` 计算，不 panic。

### 4.6 ThinkingMode — TTG三级思考模式

```rust
pub enum ThinkingMode {
    Fast,     // 简单任务，低延迟
    Standard, // 常规任务，平衡
    Deep,     // 复杂任务，高深度
}
```

***

## 5. 事件系统

> 权威源: [event-bus/src/types.rs](file:///d:/Chimera%20CLI/crates/event-bus/src/types.rs)

### 5.1 双通道架构

| 通道 | 适用事件 | 实现 | 语义 |
| ------------- | ---------- | ------------------------------ | ------------ |
| **broadcast** | Normal事件 | `tokio::sync::broadcast` | 发布-订阅，可被背压丢弃 |
| **mpsc** | Critical事件 | `Vec<UnboundedSender>` fan-out | 点对点，确保送达 |

### 5.2 EventMetadata — 事件元数据

```rust
pub struct EventMetadata {
    pub event_id: Uuid,           // UUIDv7(时间有序)
    pub timestamp: DateTime<Utc>,
    pub source: String,           // 发布者crate名
}
```

### 5.3 EventSeverity — 事件严重级别

```rust
pub enum EventSeverity {
    Normal,    // 可被背压丢弃
    Critical,  // 不可丢弃，走mpsc
}
```

### 5.4 Critical事件清单(必须走mpsc)

> **双清单口径(2026-10-28 代码级复算,规模以代码常量为唯一事实源、勿抄数字)**:本表覆盖 **`severity()=Critical` 事件(共 22 个 = 18 mpsc 旁路 + 4 broadcast-only)**；
> ⚠ 本节数字是**快照**，且**已在同一天连改两次**：C-135 先把误写的 20/16 校正为 21/17（补上漏记的 `ShadowBreakerTripped`），C-64b 又把 `SandboxViolation`（沙箱拦截）由 Normal 升为 Critical ⇒ **22 = 18 + 4**。两处常量（`CRITICAL_TOTAL` / `CRITICAL_MPSC_VARIANTS`）与 `LANE_FORBIDDEN_SHARD` 已同批对齐。
> 权威源为 `crates/event-bus/src/registry.rs` 的 `define_event_registry!` 注册表 severity 列(单点展开生成,types.rs 保留 enum 本体,勿引行号)。
> **mpsc 旁路清单为 severity-Critical 的子集(17 个,`bus.rs::is_critical_mpsc_event()` matches 臂唯一事实源,规模常量 `CRITICAL_MPSC_VARIANTS`=17)**:含 `SkepticVeto/RedTeamAudit/BudgetExceeded/AgentTaskFailed/AsaIntervention/AffinityQuotaExhausted/R2FreezeViolation/R2FreezeRollbackFailed/FormalViolation/VetoOverridden/R1ShadowRollbackFailed/StopRulingIssued/FormalVerificationFailed/CertifyIssued/FailureRegistered/ShadowBreakerTripped/SandboxViolation`（`ShadowBreakerTripped` 由 C-13/M09 于 2026-10-25 升入、`SandboxViolation` 由 C-64b 于 2026-10-28 升入；`ErrorSignatureMatched` 由第三波 U3 于 2026-11-22 经用户授权六锁删除——ADR-329 先例）。
> **broadcast-only 注记**:`CheckpointSaved/ConsensusReached/SlowConsumerDropped/OrphanCallDetected` 4 个为 severity-Critical 但**不进 mpsc 旁路**(记忆/协商/慢消费者/孤儿检测语义,依赖 broadcast 重订阅恢复;总规模常量 `CRITICAL_TOTAL`=22)。历史:`VetoOverridden`/`R1ShadowRollbackFailed` 于 Phase 10 W5 补入旁路;`FormalVerificationFailed` 曾按 ADR-159 被当作 `GsoeError` 变体剔除,复证 types.rs 有其枚举变体且已定级 Critical 后纳入旁路;v2.3 Certify 体系补入 `CertifyIssued`/`FailureRegistered`(旧文档值 14 由此到 16)。
>   **v2.10.0-omega 时点(历史)**:Critical 事件清单彼时保持 13 不变;新增 3 个
>   **Normal 级**观测事件(`DebateCompleted` / `DelegationCompleted` /
>   `ParliamentStrategyCapChanged`),专门为 L8 协调度量接线闭环服务,不污染
>   Critical 旁路通道语义(回归面最小化)。v2.11.0-omega 时点:
>   `DebateCompleted` 追加 `#[serde(default)]` 的 divergence/abstention\_rate/
>   consensus\_margin Option 字段(零破坏,见 ADR-064 M2 多维共识质量)。
>   **v2.13.0-omega (MCA M0) 时点**:新增 `AffinityQuotaExhausted` Critical 事件,总数 13 → 14(其后演进至现 16/20,以常量为准)。

| 事件 | 原因 | 新增来源 |
| ------------------------ | --------------------------------------------- | --------------------- |
| `CheckpointSaved` | 丢失将导致Quest无法恢复 | Week 2 |
| `ConsensusReached` | 议会共识必须送达,丢失导致执行不一致 | Week 2 |
| `SlowConsumerDropped` | 慢消费者被丢弃必须通知,丢失导致订阅方状态漂移 | Week 4 |
| `OrphanCallDetected` | 孤儿调用检测(对应 Claude Code 尸检 5.4% 孤儿调用教训) | Week 4 |
| `SkepticVeto` | 安全否决必须送达,丢失导致高风险操作继续执行 | Week 5 |
| `VetoOverridden` | 否决覆盖审计不可丢失,丢失导致覆盖行为不可追溯 | P1-3 |
| `RedTeamAudit` | 红队审计结果必须送达,丢失导致安全机制失效 | Week 5 |
| `BudgetExceeded` | 预算超限必须触发治理,丢失导致资源持续消耗至OOM | F-001 修复 |
| `AgentTaskFailed` | Agent任务失败影响Quest完整性,丢失导致失败无人响应 | ADR-026(v2.0.0) |
| `AsaIntervention` | ASA安全干预必须送达,丢失导致高风险操作继续执行 | P1-W2.1.4 |
| `R1ShadowRollbackFailed` | R1影子模式回滚失败,丢失导致退化策略持续生效 | P4-W16.2.2 |
| `R2FreezeViolation` | R2冻结违反等同安全事件(奖励黑客风险立即生效) | ADR-042 决策 4 |
| `R2FreezeRollbackFailed` | R2回滚失败意味着R2路径代码可能仍在生效 | ADR-042 决策 4 |
| `AffinityQuotaExhausted` | 厂商额度耗尽必须触发降级链切换,丢失导致请求持续打向死通道 | ADR-065 (MCA M0) |
| `FormalViolation` | 形式化验证违反,丢失导致契约违反无人审议、候选继续进入后续阶段 | P1-5 |
| `StopRulingIssued` | 停止裁决丢失导致 Quest 无界运行,必须保证投递到 quest-engine 取消路径 | Phase 10 W4 (v2.27.0) |
| `FormalVerificationFailed` | 验证器否决候选必须送达,丢失则违规候选继续进入后续阶段(与 FormalViolation 同语义) | L4 深度优化 P1-1(复证纳入旁路) |
| `CertifyIssued` | 认证签发事件必达(v2.3 Certify 体系 b.1) | v2.3(b.1) |
| `FailureRegistered` | 失败登记事件必达(v2.3 FailureRegistry b.4) | v2.3(b.4) |

> **🔴 红线**:
>
> * `BudgetExceeded.severity()` 必须返回 `Critical`(F-001 修复,Hard Constraint 第 10 条)
>
> * `AgentTaskFailed.severity()` 必须返回 `Critical`(ADR-026,§6.2 红线)
>
> * `R2FreezeViolation` / `R2FreezeRollbackFailed` 必须返回 `Critical`(ADR-042 决策 4)
>
> * `StopRulingIssued` 必须返回 `Critical`(Phase 10 §16.4,ADR-085 双清单对齐;原同列的 `ErrorSignatureMatched` 已由第三波 U3 授权删除)
>
> - 权威源:`NexusEvent::severity()` 方法(`registry.rs` `define_event_registry!` 注册表展开生成,types.rs 保留 enum 本体,`event_types.rs` 镜像已按 ADR-160 退役),通过无通配符 `match`(fail-closed)确保新增 Critical 事件必须同步注册表

### 5.5 核心事件变体(部分)

| 事件 | 发布方→订阅方 | 载荷关键字段 |
| ----------------------------------------------------- | ------------------------------------ | ----------------------------------------------------------------------------------------------------------------------- |
| `UserIntentEncoded` | L10→L9 | intent\_id, raw\_text, risk\_level |
| `QuestCreated` | L9→L8 | quest\_id, title, task\_count |
| `ThinkingModeSwitched` | L9→L8 | quest\_id, from\_mode, to\_mode, reason |
| `CheckpointSaved` \[Critical] | L9→存储 | quest\_id, checkpoint\_id, hash |
| `OmniSparseMasksComputed` | L6→L2/L3 | masks(五维度) |
| `ConsensusReached` \[Critical] | L8→L5 | proposal\_id, outcome |
| `BudgetExceeded` \[Critical] | L8→全系统 | budget\_type, current, limit |
| `SkepticVeto` \[Critical] | L8→L4 | proposal\_id, veto\_reason |
| `RedTeamAudit` \[Critical] | L4→L8 | audit\_result, vulnerabilities |
| `AgentTaskFailed` \[Critical] | L9→L8/L4 | agent\_id, task\_id, error |
| `AuditLogged` \[Normal] | L4→观测面 | audit\_hash, severity（`seccore/src/audit.rs:423` 在 Merkle 链追加成功后发布;定级 `registry.rs:151`） |
| `MemoryMetricsReported` | L2→L9 | tier\_stats, hit\_rate |
| `RouterStatsReported` \[Normal] | （**生产侧无发布方**）→L6/L10 | kvbsr/sesa/faae\_stats(hit\_rate, p50/p95/p99 latency)；消费方 `osa-coordinator/src/six_dimension.rs:133` + `chimera-tui/src/data/sync.rs:617`，定级 `registry.rs:227`；全库 4 处构造点**全在测试态**（`chimera-tui/src/data/mod.rs:708`、`osa-coordinator/src/six_dimension.rs:383`、`event-bus/tests/variant_count_test.rs:548`、`osa-coordinator/tests/six_dimension_test.rs:196,208`）⇒ 无任何生产发布方 |
| `QuestCompleted` | L9→L10 | quest\_id, status(Completed/Failed/Cancelled) |
| **`DebateCompleted`** \[v2.10.0+ Normal] | L8→L9/efficiency-monitor | debate\_id, weighted\_approval\_rate, participation\_rate, latency\_ms, divergence, abstention\_rate, consensus\_margin |
| **`DelegationCompleted`** \[v2.10.0+ Normal] | L9 chimera-mas→L9/efficiency-monitor | batch\_id, agent\_count, total\_overhead\_ms, quest\_id |
| **`ParliamentStrategyCapChanged`** \[v2.10.0+ Normal] | L8→efficiency-monitor | from\_cap, to\_cap, reason, ratio\_at\_change |

### 5.6 Phase 10 §16 跨层协同闭环新增事件(v2.27.0-omega 已收编)

> **状态声明 (2026-08-20 收编)**:以下 8 个变体为 **Phase 10 §16 跨层协同闭环审计修复**(对应
> `docs/reports/phase10-cross-layer-closure-report.md` W1-W7)的**正式发布新增**,随 **v2.27.0-omega**
> (2026-08-19 发布)已提交并**收编入权威口径**。§5.6 从"在途提示"转为"发布记录"，8 个事件已并入权威基线,
> `check_doc_consistency.ps1` 的 \[GAP-F2] 随收编自然消除。
> **变体总数不在此登记**：唯一权威取法为枚举 `crates/event-bus/src/types.rs` + 基线 `scripts/doc_count_freeze.txt`,现取命令 `pwsh scripts/check_doc_consistency.ps1`(2026-10-11 实测 **152**;历史时点链:2026-08-20 收编 144 → 2026-09-21 测 146 → 152)。`event_types.rs` 镜像已按 ADR-160 退役。

| 事件 | 域归属 | 发布方→订阅方 | 载荷关键字段 | Wave |
| ----------------------------------- | --------------- | --------------------------------------------------------------------------------------------- | ------------------------------------------------------ | ---- |
| `StopRulingIssued` \[Critical] | L9 Quest 停止姿态 | `quest-engine/runtime.rs`（经注入的 `StopPolicyPort` 裁决）→`quest-engine/control.rs`(cancel\_quest) | quest\_id, reason, payload | W4 |
| `VariantApproved` | L5 GSOE 变体批准 | 当前无生产发布点（合成路径已移除，待 L5 真实基线与独立 ADR 接线） | variant\_id, approval | — |
| `ParentSelected` | L9 终局父本 | `quest-engine/runtime.rs`（仅 `ExperienceCardSource` 注入真实经验卡时发布）→`gsoe-evolution/operators/variant_subscriber.rs`(register\_visit 同步 UCB) | parent\_id, child | W4 |
| `TokenLedgerRecorded` | L1 token 账本 | token\_ledger 记录路径→L3 持久化 | ledger\_id, delta | W4 |
| `AssessmentUpdated` | L9 自我评估 | RuntimeAuditor 周期报告(组合根装配)→L9 策略调整 | assessment, score | W4 |
| `BusThroughputReported` | L1 EventBus 吞吐量 | `event-bus/bus.rs::spawn_throughput_reporter`→订阅器 | published\_total, rate | W6 |
| `SecurityInterceptionReported` | L4 沙箱拦截率 | `seccore/interception_stats.rs` + `sandbox.rs::spawn_interception_reporter`→订阅器 | total\_requests, blocked\_requests, interception\_rate | W6 |

> **诚实数据原则 (v4.0 预留)**:~~`ErrorSignatureMatched` 的消费端~~(该变体已随第三波 U3 授权删除)、L10 用户满意度、L4 误拦截率、
> RLTrajectory 下游训练消费均无真实数据源,**禁止实施伪造采集**,仅在真实通道上线后激活
> (见 `phase10-cross-layer-closure-report.md` §三)。

### 5.7 审计遗留修复接线登记(fix-audit-followup,2026-08-28)

> **来源**:docs/reports/audit-followup/(WS-1\~WS-5)。变更均为"接线/门禁/定稿"，**该批次未新增变体**（其时总数 145；现测总数见 §5.6 状态声明——一律以 `types.rs` 枚举与 `check_doc_drift.sh` 自报为准，不在本行登记）。

| 类别 | 项 | 处置 |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| B1 旁路生产者补齐 | `R2FreezeRollbackFailed`(Critical 旁路成员,此前 0 生产发布) | auto-dpo `freeze_guard::attempt_rollback_with_guard` 回滚失败真实发布(metadata.source="auto-dpo:freeze\_guard");不触碰 R2 冻结关键词 |
| 幽灵事件接线 13 | `McpMessageReceived`(mcp-mesh)/`DecayMetricsReported`(decay-engine)/`ChtcAdapterStatus`(chtc-bridge)/`ClvSnapshotReported`(nexus-core CLV)/`BudgetMetricsUpdated`(decb-governor) | 有 TUI 专用面板的 5 个补真实生产者(字段照 §5.2 定义,severity=Normal) |
| 幽灵事件接线 13(续) | `EvolutionTriggered`(gsoe)/`AuditLogged`(seccore Merkle)/`R1ShadowRegressionDetected`+`R1ShadowPromotionReady`(chimera-mas shadow)/`AffinityUnknownField`(repo-wiki)/`CacheAffinityApplied`(scc-cache)/`ContextBudgetAllocated`(chimera-mas INV-7)/`ActivationThresholdAdjusted`(gea-activator) | 语义点真实发布 + 单测断言投递 |
| 幽灵事件预留 1 | `BenchmarkMetricsCollected` | **无自然发布流**(efficiency-monitor 仅 Prometheus 采样,efficiency 无 7 字段基准快照)→ 正式登记 **预留(未接线,禁删)** |
| Critical 清单定稿 | `FormalVerificationFailed` | 确认为 **`GsoeError`** **变体**(gsoe-evolution/src/error.rs:98),**非 NexusEvent**;**从 Critical 事件文档清单剔除并加注**(旁路口径 13 不变,无新增事件面) |
| C1 红线 #8 | `xts_top_k`(nexus-contracts/util) | 替换 7 站 8 处 `sort_by` 调用点(O(n),select\_nth\_unstable\_by) |
| E1 门禁 | `check_perf_redlines.ps1` Part 3 | 全量 bench 三态登记(gated/registered/dev-only),unknown=0 门禁 |

### 5.8 FormalVerificationFailed 定稿注记(2026-08-28)

审计(维度2)确认:`FormalVerificationFailed` 在代码库中是 **`GsoeError`** **的错误变体**(gsoe-evolution/src/error.rs:98,
由 aegis/critic 返回),**不是** `NexusEvent`。此前规则文档/红线 §5 将其列为 Critical 事件属"规格名 vs 实现名"漂移。
**定稿决定**:不新增虚假事件面——从 Critical 事件清单删除该称谓;若未来需要其走事件总线,须重新立项新增
NexusEvent 变体并注册 mpsc 旁路(禁止为对齐文档而伪造发布)。既有 Critical 旁路成员清单(`is_critical_mpsc_event`,**现 14 个,`bus.rs:48 CRITICAL_MPSC_VARIANTS = 14` 计数守护**)不受影响。
> ⚠ **但本决策第 5 项的前提已被实现推翻**(2026-09-22 复证；2026-11-18 ADR-322 后路径更新):`crates/nexus-events/src/types/` 现有 `FormalVerificationFailed` 枚举变体,`crates/nexus-events/src/registry.rs` 将其定级 `Critical, Security`,并已列入 `crates/event-bus/src/bus/mod.rs` mpsc 旁路清单 ⇒ 它**同时**是 NexusEvent 与 GsoeError 变体(`gsoe-evolution/src/error.rs:98` 亦存在)。ADR-159 决策 5 需补 superseding 记录(见账本 §92 / 待裁决项 #20)。

### 5.9 微观重复收敛登记(第三轮冗余审计,2026-08-30)

> **来源**:`docs/reports/audit-redundancy/第三轮执行报告.md` + ADR-160"后续轮次进度"。
> **落点约定**:跨 crate 的**无副作用微观算法**(Top-K / 激活函数 / 分位数)一律收敛到 L0
> `nexus_contracts::util`,禁止在各 crate 再写本地副本;受 ADR-033 例外治理约束(见 §3.0)。

| 批次 | 收敛 | 结果 |
| -- | ---------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| A | `select_top_k_desc` ×3 | → `util::xts_top_k_by`(O(n));生产调用点归零,本地定义归零 |
| B | `sigmoid` ×2(字节级相同) | → `util::sigmoid`;`gea-activator` 新增 L9→L0 边(依赖铁律允许) |
| C | `percentile` ×14 | 分层:6 个 `tests/` 函数体 → `util::percentile_sorted<T: Copy>`;7 个 bench 按 ADR-159 决策 3 **冻结登记**(不删);`affinity_metrics.rs` 有意保留独立实现(O(n) 方法形态) |
| D | `cheap_index` 余弦分叉 | **诊断不改码**:6 维分叉(输入类型/不等长语义/NaN/零向量阈值/clamp/4.2× 性能)须独立 ADR + TDD |

**口径变更**:`percentile_sorted` 统一为 `round((n-1)·p)` 索引(原各站 `trunc(n·p)` 混用),索引差 ≤1 个样本;
已用 `--release -- --ignored` 实跑 16 项 p95 SLO 红线验证无回退。

> ⚠️ **测试方法学**:p95 红线测试全部标 `#[ignore]`,debug 模式 `cargo test` 会给出"ignored"的**假绿**;
> 唯一有效断言路径是 `cargo test --release -p <crate> -- --ignored`。

***

## 6. 依赖关系铁律

> 权威源: 本规则 §2.2

### 6.1 依赖方向

```
L(N) → L(N)   ✓ 同层互引允许
L(N) → L(N-1) ✓ 向下依赖允许
L(N) → L(0)    ✓ L0 Contracts 恒允许(ADR-033)
L(N) → L(N+1) ✗ 向上依赖禁止
L(N) ──event-bus── L(M)  ✓ 跨层通信只能走Event Bus
L(N) ──mcp-mesh─── L(M)  ✓ 跨进程通信只能走MCP Mesh
```

### 6.2 硬约束

1. **nexus-core最小依赖**: 不能直接import上层任何crate
2. **event-bus唯一跨层通道**: 所有状态变更必须通过事件类型广播
3. **违规必须拒绝**: 任何违反依赖方向的import必须被拒绝，除非有ADR记录特批
4. **dev-dependencies例外**: 测试代码可绕过生产依赖方向，但仅限`tests/`目录
5. **#!\[forbid(unsafe\_code)]**: 所有crate必须声明，crate级属性，不传播到依赖

### 6.3 已修正的历史违规(通过Event Bus)

| 违规编号 | 原违规路径 | 修正方式 | 事件类型 |
| ----- | ---------------------------- | ---- | ------------------------- |
| V1 | OSA→HCW 向上依赖 | 事件通知 | `OmniSparseMasksComputed` |
| V2 | MLC→efficiency-monitor 跨层 | 事件通知 | `MemoryMetricsReported` |
| V3/V4 | Parliament→GSOE/AutoDPO 向上依赖 | 事件通知 | `ConsensusReached` |

***

## 7. 端到端数据流

```
用户输入
  ↓
[NMC Encoder] (L2) ─── 多模态编码 ───→ CLV (512维)
  ↓ UserIntentEncoded
[Quest Engine] (L9) ─── DAG分解 + TTG ───→ Quest + Tasks
  ↓ QuestCreated
[Parliament] (L8) ─── 多角色辩论 + 投票 ───→ 审议结果
  ↓ ConsensusReached / SkepticVeto
[OSA Coordinator] (L6) ─── 五维稀疏掩码 ───→ OmniSparseMasks
  ↓ OmniSparseMasksComputed
[HCW/MLC/CMT] (L2/L3) ─── 稀疏加载 ───→ 上下文/记忆/能力
  ↓
[KVBSR/FaaE/SESA] (L6) ─── 语义路由 ───→ 选中专家/能力
  ↓ ModelRouteSelected
[GEA Activator] (L9) ─── 门控激活 ───→ 激活门控信号
  ↓
[PVL Layer] (L7) ─── 并行流式生成验证 ───→ 候选输出
  ↓
[GQEP Executor] (L7) ─── 聚集执行 + QEEP保证 ───→ 结果
  ↓
[MTPE/SSRA] (L7) ─── 预测加速/策略融合 ───→ 最终输出
  ↓
[SecCore] (L4) ─── 沙箱执行 + 审计 ───→ 执行结果
  ↓
[RepoWiki/GSOE/AutoDPO] (L5) ─── 知识沉淀/进化/DPO ───→ 学习更新
  ↓ QuestCompleted / CheckpointSaved
[Event Bus] (L1) ─── 广播状态变更 ───→ 全系统
  ↓
[Chimera TUI] (L10) ─── 14面板实时展示 ───→ 用户
```

***

## 8. 关键设计模式

### 8.1 枚举分发(Enum Dispatch)优先于Trait Object

**WHY**: 避免Box<dyn Trait>的动态分发开销与vtable复杂度，编译期可穷举match。

**示例**: chtc-bridge的`IdeAdapter`是enum而非trait object：

```rust
pub enum IdeAdapter {
    VSCode(VSCodeAdapter),
    Vim(VimAdapter),
    Emacs(EmacsAdapter),
    IntelliJ(IntelliJAdapter),
    Zed(ZedAdapter),
}
```

**例外**: chimera-tui的`TuiDataSource`因CLI入口实例化便利性使用trait object。

### 8.2 Arc零拷贝共享

异步任务间共享只读数据使用`Arc::clone(&x)`(增量引用计数)，而非`Arc::new(self.x.clone())`(创建独立副本)。

### 8.3 双通道事件投递

* Normal事件: `tokio::sync::broadcast`，支持多订阅者，可被背压丢弃

* Critical事件: `Vec<UnboundedSender>` fan-out mpsc，点对点确保送达

### 8.4 spawn\_blocking隔离阻塞I/O

所有rusqlite调用必须包装在`tokio::task::spawn_blocking`中，避免阻塞async runtime。

**示例模式** (repo-wiki/scc-cache 79处遵循):

```rust
let result = tokio::task::spawn_blocking(move || {
    conn.execute("INSERT INTO ...", params![])?;
    Ok::<_, rusqlite::Error>(())
}).await??;
```

### 8.5 id\_newtype! 宏统一ID类型

所有实体ID使用newtype模式，类型安全，防止不同ID类型混用。

### 8.6 Top-K用select\_nth\_unstable (O(n))

禁止使用`sort_by`(O(n log n))做Top-K选择，必须用`select_nth_unstable`。

### 8.7 FuturesUnordered并发收集

优于`join_all`，减少内存占用，支持流式结果处理。

### 8.8 publish\_blocking()同步发布

sync方法(audit/verify\_security/switch\_tier)使用`publish_blocking`；async方法使用`publish().await`配合作用域MutexGuard。

***

## 9. 工程红线与实战教训

### 9.1 原始六条尸检红线(Claude Code教训)

| 问题 | Claude Code教训 | 本项目红线 |
| ----- | ------------------- | --------------------------------------------- |
| 函数太大? | `print.ts` 3167行神函数 | **单函数 ≤200行，超过必须拆模块**（现状 2026-09-22 实测 **10 处超标** = 生产码 6 + 测试码 4；`scripts/audit_fnlen.py` 系报告型门（跑全仓 rc=0），CI 仅跑 smoke 自证工具牙口 ⇒ **本红线未被判定达标**，逐条清单与复现命令见 `docs/reports/DOC-AUDIT-FACTS_2026-09-20.md` §25） |
| 结果丢了? | 5.4%孤儿调用 | **所有异步操作必须有GQEP聚集/超时处理** |
| 裸奔? | 命令插值+auth跳过 | **所有外部调用经SecCore沙箱+Decay衰减** |
| 竞态? | void Promise无await | **所有async必须await或spawn管理** |
| 功能乱? | 44个未发布标志 | **禁止功能标志，用能力场自然进化替代** |
| 内存爆炸? | 1M Token暴力加载 | **必须经HCW分层+OSA稀疏化后再加载**(1M = 128K实际 + 8×稀疏压缩) |

### 9.2 Week 1-8 新增红线(违反即阻塞发布)

| 红线 | 教训来源 | 说明 |
| -------------------------------------- | ---------------------------- | -------------------------------------------------------------------------- |
| **禁止持锁.await** | faae-router 4 Critical | DashMap/Mutex写锁跨await导致死锁，必须快照→释放→await |
| **rusqlite必须spawn\_blocking** | repo-wiki/scc-cache 79处 | rusqlite非async，直接调用阻塞runtime |
| **broadcast先subscribe再spawn** | Week 6 SSRA + Week 7 4 crate | `bus.subscribe()`必须在`tokio::spawn()`之前同步调用，否则事件静默丢失 |
| **BudgetExceeded severity = Critical** | C2修复 | 禁止降级，必须返回`EventSeverity::Critical` |
| **Critical安全事件用mpsc** | efficiency-monitor | SkepticVeto/RedTeamAudit/AsaIntervention/BudgetExceeded必须用mpsc channel确保送达 |
| **sqlite-vec禁用** | ADR-005降级 | sqlite-vec 0.1.9 binding需unsafe，改用 nexus-compute HNSW（10K-100K entry scale） |
| **Top-K用select\_nth\_unstable** | 工程约定 | O(n)替代O(n log n) sort\_by |
| **f32禁止隐式转f64比较** | sesa-router教训 | `0.4f32 as f64`精度膨胀导致稀疏度误判，全程保持f32 |

### 9.3 async反模式清单

1. ❌ 持锁跨`.await` → ✅ 锁内取快照→释放锁→await快照
2. ❌ async中直接调用rusqlite → ✅ `spawn_blocking`包装
3. ❌ `spawn`之后再`subscribe` → ✅ subscribe在spawn之前同步调用
4. ❌ `with_event_bus` consume bus后subscribe → ✅ 构造器内部subscribe或subscribe后再传入
5. ❌ `Arc::new(self.chains.clone())`创建独立副本 → ✅ `Arc::clone(&self.chains)`共享引用
6. ❌ fire-and-forget spawn无JoinHandle管理 → ✅ 幂等操作可接受；关键路径必须管理JoinHandle
7. ❌ sync方法中直接调用async publish() → ✅ sync方法用`publish_blocking()`

***

## 10. 构建、测试与运行

### 10.1 环境设置

**Windows PowerShell (首次配置)**:

```powershell
$env:CARGO_HOME = 'D:\Chimera CLI\.toolchain\cargo'
$env:RUSTUP_HOME = 'D:\Chimera CLI\.toolchain\rustup'
$env:TMP = 'D:\Chimera CLI\tmp'
$env:TEMP = 'D:\Chimera CLI\tmp'
$env:PATH = "D:\Chimera CLI\.toolchain\cargo\bin;D:\msys64\mingw64\bin;$env:PATH"
```

或运行安装脚本自动配置:

```powershell
.\install.ps1 -SetupEnv
```

> **工具链已固化**: `.cargo/config.toml` 已入库（固化 linker=gcc / incremental=false / FTS5），日常开发无需手动设置 CARGO\_INCREMENTAL 或 linker。**`rust-toolchain.toml`** **刻意不入库**（全局单值配置会破坏跨平台 CI：MSVC 宿主展开为 MSVC、写死 GNU 三元组又令 Linux/macOS runner 失败）；GNU 工具链 channel 由 `install.ps1 -SetupEnv` 的项目本地 `rustup default stable-x86_64-pc-windows-gnu` 保证。; v2.21.0-omega (P9-T2) 新增 \[profile.test]: opt-level=0 + codegen-units=16 + debug=0 加速测试编译

### 10.2 常用构建命令

```powershell
# 快速类型检查(推荐日常使用)
cargo check --workspace

# 只检查单个crate
cargo check -p <crate-name>

# 完整构建
cargo build --workspace

# Release构建(体积优化，产物<50MB)
cargo build --workspace --release
```

### 10.3 测试命令

```powershell
# 全量测试(全部 crate 单元+集成+E2E(crate 数以 Cargo.toml members 为准),累计 passed 数以 docs/reports/ 最新回归报告为准(2026-09-02 时点全量重测,485 test target,出处 redundancy-R9-disposition_2026-09-02.md;此后架构减法批次需重测);演进 v2.27.0=10836 → v2.28.0=11522 → 11564 → 11587 → 11794(2026-09-17 M13 提交态实测终值,回写提交 d3840ba)→ 12389(2026-11-14 全量回归实测,出处 docs/reports/toolchain-r11-three-domain-execution-2026-11-14.md,570 targets / 2 failed 归属非本批);静态两尺 11232 strict / 11276 loose 与否证见 `docs/reports/DOC-AUDIT-FACTS_2026-09-20.md` §24;更早 PROBE P-1.3 基线 8455 见 PROBE 进度报告)
cargo test --workspace

# 单crate测试
cargo test -p <crate-name>

# 单测试用例
cargo test -p <crate-name> <test-name>

# 显示测试输出
cargo test --workspace -- --nocapture

# 压力测试(#[ignore]标记)
cargo test --workspace -- --ignored --nocapture

# Release模式压力测试(性能阈值测试必须release模式)
cargo test --workspace --release -- --ignored --nocapture
```

**已注册的E2E/安全/压测target**:

* `week5_event_flow`, `week6_setup`, `week6_main_flow`, `week6_security`

* `week7_setup`, `week7_main_flow`, `week7_security`, `week7_stress`

* `quest_lifecycle`, `full_integration`, `stress_test`, `week8_final_acceptance`

* `owasp_top10`

运行单独E2E:

```powershell
cargo test --test week8_final_acceptance
cargo test --test owasp_top10
```

#### 测试加速工具(P9-T2/P9-T3,2026-08-05)

| 工具 | 路径 | 说明 |
| ------------------ | ---------------------------------------------- | --------------------------------------------------------------------------------------------- |
| 三档 nextest profile | `.config/nextest.toml` | `ci-fast`(PR 快轨) / `default`(=full) / `stress`(nightly 压测,test-threads=2) |
| 等待缩放宏 | `nexus-contracts::test_scale::scaled_timeout!` | `CHIMERA_TEST_TIMEOUT_SCALE` 环境变量驱动,clamp \[0.01,1.0],缺省 1.0 与原行为等价;ADR-033 "纯类型+受控纯逻辑"口径下的受控例外之一(登记表 `lib.rs::ADR_033_EXCEPTION_MODULES`;旧口径"零逻辑"已于 2026-10-09 追加节订正) |
| 测试编译加速 | `.cargo/config.toml [profile.test]` | `opt-level=0` + `codegen-units=16` + `debug=0` + `[profile.test.build-override]`,冷全量编译 \~-75% |
| 基准采集脚本 | `scripts/bench_test_runtime.{sh,ps1}` | ci-fast/default/stress 三档分派 + JSON 报告解析 |
| 临时文件清理 | `scripts/clean_test_temp.ps1` | 清理 tmp/ 下 .tmp\* 残留(实测 47 目录) |

**实测**: ci-fast 档 wall time 12.94s → 4.12s(-68.1%);深度优化后 3.629s(-71.9%)。qeep-protocol 36 处协议超时已替换为 scaled\_timeout!(P9-T3)。

### 10.4 Lint与格式

```powershell
# clippy(Windows下--jobs 2避免OOM;CI 侧 2026-09-05 起 4 个 Rust job 已钉定工具链 1.97.1,不再随 stable 浮动)
$env:RUST_MIN_STACK = '33554432'
$env:CARGO_INCREMENTAL = '0'
cargo clippy --workspace --all-targets --jobs 2 -- -D warnings

# 格式化检查(本机 --all 报 os error 206 时改用逐包聚合:python scripts/verify_fmt_all_packages.py)
cargo fmt --all -- --check

# 应用格式化
cargo fmt --all
```

### 10.5 基准测试

```powershell
# 单个crate的criterion基准
cargo bench -p <crate-name>
```

### 10.6 安全审计

```powershell
cargo audit --deny warnings `
  --ignore RUSTSEC-2026-0190 `
  --ignore RUSTSEC-2026-0002 `
  --ignore RUSTSEC-2024-0436 `
  --ignore RUSTSEC-2025-0141 `
  --ignore RUSTSEC-2025-0119
```

> 5个ignore为经评估确认不影响项目的间接依赖(与 audit.yml 保持一致)。

### 10.7 Fuzz测试(委托Linux CI)

Windows GNU环境无法运行cargo-fuzz(libFuzzer仅适配MSVC)，本地做静态检查:

```powershell
# fuzz配置静态检查
cargo check --manifest-path fuzz/Cargo.toml
```

实际fuzz运行由`.github/workflows/fuzz.yml`在tag推送时在Linux CI上执行(8 target × 300s,与 `fuzz/Cargo.toml` 同步)。

### 10.8 Docker

```powershell
# 构建镜像
docker build -t chimera-cli:local .

# 验证
docker run --rm chimera-cli:local --version
# 期望输出: chimera 2.9.30-omega
```

基础镜像: `gcr.io/distroless/cc-debian12`(无shell，nonroot UID 65532)\
镜像体积: < 100MB(release.yml断言)

### 10.9 运行CLI

```bash
# 查看版本
cargo run -p chimera-cli -- --version

# Wiki查询
cargo run -p chimera-cli -- wiki "查询关键词"

# 启动TUI(无子命令默认启动TUI)
cargo run -p chimera-cli
cargo run -p chimera-cli -- tui

# 单次任务
cargo run -p chimera-cli -- run "任务描述"

# 使用配置文件
cargo run -p chimera-cli -- --config ~/.chimera/omega.yaml wiki "查询"
```

安装后可直接使用:

```bash
chimera --version
chimera              # 默认启动TUI
chimera wiki "查询"
chimera tui
```

### 10.10 发布前检查清单

1. ✅ 确认`Cargo.toml` workspace.package.version与待发布tag一致
2. ✅ 确认`CHANGELOG.md`已存在对应版本汇总章节
3. ✅ `cargo check --workspace`
4. ✅ `cargo clippy --workspace --all-targets --jobs 2 -- -D warnings`
5. ✅ `cargo fmt --all -- --check`
6. ✅ `cargo test --workspace`
7. ✅ `cargo test --workspace --release -- --ignored --nocapture`
8. ✅ `cargo audit --deny warnings --ignore RUSTSEC-2026-0190 --ignore RUSTSEC-2026-0002 --ignore RUSTSEC-2024-0436 --ignore RUSTSEC-2025-0141 --ignore RUSTSEC-2025-0119`
9. ✅ `cargo check --manifest-path fuzz/Cargo.toml`
10. ✅ Docker镜像验证(或降级验证`scripts/verify_docker_locally.ps1`)
11. ✅ `cargo build --workspace --release`确认binary体积<50MB
12. ✅ `git tag v<x.y.z>-omega && git push origin v<x.y.z>-omega`

***

## 11. 架构决策记录 (ADR)

> 权威源: 本节 + `docs/architecture/adr_index.md` + `docs/architecture/ADR-*.md`(物理文件,主编号至 **ADR-198**(ADR-161~169 为 Phase R 草案,ADR-170 十一定律收录,ADR-171~192 为 phaseR/收口/接线/治理批次:含 ADR-177 mca-gateway GATED 重分类、ADR-180 batch2 收口遥测、ADR-181 影子能力状态、ADR-182 acb-governor 退役执行、ADR-183 TUI 经验卡片接线 + InjectionStrategy 下线、ADR-184 NexusError 无 source 字段取舍、ADR-185 gea/gqep/qeep 三岛链接线、ADR-187 内环界 Check A 退役（Q3 α′ 裁决）、ADR-188 退役 crate 事件所有权冻结、ADR-189 csn-substitutor 层号归 L10、ADR-190 性能门 I7 幽灵治理、ADR-191 L1 事件可靠性契约、ADR-192 mlc L2 分层检索、ADR-193 架构减法 41→39、ADR-194 裁决权分离契约、ADR-195 异构计算维持否决（v6.0.0 总案裁决，Proposed 待批）、ADR-196 计算派发面承接扩展（Proposed / 储备）、**ADR-197 计算池饱和观测事件 + 契约 API 有生产者巡检（Accepted 2026-10-01，含代码实施，事件变体 151→152）**、**ADR-198 PowerShell 5.1 parity 守门（G-85）与计算面阈值校准闭环 Phase B1（Accepted 2026-10-02）**;Phase 1-5 治理 ADR 以四份合并档落档:ADR-095~134 / ADR-135~144 / ADR-145~152 / ADR-153~156,另有 ADR-157/158/159/160 单档;含 ADR-053 rev0\~rev4 多版本)
> **2026-11-06 增补（收尾批次）**：本轮落盘 **ADR-244**（`ToolRuntime` 单装配点收敛：组合根注入生产 `BuiltinToolExecutor`，`exec` 复用 `ctx.tool_runtime`；契约测试改为双向守门）与 **ADR-245**（`mcp call --network` 显式开关；默认 `InProcessClient` 零网络副作用，SSRF 守卫先于开关）。本节「主编号至 ADR-198」及其下方 `v2.28.0-omega` 实证段均为**历史时点值**，编号-主题映射仍以 `adr_index.md` 为唯一权威。
>
> **v2.28.0-omega 实证状态** (2026-08-30 时点穷举 43 个 Cargo.toml + types.rs 精确枚举 + 可达性棘轮;该时点数值已被后续架构减法批次取代,现势见顶部三方一致块):
>
> * **主编号至 ADR-198** (ADR-001~006 + ADR-026~037 + ADR-042~085 + ADR-086~094 融合裁决 + ADR-095\~160 Phase 1-5 治理 + ADR-161~169 Phase R 草案 + ADR-170 十一定律收录 + ADR-171~192 phaseR/收口/接线/治理批次(ADR-177 GATED 重分类、ADR-167 audit 口径一致性、ADR-160 可达性棘轮、ADR-187 Check A 退役、ADR-190 I7 幽灵治理、ADR-191 事件可靠性契约、ADR-192 mlc L2 分层检索) + ADR-193 架构减法 41→39 + ADR-194 裁决权分离契约 + ADR-195/196 异构计算裁决与计算派发面承接（均为 2026-09-30 Proposed 草案） + ADR-197 计算池饱和观测事件与契约 API 巡检（Accepted 2026-10-01，含代码实施） + ADR-198 PowerShell 5.1 parity 守门与阈值校准闭环（Accepted 2026-10-02，新增 G-85） + ADR-SIMD-001(预留);编号-主题映射以 `adr_index.md` 为准)
>
> * **NexusEvent 变体数不在此登记**（2026-09-21 校正：原记"= 145 权威口径"为 2026-08-30 时点值，已被后续批次超越）：唯一取法为枚举 `crates/event-bus/src/types.rs`，分类由其 `metadata()` 负责（`event_types.rs` 镜像已按 ADR-160 决策 5 退役删除，分类真值源收敛为 types.rs 一处），并由 `scripts/check_doc_drift.sh` 自报校验
>
> * **`#![forbid(unsafe_code)]`** **46/46 crate 全合规**（2026-10-20 现取口径：`crates/*/src/lib.rs` 共 46 个，逐个 grep 均含该属性；旧值 41/41 为 ADR-222 拆分前时点，新增 8 个 crate 的 lib.rs 同样带 crate 级声明；lib.rs 层声明，依赖 crate 内部 unsafe 如 rusqlite/prometheus-client 不传播）
>
> * **ADR-2xx 批次指针（编号上限与登记数一律以 `docs/architecture/adr_index.md` 现取，本文件不锁上限）**：L0 专项已连续多轮收口（轮次不在此登记，编号上限与登记数以 `adr_index.md` 现取）——ADR-212~220 六轮（门族 G-99/G-105/G-107/G-113/G-115/G-117~120/G-123~124）+ ADR-221（第七轮全量审计与验证基线）+ **ADR-222**（第八轮：L0 边界重裁 → L0-A/L0-B 层名亚层 + `nexus-contracts` 拆 1+6 + `nexus-telemetry` 上提，新增 G-125/G-126，**部分 supersede ADR-212 D1/D2 与 ADR-049 D1**）+ **ADR-223**（深水区收口：L0-B 外部依赖面门 G-131/G-132、sibling 装配面棘轮 G-129/G-130、遥测双事件族、`OsFs` 占位债清偿与 G-53 `NEGATION` 扩词；**继承 ADR-222 D1–D6，不重开边界**）。上方两处「主编号至 **ADR-198**」属 **2026-10-02 时点快照，已过期**，不得当登记数依据；下表逐条行也只覆盖早期 ADR，近批的决策-主题映射只查 `adr_index.md`。**ADR-229~232（2026-10-31 工具执行面批次）**：ADR-229 执行面三层倒置（契约 L0 `spec::tool_plan` → trait+运行时 L7 `gqep-executor::tool_plane` → provider 适配器 L10 `chimera-cli::tool_plane`，有界许可 + 绝对 deadline + `invoke_batch` 保序）、ADR-230 MCP 单服务器 `ToolInvoke` RPC（与 2PC 按"是否需要分布式原子性"分界，旧 2PC 逐字不变）、ADR-231 Quest DAG 执行编排 + 租约回收 + Hook Ask fail-closed（并行度由 DAG 形态决定，不由配置放宽）、ADR-232 LLM 工具循环（白名单式启用 + 四重硬上限 + 审批默认拒绝 + 结果不可信）。四条共同约束＝**默认 off、事件面零新增变体、不新建 crate**；逐条决策与回滚次序见各 ADR 物理文件，实测读数见 `docs/reports/toolchain-execution-plane-2026-10-31.md`。**ADR-309（2026-11-15，L0 重构 W4-1）**：`nexus-core/src/compute/` 迁出为独立 crate `nexus-compute`（L0-B 核心基础面，机器层号 1，与 ADR-222 D3 同构）；nexus-core 保留 `pub mod compute { pub use nexus_compute::*; }` shim 一个版本窗（旧路径与类型同一性编译期锁定，消费方零 diff）；bench 三件套随迁、crate 数与台账同批刷新（G-90/G-131/G-135/G-125/G-126/doc_count_freeze，逐一以门实跑为准）；revert 两 commit 即回滚。

| ADR | 主题 | 决策 | 落地状态 | 代码实证 |
| ----------- | ---------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| ADR-001 | 沙箱运行时选择 | 优先 gVisor,降级 seccomp+WASM | ✅ **Linux 已实现**（2026-09-21 校正） | `seccore/Cargo.toml` **已声明可选 `wasmtime`**（原文「无 wasmtime 依赖」与其同行括注「wasmtime 已下沉到 seccore 直接声明」自相矛盾，现统一为后者；`wasm-sandbox = ["dep:wasmtime"]` feature gate，见 `crates/seccore/Cargo.toml:14,45`，ADR-035 决策 2/3）;实际为 `tokio::process::Command` + 策略过滤 + **gVisor 子进程**（2026-09-21 校正：`seccore/src/gvisor.rs` 672 行真实实现 runsc 检测与启动，`detect` :325 / `is_available` :343 / `TokioCommand::new(runsc_path)` :386；非 Linux 与未注入 runtime 时按设计降级 `sandbox.rs:10-12`/`:92`）。旧引「`sandbox.rs:474` 注释"当前实现为降级版本"」为**幽灵引用**：该注释已从代码移除（全 `crates/` 零命中） |
| ADR-002 | 能力衰减模型设计 | 连续权限流体模型,能力随时间/风险动态衰减 | ✅ 落地 | `decay-engine` 3 个依赖(thiserror/dashmap/tracing),2 源文件 |
| ADR-003 | Event Bus 实现选型 | Tokio broadcast + mpsc 双通道 | ✅ 落地 | **NexusEvent 变体数以 `crates/event-bus/src/types.rs` 现计(权威口径 = types.rs 单表 + metadata() 分类;event\_types.rs 镜像已按 ADR-160 退役;本行旧值 145 为 2026-08-30 时点)** (v2.3.1=74 → v3.1.0=+8 TuiAction/Chat → v5.0=+3 R1Shadow → polish-v2.7=+24 增量 → v2.10.0=+3 观测事件 → MCA M0=+6 Affinity 事件 → P9 演进=+11 → W10=+2 TuiHello/TuiHelloAck → Phase 10=+8 StopRuling/VariantApproved/ParentSelected/ErrorSignatureMatched/TokenLedgerRecorded/AssessmentUpdated/BusThroughputReported/SecurityInterceptionReported),broadcast + mpsc 旁路(Critical 事件);`arc-swap` RCU 原语保护内环共享状态(P2-W7.2.3);v2.11.0 新增 `publish_batch`/`publish_batch_blocking` 原语(摊销 receiver\_count 背压采样,N=5 降 16.3% / N=10 降 20.4%) |
| ADR-004 | 消息序列化协议 | MessagePack(rmp-serde) | ✅ 落地 | `crates/*/src` 内 26 个 .rs 文件引用 rmp-serde(2026-09-21 实测;连 tests 共 41 个)——旧记「18 个文件」为 v1.0 时点值,未复现;Checkpoint 持久化主流协议 |
| ADR-005 | 持久化存储选型 | SQLite + 向量,sqlite-vec 降级为内存 HNSW | ⚠️ **部分降级** | sqlite-vec 因 unsafe 禁用；通用 HNSW 归 `nexus-compute`，repo-wiki 拥有 Current-only 索引生命周期（ADR-344） |
| ADR-026 | CHIMERA-MAS 多 Agent 协同子系统 | L9 Quest 层归属 + event-bus 扩展 + AgentTask wrapper | ✅ 落地 | `chimera-mas/Cargo.toml` **14 个内部 crate 依赖**(2026-09-21 实测 `[dependencies]`;旧记 24 未复现) + 5 个 Part II 章节;v2.0.0-omega Stage A 骨架 |
| ADR-027 | CHIMERA-MAS 四象限 + 优先级调度 | 孙代理四象限(INV-3/4) + WSJF + E01-E08 专家团队 | ✅ 落地 | `chimera-mas/src/quadrant.rs` + `scheduler.rs`;v2.1.0-omega Stage B |
| ADR-028 | CHIMERA-MAS Part II 闭环能力 | 7 项闭环(上下文预算/分块/归档/知识/稳定/PDCA/INV) | ✅ 落地 | `chimera-mas/src/{context,chunker,archive,knowledge,stability,pdca,invariants}.rs`;v2.2.0-omega;INV-7/INV-8 不变量 |
| **ADR-029** | **AETHER TUI v3.1 交互式重构** | **自研渲染引擎(纯 safe Rust,L3 双缓冲 diff/L4 Flexbox/L5 组件)+ Action 统一协议(8 变体 append-only)+ Registry 单一事实源 + InputRouter 5 态路由(Normal/Insert/Command/GPrefix/WPrefix)+ i18n 默认中文 +** **`v3-engine`** **feature 双轨迁移** | ✅ **M0 落地** | `chimera-tui/src/{actions,engine,components,i18n,input}/` 5 模块 + `event-bus` TUI 段现 **11 变体**(types.rs:1567-1740;ADR-029 原始 8 变体 + W10 增 TuiHello/TuiHelloAck + FC-2 增 TuiChatHistoryReplaced;旧记「8 变体(types.rs:1549-1655)」行号已漂移) + `chimera-cli` action\_orchestrator 订阅;commit `bf9aa75`(2026-07-21);M2 起 v3-engine feature 启用渲染 |
| **ADR-030** | **unsafe 红线不特批** | **安全等价物重写(arc-swap / crossbeam / bumpalo 替代 unsafe 库)** | ✅ 落地 | workspace 引入 `arc-swap`(event-bus Cargo.toml;版本以 `Cargo.toml` `[workspace.dependencies]` 为准,旧记行号 L251-255 已漂移);`#![forbid(unsafe_code)]` **46/46 crate 全覆盖**(2026-10-20 现取；旧记 41/41 为 2026-09-21 实测、43/43 为架构减法前时点，均为历史快照) |
| **ADR-031** | **Harness-as-Spec + omega-learner 边界** | **C2 嫁接点命名映射表 + §5.2 九项裁决对账附录 + omega-learner 异步下发 SelectorPolicy::Learned** | ✅ 落地 | `omega-learner/src/{bandit,policy,shadow}.rs`;LinUCB + Shadow Mode + 本地 fallback |
| **ADR-032** | **双通道评估器(RHI-CG)** | **通道 A 提议 + 通道 B 否决(双通道互不覆盖)** | ✅ 落地 | `auto-dpo/src/rhi_channel_a.rs` + `gsoe-evolution/src/ci_gate.rs`;P5.1/P5.2 完整闭环 |
| **ADR-033** | **L0 nexus-contracts** | **纯类型 + 受控纯逻辑（无 IO/async/网络/随机）+ 零外部业务依赖契约层,依赖铁律扩展** **`L(N) → L(0)`** **恒允许**（“零逻辑”总括词已于 2026-10-09 量体订正，见本 ADR 追加节） | ✅ 落地 | `crates/nexus-contracts/src/lib.rs` 外部仅依赖 `serde` workspace（**ADR-222 D2/D4 后另依赖 6 个 L0-A sibling 作 facade 重导出，方向单向；旧口径「零 workspace 内部依赖」已订正，以 `crates/nexus-contracts/Cargo.toml` 实读为准**）;承载 `OmniSparseMasks` / `HarnessSpec` / `TemporalMeta` / `NamespaceQuota` / `SelectorPolicy` / `BudgetTier`(ADR-054 决策 3,P9-T3 上提) / `command_validation` 契约(`Command`/`CommandPolicy`/`AttackType` + `CommandValidator` trait,ADR-054 决策 3,P9-T4) + `domain` 契约(`ThinkingMode`/`MultimodalInput`/`UserIntent`/`Quest`/`Task`,ADR-054 决策 6,P9-T7) + `event_payload` 契约(`EventSeverity`/`TaskPriority`/`AgentStatus`,P9-T7) |
| **ADR-034** | **灰度=能力场 + 编译期 feature** | **否决运行时 Feature Flag,采用 CapabilityToken 四态 + 编译期** **`v3-engine`** **/** **`wasm-sandbox`** **feature 双轨** | ✅ 落地 | `chimera-tui/Cargo.toml:10-12` `v3-engine` feature 默认 off;`seccore/Cargo.toml` `wasm-sandbox` feature gate |
| **ADR-035** | **威胁模型下修 + wasmtime 沙箱重启路径** | **wasmtime 下沉到 seccore 直接声明 +** **`wasm-sandbox`** **feature gate 隔离 + 重启路径** | ✅ 落地 | `seccore/Cargo.toml` wasmtime 独立声明;`sandbox.rs:474` 注释降级说明 + 重启路径代码 |
| **ADR-037** | **能力场灰度工程化方案** | **CapabilityToken 四态 + EWMA α=0.1 + AsaIntervention 安全闭环** | ✅ 落地 | `parliament/src/capability_token.rs` + ~~`acb-governor/src/ewma.rs`~~(已随 ADR-182 退役);P4-W14.5 实施 |
| **ADR-042** | **R2 形式化验证器冻结** | **R2(GSOE×AutoDPO 约束 RL)FormalVerifier 落地前无条件冻结 + 5 项工程实施决策** | ✅ 落地 | `gsoe-evolution/src/freeze.rs`;5 项决策:冻结范围 + 期限 + 三阶递进解冻 + 违反处置 + 工程硬约束 |
| **ADR-043** | **R1 召回配额 CQL/IQL 影子模式设计** | **影子模式开关 + 对比报告 + 2 周解冻条件 EWMA≥0.7/胜率≥71.4% + 回滚预案 4 项** | ✅ 落地 | `omega-learner/src/shadow_mode.rs`;P4-W16.2.4 实施 |
| **ADR-044** | **RHI-CG 双通道工程实施** | **JudgeClient + LlmInvoker + CiGate trait;P5.1 决策回溯 + P5.2 通道 B 预留** | ✅ 落地 | `auto-dpo/src/rhi_judge_client.rs` + `gsoe-evolution/src/ci_gate.rs` |
| **ADR-045** | **INV-9 命名调和** | **`check_inv9_delegation_acyclic`** **为权威名,解除 Channel B 实施约束** | ✅ 落地 | `gsoe-evolution/src/invariants.rs` 命名修正 |
| **ADR-046** | **ImmuneSystem facade 设计** | **悖论三探针(memory\_paradox/reasoning\_trap/evolution\_hack) + 事件订阅镜像 + 不可进化面定义** | ✅ 落地 | `parliament/src/immune_system.rs` + 3 子探针模块;P5.3 完整落地 |
| ADR-065 | MCA 总纲与 L10 mca-gateway 多通道亲和网关 | 网关落位 L10 独立 crate(第 38 个,仅依赖 L0/L1);三协议 Codec + spec 驱动适配器;流式数据面走 bounded mpsc 不进 event-bus | ✅ 落地 | `mca-gateway/Cargo.toml` 第 38 个 workspace member;`gateway.rs` + `affinity/` 子模块;M4 全量落地 |
| ADR-066 | 能力协商与三态降级协议 | 三态降级(FullFidelity/DegradedNotified/ChannelRejected);TTG×七厂商思考映射数据化;会话状态守恒;健康探针 EWMA + 熔断互补 | ✅ 落地 | `mca-gateway/src/negotiation/` + `health.rs`;E5 哨兵 proptest 200 例 |
| ADR-068 | 成本治理与峰谷模型 | model-router 通道化;omega-learner s9 路由臂;acb-governor 成本模型(EWMA+CostVerdict);跨厂商级联降级 FrugalGPT | ✅ 落地(落点已随两次退役迁移) | `mca-gateway/src/adapters.rs`(通道化;原 `model-router/src/channel.rs` 已按 ADR-172 退役) + `omega-learner/src/s9_route.rs`(导出 `S9RouteLearner`,见 `lib.rs:249`;旧记的 arm9.rs 文件名全库不存在) + ~~`acb-governor/src/cost_model.rs`~~(已随 ADR-182 退役;成本面现由 `mca-gateway/src/cost_guard.rs:71 CostGuard` 承载) |
| ADR-067 | 跨厂商级联与去相关议会 | 跨厂商去相关(ProviderAffinityRegistry);厂商集中度免疫探针(EWMA>70% 告警);级联升级复用 ConsensusQualityMetrics | ✅ 落地 | `parliament/src/provider_affinity.rs` + ~~`acb-governor/src/concentration_probe.rs`~~(已随 ADR-182 退役) |
| **ADR-054** | **Phase 9 三环循环元架构重组设计(2026-08-04 落档预备)** | **8 项决策:① 内环边界 9 候选不变(omega-learner/chimera-mas 留外环) ② L0/L1 三底座永久外环基础设施 ③ 2 条生产违规边解耦(quest→decb 类型上提 L0 / parliament→seccore 事件化) ④ 内环三层通信(共享内存+mpsc+EventBus) ⑤ 保持单 workspace+依赖审计脚本 ⑥ 病理处置确认(D3/D4 已消除) ⑦ 接口冻结+门禁发布 ⑧ criterion 四基准** | Proposed, **P9-T3/T4/T5/T7 部分落地(2 条生产违规边已消除,D1 首批下沉完成)(2026-08-04)** | 依据 `_blueprints/three-ring-reorg/Phase0_评估报告_v2.20.md`(P9-T1,38 crate 实况);权威索引见 `adr_index.md` |

\| **ADR-086\~094** | **十源融合文档逐项裁决(v4.0 §2.5)** | **对《Agent\_CLI\_Architecture\_Fusion》9 项主张逐条裁决(采纳/增强/否决)** | ✅ 落档 | 见 v4.0 六编总案 §2.5;无独立物理文件,裁决并入 Phase 1 治理 |
\| **ADR-095\~134** | **Phase 1 治理奠基(40 条合并档)** | **ComputeBridge 双运行时(rayon 独立池替换 spawn\_blocking 桥接)、ShardedBus 分片总线双跑、CBMR 微批写、CausalGraph 归因、22 周计划奠基、无锁三件套等** | ✅ 落地 | `ADR-095-134-phase1-consolidation.md`;对应九源手册 W1-W8、v4.0 WI 系列 |
\| **ADR-132** | **CausalGraph 因果归因管道(补建)** | **causal.rs VectorClock(Lamport)+ diff 事件 5s 窗口因果链回溯;归因 P95 >5s 降级人工兜底** | ✅ 落地 | `ADR-132-causal-graph-attribution.md`(独立补建档,Phase 4 W22) |
\| **ADR-135\~144** | **Phase 2 治理(10 条合并档)** | **135 rayon 入 L1 批准 / 136 ShardedBus 首批 3 crate 接入 / 137·151 否决 3 个新建 crate(增强既有) / 138 合并登记口径 / 139 CSC→hcw-window / 140 RSB→mlc-engine / 141 session-store 新建 L3 / 142 RTL Shadow 转正流程 / 143 telemetry→event-bus 增强 / 144 decay 重构登记为架构限制(Amdahl 0.97×)** | ✅ 落地 | `ADR-135-144-phase2-governance.md`;W9 治理周 |
\| **ADR-145\~152** | **Phase 3 治理(8 条合并档)** | **145 mas-sched 拆出 L9(strangler) / 146 nexus-hook L9(seccore 沙箱) / 147 execpolicy 六模式映射 / 148 nexus-subagent L7(Task Auction+Swarm≤8+嵌套禁令) / 149 事件双轨注册表配额(≤64/空间,145 内置分毫不动) / 150 MCP client\_v2 适配层 / 151 否决 nexus-moe-router+nexus-learn 新建 / 152 WI-34 中期验收诚实口径** | ✅ 落地 | `ADR-145-152-phase3-governance.md`;W15-W18 |
\| **ADR-153\~156** | **Phase 4 治理(4 条合并档)** | **153 分片总线 Go/No-Go(双跑零 diff≥7 天→Go 全量 B 级) / 154 供应商漂移守卫(provider\_drift,只报警不熔断) / 155 WI-34 终验偏差登记 / 156 集成与影子双跑波次** | ✅ 落地 | `ADR-153-156-phase4-governance.md`;W21-W24 |
\| **ADR-157** | **利用率双口径三条件联合判定** | **probe 双侧负载 + TokioProbe.busy\_us(cfg 双口径);combined 0.552→0.999(release),三条件全达成** | ✅ 落地 | `ADR-157-dual-track-utilization-judgment.md`(P5-T1) |
\| **ADR-158** | **payload 级双跑比对** | **canonical\_fingerprint + compare\_cross\_instance 跨实例指纹比对** | ✅ 落地(13/13,含 50 组 proptest) | 登记于 `docs/reports/phase5-wave5-closure.md` T4,无独立物理文件 |
\| **ADR-159** | **审计遗留项系统性修复治理** | **fix-audit-followup 波次,审计发现项闭环登记** | ✅ 落地 | `ADR-159-audit-followup-governance.md` |
\| **ADR-160** | **生产可达性棘轮 + event\_types 镜像退役** | **43=28 可达+15 孤岛冻结清单(CI 棘轮,新孤岛未登记即失败);event-bus 分层子枚举镜像 event\_types.rs 退役删除,分类真值源收敛 types.rs 单表;依赖层图 .sh/.ps1 双源追平** | ✅ 落地 | `ADR-160-crate-reachability-gate-and-event-types-retirement.md` + `scripts/check_crate_reachability.sh` + `crate_reachability_freeze.txt` |
\| **ADR-170** | **正式收录 OMEGA 第 10/11 定律(Ω₁₀-Card / Ω₁₁-Synthesize)** | **Ω₁₀-Card=经验卡片数据结构定律(不可变+版本化+append-only 事件流);Ω₁₁-Synthesize=按需记忆合成算法定律(懒加载+非阻塞+Debug→同错误签名兄弟定向检索);守恒表述升级为"OMEGA 十一定律(九基座+两扩展)";原文编号拟 161 被孤岛偿还占用,顺延 170** | ✅ Accepted(2026-09-02) | `ADR-170-omega-11th-laws.md` |
\| **ADR-182** | **acb-governor 生产孤岛退役执行** | **首个 crate 级孤岛净减:十步删除清单全量执行(crate 删除/根 manifest/层图 .sh+.ps1/freeze+bench 清单/CODE_WIKI 回写);验证协议 check/test/clippy/dependency rules/棘轮全绿;M10 批次同批 lsct-tiering 经 cmt 生产边转正(16→14),decb/scc 转正被依赖铁律驳回并回登记(内环保守白名单 + L2→L3 方向误判,重路由候选见 §3.11)** | ✅ 执行完成(2026-09-16,M10;原 Proposed 状态随执行闭合) | 物理文件 `ADR-182-acb-governor-retirement-execution.md`(本地未入库,与 ADR-161 同政策);执行证据 = 本表 + freeze REMOVED 注记 + 棘轮输出 |
| **ADR-185** | **gea-gqep-qeep 三岛链接线(wave 3c)** | **M11 裁决执行六决策:D1 gea 消费者=mas(L9→L9 同层,兑现 feedback.rs:7-12 书面设计;否决候选 B CLI 组合根空转/候选 C gea→gqep 自洽环,ADR-179 判据留档);D2 E01-E08→gea 64 维 one-hot 桥接词表(象限 one-hot+强度/风险维+FNV-1a 标签哈希)+ `mas_gea_config` 重校准(w4=0.25 使 Ω-Evolve 反馈闭环真正影响门控,bias 0.35 补偿稀疏向量);D3 gqep 消费者=chimera-cli doctor 8 探针并行 gather(`gather_collected<T>` 泛型化,索引 tag 还原注册序,输出内容零变化;否决 mas 路径援引 delegation.rs:726);D4 ADR-048 例外边收编(Check B 只 flag 向上依赖,L7→L4 无豁免天然绿,is_adr_exception .sh+.ps1 移除后双门仍绿=可执行证据,INV-GQEP-1~4 零扰动);D5 零新增 NexusEvent 变体(145 锁定,复用 ExpertActivated/ActivationThresholdAdjusted/ActivationCacheStats,CRITICAL 13/17 分毫不动);D6 棘轮 shrink-only 14→11(reachable=30/frozen=11/new_gaps=0 实测)+ CODE_WIKI §3.11/§1 口径回写** | ✅ Accepted(2026-09-16,M12;开工前查重 git/文件系统均无同名) | 物理文件 `ADR-185-gea-gqep-qeep-wiring.md`(tracked 入库);执行证据 = 本表 + freeze REMOVED 注记 + 棘轮输出 + mas/cli 集成测试(ExpertActivated 断言/confidence 升降循环断言/GatherCompleted 断言) |

| **ADR-192** | **mlc L2 语义检索分层(精确层 + HNSW 近似层)** | **立项判据 = `docs/reports/perf-slo-2026-09-25.md` §1.1 实测(10k 4.117ms 越 4ms redline 入 5ms SLO 警示带、100k 42.136ms 为 O(n) 线性 10× 特征)，既有 `mlc_l2_knn` SLO 与「4096<200ms」条款不放宽**;D1 `recall_by_clv` 签名与输出契约零破坏 + 按条目数路由(<4096 精确扫描逐位不变;≥4096 HNSW 取候选后逐条**重算精确余弦并 clamp**，近似性只在候选选取，recall@10 对精确 ground-truth ≥95%);D2 `HNSW_MIN_ENTRIES=4096`(小输入不回退纪律，与 osa 尺寸自适应同哲学);D3 hnsw_rs 不支持删点 → dataid 单调不回收 + tombstone + over-fetch(min(死点,2×top_k)) + 死点占比达 25% 重建（`try_write` 内全量重建；绝对上限规则经建图成本实测后已撤销），**重建窗口回退精确扫描**(降级方向=变慢而非变错)；建图/重建落在读路径，写路径只做 O(log n) 增量；图参数由 4096×64 簇语料扫参定档（M=32、ef_construction=100、ef_search 50/100/200 阶梯）；实测收益（release 同批对照）10k 4.386ms → 0.446ms（9.8×）、100k 47.174ms → 2.110ms（22.4×）；质量判据取分数制三档（质量比 ≥0.99 / 分数容差 recall ≥0.95 / id 制 recall ≥0.90 仅哨兵）;D4 近似层 Top-K 走 L0 `xts_top_k_by`(红线 R8，不新增 sort_by 站点);D5 `CHIMERA_NO_HNSW_MLC` env 一键关闭=回到 ADR-005 纯线性行为 | ✅ Accepted(2026-09-26) | `ADR-192-mlc-l2-tiered-hnsw-retrieval.md` + `crates/mlc-engine/src/l2_semantic.rs`(线性精确层 `recall_exact` + `HnswTier` 侧表分层路由) + `crates/mlc-engine/benches/hnsw_tiered.rs`(双档对照) + `scripts/perf_thresholds.toml`/`bench_check.yml` 三源登记 |

| **ADR-195** | **异构计算（GPU 卸载）维持否决 + 重启三门判据（v6.0.0 总案裁决）** | **评审对象 = 根目录 CPU+GPU 异构融合总案 v6.0.0；证据正文 = docs/reports/hetero-compute-v6-assessment-2026-09-30.md**。D1 **affirm（非 supersede）**既决否决 ADR-107/123/124/126，不引入 GPU 计算依赖、不新增第三运行时（ADR-126 已决双运行时唯一，ADR-127 已裁决派发入口合并入 ComputeBridge）;D2 永久排除四面——确定性归约（DetReduce 跨构建逐位一致）、Critical 发布不阻塞、事件相等性、R2 冻结，不随重启门放开;D3 重启三门（G-A 违例且 CPU 算法与并行两级优化已穷尽（并行一路现测已满足：P1-T14/WI-34 已默认开启八 crate 卸载；算法一路先例 ADR-192 9.8×/22.4×）、G-B 生产常驻载荷 ≥ 现阈值×10 且过 roofline、G-C 不落入 D2 四面且提供 CPU 对照判据）**同时**满足方可另立 ADR;D4 落点预先改判（禁 L1；降级路径走配置/env 而非 feature 标志，ADR-122）;D5 三项 scratch 前置实验（forbid × bytemuck Pod 共存无先例、windows-gnu 可链接性、headless 适配与覆盖率影响）;D7 未实测加速比一律禁止登记入性能三源（ADR-190 反幽灵门）。**本轮零代码变更，六条 SLO 与 151/10/39 三计数零改动** | 🔶 Proposed(2026-09-30)、待委员会批准（依 ADR-194 D1 不自宣 Accepted） | `ADR-195-heterogeneous-gpu-rejection-affirmation.md` + `docs/reports/hetero-compute-v6-assessment-2026-09-30.md` + `crates/nexus-compute/src/`（ADR-309 自 `nexus-core/src/compute/` 随迁，现状证据）+ `docs/architecture/ADR-095-134-phase1-consolidation.md:23,39,40,42`（被重申的既决否决） |
| **ADR-196** | **计算派发面承接扩展（TaskKind/HtsTable 登记位扩容 + 借用与共享表项解耦 + NMC 模型资产前置）** | ADR-195 D6 残余价值转接。D1 扩展一律走既有抽象（TaskKind + HtsTable + ComputeBridge 的 L-f route），**否决另建统一计算层与异构调度器两套平行系统**（后者与 compute/hts.rs 的 HTS 缩写撞名，且其阈值数字逐字抄自 dispatch.rs 静态阈值表）;D2 TaskKind **只增四登记位** HcwEntryScore/NmcEncode/ExpertScore/DecayBatch（提案九变体中 ParliamentVote/EventFilter 按 D2-bis 明确不登记，MlcRecall 仅条件登记），HtsTable 由六Entry 扩为十Entry，**同批原子同步六处**（枚举/ALL/threshold 及其测试/动态表/动态↔静态等价锁/三态路由遍历断言），阈值逐项标 ThresholdSource 且沿用现行实际生效值不自创;D3 **借用与共享表项解耦**——现测发现 P1-T14/WI-34 已为 8 个 crate 默认启用 spawn_compute_batch 卸载（hcw/nmc/faae/osa/decay/repo-wiki/gsoe/mlc，带 env 回退与逐元素一致断测）**⚠ 2026-10-02 覆盖面更正：mlc 走 hnsw.parallel_search 内建 rayon、从未经 spawn_compute_batch，不并入该计数；7 个 spawn_compute_batch 点位中只有 5 个有真实生产调用链（hcw compressor.rs:202 / faae router.rs:200 / decay engine.rs:532 / osa coordinator.rs:518 / repo-wiki vector.rs:223），nmc 与 gsoe 仅有公开 API 而仓内零生产调用方（nmc-encoder/src/lib.rs:66 的 pub use 是重导出非调用；fitness_parallel::select_elite 无外部调用，engine.rs:381 的 Self::select_elite 是另一个同名私有符号）。判定法：排除 parallel.rs 的 #[cfg(test)] 尾与 benches/、tests/ 后反查生产调用点**；两处语义借用（hcw→CscCollapseScore、nmc→ClvSimilarity）与一处共享表项（faae+decay 同挂 Generic）的注释均自陈为**刻意波次约束且阈值选择有理由** ⇒ 不定性为缺陷；可证损害在于 HtsTable 全表 RCU store 与 SPRT 历史按表项记录 ⇒ 两类不相关负载会连带升降阈值；拆位后每负载可独立校准（**纯命名重构，路由行为零改变**）；Top-K 继续走 L0 xts_top_k_by（R8 不新增 sort_by 站点），**并行仅限分数计算、归约仍走 DetReduce**;D3-bis 清点全库唯一未挂桥的生产相似点 memory_graph recall_with_graph 种子扫描（先量实再入池）;D4 NMC 模型资产闭环（获取路径+SHA-256 清单+保持 backend=None 占位语义+三档真实推理基准按三源登记），**排除 candle/ort 新推理栈**;D5 登记「nexus-core 最小依赖无机器门」治理空档并移交委员会（下一可用门号 G-85）;D6 「HTS」在本仓唯一指代 compute/hts.rs | 🔶 Proposed / 已决-未实施（储备），**不授权本轮代码变更** | `ADR-196-compute-backend-dispatch-extension.md` + `crates/nexus-compute/src/dispatch.rs` + `crates/nexus-compute/src/hts/` + `crates/nexus-compute/src/bridge.rs`（ADR-309 随迁） + `crates/repo-wiki/src/vector/parallel.rs` + `crates/hcw-window/src/parallel.rs` + `crates/faae-router/src/parallel.rs` + `crates/decay-engine/src/parallel.rs` + `crates/nmc-encoder/src/parallel.rs` + `crates/mlc-engine/src/memory_graph.rs` + `crates/osa-coordinator/src/config.rs`
| **ADR-197** | **计算池饱和观测事件与契约 API 有生产者巡检（CPU 计算面 Phase A）** | 源于四维审计（docs/reports/cpu-hetero-four-dimension-audit-2026-10-01.md）识别的同类缺陷：**契约已承诺、闭环未接上**，且 nexus-core 235 项测试全绿 + clippy 零告警均不能发现（公开 API 不受 dead_code 约束）。D1 新增 NexusEvent 变体 ComputePoolSaturated（Normal/System，字段全为整型与千分比；**单口径占用与双口径合成两字段并存**，避开重现 ADR-155 的单侧化误读；按同族周期观测事件惯例用扁平内联而不进 payloads.rs，因其结构体仅在消费者跳层不可达时才存在），**不进** Critical mpsc 清单与分片禁区 ⇒ Critical 双清单不动；六锁同步（types.rs / registry.rs 宏定级 / membrane.rs 只读指标归类 / variant_count_test 样本与序数 152 与 Normal 121 / doc_count_freeze 重锁 / chimera-tui 事件分类臂），事件变体账面 151→152。D2 饱和阈值走 env（CHIMERA_COMPUTE_SATURATION_BP 默认 900 = 90%，非法值 fail-safe 回落；CHIMERA_COMPUTE_STRICT_POOL 默认关），**默认降级 Inline（变慢不变错）而非报错**，仅严格模式返 Saturated ⇒ “熔断未接线”的旧注释与实现首次一致；**不新增 Figment 配置段**（避开 14 段模型/sample parity/fuzz 面）。D3 上报器由**装配层启动**（与吞吐量、拦截率两个周期报告器同族；上报器只驱动周期，采样/累计/去抖/发布收敛在新接入的 UtilizationSampler::sample_and_report，先例 = dispatch.rs::decide 的分离面），**否决 efficiency-monitor 直依 nexus-core**（dep_edge_freeze 无此边，新增即撞 G-33 只减不增棘轮；而 nexus-core 已依 event-bus 并有 ClvSnapshotReported 先例）。D4 静默失真分两类处置：gsoe 并行适应度 unwrap_or(0.0) 改为失败回退同式串行值并告警（保持下标对齐）；10 处 enable_sharding 的静默忽略收敛到 EventBus::try_enable_sharding(component)（降级方向不变、结果按级别落日志）；**对照组明确不改**：hcw 的空入参保护与 osa 的启发式回退不是静默失真。D5 新建 scripts/check_dead_contract_apis.py（WIRED 项必须有生产调用点，未接线项标 DEFERRED 并写理据，自测带真阳/真阴双向夹具防假守护），**暂不登记为正式门**（G-85 待委员会与 spec_ref）。诚实遗留：单任务卸载 API 与阈值更新入口仍为 DEFERRED（前者需“接真调用方或删 API”决议，后者属 Phase B1/ADR-196） | ✅ Accepted 2026-10-01（用户批准实施计划） | ADR-197-compute-pool-saturation-event.md + crates/event-bus/src/types.rs + crates/event-bus/src/registry.rs + event-bus/src/membrane.rs（B5/ADR-312 已退役）+ crates/event-bus/src/bus/mod.rs + crates/nexus-compute/src/telemetry.rs + crates/nexus-compute/src/utilization.rs + crates/nexus-compute/src/bridge.rs（ADR-309 随迁）+ crates/gsoe-evolution/src/fitness_parallel.rs + crates/efficiency-monitor/src/collectors.rs + crates/chimera-cli/src/experience_loop.rs + scripts/check_dead_contract_apis.py
| **ADR-198** | **PowerShell 5.1 parity 守门与计算面阈值校准闭环（Phase B1）** | 两条线索同一根因家族：声称的守护没有牙。线一（parity）：实测 24 个 scripts/*.ps1 中 **17 个无 UTF-8 BOM 且含非 ASCII**，其中 **11 个在 Windows PowerShell 5.1 下根本解析失败（合计 55 个 parse error）**，包括被根 e2e tests/dependency_rules_inner_ring_test.rs 调用的 check_dependency_rules.ps1（pwsh 7 侧 rc=0，5.1 侧 386:1 意外标记 —— 首字节无 EF BB BF 且含 1034 个非 ASCII 字节，按 ANSI 解码吞掉引号使 tokenizer 错位）;修复 = **字节级前置 BOM**（每文件 +3 字节）。**完成审计重定位**：`git show HEAD:` 实测 24 个 blob 中 20 个已带 BOM，4 个不带的均为纯 ASCII（按规则合法），`ls-files -v` 全为 H ⇒ 丢失属**本机工作树漂移而非仓库缺陷**，补 BOM 等于还原提交态（`git diff HEAD` 对这 17 个文件为 0）；所以 G-85 的真实价值是把 BOM 存在性从依赖 git 可见性（漂移期间 status 报无改动，已证不可靠）改为逐字节机器判据。修后 PARSE_FAIL=0/24 且根 e2e 5 passed/0 failed（上批全量回归唯一失败的根因）;门实物 check_ps1_bom_gate.py（带 --selftest 四夹具）登记为 **G-85 并同批接入 ci.yml 阻断位**：因为只登记不接线则 audit_gate_parity 立即红，而“账面有门、实物无守护”正是此缺陷能长期存活的原因（实测登记后未接线 rc=1 → 接线后 rc=0）;台账纠偏：旧文声称的“G-60 = BOM 门”在 gate_manifest.toml 从未存在。线二（Phase B1）：新增 compute/calibration.rs，把已有 SPRT（hts::sequential_test，不改 Wald 常数与 s_min）接到 update_threshold;CHIMERA_COMPUTE_CALIBRATION 三态 off（**默认**，不探测不写表）/observe（采样+判定不写表）/apply（Promote 才写表），非法值 fail-safe 回落 off;关键约束——入参是 FnOnce 闭包不能双跑，成对样本只能由“探测式分流”获得（每 64 次取 1、奇偶交替走池/Inline），两桶统一按 µs/项 记账以免把“任务更大”误判为“池更慢”;写表候选 = 当前阈值折半（下限 16，一次只走一小步，终局一次性 alpha 预算墙防 p-hacking），Reject 不写表也不反向调;写表只在低频周期上报器发生，不进卸载热路径。默认取 off 而非计划原写的 observe：探测本身会改执行路径，与 ADR-197 A1 教训（无拐点数据不做默认行为变更）一致。同轮 bench（off vs observe）batch/16 11.47→11.08µs、batch/128 41.3→38.4µs，均落在已知 ±40% 同机方差内 ⇒ 探测无可测代价；台账升级 update_threshold 由 DEFERRED → WIRED（uses=1）;边界：B1 不依赖 ADR-196（TaskKind 扩容是 B2 前置）;audit_gate_selfreport 的 rc=1（GAP-B1：三份文档未记 crate 数 39）经调用链（走 pwsh 而非 5.1）与 git status（文档处提交态）双向证据判为既存红，本批不越界代改 | ✅ Accepted 2026-10-02（用户批准实施计划） | ADR-198-ps1-bom-parity-and-threshold-calibration.md + scripts/check_ps1_bom_gate.py + scripts/gate_manifest.toml（G-85） + .github/workflows/ci.yml + scripts/*.ps1（17 个各 +3 字节） + crates/nexus-compute/src/calibration.rs + crates/nexus-compute/src/bridge.rs + crates/nexus-compute/src/telemetry.rs（ADR-309 随迁）

| **ADR-340** | **EvolutionOperatorRouter 归 L5 与 CardQuery 所有权（DEC-L5-01）** | router/card feedback/父本与变体订阅归 gsoe；faae 删除 L6→L5 与 chimera-cli 幽灵边；CardQuery 抽象留 L5、L10 适配 L3；三因子评分/选择/RNG 分离；无真实 execute 消费者保持 GATED | ✅ Accepted(2026-11-28) | `ADR-340-l5-operator-and-card-query-ownership.md` |
| **ADR-341** | **repo-wiki Current-only 与严格数据契约（DEC-L5-02）** | 知识契约归 L0；默认仅召回 Current；应用层+trigger 拒状态逆转；严格行解码、有限浮点、batch 原子性、compact CAS、FTS schema/LIMIT、typed API 与幂等事务回执 | ✅ Accepted(2026-11-28) | `ADR-341-repo-wiki-current-only-and-strict-data.md` |
| **ADR-342** | **正式验证归 L4、证据绑定 proposal、breaker 先观察（DEC-L5-03）** | 验证器与 Unfreeze 治理归 decay-engine，DTO 归 L0；FormalEvidence 绑定 proposal/digest/generation/signals；Strict 单点裁决；propose→collect→commit；NaN/未知节点/截断 fail-closed | ✅ Accepted(2026-11-28) | `ADR-342-l4-formal-evidence-and-proposal-binding.md` |
| **ADR-343** | **候选 CI 隔离与子进程资源边界（DEC-L5-04）** | 注册字节预算；candidate 新于 active 且属后代并绑定 CI；临时目录物化、spec/workspace 指纹分离；stdout/stderr 上限；Unix 进程组与 Windows 进程树回收；DFS 迭代 | ✅ Accepted(2026-11-28) | `ADR-343-candidate-ci-isolation-and-resource-bounds.md` |
| **ADR-344** | **L0 知识端口与通用 HNSW 所有权（DEC-L5-05）** | WikiEntry/Query/Embedding/端口归 L0；HnswStore 归 nexus-compute；MAS 经端口与 L4 消费，删除 L9→L5 生产边；L10 KnowledgePorts 保持 GATED | ✅ Accepted(2026-11-28) | `ADR-344-l0-knowledge-ports-and-hnsw-ownership.md` |
| **ADR-345** | **统一 ExecPolicy、取消 drain、AccessSet 与 ResourceGate（DEC-L5-06）** | 共享 runtime 强制策略；ToolCallSet 有界 drain 与守恒报告；drain/cleanup 共享绝对 deadline；reads/writes 资源语义与 RAII gate；Budget→provider→resource→lane 准入；共享 arbiter 防重复扣费 | ✅ Accepted(2026-11-28) | `ADR-345-tool-policy-cancellation-and-resource-gate.md` |
| **ADR-346** | **性能门单一口径与 strict ghost（DEC-L5-07）** | formal `/7` 关键词；恢复 HNSW 1K bench；wiki median/p95 口径分明；bench strict ghost；L5 src 触发；Wiki/Tool/Post audit 观测；新阈值先校准 | ✅ Accepted(2026-11-28) | `ADR-346-performance-gate-truthfulness.md` |
| **ADR-347** | **GATED 面接线/退役窗口与文档三态（DEC-L5-08）** | LIVE/GATED/RETIRED 与生产可达性一致；generator/MAS/router 如实 GATED；删除不存在成功事件主张；补 r2_unfreeze 与 mca+hooks CI；文档/contract/index 同批更新 | ✅ Accepted(2026-11-28) | `ADR-347-gated-surfaces-and-documentation-truth.md` |

### 11.1 ADR 降级追溯

**ADR-001 沙箱降级路径**:

```
设计目标(gVisor)
    ↓ [技术约束:Windows 平台 gVisor 不可用,gVisor0.4 仍处实验阶段]
降级方案:seccomp 风格进程级隔离 + tokio::process 沙箱
    ↓ [进一步约束:WASM 沙箱未启用,无 wasmtime 依赖]
当前实现:Linux 走 `seccore/src/gvisor.rs` 的真实 runsc 沙箱(检测 + OCI bundle + 子进程启动);非 Linux 平台与未注入 runtime 时降级为 seccomp 风格进程级隔离 + tokio::process(旧述「`sandbox.rs:474` 注释"当前实现为降级版本"」为幽灵引用,该注释已不在代码中）
    ↓ 后续路径
可重启路径:引入 wasmtime + WasmEdge 重建 WASM 沙箱(gVisor 在 Linux CI 验证)
```

**ADR-005 向量检索降级路径**:

```
设计目标(SQLite + sqlite-vec HNSW)
    ↓ [技术冲突:sqlite-vec 0.1.9 Rust binding 需 sqlite3_auto_extension + unsafe]
冲突:违反 `#![forbid(unsafe_code)]` crate 级属性(§2.2 依赖铁律延伸,工程红线 §6.1)
    ↓ 降级方案
历史方案 1(已替代):内存 KNN,适用 10-1000 entry scale
当前方案(ADR-344):通用 HNSW 归 L0-B `nexus-compute/src/vector/`,repo-wiki 只持有知识索引生命周期并提供兼容 re-export；继续禁止 sqlite-vec 的 unsafe 绑定
```

***

## 12. 目录结构索引

### 12.1 根目录

```
D:\Chimera CLI\
├── .cargo/
│   └── config.toml              # Cargo配置(linker、incremental、SQLITE_ENABLE_FTS5)
├── .github/
│   └── workflows/
│       ├── audit.yml             # 每日cargo audit + PR触发
│       ├── fuzz.yml              # tag触发fuzz(8 target × 300s，Linux CI)
│       ├── release.yml           # tag触发5平台build + docker + release
│       └── test-install-scripts.yml
├── crates/                       # **39 个 crate 源码**(v2.29.0-omega 在途,见 §3 索引 + §3.11 可达性清单;架构减法批次删 auto-dpo/model-router + 新增 router-traits,ADR-193 两批次退役 router-traits、整并 lsct-tiering 入 cmt-tiering,39 = 30 生产可达 + 9 GATED + 0 冻结孤岛,棘轮实测 reachable=30/frozen=0/new_gaps=0,口径以 check_crate_reachability.sh 输出为准)
│   ├── nexus-core/          (L1)
│   ├── event-bus/           (L1)
│   ├── nmc-encoder/         (L2)
│   ├── hcw-window/          (L2)
│   ├── mlc-engine/          (L2)
│   ├── scc-cache/           (L3)
│   ├── cmt-tiering/         (L3)
│   ├── seccore/             (L4)
│   ├── decay-engine/        (L4)
│   ├── qeep-protocol/       (L4)
│   ├── repo-wiki/           (L5)
│   ├── gsoe-evolution/      (L5)
│   ├── osa-coordinator/     (L6)
│   ├── kvbsr-router/        (L6)
│   ├── faae-router/         (L6)
│   ├── sesa-router/         (L6)
│   ├── pvl-layer/           (L7)
│   ├── gqep-executor/       (L7)
│   ├── mtpe-executor/       (L7)
│   ├── ssra-fusion/         (L7)
│   ├── parliament/          (L8)
│   ├── decb-governor/       (L8)
│   ├── quest-engine/        (L9)
│   ├── gea-activator/       (L9)
│   ├── efficiency-monitor/  (L9)
│   ├── chimera-mas/         (L9)
│   ├── mcp-mesh/            (L10)
│   ├── csn-substitutor/     (L10)
│   ├── chtc-bridge/         (L10)
│   ├── mca-gateway/         (L10)
│   ├── chimera-tui/         (L10)
│   └── chimera-cli/         (L10)
├── docs/
│   ├── architecture/
│   │   ├── README.md
│   │   └── CODE_WIKI.md       # 本文件
│   ├── grafana/
│   │   ├── README.md
│   │   └── dashboard.json
│   ├── release/
│   │   └── release_guide.md
│   └── tui/
│       └── README.md
├── examples/
│   ├── config.sample.toml
│   └── config.sample.yaml
├── fuzz/                         # Fuzz测试(独立workspace)
│   ├── Cargo.toml
│   └── fuzz_targets/             # 8 个 target(与 fuzz/Cargo.toml [[bin]] 及 fuzz.yml matrix 同步)
│       ├── cacr_budget_parse.rs
│       ├── checkpoint_deserialize.rs
│       ├── config_section_parse.rs
│       ├── event_serialize.rs
│       ├── harness_spec_parse.rs
│       ├── quest_parse.rs
│       ├── seccore_sandbox.rs
│       └── sse_parse.rs
├── scripts/
│   ├── setup-gpg-signing.ps1
│   ├── verify-p0-cleanup.ps1
│   ├── check_fuzz_config.ps1
│   ├── verify_docker_locally.ps1
│   └── (对应的.sh脚本)
├── tests/                        # Workspace根E2E测试
│   ├── e2e/                      # E2E target(注册于根 Cargo.toml [[test]]；清单与计数以 manifest 现取)
│   ├── security/
│   │   └── owasp_top10.rs       # OWASP A01-A10渗透测试
│   └── stress/
│       └── week7_stress.rs      # 1000次压测
├── .config/                      # nextest.toml(测试画像 default/ci-fast/full/stress/slo)
├── agents.md                     # 项目规则权威副本(另见 .claude/ .qoder/ .trae/ 派生面)
├── Cargo.toml                    # Workspace根配置(members 为 crate 数权威源)
├── Cargo.lock
├── Dockerfile                    # 多阶段distroless镜像
├── CHANGELOG.md                  # 版本演进史
├── README.md                     # 项目首页
├── LICENSE                       # Apache-2.0
├── install.ps1                   # Windows安装脚本
├── install.sh                    # Linux/macOS安装脚本
└── test_version_verification.ps1 # CI版本校验模拟
```

### 12.2 Crate内部标准布局

```
my-crate/
├── Cargo.toml          # version.workspace=true, edition.workspace=true
├── src/
│   ├── lib.rs          # 公开API导出 + #![forbid(unsafe_code)] + prelude
│   ├── types.rs        # 核心类型定义
│   ├── config.rs       # 配置解析(Figment多源)
│   ├── error.rs        # 错误类型(thiserror enum)
│   └── ...             # 功能子模块
├── benches/            # Criterion基准测试
│   └── *.rs
└── tests/              # 集成测试 + proptest
    ├── integration.rs
    └── proptest.rs
```

### 12.3 关键文档入口

| 文档 | 路径 | 用途 |
| ----------------- | ---------------------------------------------------------------------------------------------------- | ------------------------------ |
| **CODE\_WIKI.md** | [docs/architecture/CODE\_WIKI.md](file:///d:/Chimera%20CLI/docs/architecture/CODE_WIKI.md) | **本文件** — 架构权威源 |
| 项目规则 | [.trae/rules/nuxus规则.md](file:///d:/Chimera%20CLI/.trae/rules/nuxus规则.md) | 全局规则、红线、async/SQLite/安全 |
| 项目命令 | [.claude/CLAUDE.md](file:///d:/Chimera%20CLI/.claude/CLAUDE.md) | 环境设置、常用命令、CI/CD |
| CHANGELOG | [CHANGELOG.md](file:///d:/Chimera%20CLI/CHANGELOG.md) | Week 1-8验收记录 + v1.0.0-omega GA |
| README | [README.md](file:///d:/Chimera%20CLI/README.md) | 项目首页、安装、快速开始 |
| 从零搭建终极文档 | [AETHER\_NEXUS\_OMEGA\_从零搭建终极文档\_v3.md](file:///d:/Chimera%20CLI/docs/architecture/AETHER_NEXUS_OMEGA_从零搭建终极文档_v3.md) | 工程实施升级参考(已落位 docs/architecture,2026-08-30 复核) |
| 模块级优化报告 | [AETHER\_NEXUS\_OMEGA\_模块级系统性优化分析报告.md](file:///d:/Chimera%20CLI/docs/architecture/AETHER_NEXUS_OMEGA_模块级系统性优化分析报告.md) | 模块优化主参考(已落位 docs/architecture,2026-08-30 复核) |

***

## 附录: 版本历史

| 版本 | 日期 | 主要里程碑 |
| ---------------------- | -------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| v1.0.0-omega | 2026-06-28 | GA发布，34 crate全覆盖，3000+测试全绿 |
| v1.4.0-omega | 2026-07-09 | L1-L10全部34 crate功能完整，E2E测试体系建立 |
| v1.5.7-omega | 2026-07-12 | 首个含GitHub Release artifacts的版本 |
| v1.7.0-omega | 2026-07-14 | TUI完整重构(M0-M6)，P0安全修复，Scoop/Homebrew分发 |
| v1.8.0-omega | 2026-07-15 | TUI企业级套件 + v3.1 M0 引擎骨架 + 8 项 TUI 决策 |
| v2.0.0-omega | 2026-07-22 | `chimera-mas` 多 Agent 协同子系统(ADR-026,35→37 crate) |
| v2.1.0-omega | 2026-07-24 | 四象限稳定分工 + WSJF 调度(ADR-027) |
| v2.2.0-omega | 2026-07-25 | Part II 七项闭环能力(ADR-028,INV-7/INV-8) |
| v2.3.0-omega | 2026-07-26 | Phase A 架构审计 + Phase B TUI 收尾 + Phase C 治理 |
| v2.3.1-omega | 2026-07-26 | 发布流程补救(patch) |
| v2.4.0-omega | 2026-07-26 | `nexus-contracts` L0 + `omega-learner` L6(ADR-033) |
| v2.8.0-omega | 2026-07-29 | polish-v2.7 Phase 1-6 合并发布(closure Stage A) |
| v2.9.0-omega | 2026-07-30 | L10 深度打磨与跨层优化(P0/P1/P2/P3 全档) |
| v2.10.0-omega | 2026-07-31 | L8 协调度量接线闭环 + 推理悖论红线风控(ADR-063) |
| **v2.11.0-omega** | **2026-07-31** | **L8 Parliament 深度优化第二轮(ADR-064):M1 override 度量盲区修复 + M2 多维共识质量 + M3 悖论风险模型 + M4 委托可维护性;event-bus** **`publish_batch`** **原语;`arc-swap`** **优化 O(R×T) clone** |
| v2.12.0\~v2.13.0-omega | 2026-08-01 | MCA PANTHEON + 形式化验证器 M0 |
| v2.14.0\~v2.19.0-omega | 2026-08-02 | P2 Sprint 14 项任务全量交付 |
| v2.20.0-omega | 2026-08-03 | PROBE HCW-Sparse 深度优化完整闭环(P-1\~P3,38 crates,126 NexusEvent,ADR-070/071) |
| v2.21.0-omega | 2026-08-04 | CLI --help 规整化 + LLM 统一入口(`chimera llm` 子命令 + TUI `/model`；旧述 `/llm` slash 系幻影，注册表与 git 历史均无) |
| v2.22.0-omega | 2026-08-07 | MCA token 效率深度优化(coalescing + token\_estimate + 亲和缓存) |
| v2.24.0-omega | 2026-08-08 | Phase 9 三环循环元架构重组收尾(P9-T12)+ RUSTSEC-2026-0217/0222/0223 修复 |
| v2.25.0-omega | 2026-08-08 | Milestone B 全部交付 B-1\~B-6(RL 共享类型/Ambient Mode/九层防御/PlatformGroundingSpec/Agent Grep CLI/关键路径) + Milestone C R2 解冻前置 + Milestone D RL 全栈三位一体闭环 |
| **v2.26.0-omega** | **2026-08-11** | **Concord TUI 重构 W0~W11 全部收尾（**此处「全部收尾」指波次工程收口，不等于清单内每项均已落码**：W8~W11 若干子项实测未接线/未注册，逐项现状的唯一权威源是 docs/tui/README.md 的「Concord 重构 W7~W11 新增能力」节）:SlashCommandRegistry 53 命令注册 + `/` 一级整合(ADR-075) + Chat/Quest 双轨会话模式(ADR-076) + ApprovalMode 动态 Shift+Tab(ADR-074) + NewlineGate 闸门(ADR-078) + i18n 中英门户 + 10 份 ADR-074~083 落档;9954 passed / 0 failed** |
| **v2.27.0-omega** | **2026-08-19** | **Phase 10 §16 跨层协同闭环审计修复正式发布(W1-W7:经验卡片组合根 + Quest 生命周期桥 + 卡片生成触发点 + 事件协议补齐 + mpsc 双清单对齐 + 合成闭环 + 奖励缺口);NexusEvent 136→144;10836 passed / 0 failed;权威基线升级(ADR-085 双态收编)** |
| **v2.27.1-omega** | **2026-08-20** | **GPG 签名补发 + MCA E2E 超时加固(无功能性变更)** |
| **v2.28.0-omega** | **2026-09-02 发布提交 `af62e44` 已落(tag 待推)** | **Phase 1-5 Ch12 波次 W1-W26 全部收尾:ComputeBridge 双运行时 + ShardedBus 分片总线双跑 + CausalGraph 归因(ADR-132)+ 供应商漂移守卫 + 利用率双口径(ADR-157)+ payload 双跑(ADR-158);新增 5 crate(39 app-server/40 session-store/41 mas-sched/42 nexus-hook/43 nexus-subagent,38→43);ADR-095\~160 治理;ADR-160 可达性棘轮(28 可达/15 孤岛,后经 ADR-177 重分类 14+1 GATED)+ event\_types.rs 镜像退役;11587 passed / 0 failed(2026-09-02 重测);\[2.28.1\]/\[2.28.2\] 在途补丁登记** |

***

## 13. 8 位资深专家分布式深度分析摘要 (Code Wiki v2.0 专属)

> **生成日期**: 2026-07-23(初版)· 2026-07-30(v2.8.0-omega 基线同步)· 2026-07-31(v2.11.0-omega 基线同步)· 2026-08-01(v2.13.0-omega 同步)· 2026-08-02(v2.19.0-omega 同步)· 2026-08-05(v2.21.0-omega 同步)· 2026-08-09(v2.25.0-omega 同步)· 2026-08-11(v2.26.0-omega 同步)· 2026-08-20(v2.27.1-omega 同步)· **2026-08-30(v2.28.0 在途同步)**
> **生成方法**: superpowers-main 极致深度思考 + staff-engineer-mode 按 surface 路由专家 + 6 个并行 Task 子代理深度源码分析 + 7 处 Cargo.toml 实证修正
> **分析基线**: `Cargo.toml` workspace.package.version = `2.28.0-omega`(2026-09-06 核验时点值,发布提交 af62e44 2026-09-02 落;现行 version 见本文顶部三方一致块),**成员数与可达性以 `Cargo.toml` `workspace.members` + `scripts/check_crate_reachability.sh` 现测为准**(本行旧值「42 members / 32 可达 + 9 冻结孤岛 + 1 GATED / reachable=32 frozen=9」为 2026-09-17 M13 时点快照,现势为 **41 members = 32 生产可达 + 9 GATED + 0 冻结孤岛**,见 §3.11)**,**测试基线见 `docs/reports/` 最新回归报告**(旧登记 11794 passed / 0 failed = 2026-09-17 M13 提交态全量回归实测 = M12 基线 11787 + 本分支新增 7 测试;架构减法/三层锁变更后待重测)**,**NexusEvent 变体数以 `crates/event-bus/src/types.rs` 现计**(旧登记 145 为时点值,event\_types.rs 镜像已退役)
> **时点声明(2026-08-30)**:本节 §13.2~13.6 的**明细数据为 Code Wiki v2.0(2026-07-23)编制时的 v1.x/v2.19 时点快照**(如"TUI 17 面板""38 crate 中 33 依赖"等),保留为历史证据;一切当前口径以本文档 §1(身份/测试规模)、§3(crate 索引 + §3.11 可达性现状)、§5(事件系统)与顶部三方一致块为准。

### 13.1 专家团队组建

| 专家 ID | 角色 | 10+ 年经验方向 | 重点分析 Surface |
| ------- | ------ | ------------ | ---------------------------------------------------------------------------------------------------------------------- |
| **E01** | 首席架构师 | 分布式系统/架构治理 | **11 层架构(L0 + L1-L10) + 42 crate(M10 批次后 27 可达/14 孤岛 + 1 GATED)依赖铁律 + ADR 实证** |
| **E02** | 安全架构师 | 零信任/红蓝对抗 | L4 Security(seccore/decay-engine/qeep-protocol)+ OWASP A01-A10 |
| **E03** | 记忆系统专家 | 神经形态 AI/认知架构 | L2 Memory(nmc-encoder/hcw-window/mlc-engine) + L3 Storage(scc-cache/cmt-tiering) |
| **E04** | 路由算法专家 | 运筹学/优化理论 | L6 Router(osa-coordinator/kvbsr-router/faae-router/sesa-router) + EDSB 概率均衡 |
| **E05** | 生产系统专家 | SRE/DevOps | CI/CD 5 平台 matrix + Docker distroless + release pipeline + 5 platform binary |
| **E06** | 认知科学专家 | 思维模型/任务分解 | L7 Execution(pvl-layer/gqep-executor/mtpe-executor/ssra-fusion) + L8 Parliament(parliament/acb-governor/decb-governor) |
| **E07** | 任务调度专家 | 调度算法/PDCA | L9 Quest(quest-engine/gea-activator/efficiency-monitor/chimera-mas) + Part II 7 闭环 |
| **E08** | 前端交互专家 | TUI/UX 工程 | L10 Interface(chimera-tui/chimera-cli/chtc-bridge/mcp-mesh/csn-substitutor) |

### 13.2 6 个并行子代理深度分析结果

| 子代理 | 分析 surface | 关键发现 |
| ------------------- | -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **子代理 1** (E01) | **38 个 Cargo.toml** 穷举审计 | **8 处不一致**(已 7 处修正):seccore/mcp-mesh 虚标依赖;decay-engine/qeep-protocol/auto-dpo/gsoe-evolution 中度虚标;repo-wiki 虚标 dashmap;v2.4.0-omega 新增 nexus-contracts/omega-learner 已纳入索引 |
| **子代理 2** (E02) | L4 Security 全部 3 crate 源码 + OWASP 测试 | 4 层防御模型(SecCore Sandbox + Merkle Audit + ASA + QEEP);OWASP A01-A10 全部覆盖;A02(加密)用 SHA-256 链式哈希;A03(注入)用零信任白名单 + Merkle 拦截 |
| **子代理 3** (E03) | L2/L3 全部 6 crate 源码 | HCW 重要性评分:`score = w1·recency + w2·frequency + w3·relevance`(实现在 `hcw-window/src/selector.rs`);MLC 四级基于访问频率 + 时间衰减;NMC 5 模态加权融合 |
| **子代理 4** (E04) | L6 全部 4 crate 源码 | OSA 5 维稀疏掩码(Routing/Context/Memory/Audit/Budget);EDSB 概率均衡 O(1) 散列;FaaE 工具即专家语义匹配;SESA 三层路由(前置→掩码→稀疏→激活) |
| **子代理 5** (E05) | .github/workflows + Dockerfile + release.yml | 5 平台 matrix(WoA + Linux x86\_64/aarch64 + macOS x86\_64/aarch64);`fail-fast: false`;Docker distroless/cc-debian12 + nonroot UID 65532;HEALTHCHECK + RUST\_BACKTRACE=1;fuzz 委托 Linux CI(Windows-GNU 不可用) |
| **子代理 6** (E06/E07) | L7/L8/L9 全部 11 crate + chimera-mas 16 子模块 | PVL 5 步反馈闭环(produce→verify→diff→refine→commit);ACB 自适应预算 + DECB 动态紧急预算;TTG 三级思考切换(Quick/Standard/Deep);LHQP 检查点 MessagePack;INV-7 预算触发 LRU 淘汰 Warm/Cold(非 Hot);INV-8 归档单调 Hot→Warm→Cold→Ice |
| **子代理 7** (E08) | L10 全部 5 crate 源码 | TUI 17 面板(v1.8: 14+3 新增);5 IDE 适配器 enum dispatch(VSCode/Vim/Emacs/IntelliJ/Zed);MCP Mesh 进程内消息 + 事件总线(无 HTTP);CSN 降级链 + 相似度匹配;5 平台 binary 3.44MB |

### 13.3 7 处 Cargo.toml 实证修正清单 (Code Wiki v2.0 核心交付)

| # | crate | v1 描述 | v2.0 实证(基于 Cargo.toml) | 性质 |
| - | ---------------- | -------------------------------------------------- | ------------------------------------------------------------------------------------------- | --------------------------- |
| 1 | `seccore` | 11 依赖(含 wasmtime/rusqlite/dashmap/uuid/nexus-core) | **8 依赖**:tokio · serde · sha2 · hex · chrono · tracing · thiserror · event-bus | **严重虚标**(5 项实际无) |
| 2 | `decay-engine` | 7 依赖(含 tokio/serde/chrono/nexus-core/event-bus) | **3 依赖**:thiserror · dashmap · tracing | **严重虚标**(4 项实际无) |
| 3 | `qeep-protocol` | 9 依赖(含 serde/tracing/nexus-core/event-bus) | **5 依赖**:tokio · uuid · chrono · dashmap · thiserror | **严重虚标**(4 项实际无) |
| 4 | `auto-dpo` | 9 依赖(含 dashmap/rand/chrono/uuid/nexus-core) | **6 依赖**:event-bus · tokio · serde · serde\_json · thiserror · tracing | **中度虚标**(5 项实际无) |
| 5 | `gsoe-evolution` | 10 依赖(含 rand/dashmap/chrono/uuid) | **8 依赖**:tokio · serde · anyhow · thiserror · tracing · ndarray · event-bus · nexus-core | **中度虚标**(4 项实际无) |
| 6 | `mcp-mesh` | 14 依赖(含 reqwest/axum/sha2/hex/nexus-core/seccore) | **9 依赖**:tokio · serde · anyhow · thiserror · tracing · uuid · chrono · dashmap · event-bus | **严重虚标**(6 项实际无,HTTP 实际未启用) |
| 7 | `repo-wiki` | 12 依赖(缺 prometheus-client) | **15 依赖**(新增 prometheus-client,移除虚标 dashmap) | **轻度虚标 + 漏标** |

### 13.4 关键不变量与约束编码

| 不变量 | 编码位置 | 触发条件 | 动作 |
| -------------------------------------- | ------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- | ------------------------------------------- |
| **INV-7 上下文预算界** | `chimera-mas/src/invariants.rs` `InvariantChecker::check_inv7_context_budget()`（`invariants.rs:275`；两条约束 = 单 Agent 驻留 ≤ `effective_capacity`、全局 `m_total ≤ m_budget × 0.9`） | `m_total > m_budget × MEMORY_BUDGET_UTILIZATION`（常量 `MEMORY_BUDGET_MB = 130` @ `invariants.rs:87`、`MEMORY_BUDGET_UTILIZATION = 0.9` @ `invariants.rs:95` ⇒ 阈值 117 MB；`nexus-contracts-memory/src/memory/quota.rs:85`+`:88` 另有同值镜像） | 早退返回 `MasError::TokenBudgetExceeded`（**检测型，不执行淘汰**；Hot 256 条 LRU 与 Warm/Cold 降级由归档调度独立负责，见 `archive/mod.rs:28`） |
| **INV-8 归档单调性** | `chimera-mas/src/invariants.rs` `InvariantChecker::check_inv8_archive_monotonicity()` | 检测到 Cold→Warm 升级请求 | `InvariantChecker::check_inv8_archive_monotonicity()` 以 `?` 早退返回 `MasError::ArchiveMonotonicityViolated`（调用点 `archive/scheduler.rs:123` 的 `trigger`；该模块自述见 `archive/scheduler.rs:15`） |
| **MAX\_AGENT\_DEPTH = 5** | `chimera-mas/src/orchestrator.rs:49` 的 `pub const MAX_AGENT_DEPTH: usize = 5`（`nexus-contracts-memory/src/memory/quota.rs:91` 镜像同值；`delegation.rs` 内该常量出现 0 次） | 深度 = 1(根) + 子任务级数;5 级时叶子必须 leaf | 委托拒绝,返回 `MasError::MaxDepthExceeded`（`MasError` enum 实测 40 个变体，变体名以 `crates/chimera-mas/src/error.rs` 为准） |
| **`#![forbid(unsafe_code)]`** | **46/46 crate** 的 `src/lib.rs` 顶部属性区（2026-10-20 现取；旧值 41/41 为拆分前时点。实测**无一处位于第 1 行**——前导是 `//!` 模块文档注释；`grep -l` 口径 46/46 命中） | 任何 unsafe 块 | `rustc` 编译失败 |
| **Critical 事件 mpsc** | `event-bus/src/bus.rs` `publish_critical()` | `SkepticVeto`/`RedTeamAudit`/`AsaIntervention`/`BudgetExceeded`/`AgentTaskFailed` | mpsc fan-out,保证送达 |
| **BudgetExceeded severity = Critical** | `event-bus/src/registry.rs`(`NexusEvent::severity()`,`define_event_registry!` 注册表展开生成) | 任何 BudgetExceeded 事件 | `severity()` 必须返回 `EventSeverity::Critical` |

### 13.5 与三方权威源的一致性声明（⚠ **本表是 v2.19.0 时点快照，✅ 只对该时点成立**：表中 version / crate 数 / 测试规模 / 事件数 / Critical 名单均已被后续批次超越，现势值按本文顶部「三方一致性」块与 `docs/reports/` 最新回归报告现取，勿照抄本表）

| 权威源 | 字段 | 值 | 一致性 |
| -------------------------------------- | ------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --- |
| `Cargo.toml` workspace.package.version | version | `2.19.0-omega` | ✅ |
| `Cargo.toml` `[workspace.members]` | crate 数 | **38**(含 chimera-mas + nexus-contracts + omega-learner + mca-gateway) | ✅ |
| `CHANGELOG.md` v2.19.0-omega | 测试规模 | 8455(含 MCA 亲和体系 + P3 Sprint:ASA PPO/贝叶斯平均/DelegationExecutor 超时映射/CoordinationMetricsCollector 上限锁/ConsensusQualityMetrics 熵基归一化/gVisor benchmark) | ✅ |
| `event-bus/src/types.rs` | event 变体 | 129(74 v2.3.1 → +7 Agent → +28 v2.x → +3 观测事件 → +6 MCA Affinity → +11 至 v2.20.0 快照,2026-08-05;与 §11 表头一致) | ✅ |
| `crates/chimera-mas/Cargo.toml` | 内部依赖 | 24 个 workspace 成员 | ✅ |
| `nuxus规则.md` §3.4 | 当前阶段 | 第三阶段(模块级系统性优化) | ✅ |
| `.claude/CLAUDE.md` §1 | 工具链 | `D:\Chimera CLI\.toolchain\`,GNU stable | ✅ |
| `project_memory.md` Hard Constraints | Critical 事件数 | 14(含 R2Freeze/R2Rollback/AffinityQuotaExhausted/CheckpointSaved/ConsensusReached/SlowConsumer/OrphanCall/SkepticVeto/VetoOverridden/RedTeamAudit/BudgetExceeded/AgentTaskFailed/AsaIntervention/R1ShadowRollback) | ✅ |

### 13.6 关键架构洞察(分布式分析沉淀)

★ **Insight 1 — L1 上帝 crate 现象**:`nexus-core` 与 `event-bus` 是跨层依赖密度最高的核心节点（具体数量以各 `Cargo.toml` 与依赖图现取）。两者构成 L1 上帝节点,任何核心 API 变更需 major 版本升级。改进方向:内环/外环重组(参考 `三环循环_十层接口_元架构重组深度分析.md` Phase 0;**Phase 0 评估已于 2026-08-04 完成,P9-T1**);v5.0 P2 引入 `nexus-contracts` 零依赖契约层作为 L0 解耦基底(ADR-033)。

★ **Insight 2 — L6 Router 耦合面(现状)**:`osa-coordinator` 曾被记为 L6 router 的星型中心;**该星型已消解** —— `kvbsr-router`/`faae-router`/`sesa-router`/`omega-learner` 对 `osa-coordinator` **无生产依赖边**(仅注释提及)；各 crate 的完整依赖以自身 `Cargo.toml` 现取。共享类型定义点:`OmniSparseMasks` = `crates/nexus-contracts-sparse/src/sparse/omni_masks.rs:46`,`SparseMask<T>` = `crates/nexus-contracts-sparse/src/sparse/masks.rs:53`(ADR-033 基底 + P2-W5.2/P9-T3 上提)。

★ **Insight 3 — chimera-mas 协同广度**:`chimera-mas` 作为 L9 hub 通过 L0 知识端口、L0-B HNSW 与 L4 formal/治理消费跨层能力；A10 后不再直接依赖 L5 repo-wiki/gsoe-evolution，也不再把 L6 RiskLevel 混入知识风险类型。依赖数量以各 `Cargo.toml` 现取，不在本文登记。

★ **Insight 4 — 双通道事件总线的工程价值**:`event-bus` 的 Normal 通道(broadcast)+ Critical 通道(mpsc fan-out)设计,有效解决"事件静默丢失"问题(Week 6 SSRA 教训 + Week 7 4 crate 遵循)。

★ **Insight 5 — 三重悖论在 Chimera 的具体映射**:① 记忆悖论:MLC 基于访问频率的冷热迁移无法区分任务相关性,OSA 静态稀疏掩码无法替代 MemCon 式自适应;② 推理悖论:**全 crate 面**(成员数见顶部三方一致块)跨层协调成本存在阈值,SkepticVeto 可被策略性利用;③ 进化悖论:GSOE/AutoDPO 验证器层级为 L3(执行反馈),存在"奖励黑客"游戏化风险。改进方向:R2 形式化验证器(L4/L5)跃迁,落地前无条件冻结(ADR-042 已落地);P5.3 ImmuneSystem facade 三探针(ADR-046)实时监控悖论状态。

### 13.7 后续工作建议

1. **Code Wiki v3.0 路线图**:接入 LLM 自动审计脚本,每周自动对比 Cargo.toml 与文档,检测虚标/漏标(本版本已完成 7 处修正)
2. **专家评审固化**:8 位虚拟专家角色模板化,纳入 PR review 流程
3. **ADR 自动降级追溯**:ADR-001/005 降级路径用 mermaid graph 渲染,纳入 CI 文档构建
4. **INV-7/INV-8 不变量 proptest 强化**:chimera-mas 1000 次 proptest 已落地,可推广到其他关键不变量

***

**NEXUS-OMEGA** — Ω-Sparse · Ω-Compress · Ω-Evolve · Ω-Event

> Code Wiki v2.0 · 2026-07-23 · 8 位专家分布式深度分析交付物

### 🔖 v2.26.0-omega 同步批注（2026-08-15 追加）

> **基线状态**（**当时快照**，2026-10-10 标注；现值见本文顶部「三方一致性」行与 `scripts/doc_count_freeze.txt` 三键）：**v2.26.0-omega**（2026-08-11）· **38 crates** · **136 NexusEvent 变体**（types.rs 枚举 + metadata() 双重验证）· **9,954 tests passed / 0 failed**
>
> **★ R2 解冻影子期标注**：R2（GSOE×AutoDPO 约束 RL）仍处解冻影子期（≥14 天，2026-07-29 rev4 治理签署），五要素 fail-closed 门禁持续生效，五关键词（constrained\_rl / r2\_policy / train\_r2 / GsoeAutoDpoRL / evolve\_with\_constrained\_rl）CI 扫描继续生效。ADR-042 无条件冻结 + ADR-043 影子模式 + ADR-053 rev4 治理签署全部有效。
>
> **订正（2026-10-08 / v3.5 W6-2，按盘上实况；上一行的结论不变，仅把论据改对）**：
> ① 观察期的比较单位已由 `ADR-053-rev2` 决策 3A′ 从“日历日”改为**独立评估批次**（≥14 个无变体结转的批次），`ADR-053-rev4` 再细化为“≥14 独立批次 + min(Wilson, bootstrap) 单侧 95% 下界 > 0.5”⇒ 本段“≥14 天”是 rev1 时点残留；**2026-07-29 是 rev4 的治理签署日，不是影子期起算日**。
> ② 五关键词**没有独立的 CI 扫描 job/门**：现测 `.github/workflows/*.yml` 与 `scripts/*` 对其各 **0 命中**；实际守卫是 `tests/e2e/r2_freeze_violation_e2e.rs` 的源码文本断言（11 处命中，随全量回归在 CI 跑）——“有守卫”为真，“CI 关键词扫描”为假。另 `scripts/check_r2_shadow_redlines.ps1` 扫的是**另一组信号**（Python 进程 / 网络外发 / apply-promote-activate-deploy-enable / 梯度符号），覆盖面仅 `crates/gsoe-evolution/src/rtl_shadow.rs` 与 `crates/omega-learner/src/rtl_seam.rs` **两个文件**，且**未登记于 `scripts/gate_manifest.toml`**（不在 91 门内）⇒ 不得把它当全仓 R2 红线门叙述。
> ③ 影子期**从未起算**：`crates/chimera-mas/src/shadow/readiness.rs` 的 `SHADOW_PERIOD_DAYS_REQUIRED = 14` 只比较调用方传入的 `shadow_period_days`字段，盘上无起算时间戳；`ShadowModeOrchestrator` 在生产链**零构造**（消费者仅 chimera-mas 再导出 + `#[cfg(test)]` + e2e）⇒ 任何“已满 14 天/14 批次”的说法在盘上无支撑，解冻判据目前**不可计时也不可判定**。
>
> **★ RL 开发闸门（Rust-First,2026-08-15 治理决策）**：现阶段只做 Rust 侧；Python 侧（RL 版）训练服务仅保留规划（`docs/architecture/rl-client-protocol.md` 协议契约保留为设计资产，Python 服务实体禁止实施）；待整个 Rust 系统彻底成熟并稳定运行后（R2 解冻 + 稳定性观察期通过）再开启 RL。权威源：`.trae/rules/nuxus规则.md` §1.4 / `AGENTS.md` §1.2。

### 🔖 v2.27.1-omega 同步批注（2026-08-20 追加）

> **基线状态**（**当时快照**，2026-10-10 标注；现值同上）：**v2.27.1-omega**（2026-08-20）· **38 crates** · **144 NexusEvent 变体**（types.rs 枚举 + metadata() 双重验证，2026-08-19 实测）· **10,836 tests passed / 0 failed**
>
> **★ Phase 10 §16 跨层协同闭环已发布收编**：v2.27.0-omega（2026-08-19）正式发布（W1-W7 全波次闭环），v2.27.1-omega（2026-08-20）为 GPG 签名补发 + MCA E2E 超时加固。ADR-085 双态治理已收编：权威口径从 136（v2.26.0-omega）升级为 144（v2.27.0-omega），`check_doc_consistency.ps1` GAP-F2 自然消除。在途 8 事件见 §5.6 已转为发布记录。

---

## 14. v3.4.0 §4.1/§4.2 三态差异登记（2026-11-19 现取）

> **判据口径**：本仓「**代码是事实源，文档是投影**」；仅当主张属安全/契约硬约束时以文档为准——本节登记的条目**均不属**该类。
> **判定三态**：`已一致` / `文档滞后` / `代码待补`。
> **取数纪律**：每条「事实源」列都是 2026-11-19 当场实跑的命令或磁盘路径；未取数的写「未取数」。
> **覆盖范围说明**：本节登记 §4.1 的 6 条结构/计数主张 + §4.2 的 10 条组件主张（抽样自该表 60+ 行）。§4.2 剩余行多为同一病根（「落地方案」列写成「新增 crate」而实际落在既有 crate 子模块），按本节同一判据处理，需要时按「事实源」范式增量补登。

| 文档主张 | 代码现状 | 判定 | 事实源 | 处置 |
|---|---|---|---|---|
| §4.1 L1 把 `token-ledger`、`segment-aware-per` 列为 `event-bus` 内部扩展 | 两子系统已随 ADR-312 物理退役（B5 提交 `2abc977b`：token_ledger 603 行 / segment_per 479 行删除） | `文档滞后` | `crates/event-bus/src/lib.rs:141-143`（四撤主张面退役 NOTE）；`git grep -n "segment_aware" -- "crates/**/*.rs"` = 0 命中 | 改文档：该两行标「已退役（ADR-312）」 |
| §4.1 L1 把 `model-router` 列入扩展清单 | crate 已物理删除 | `文档滞后` | `Test-Path crates/model-router` = False；本文 §3.12 表（提交 `38c72e6`，ADR-172） | 改文档：删条目并指向 §3.12 |
| §4.1 L3 把 `lsct-tiering` 列为独立 crate | 已整 crate 并入 `cmt-tiering` | `文档滞后` | `Test-Path crates/lsct-tiering` = False；`crates/cmt-tiering/src/lsct/` 在盘；本文 §3.12 表（`bd3b10a`，ADR-193 批次二） | 改文档：标「已并入 cmt-tiering」 |
| §4.1 L8 把 `acb-governor` 列为 crate | 已退役删除（ADR-182，M10 2026-09-16） | `文档滞后` | `Test-Path crates/acb-governor` = False；`Cargo.toml:279` 注释；本文 §3.12 表（`697b6c2`） | 改文档：删条目并指向 §3.12 |
| §4.1 L10 写 `chimera-tui(22面板…)` | 现取 `PanelId` = **30**；焦点环 `REGISTERED_FOCUS_ORDER` = **29** | `文档滞后` | `crates/chimera-tui/src/types.rs:50`（enum）、`:288-326`（焦点环 29 项）、`:337`（`ALL`，30 项）；不变式 `ALL == REGISTERED_FOCUS_ORDER ∪ {InjectionStrategy}`（`:335`） | 改文档：写「面板数以 `PanelId` 现取为准」 |
| §4.1 基线「38 crate / 144 NexusEvent / 10836 tests」与「基线 38 + 新增 ~15 = ~53 crates」 | 现取 `workspace.members` = **48**；`nexus_event_variants` = **155**；测试 passed 数不登记 | `文档滞后` | `Cargo.toml` `workspace.members`（48 条）；`scripts/doc_count_freeze.txt:25`（`nexus_event_variants = 155`） | 改文档：删计数，改权威源指针 |
| §4.2 `experience-card-bus`（L1 / 🟢 / `event-bus` 内部扩展） | 已实现：`ExperienceCardBus` + `GlobalCardStats` | `已一致` | `crates/event-bus/src/experience_card_bus.rs`；`crates/event-bus/src/lib.rs:139`（`pub mod`）/`:220`（导出） | 无需动作 |
| §4.2 `experience-card-viz`（L10 / 🟢 / `chimera-tui` 新增面板） | 已实现且注册进焦点环 | `已一致` | `crates/chimera-tui/src/panels/experience_card_viz.rs`；`crates/chimera-tui/src/types.rs:319` | 无需动作 |
| §4.2 `conflict-degradation`（L2 / 🟢 / `mlc-engine` 内部扩展） | 已实现为 `DegradationChain`（Hybrid/SemanticOnly/KeywordOnly/Empty 四态） | `已一致` | `crates/mlc-engine/src/pyramid.rs:124`（`DegradationChain`）/`:108-111`（检索策略） | 可选：文档补模块名 `DegradationChain` |
| §4.2 `six-class-feedback-integrator`（L4 / 🟢 / 「`error-signature-collector` 内部」） | 已实现，但载体是 seccore 的**兄弟模块**而非 `error-signature-collector` | `已一致`（落地方案列偏差） | `crates/seccore/src/execution_feedback.rs:32`（`ExecutionFeedbackIntegrator`）/`:26`（消费 `nexus_contracts::experience_card::ExecutionStatus`） | 改文档：落地方案列改为 `seccore/src/execution_feedback.rs` |
| §4.2 `injection-strategy`（L2 / 🟢 / 「`hcw-window` 内部扩展」） | 已实现为 `MemoryPyramid::inject_context`，载体在 `mlc-engine` | `已一致`（载体偏差） | `crates/mlc-engine/src/pyramid.rs:417`（`inject_context`）/`:436-444`（动态卡片→用户消息前、人格→系统提示末尾） | 改文档：落地方案列改为 `mlc-engine/src/pyramid.rs` |
| §4.2 `variant-pool`（L5 / 落地方案「新增 `variant-pool` crate」） | 实际为 `parliament` 内模块 | `文档滞后` | `crates/parliament/src/variant_pool.rs`；`crates/parliament/src/lib.rs:110` `pub mod variant_pool;`；`Test-Path crates/variant-pool` = False；ADR-051 决策「不新建 crate」 | 改文档：落地方案改「`parliament` 内部扩展」 |
| §4.2 `hils-attention`（L2 / 🟡 新增 crate `crates/hils-attention`） | 已实现，但内嵌 `hcw-window` | `文档滞后` | `crates/hcw-window/src/hils.rs:6`（注明「ADR-049 决策 1（hils-attention 内嵌 hcw-window，保持 38 crate 基线）」）；`crates/hcw-window/src/lib.rs:69` `pub mod hils;`；`Test-Path crates/hils-attention` = False | 改文档：标「内嵌 hcw-window」 |
| §4.2 `error-signature-collector`（L4 / 「新增 `error-signature-collector` crate」） | 实际为 `seccore` 内模块 | `文档滞后` | `crates/seccore/src/error_signature_collector.rs`；`Test-Path crates/error-signature-collector` = False | 改文档：落地方案改「`seccore` 内部扩展」 |
| §4.2 `runtime-auditor`（L10 / 「新增 `runtime-auditor` crate」） | 实际为 `efficiency-monitor` 内的 `auditor` 模块 | `文档滞后` | `crates/efficiency-monitor/src/auditor.rs`；`Test-Path crates/runtime-auditor` = False | 改文档：落地方案改「`efficiency-monitor` 内部模块」 |
| §4.2 `rl-client`（L1 / 🟢 / 「`rl-client` 升级」） | 实际为 `chimera-cli` 内的 feature-gated 模块（默认 off） | `文档滞后` | `crates/chimera-cli/src/rl_client.rs:1-4`；`crates/chimera-cli/src/lib.rs:110-111`（`pub mod rl_client;`）；`Test-Path crates/rl-client` = False | 改文档：落地方案改「`chimera-cli` 内 feature-gated 模块」 |
| §4.2 `experience-card-system` 与 `on-demand-synthesizer`（L2 / 「新增 crate」） | 两者均为 `mlc-engine` 内模块 | `文档滞后` | `crates/mlc-engine/src/lib.rs:58` / `:76`（`pub mod`）+ `:126-127`（导出）；`Test-Path crates/experience-card-system` / `crates/on-demand-synthesizer` 均 False | 改文档：落地方案改「`mlc-engine` 内部模块」 |
| §4.2 `experience-card-generator`（L7 / 「新增 `experience-card-generator` crate」） | 实际为 `pvl-layer` 内模块 `card_generator` | `文档滞后` | `crates/pvl-layer/src/card_generator.rs`（`ExperienceCardGenerator`）；`Test-Path crates/experience-card-generator` = False | 改文档：落地方案改「`pvl-layer` 内部扩展」 |
| §4.2 `process-score-calculator`（L7 / 「新增 `process-score-calculator` crate」） | 实际为 `pvl-layer` 内模块 `process_score` | `文档滞后` | `crates/pvl-layer/src/process_score.rs`；`Test-Path crates/process-score-calculator` = False | 改文档：落地方案改「`pvl-layer` 内部扩展」 |
| §4.2 `dynamic-verification-depth`（L7 / 「新增 `dynamic-verification-depth` crate」） | 实际为 `pvl-layer` 内模块 `dynamic_depth` | `文档滞后` | `crates/pvl-layer/src/dynamic_depth.rs:28`（`VerificationDepth`）；`Test-Path crates/dynamic-verification-depth` = False | 改文档：落地方案改「`pvl-layer` 内部扩展」 |

**本节小结（2026-11-19 现取）**：登记 **20** 条主张 —— `已一致` **5** 条 / `文档滞后` **15** 条 / `代码待补` **0** 条。`文档滞后` 的主导病根是「落地方案」列把既有 crate 子模块写成「新增 crate」（13 条），其余 2 条为已删/已并 crate 仍留在 §4.1 架构图与基线计数（`model-router`/`acb-governor`/`lsct-tiering`/`token-ledger`/`segment-aware-per`、22 面板、38/144/10836）；`已一致` 的 5 条中 2 条存在「落地方案列载体写错」的局部偏差（`six-class-feedback-integrator` 与 `injection-strategy`），功能本身已落地。**未发现「文档主张为硬约束且代码未做到」的条目，故 `代码待补` 为 0** —— 若后续新增安全/契约类硬约束主张，须按「文档为准」单独裁决。

### 14.1 v3.4.0 §10（L5 Knowledge）对照表回执（2026-11-30 现取，ADR-337 后果节承诺闭环）

> **背景**：ADR-337（gsoe-evolution 面收敛）后果节承诺「剩余偏差（v3.4.0 §10 对照表）登记于 CODE_WIKI 由后续文档波次统一回执」；本节即该回执。§10 全章为 L5 设计规范来源，但按基线文档头部注 E 属「愿景口径示例不可照抄」；本表逐节登记 §10 设计组件 → 代码现实落点。
> **判据口径**：与 §14 相同（代码是事实源）；事实源列为 2026-11-30 现取。

| §10 设计组件 | 代码现状落点 | 判定 | 事实源 |
|---|---|---|---|
| §10.1 四套原子算子（Draft/Improve/Debug/Crossover） | `gsoe-evolution` 内模块 `four_operators`（未新建独立 crate，头部注 E 与 ADR-049 内嵌口径一致） | `文档滞后`（载体） | `crates/gsoe-evolution/src/four_operators.rs`（`AtomicOperatorTrait:143` / `OperatorContext:73` / 四算子 `:181/:219/:264/:335`）；`Test-Path crates/four-operators` = False |
| §10.2 三因子父本选择器（Quality+Progress+Novelty，UCB+Softmax+冷却） | `gsoe-evolution` 内模块，`RandomSource` 可注入、评分纯函数、选择有状态（ADR-340 三分离） | `已一致` | `crates/gsoe-evolution/src/three_factor_selector.rs`（`RandomSource:37` / `ThreeFactorSelector:88-161`） |
| §10.3 AEGIS-GSOE 四阶段（digest→plan→generate→select） | `gsoe-evolution` 内模块 `aegis`（AEGIS-lite 降级设计，ADR-050+ADR-049 决策 1 否决新建 `aegis-engine` crate）；Stage4 Critic 含 R2 三重守护 | `文档滞后`（载体） | `crates/gsoe-evolution/src/aegis/`（`AegisPipeline::run_once` `aegis/mod.rs:142`；`critic.rs` `run_m0_guard:235`）；lib.rs `:37-40` 偏差记录 |
| §10.4 变体隔离池（VariantPool） | L8 `parliament` 内模块（ADR-051 决策不新建 crate，§14 表 §4.2 `variant-pool` 行已登记同一结论） | `文档滞后`（层与载体） | `crates/parliament/src/variant_pool.rs`；`crates/parliament/src/lib.rs` `pub mod variant_pool` |
| §10.4 CheckpointPreserver（保留历史最佳 + 停止策略） | `gsoe-evolution` 内模块，`should_stop` 停止策略 `MAX_ATTEMPTS_BEFORE_STOP=10`（RSIBench 78.26% 发现落地） | `已一致` | `crates/gsoe-evolution/src/checkpoint_preserver.rs`（`evaluate:110` / `should_stop:136` / 常量 `:83`） |
| §10.5 Skill 生命周期状态机（Probationary→Active→Archived） | `repo-wiki` 内模块 `skills::lifecycle`（MSCE 三态 + proptest），经 `chimera wiki --skills` 生产消费（W-V 前四工作流 G-3 接线） | `已一致` | `crates/repo-wiki/src/skills/lifecycle.rs`（`SkillLifecycleManager`）；`crates/chimera-cli/src/commands/wiki.rs:241` |
| §10.1 `OperatorContext` 引用 `dual_experience_bank`（文档自相矛盾：§4.2 列 L5 新增 crate / §7.2 列 L2） | DualExperienceBank 唯一归属 L2 `mlc-engine`（ADR-338 裁决）；L5 经 `CardQuery` 依赖倒置消费，无直接依赖 | `文档滞后`（ADR 已裁） | `crates/mlc-engine`（ADR-338）；`crates/gsoe-evolution/src/four_operators.rs:38-48`（`CardQuery` trait） |
| §4.2 `grpo-trainer`（L5 / 在线 GRPO / 🔴 v4.0 计划） | 未落地（与文档标注一致）；Rust 侧 RL 开发闸门下仅保留规划，`r2_path`/`r2_unfreeze` feature 门默认关闭 | `已一致`（计划态） | `crates/gsoe-evolution/Cargo.toml` `[features]`（`default=[]`）；基线文档 §17.3（仅保留规划，禁止实施） |
| §10.1/§16.4 示例代码（`UnboundedSender` / Top-K `sort_by` / `nexus_contracts` 根导出 / §16.4 四事件名） | 均不可照抄：现实现为 bounded mpsc（容量 4096）/ `select_nth_unstable*` / mod 级导出；§16.4 事件名在 `nexus-events` 零命中（经验卡片走 `ExperienceCardBus` 双流） | `文档滞后`（头部注 E/D 已警示） | 基线文档头部注 D/E；`crates/event-bus/src/experience_card_bus.rs`；ADR-347 决策 4 |

**本节小结（2026-12-03 修订；2026-11-30 现取基线）**：登记 **9** 条 §10 对照 —— `已一致` **4** 条 / `文档滞后` **5** 条 / `代码待补` **0** 条。**本表只覆盖 v3.4.0 文档 §10 的 9 条组件的载体落点，不构成对整个 L5 面的行为性结论**；原措辞「`文档滞后` 全部为载体偏差，无行为性偏差；L5 面无『文档硬约束未达成』项」已按代码事实撤销，理由如下：
> ① **并非全部是载体偏差**：本表末行（§10.1/§16.4 示例代码）判定即非载体偏差 —— 文档示例写 `UnboundedSender`、Top-K `sort_by`、`nexus_contracts` 根导出与 §16.4 四事件名，现实现为 bounded mpsc（容量 4096）、`select_nth_unstable*`、mod 级导出，且 §16.4 四事件名在 `crates/nexus-events/src/types/` 零命中（经验卡片走 `crates/event-bus/src/experience_card_bus.rs` 双流），属**行为/接口形态偏差**（该行原判定「文档滞后（头部注 E/D 已警示）」成立）。
> ② **L5 面存在 §10 之外的接线缺口**：2026-12-03 L5 契约头对拍实测 —— `repo-wiki` 的 `WikiUpdated` 事件在**生产装配面零投递**。注入点 `WikiStore::with_event_bus`（`crates/repo-wiki/src/store.rs`）的全仓调用点仅本 crate 自测与 `crates/repo-wiki/tests/write_cancellation_contract.rs`；L10 侧两条 WikiStore 生产构造点（`crates/chimera-cli/src/db_open.rs::open_wiki_store` 与 `crates/chimera-cli/src/composition.rs` 的 `WikiWorkflowPlane::get`）均只调 `WikiStore::open` ⇒ `crates/repo-wiki/src/store/writer.rs` 的 `publish_wiki_updated` 在 `ctx.bus` 为 `None` 时静默 `return`，消费方 `crates/efficiency-monitor/src/auditor.rs` 的 `count("WikiUpdated")` 生产恒 0。已按三态口径在 `crates/repo-wiki/src/lib.rs` 契约头登记为 **GATED**（变体仍被真实构造，故机器派生的 `PRODUCERS: 1 WikiUpdated` 不变——`scripts/crate_contract.py` 的口径是「src/ 内构造点」，非「生产已投递」，见 `crates/event-bus/src/lib.rs` 的「装配态口径」段）。
> ②-更正（2026-12-12，W-V8 P1）：上段「生产装配面零投递 / 已按三态口径登记为 GATED」为 2026-12-03 快照，**现状已 LIVE** —— 生产装配面已注入 EventBus（`crates/chimera-cli/src/db_open.rs:59` 的 `open_wiki_store_with_bus` 与 `crates/chimera-cli/src/db_open.rs:102` 的 `open_wiki_store_with_bus_and_config` 均 `with_event_bus(bus)`），后者由 `crates/chimera-cli/src/commands/wiki.rs:158` 与 `crates/chimera-cli/src/composition.rs:914` 调用，`publish_wiki_updated` 真实投递；`crates/repo-wiki/src/lib.rs` 契约头已同批由 GATED 改判 LIVE。历史计数行不改写。
§10 对照至此由 §14.1 统一承接，ADR-337 后果节承诺闭环；后续 L5 文档引用 §10 时以本表为落点对照权威。**L5 面的整体一致性须另按「模块面 LIVE/GATED/RETIRED + 生产接线」口径逐面核验，不得由本表的 9 条外推。**

