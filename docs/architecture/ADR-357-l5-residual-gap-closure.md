# ADR-357：L5 残余缺口闭合——观测接线、契约死面、取消语义与配置边界（DEC-L5-17 ~ DEC-L5-21）

- 状态：Accepted（2026-12-03，Task 1~3 实施并验证；提交 `c9f33878` / `b046c97e` / `04151b45`）
- 日期：2026-12-03
- 决策键：DEC-L5-17、DEC-L5-18、DEC-L5-19、DEC-L5-20、DEC-L5-21
- 关联：ADR-354（L0 工作流契约与 `TaskKind::IoBound` 路由）、ADR-355（共享 DAG 内核抽取）、ADR-356（govd 真依赖 DAG）、ADR-349（D-01 写提交边界）、ADR-350（写队列有界化）、ADR-347（公开面三态治理）、ADR-344（L0 知识端口与 HNSW 所有权）；规格 `.trae/specs/audit-and-refactor-l5-knowledge-layer/spec.md`（§1.7 冲突台账 R-01~R-03、§2.1 诊断表 A1/A2/A3/A4、§8.1 决策表）

## 背景

L5 波次重构（ADR-340~356）已收口，但本轮穷尽式审计在其之后仍确认四组残余缺口。前两组影响**契约真实性**（代码与注释/契约面不一致），后两组影响**资源与配置边界**。本 ADR 只记录「做什么决策」，具体实施分 Task 1~3 落地。

**A1（观测断链，P1）——`WikiUpdated` 生产零投递。**
`crates/chimera-cli/src/db_open.rs:43-48` 的 `open_wiki_store(db_path)` 是 L5 唯一的生产 WikiStore 构造出口，它**不注入事件总线**；`crates/repo-wiki/src/store/writer.rs:246-262` 的 `publish_wiki_updated` 在 `ctx.bus` 为 `None` 时**静默 return**（`crates/repo-wiki/src/store.rs:376` 的插槽初值即 `None`）。后果是 `crates/efficiency-monitor/src/auditor.rs:461-462` 的 `count("WikiUpdated")` **恒为 0** ⇒ RuntimeAuditor「经验沉淀率」分子恒 0，指标在结构上不可能反映真实沉淀。
更严重的是**注释与事实相反**：`crates/repo-wiki/src/store/writer.rs:240-241` 明写「auditor 把 `count("WikiUpdated")` 计入经验沉淀维度分子」，读者据此认为接线已完成（R-01）。
`crates/repo-wiki/src/store.rs:432-437` 的 `with_event_bus` 插槽机制本身是好的（写线程经 `Arc<Mutex<Option<EventBus>>>` 即时可见），缺的只是**生产装配点的注入**。进程内唯一的事件总线实例在 `crates/chimera-cli/src/composition.rs:1091`（`EventBus::new()`），经 `crates/chimera-cli/src/composition.rs:895-897` 的 `AppContext.bus` 暴露；`crates/chimera-cli/src/commands/wiki.rs:146` 与 `:227-230` 是 wiki 命令的两处 store 取得点，但命令面当前**拿不到 bus**（`crates/chimera-cli/src/commands/mod.rs:231` 只传 `&ctx_ref(&ctx)?.workflow`）。

**A2（契约死面，P1）——`WorkflowKind::WikiIndexRebuild` 有定义无实现。**
`crates/nexus-contracts/src/spec/workflow_contract.rs:110-125` 声明 `WorkflowKind` 七变体，`WikiIndexRebuild` 在 `:114`；但 `crates/repo-wiki/src/workflow/handler.rs:120-147` 的 `into_registry` 只注册 `WikiIngest`/`WikiSearch`/`SkillLoad` 三种 ⇒ 该变体全仓**零 handler、零测试**（R-02）。可观测后果是 `crates/repo-wiki/src/workflow/mod.rs:309-338` 的 `build_graph_and_nodes` 按 kind 查表，缺失即 `InvalidInput("no handler registered for kind ...")`：任何按契约提交 `WikiIndexRebuild` 的调用方都会在提交面被拒。而 HNSW 重建（`crates/repo-wiki/src/store/hnsw.rs:82-87` 单飞闸 + `:173-189` 三重闸门发布 + epoch CAS）是 L5 最重的 CPU 任务，当前**不走统一调度**，无资源门、无审计、无 deadline。

