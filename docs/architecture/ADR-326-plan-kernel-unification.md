# ADR-326: PlanRunner 调度内核统一——legacy 层屏障退役为依赖就绪单内核（L2 Round-2 W-U1）

- **状态**: Accepted (2026-11-19)
- **伞决策**: ADR-325 D3
- **前置**: 上轮 L2 方案 §四 5c 登记「legacy run 混层分段移植需独立 ADR + proptest 不变量重审」
- **波次**: L2 Round-2 W-U1（破坏式）

## 1. 背景与问题

`PlanRunner` 双入口并存（W2 期合流 feat/toolplane-execution 的结构性遗产）：
- **legacy `run`**（exec --plan 主路径）：Kahn 分层 `compute_layers` → 层间串行 → 层内三分支（全读并发/全写串行/混层按写屏障分段，ADR-281 语义）；**软截止**契约（层界超时 → Ok + `truncated=true` + `truncation=PlanTimeout`，CLI `--plan-strict` 依赖它映射退出码 4）；终端聚合 = 拓扑终端声明序倒序取第一个已执行（ADR-277）。
- **新 `run_with`**（tool plan / quest 计划面）：依赖就绪即派发 + `FuturesUnordered` 在飞窗口 + 写屏障独占；**硬截止**契约（deadline → `Err(TimedOut{completed})`）；终端聚合 = 单终端旧语义 / 多终端 `{"terminals":{...}}`。

两套调度语义、两套旋钮（`concurrency` vs `PlanGuards.max_parallel`，明文「永不互相写入」）、两套失败类型（`PlanError` vs `PlanRunError`）。维护双份内核的分叉风险已被实测验证（ADR-277 层序漂移、ADR-281 分段性能、W4b 双处 typed 消费）。

## 2. 决策

- **D1 单内核**：`run_with` 的依赖就绪派发循环提取为 `dispatch_kernel(plan, opts, soft_deadline) -> KernelExit`（env/counters 经可变参数上行，**终端聚合策略上提到各公开包装层**）；`run` 与 `run_with` 退化为薄包装。派发/提交/写屏障/取消/deadline 机制全仓唯一。
- **D2 软/硬截止缝合**：`soft_deadline=true`（`run` 路径）时，deadline 触界（派发顶检查或节点 `timeout_at`）折断为 `KernelExit::TimedOut` → 包装层构建 **部分 env 摘要**（`truncated=true` + `truncation=PlanTimeout`，legacy 契约逐字保留——`--plan-strict` 退出码 4 链路不变）；`soft_deadline=false`（`run_with`）保持 `Err(TimedOut{completed})`（其既有契约不变）。取消面：`run` 传 `cancel=None` 结构不可达，防御臂折断同软截止。
- **D3 终端聚合双策略**：`run` 保留拓扑终端声明序倒序聚合（ADR-277 锁定测试不动）；`run_with` 保留单终端/terminals 字典。聚合消费 env——env 由内核产出，聚合是包装层的纯函数。
- **D4 预算判定对齐 `>=`**：legacy 层界 `sum > budget`（严格大于）与 `run_with` `used >= budget` 差一字——统一取 **`>=`**（fail-closed：恰好触界即熔断）。精确等额场景下 legacy 路径熔断提前一格，属执行序变化登记面（V14）。
- **D5 逃生门**：`CHIMERA_PLAN_KERNEL=legacy` ⇒ `run` 走私有化保留的 `run_legacy_segmented`（今日实现逐字保留，proptest 不变量继续锁定）一个版本窗；默认 unified。版本窗后随 ADR-325 D6 的退役节奏物理删除。
- **D6 proptest 重审**：四条既有不变量（mixed_layer_two_writes_keep_declaration_order / write_barrier_for_read_segments / same_layer_writes_stable / summary_equivalent_across_concurrency）在 unified 默认下必须原样成立；新增写序保持与确定性断言由既有 proptest 覆盖（ready 队列播种按声明序、advance 按边表序的机制不变）。
- **D7 旋钮映射（实施期补遗，proptest 实测纠正）**：legacy `concurrency` 旋钮（`with_concurrency`，`readonly_layer_respects_concurrency_bound` 不变量锁定「在飞峰值 ≤ concurrency」）= 层内并发上界 → 统一内核的派发窗口——`run` 包装层以 `max_parallel: self.concurrency` 构造 `PlanRunOptions`。映射缺位的实测后果：`with_concurrency(1)` + n=2 场景在飞峰值 2 突破上界 1（proptest 红，minimal input `n=2, concurrency=1`）。默认 8 与 `PlanGuards.max_parallel` 基线同值，数字观感一致。

## 3. 行为变化登记（V13/V14，接 ADR-325 §4）

| # | 变化 | 修复前 | 修复后 | 回退 |
|---|---|---|---|---|
| V13 | exec --plan 节点执行序 | 层屏障（同层全部完成才进下层） | 依赖就绪 + 写屏障独占窗口（节点前驱提交即派发） | `CHIMERA_PLAN_KERNEL=legacy` |
| V14 | 混层场景并行度 | 混层分段（读段并行、段间串行） | 写屏障独占窗口（读节点随时填充、写节点独占在飞） | 同上 |

结果归因（节点 id）、fail-soft 语义、只读投影、`PlanError` 外签名均逐位不变；超时契约逐字保留（软/硬各自）。

## 4. 风险与回滚

- 写序漂移风险：proptest 四不变量 + 声明序稳定化机制保留（Graph 注释在案）。
- makespan 回归风险：criterion 前置基线 `wu1-before`（plan_dag_skew / tool_plan）对照，阈值按 ADR-296 规程（dev-only 无 CI 门槛，劣化超 10% 触发复核）。
- 回滚：revert 本波单 commit；或运行时逃生门切换 legacy 内核。

## 5. 后续

- 逃生门一版本窗后：`run_legacy_segmented` + `compute_layers` + exec_layer 家族物理退役（独立小批）。
- `sched_plane` / `run_execute_batch` 六面在飞峰值对照随 W-F 收口复核。
