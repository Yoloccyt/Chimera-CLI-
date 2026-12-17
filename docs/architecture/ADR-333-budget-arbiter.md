# ADR-333: 跨执行面预算仲裁面（BudgetArbiter）——重裁 ADR-325 D4「禁止第四层额度」

- **编号**：ADR-333
- **日期**：2026-11-22（草案落档；**状态：Accepted（2026-11-22，用户经第四波全量方案批准）**）
- **关联**：ADR-325（L2 工具层 Round-2 伞，D3 统一内核 / D4 三层额度）、ADR-234（取序）、ADR-281（层屏障语义）、ADR-330/331（L4 第二波，观测面奠基）、L4 第二波执行报告 `docs/reports/l4-wave2-and-scheduler-execution-2026-11-22.md`
- **施工方案**：本 ADR 批准后按 §5 清单实施；方案文档随执行报告本地留档（ADR-325 D8 先例）

---

## 1. 背景与问题

ADR-325 D4 规定工具执行面三层额度各归其位——`BatchPolicy`=turn 节流、`BoundedToolScheduler` lane+provider=provider 保护、`PlanGuards.max_parallel`=计划窗口——并明写「**禁止第四层额度**」。该决策防的是额度语义叠床架屋（四个互不知晓的常数各自限流，调用方无从预期端到端行为）。

L4 第二波（S2'）已在层内落地：provider 容量注册期确定性化（`seed_provider_caps`）、许可等待观测（`wait_us_total`/`permit_wait_hist[8]`）、可取消 gather（`gather_cancellable`）。**剩余病灶（P-2）**：三个执行面（gatherer/batch、tool_plane、toolplan_runner）的并发上界相互独立（100 / 2+6+8 / 8），无跨面仲裁，异构工具混跑时互相超订或饿死。量化锚（Windows GNU 小样本，[待验证]，权威读数待 CI bench_check）：

| bench | 读数 |
|---|---|
| `sched_plane/per_plane_4x8` | 23.503 ms（中位） |
| `sched_plane/shared_budget_8` | 97.217 ms（中位）≈ 4.1× |

S2' 的观测指标证明等待已可测量，但**没有仲裁面可消化这些等待**——观测只能确诊，不能治疗。

## 2. 决策（已批准）

### D1 — 重裁 D4：仲裁面是「预算的唯一真源」，不是第四层额度

新增 `tool_plane::budget::BudgetArbiter`：全局在飞预算总池（默认 16 [目标,待 bench 定标]）+ 交互保底（2，ADR-234 A2-1 取序不变）+ per-provider 默认（8）。三层额度**语义原样保留**（turn 节流/lane 隔离/窗口屏障各自的保护目标不动），变更的只是数字来源：三层从"各自硬编码常数"改为"向仲裁面注册领取分区预算"。

**与 D4 原文的逐句对照**：

| D4 原文 | 本重裁后 |
|---|---|
| "三层额度各归其位" | 不变——三层的保护语义与判定位置不动 |
| "禁止第四层额度" | 仲裁面不产生新的**额度语义**（不做拒绝判定、不替代任何一层的准入逻辑），只做预算分配；拒绝语义仍由原三层执行 |

### D2 — 默认禁用（opt-in），配置驱动能力场

`GqepConfig.arbiter_total: Option<usize>`（None=禁用=现状零行为变化）；启用走 `[tool_policy] arbiter_total` 装配期配置（ADR-034 灰度=能力场精神：配置项是装配期能力面，非运行时开关）。批准前 CI/本地构建零行为变化。

### D3 — PlanGuards 增 `write_window`（同批）

`WriteWindowPolicy { Exclusive（默认=现状） | Batched{max_reads_behind_write} }`：Batched 只放宽"声明序在写节点之后且与写无依赖边"的只读节点并发。**不变式红线**：写/写、写/读永不并发（dispatch_kernel 写屏障语义守恒）；只读 DAG 各并发度 `PlanSummary` 逐字段相等（既有 proptest 锁不回退）。

### D4 — fail-open 降级与观测

仲裁面异常/饱和时降级为现状（三层独立额度），不引入新的失败面；`ArbiterSnapshot { total, issued, waiting_by_layer }` 经 `ToolMetrics` 快照出口对 TUI/治理台可观测（对齐 S2' 既有观测模式，零 prometheus 依赖）。

## 3. 否决项

- **维持 D4 不动（选项 A）**：P-2 残留，跨面超订无解；观测指标空转。否。
- **推翻 D4 恢复自由额度（选项 C）**：回到 D4 所防的叠床架屋。否。
- **把仲裁面做成拒绝语义层**：与三层准入逻辑重复，制造第五处拒绝文案。否。

## 4. 代价与风险

- 新增全局状态点（arbiter）：需 proptest 不变式（Σ层预算 ≤ total；仲裁时序 content-neutral——S2' 已立锁家族扩充）兜底。
- 测试面新增 flaky 风险（时序敏感）：以"内容中立"机证 + opt-in 默认禁用控制爆炸半径。
- bench 阈值需重锁：`sched_plane`/`plan_dag_skew` 改造前后 CI 权威读数对比归档执行报告。

## 5. 批准后的施工清单（ready-to-implement）

1. `gqep/src/tool_plane/budget.rs`：`BudgetArbiter`/`LayerBudget`/`ArbiterSnapshot`（签名见计划文件 §4.2）。
2. `gqep/src/config.rs`：`GqepConfig.arbiter_total: Option<usize>`（serde default None）。
3. `tool_plane/scheduler.rs`：acquire 前 consult arbiter（无注入零开销分支）。
4. `toolplan_runner.rs`：`PlanGuards.write_window` + dispatch_kernel 策略分支。
5. `chimera-cli/src/composition.rs` + `config_types.rs`：`[tool_policy] arbiter_total` 接线。
6. `benches/budget_overhead.rs` 新建 + `plan_dag_skew` 复测（达标：[目标] <5µs/许可；Batched ≥+15% [待 CI]）。
7. 测试：仲裁面 proptest + Batched 写屏障机证 + 默认禁用行为逐位相等锁。

## 6. 前置条件（批准信号 checklist）

- 用户书面批准本 ADR（AskUserQuestion 落档）。
- CI bench_check 环境跑出 S2' 现状权威基线（sched_plane/plan_dag_skew）。
- 全量回归绿（`--no-fail-fast --jobs 2` 口径）+ 门台账不回退。

## 7. 批准记录

- **批准方式**：用户于 2026-11-22 经**计划模式选项 1（全量批准）**批准——即 ADR-333 全量实施 + 债务批一并执行，授权依据满足 §6 checklist 首项。
- **批准时点**：2026-11-22，第四波方案（D2–D4 分派）批准时同步生效。
- **实施登记**：实施批 D2（BudgetArbiter 核心 + 配置声明 + scheduler 接线 + 机证测试）、D3（`PlanGuards.write_window`，D3 辖区）、D4（fail-open 降级与观测口径）的 commit 与测试读数将在本批执行报告中统一登记（ADR-325 D8 先例：方案文档随执行报告本地留档）。
- **状态翻转**：文件头状态由 Proposed 翻转为 Accepted（本节为批准的事实记录，不可回退为待批准而不撤销实施）。