**A3（取消语义，P2）——启动间隔 limiter 的等待不响应取消。**
`crates/repo-wiki/src/workflow/mod.rs:442-446` 的启动间隔 limiter 获取点传入的是 `CancellationToken::new()`（**永不取消**的令牌），且 `let _ = ...` **丢弃**了 `LimitOutcome`，无法区分「取消」与「限流窗口结束」（spec §9.2 风险登记项）。
须诚实记述其**当前可见度**：`crates/nexus-compute/src/workflow/runner.rs:206-247` 的 `wrap_node` 用 `tokio::select!` 把节点 future 与 `ct.cancelled()` 竞速，取消时内核 **drop 节点 future**，连带 drop 掉 `limiter.acquire(...)` 的等待 ⇒ **端口层今天已经能及时取消**。因此 A3 的残余缺口是**实现层的语义空洞**（等待本身不响应取消，只被内核 drop 兜住；`LimitOutcome` 被丢弃），而非端口层可观测的滞留。相应地，红灯测试取**结构锁 + 行为护栏**双重形态（见「决策 3」）。

**A4（配置边界，P2）——`WikiConfig` 无范围校验。**
`crates/repo-wiki/src/types.rs:35-81` 的 `read_pool_size`（`:42-43`）与 `write_queue_capacity`（`:79-80`）仅有 `#[serde(default)]`，无范围校验、无 `validate()`。`crates/repo-wiki/src/store.rs:359-367` 把 `write_queue_capacity` **clamp 为 1 并告警**，`crates/repo-wiki/src/store.rs:386` 把 `read_pool_size` **`.max(1)`**——都是静默降级：配置者写 `read_pool_size: 0` 得到的不是显式失败，而是一个「看起来生效了」的错配配置。
同仓已有 fail-closed 先例：`crates/gsoe-evolution/src/config.rs:50-101` 的 `GsoeConfig::validate` 逐项越界显式 `ConfigError`，并以 `crates/gsoe-evolution/src/config.rs:18` 的 `MAX_ROLLOUT_COUNT = 65_536` 作为上界锚点。

**A5/A6（公开面三态，P3）——零消费者公开项的治理口径。**
`crates/repo-wiki/src/knowledge_ports.rs` 的 `WikiTextEmbedder`（`:86`）等公开项与 `crates/gsoe-evolution/src/lib.rs` 契约头声明的模块面，部分处于「已声明但零生产消费者」状态。ADR-347 已确立「可达≠被用」的三态治理口径（GATED/RETIRED），但**何时可删**尚无统一判据。

## 决策

**DEC-L5-17（A1）：观测断链修接线，不改指标口径。**
生产装配路径必须注入进程内唯一的事件总线，使 `WikiUpdated` 真实投递；**不**改动 `efficiency-monitor` 的 `count()` 语义、**不**改「经验沉淀率」的定义。
- 接线点：`crates/chimera-cli/src/db_open.rs:43-48` 增加带 bus 的构造入口（`open_wiki_store` 保持既有签名不变，新入口承担注入），`crates/chimera-cli/src/composition.rs:1091` 的 `EventBus::new()` 实例是唯一注入源；wiki 命令面（`crates/chimera-cli/src/commands/wiki.rs:146`、`:227-230`）从组合根取同一实例，**不得新建第二个 bus**。
- `crates/repo-wiki/src/store.rs:432-437` 的 `with_event_bus` 语义**不变**（`Arc<Mutex<Option<EventBus>>>` 插槽，写线程即时可见）。
- 订正 `crates/repo-wiki/src/store/writer.rs:240-241` 的注释：改为「auditor 的 `count("WikiUpdated")` 计数点存在，但需生产装配注入 bus 才有真实投递」。
- 理由：依赖铁律规定跨层通信只走 Event Bus（L5→L9 的观测面必须经事件面，指标绕过事件面读内部状态是架构倒退）；`count()` 机制已为此设计；`WikiUpdated` 的存在意义即通知审计面，零投递等于该事件空转。

