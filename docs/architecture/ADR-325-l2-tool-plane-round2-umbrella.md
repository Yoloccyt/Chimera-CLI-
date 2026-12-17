# ADR-325: L2 工具层 Round-2 重构伞决策（统一内核深化 · 并行调度收口 · 审计链复活）

- **状态**: Accepted (2026-11-19)
- **决策人**: 用户四裁决（方案+全波次施工 / 统一内核深化 / 复活 nexus-hook 审计链 / 先 ff main 再开新分支）
- **施工方案**: `docs/reports/l2-tool-plane-refactor-plan-round2-2026-11-19.md`（本地保留，不入库——`.gitignore:72` 政策，上轮 L2 文档先例）
- **前置**: 上轮 L2 重构（2026-11-17，7 commit `d859dcc3..c61ce4d4`）与其执行报告 §四 登记的 7 项后续批
- **基线**: 2a9e599f（分支 `refactor/l2-tool-plane-round2`；origin/main = e9f522e2 为祖先，ff 176 commit）

## 1. 背景与问题

1. 上轮收口后遗留：LLM 面副作用真值源断链（tool_loop.rs:146-149 只读 descriptor 表）、PlanRunner 主循环仍消费 String 错误契约（typed 面已加性落地未消费）、legacy `run`/`run_with` 双调度入口并存、L0 `tool_admission` 批级准入契约零生产消费者、执行面零 NexusEvent（ADR-229 D5）、streaming 派发面读写分类仍是前缀表、2PC 死面未 feature 门化。
2. 任务级并行调度要求与既有「不新造调度器、点位级收割」裁决（上轮方案 §5；ADR-281/287/295）需要收口为单一调度内核。
3. 权威源差异：任务指定的 v3.4.0 权威文档不含工具层与并行调度专章（目录第 7 项 L2=Memory；全文「调度」0 命中），不能作为本轮设计依据。

## 2. 决策

- **D1 权威源置换**：L2 工具层规范权威源 = 上轮 L2 方案（§5/§6/§8）+ `docs/architecture/_blueprints/toolchain-r12/01-现状证据-工具执行链与并行调度.md` + ADR-229/231/233/234/235/281/284/287/295/300/310 族；v3.4.0 文档降级为愿景参考（仅 §11.3 作为 L6 工具裁剪关联参考）。
- **D2 波次范围**：12 波（W0 治理 / W3b / W4b / W-U2 / W-U1 / W5b / W-S / W-H / W6E / W2R / W7 / W-F）——上轮 7 项后续批全部收口，另加三项结构性深化（内核统一 / 批准入接通 / 审计链复活）。逐波原子 commit，独立可 revert。
- **D3 统一内核**：`PlanRunner::run_with`（依赖就绪派发）定为唯一调度内核；legacy `run` 层屏障语义（ADR-281 混层分段）经独立 ADR（施工时现取号，预案 ADR-326）裁决后 delegate 化并私有化保留一个版本窗；逃生门 `CHIMERA_PLAN_KERNEL=legacy`。确定性不变式：写节点相对执行序保持 + 波内声明序稳定（ADR-281）+ 节点 id 归因。
- **D4 批准入载体**：LLM turn 派发接 L0 `tool_admission::BatchPlan/BatchPolicy/BatchReport`（既有零消费者契约，不新造类型）；三层额度各归其位——BatchPolicy=turn 节流 / BoundedToolScheduler lane+provider=provider 保护（ADR-234 A2-1 取序不动）/ PlanGuards.max_parallel=计划窗口；禁止第四层额度。
- **D5 审计链复活（修订 ADR-229 D5）**：nexus-hook PreToolUse/PostToolUse 执行面复活——L10 `HookedToolProvider` 装饰器挂 `UnifiedExecutorAdapter` 调用边界（**依赖铁律：hook 只挂 L10→L9，gqep-executor(L7) 不依赖 nexus-hook(L9)**）；`hook.*` 事件变体已在注册面（composition.rs:470-475），不新增事件变体；config 门控默认 off（零默认行为变化）；hook 超时不阻塞执行；PreToolUse deny = fail-closed。独立 ADR 落档（预案 ADR-327）。
- **D6 typed 终点**：PlanRunner 主循环消费 `execute_typed`（L0 `ToolExecResult`），全实现逐个覆盖后 `execute`/`execute_node` deprecated 一个版本窗；`from_legacy_err` 前缀解析脚手架登记退役排期；文案兼容映射表随 ADR 登记。
- **D7 2PC feature 门**：mcp-mesh 2PC 面（quantum/ + mesh execute_transaction/WAL）feature 门 `mcp-transaction` 化，默认关闭编译；`chimera mcp` 诊断面 cfg 门控降级提示；重开条件沿用上轮裁决（多 server 原子性真实场景 + server 侧自研参与者协议可用）。
  > **⚠ 2026-11-19 W2R 实施期改判（历史文档只加注不改写）**：D7 前提失效——`quantum/superposition` 已随 ADR-284 升为生产出口（`superposition_query` + `participant_client` 基座），quantum 模块不再是纯死面；`Mesh` 结构体深度编织 2PC 字段（wal_store/participant_client/prepare_phase/事件发布），门化需把活面拆出 quantum 或大规模拆分 Mesh 结构，运行时收益为零（死面仅占编译树）。**改判：W2R 不做 feature 门化**，维持既有登记态（McpToolExecutor deprecated 面 + commands/mcp 诊断语义保留 + mcp-transaction 重开条件原文）；如未来需门化，前置 = superposition 迁出 quantum 独立模块（独立 ADR）。