**DEC-L5-18（A2 契约补全 + A3 取消语义，规格 Task 2 同批）：补契约实现，不删契约变体；取消令牌必须可取消。**
`WorkflowKind::WikiIndexRebuild` 补真实 handler（映射 `crates/repo-wiki/src/store/hnsw.rs` 的重建路径），**不**删除该 L0 契约变体；同批修正 A3 的取消语义。
- handler 注册于 `crates/repo-wiki/src/workflow/handler.rs:120-147` 的 `into_registry`（与既有三 kind 同表）。
- 资源类别为 `Cpu`（重建是纯 CPU 密集），且必须经 `ComputeBridge::route` 派发（ADR-349 决策 1 的唯一计算资源路由入口；`crates/repo-wiki/src/workflow/mod.rs:619-663` 的 `run_cpu_via_bridge` 是既有落点）。
- 重建的 epoch CAS 语义**必须保持**：`crates/repo-wiki/src/store/hnsw.rs:173-189` 的三重闸门（取消哨兵 / epoch 校验 / 版本单调 CAS）不得退化，旧图不得覆盖新状态。
- **（A3 同批）** `crates/repo-wiki/src/workflow/mod.rs:442-446` 的 limiter 获取点改传**运行/节点级取消令牌**，并按 `LimitOutcome::Cancelled` 与「限流窗口结束」分流；参照实现语义见 `crates/nexus-compute/src/workflow/resource.rs:105-127` 的 `ExecutionLimiter::acquire`（进入时先裁决 `is_cancelled`；等待中 `select!` 取消臂返回 `Cancelled`；**取消不耗 token**）。
- 理由：HNSW 重建当前无资源门、无审计、无 deadline，是真实治理缺口；删除契约变体比让实现适配一个缺失的公共类型更贵（ADR-354 已确立 L0 契约面为跨 crate 公共面）。A3 的残余缺口是**实现层语义空洞**（等待本身不响应取消、只被内核 drop 兜住；`let _ =` 丢弃 `LimitOutcome` 使调用方无法区分「窗口结束」与「被取消」），一旦 limiter 等待移出内核 drop 作用域即立刻显形为滞留。

**DEC-L5-19（A4）：配置边界 fail-closed，越界显式失败。**
`WikiConfig` 增加边界校验，越界值**显式拒绝**，不再静默 clamp。
- `crates/repo-wiki/src/types.rs:35-81` 增加 `validate()` 与上界常量；`crates/repo-wiki/src/store.rs:359-367`（写队列 clamp + 告警）与 `:386`（读池 `.max(1)`）的静默降级路径改为调用 `validate()` 后显式失败。
- `WikiStore::open` 与配置反序列化入口**必须**调用 `validate()`，否则配置项仍可绕过。
- 错误面：与 `crates/gsoe-evolution/src/config.rs:52-100` 同口径的 `ConfigError` 风格（库层 `thiserror`，显式说明越界项与合法区间）。
- 上界取值以历史实测校准（规格 A-4，**中**不确定性）：先取 SQLite 连接数惯例的保守上界（读池 64 / 写队列 65_536，后者对齐 `crates/gsoe-evolution/src/config.rs:18` 的既有先例），实施时以实测数据定稿并回写本 ADR。
- 理由：静默 clamp 违反「不静默回退」；同仓 `GsoeConfig` 已有 fail-closed 先例可循。

**DEC-L5-20（A5/A6）：公开面先标注后删除。**
零生产消费者的公开项**先按 ADR-347 三态口径标注**（GATED/RETIRED），**不在本波次删除**；删除须待一个 major 迁移窗口后另行评估。
- `crates/repo-wiki/src/knowledge_ports.rs:84-120`（`WikiTextEmbedder` 等）与 `crates/gsoe-evolution/src/lib.rs:9-40` 的模块面状态登记，标注口径与 `crates/chimera-cli/src/knowledge_ports.rs:1-12` 的既有 GATED 声明一致。
- 理由：删除是不可逆 API 变更，需一个 major 的迁移窗口；先标注即已消除「可达≠被用」的误判，收益与风险之比最优。

**DEC-L5-21（治理范围）：零消费者治理只治 L5，不做全仓治理。**
本波次治理面**限定 L5**（`repo-wiki` + `gsoe-evolution`）；全仓零消费公开面治理是独立波次，前置条件是建立「零消费 API」的机器门。
- 理由：本规格范围即 L5（规格 §0.2）；全仓治理需先有可机械执行的判定口径，否则只能靠人工枚举，产出不可复现。

## 备选方案

- **A1 改指标口径**（auditor 改读 WikiStore 内部指标而非事件计数）：否决。破坏「跨层通信只走 Event Bus」的依赖铁律；`count()` 机制已为此设计；且事件投递量增加是接线的正常代价，不是缺陷。
- **A1 在 wiki 命令内新建第二个 bus**：否决。会产生第二条事件流，`AppContext.bus` 的订阅者收不到 `WikiUpdated`，审计面依旧恒 0——等于既没修好又多了条总线。
- **A2 删除 `WorkflowKind::WikiIndexRebuild` 变体**：否决。重建是 L5 最重 CPU 任务，当前不走统一调度（无资源门/审计/deadline）是真实缺口；删契约比让实现适配缺失的公共类型更贵；L0 契约面一旦删除，跨 crate 调用方的适配成本不可逆。
- **A2 handler 不经 `ComputeBridge::route` 而直调重建路径**：否决。违反 ADR-349 决策 1 的「计算资源路由唯一入口」，且会绕过 IO/CPU 归因面。
- **A2 handler 资源类别选 `Io` 或新增 `CpuHeavy`**：否决 `Io`（重建是纯 CPU 密集，归错类别会误导归因面）；**暂不**新增 `CpuHeavy`（`ResourceClass` 五类已由 ADR-354 定档，新增变体是跨 crate 契约面扩张，超出本波次范围；若实测证明需要区分，可在后续波次以 ADR 形式加）。
- **A4 保留静默 clamp、只加告警**：否决。配置者写 `read_pool_size: 0` 得到的是「看起来生效了」的错配配置，错配在运行期表现为不可解释的性能特征；`crates/gsoe-evolution/src/config.rs:52-100` 已给出 fail-closed 的同仓先例。
- **A4 直接放宽到极大上界以免误伤**：否决。放宽上界不解决「静默降级」这一形态问题；且无上界的配置项使「配多大合适」成为无据猜测。
- **A5/A6 立即删除零消费者公开项**：否决。删除是不可逆 API 变更，需一个 major 的迁移窗口；先标注即消除误判。
- **A5/A6 本波次顺带做全仓零消费治理**：否决。全仓治理需先建立「零消费 API」的机器门，否则产出不可复现；且超出本规格范围。
- **A3 保持现状（永不取消的令牌 + 内核 drop 兜底）**：否决为「现状可接受」的显式登记，但**不否决修复**：现状使等待不响应取消、`LimitOutcome` 被丢弃，一旦 limiter 等待移出内核 drop 作用域即显形为滞留。采纳「改传可取消令牌 + 分流 LimitOutcome」，同时**不**宣称 A3 有端口层可观测滞留。

## 迁移与回滚

- **A1**：装配面加性变更——`open_wiki_store(db_path)` 保持既有签名不变，新增带 bus 的构造入口并由组合根调用；`WikiStore::with_event_bus` 语义不变；既有调用点零改动。行为变化：**`WikiUpdated` 从零投递变为真实投递** ⇒ `crates/efficiency-monitor/src/auditor.rs:461-462` 的经验沉淀率分子从恒 0 变为真实值 ⇒ 该指标的历史数值不可与修复前直接比较（登记为口径变更点，非回归）。回滚方式：revert 装配面注入改动即回到零投递形态（指标回到恒 0，无功能损坏）。
- **A2**：L0 契约**加性**（`WorkflowKind` 枚举不变、只补实现）⇒ 无破坏性变更。回滚方式：revert handler 注册改动，`WikiIndexRebuild` 回到「提交被拒」形态（契约死面复现，但不产生数据损坏）。
- **A3**：L5 适配层内部变更（limiter 获取点的令牌来源与 `LimitOutcome` 分流），公共面零变更。回滚方式：revert 适配层改动即回到现状（内核 drop 兜底的等效行为）。**行为等价性说明**：修复前后的端口可观测行为一致（内核 drop 已兜底），故本项**无**行为面回滚风险。
- **A4**：**行为收紧**——越界旧配置（`read_pool_size = 0` / `write_queue_capacity = 0` / 超上界）修复前静默降级、修复后**开始失败**。须在 `CHANGELOG.md` 与发布说明中明示，并给出合法区间文档。回滚方式：revert `validate()` 调用即回到静默降级形态（不涉及数据损坏；越界配置在修复后本就打不开库，无半写状态）。
- **A5/A6**：仅注释/契约头标注，无运行时行为变化。回滚方式：revert 注释改动。
- 全部四项均为**加性**变更，无数据库 schema 变更、无数据迁移、无新依赖、无新 crate、无新 NexusEvent 变体。

## 后果