- **D8 文档口径**：方案文档与执行报告本地保留不入库；ADR 入库（`!docs/architecture/ADR-*.md` 豁免）；记忆按项目域存储更新并同步 `MEMORY.md` 索引。

## 3. 与 CI 域的正交性

本轮全部波次为运行时工具执行面（L0/L7/L9/L10）。CI 域并行调度（govd 体系，ADR-315/316/319/323）不在本轮施工范围；唯一交集是 W7 向 `gate_manifest.toml` **登记新门**（清单喂料，不重写调度器）。governance-shadow 对拍 job 退役（机检条件 ci.yml:551-556 已写死）属 CI 域独立批。

## 4. 行为变化登记（V 系延续，本轮 V10-V17）

| # | 波 | 变化 | 回退 |
|---|---|---|---|
| V10 | W3b | 用户 declared readonly 的 MCP 工具在 LLM 面按只读审批（原一律 Write 最严） | env 开关 off 逐位回退 |
| V11 | W4b | 错误归因从字符串前缀 → typed Display（文案映射表随 ADR）；V8 层间熔断点翻回 | revert |
| V12 | W-U2 | dispatch 归因键 call_id → BatchReport seq（进程内，无外部可观测差异） | revert |
| V13 | W-U1 | exec --plan 节点执行序：层屏障 → 依赖就绪（结果归因不变，时序/日志序变化） | env 逃生门 |
| V14 | W-U1 | 混层场景并行度提升（分段 → 写屏障独占窗口） | env 逃生门 |
| V15 | W5b | quest DagMode 判据升级（env 声明或依赖推断可用） | revert |
| V16 | W-S | streaming 面分类：text.echo/fs.read/fs.list 由误判 Write 改真值 ReadOnly | revert |
| V17 | W-H | hooks.enabled=true 时工具调用触发 Pre/PostToolUse（默认 off 零变化） | config off |

## 5. 风险与回滚

- 风险 R1-R10 与缓解见施工方案 §9（要点：W-U1 语义漂移由 ADR+proptest+逃生门三重护栏；hook 阻塞由超时+fire-and-forget+默认 off 护栏；2PC 门由 cargo-hack 双态覆盖）。
- 回滚：每波单 commit revert（逆序执行）；运行时逃生门先行、编译面 revert 兜底；全波无持久化 schema 变更，无数据一致性风险。
- 验收：全门 rc=0 + bench 阈值内（先实测后登记，ADR-239 D2 / ADR-296 规程）+ 行为变化全登记 + 六面批绿 + 终局 `--no-fail-fast --jobs 2` 全量。

## 6. 后续影响

- W-F 执行报告落 `docs/reports/`（本地）；执行后本索引行更新为施工完成态。
- `execute` deprecated 退役窗与 `from_legacy_err` 删除为下一版本窗独立小批。
- hook 完整 TUI 面板（新增 PanelId）另批登记。
- nexus-hook 复活后，W6 扩展中其「GATED 登记」处置被 D5 取代（复活而非封存）；chtc-bridge/client_v2/D4 处置照旧。