- **正向**：A1 恢复「经验沉淀率」的可信度（Ω₆ 复用率的核心指标从结构上恒 0 变为可反映真实沉淀），并消除 `crates/repo-wiki/src/store/writer.rs:240-241` 的误导性注释；A2 使 HNSW 重建获得资源门、审计与 deadline 治理，`WorkflowKind` 七变体全部有实现（契约面与实现面一致）；A3 使限流等待自身可取消并区分「取消」与「窗口结束」（内核 drop 兜底的隐式依赖被显式化）；A4 使配置错误在装配期显式失败而非降级成不可解释的运行期特征；A5/A6 使零消费者公开面在三态口径下可判读。
- **负向**：A1 使 `WikiUpdated` 真实投递，事件量增加（`WikiUpdated` 载荷已含 `delta` 字段，UPSERT 命中记 0），并使 auditor 指标数值发生口径跳变（历史不可直接比较）；A2 增加一条重建执行路径（须保证 epoch CAS 不退化）；A4 使越界旧配置**开始失败**（行为收紧，升级前须体检配置）；A3/A5/A6 无运行时代价。
- **口径提示**：A1 的修复点是**接线**而非指标定义——「经验沉淀率」的分母与统计口径不变，变的只是分子从恒 0 变为真实计数；A4 的上界取值（读池 64 / 写队列 65_536）是**首版待校准值**，实施时以历史实测数据定稿并回写本 ADR，本文不登记经校准的最终数值。
- **治理提示**：本 ADR 覆盖 L5 的残余缺口闭合，**不**扩张为全仓零消费面治理（DEC-L5-21）；A5/A6 的删除须待一个 major 迁移窗口后另行评估（DEC-L5-20）。

## 实施回执（2026-12-03 回填）

| 决策 | 提交 | 实施偏差与证据 |
|---|---|---|
| DEC-L5-17（A1） | `c9f33878` | 新增 `open_wiki_store_with_bus`；`WorkflowPlane` 持共享 bus；`commands/mod.rs:231` 经 `ctx_ref` 传 `app_ctx.bus.clone()`；wiki search 走带 bus 入口。`skills`/`anchors` 经核实为**只读**（skills 的 outcome 只更新内存生命周期），保持无 bus。`wiki_updated_delivery` 2/2 绿（生产装配由 `RecvTimeout` 转绿）。 |
| DEC-L5-18（A2） | `b046c97e` | `WikiIndexRebuild` handler 已注册。**实施偏差（不改变决策意图）**：该 kind 因 SQLite 快照必须异步等待，外层走 `run_async` 而非 `run_cpu`（同步 `run_cpu` 无法 await，`block_on` 会阻塞 async worker）；纯 CPU 建图仍在 `spawn_blocking` 内经 `ComputeBridge::route` 路由，并以 task-local `NODE_CPU_TASK_KIND` 传递归因键。epoch CAS 与发布闸门原文未动。 |
| DEC-L5-18（A3） | `b046c97e` | per-run `CancellationToken` 经 `WikiShared.cancel` 传入 `execute`；`LimitOutcome::{Ready,Cancelled}` 穷举分流。结构锁字面量 `acquire(CancellationToken::new())` 已消失。 |
| DEC-L5-19（A4） | `04151b45` | 上界定稿 **读池 64 / 写队列 65,536**（首版保守值，仍标「待校准」）；`WikiConfig::validate()` 复用 `WikiError::InvalidInput`；`open_with_config` 在任何连接前校验；静默 clamp/`.max(1)` 已删除。`config_bounds_contract` 5/5。 |
| DEC-L5-20（A5/A6） | `04151b45` | repo-wiki：`WikiTextEmbedder` 与 `HnswStore` 兼容 re-export 标 GATED，其余候选经内部生产调用核实为 LIVE；**gsoe-evolution 候选模块经 Grep 核实全部维持 LIVE**（审计阶段的「上游 0」是只查 `chimera-cli/src` 而漏了 `composition.rs` 的 r2_unfreeze 路径与 crate 内部调用所致），未错标。两 `lib.rs` 非注释变更 = 0。 |
| DEC-L5-21 | 同上 | 治理面严格限定 L5，未做全仓零消费治理。 |

**验证汇总**（均 rc=0）：`cargo check -p chimera-cli --all-targets`；`wiki_updated_delivery` 2/2；`workflow_index_rebuild` 3/3；`workflow_limiter_cancellation` 2/2；`workflow_cancellation` 3/3；`store_read_hardening` 7/7；`workflow_dag_contract` 9/9；`config_bounds_contract` 5/5；`a4_strict_reads` 4/4；`a5_hardening` 12/12；`store_public_api` 25/25；两 crate clippy `-D warnings` 与 fmt。

**未验证/待办**：万级条目 HNSW 重建的 Rayon 分支（小样本仅覆盖 Inline）；`WikiUpdated` 真实 CLI ingest 的端到端审计计数；事件投递量增加的吞吐基线；Linux quiet runner 性能数据。
