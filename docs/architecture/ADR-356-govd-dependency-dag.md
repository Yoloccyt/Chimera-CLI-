# ADR-356：govd 真依赖 DAG、优先级与取消（Task 11）

- 状态：Accepted
- 日期：2026-12-03
- 决策键：DEC-L5-16
- 关联：ADR-349（DEC-L5-09 决策 4「提交边界同一性」在门禁面的同款纪律：计划失真必须起跑前红）、ADR-332（govd 组级并发强制与调度观测补强）、ADR-319（cargo 门进程级互斥）、ADR-315（门级并发与资源需求域化，`group` / `resource` / `exclusive`）、ADR-328（W-G T-1 曾删除 `needs`）、ADR-300（D4 禁止回归期间并发 cargo）、ADR-228（govd 调度器本体决策）；实现提交 `e3b76b79`（feat(govd): Task 11 — 真依赖 DAG、优先级与取消（C-06 裁决））

## 背景

govd 是本仓库的门禁调度器。此前 `needs` 字段被 ADR-328 W-G T-1（2026-11-21）整键删除，理由是实测（ADR-315 W-T1）旧 `needs` 只买得到 *planner 的入列顺序*，**不是互斥**：jobs>1 时执行环把 pending 任务整批 submit 进线程池后不再读依赖，被依赖者与依赖者同时在跑；169 个门零使用，整键删除。

但删除后门禁调度器实际上**没有依赖能力**——一个声明了「必须在 X 之后跑」的门，没有任何机制保证 X 先跑完。删除的是伪实现，不是伪需求。

真正需要被表达的是**门级真依赖**：某些门必须在另一些门成功完成后才能点火（例如「先跑确定性门，再跑依赖其产物的重门」；或「先跑格式/静态检查，再跑全量回归」）。本次恢复与 ADR-328 的删除有本质区别：

- 依赖**由调度器在依赖门完成后才把下游标 ready**（不是靠入列顺序暗示）；
- 成环 / 缺目标在清单装载点与 planner 拓扑排序**双侧**判 plan error（退 2），**绝不带着坏图跑**；
- 依赖与资源互斥**正交**：`needs` 管先后次序，`exclusive` 管同一 `target/` 的 cargo 并发互斥。

同时暴露的两个缺口一并收口：① 调度器没有优先级概念，所有就绪任务按入列顺序发射；② 取消（Ctrl-C）时**没有进程树清理**——`kill()` 只杀父进程，cargo/bash 门派生的子进程存活并继续写 `target/`，污染后续回归。

## 决策

1. **`needs` 语义恢复为门级真依赖。** `Task.needs` 为 `tuple[str, ...]`，指明本门必须等待哪些门**成功完成**才可点火。恢复本键**取代** ADR-328 W-G T-1 的删除（supersede），并与之形成显式追溯链。
   - 代码证据：`scripts/govd/model.py:96-105`（`needs` 字段及其「Task 11（x-23 C-06 裁决）按**门级真依赖**恢复 `needs` 并 supersede ADR-328 W-G T-1」说明）、`scripts/govd/model.py:143`（`to_dict` 的 `needs` 序列化）。

2. **装载点校验 fail-closed：目标必须存在、图必须无环。** `manifest._finalize` 在**完整清单**上校验（`ci_surface` 过滤在本函数**之后**，校验始终针对完整清单）：① `needs` 目标不存在 ⇒ `ManifestError`；② Kahn 拓扑放置数 < 节点数 ⇒ `ManifestError`（列出成环节点）。清单失真必须在**起跑前红**，不能等执行到一半才崩。
   - 代码证据：`scripts/govd/manifest.py:106-136`（`_finalize`：重复 ID 检查、未知 needs 检查、Kahn 无环检查）、`scripts/govd/manifest.py:111-113`（WHY 在 `_finalize` 而不是调度器）、`scripts/govd/manifest.py:68-71`（`needs` / `priority` 类型校验 fail-closed，注释自陈「needs 拼错目标或 priority 越词表若被静默吞成默认，调度图就是一份没人声明过的图」）。

3. **planner 侧 Kahn 拓扑排序为第二道闸。** `toposort` 只把指向**本集合内**的任务视为排序边——指向集合外（被 profile 跳过、或在同清单其他族）的 `needs` 不参与排序（那样的门不被本计划调度，等待没有意义）。成环抛 `PlanError`（调用方退 2）。
   - 代码证据：`scripts/govd/planner.py:16-51`（`def toposort`）、`scripts/govd/planner.py:26-27`（成环抛 `PlanError`，「绝不带着环跑调度」）。

4. **稳定 tie-break：同刻就绪按清单入参序出列。** `toposort` 的就绪堆以**清单 index** 为键（`heapq` 按 index），journal / report 的顺序因此可复现，不随调度噪声漂移。
   - 代码证据：`scripts/govd/planner.py:22-25`（稳定 tie-break 说明）、`scripts/govd/planner.py:29-38`（`index` / `remaining` / `dependents` 的构建与 `heapq.heapify`）。

5. **调度器只在依赖门完成后才把下游标 ready（真依赖的执行侧）。** `_Scheduler` 维护 `_remaining`（未满足依赖数）与 `_dependents`（反向边表）；仅当某依赖门以 `Verdict.OK` 完成（含 reused-ok）时，其下游的 `_remaining` 才递减，减到 0 才入就绪队列。
   - 代码证据：`scripts/govd/cli.py:344-360`（`_remaining` / `_dependents` 构建，依赖计数只算指向本计划内的边）、`scripts/govd/cli.py:460-464`（`_finish` 中的依赖递减与 ready 推送）、`scripts/govd/cli.py:398-404`（初始入队只推 `_remaining == 0` 的门）。

6. **失败传播：非 OK 完成 ⇒ 依赖它的下游（传递闭包）全部记 Skipped。** 显式落台账，不计失败数但进报告；互不相关分支不受影响。resume 路径同纪律：上游在上一轮已失败时，下游不得点火（`_pre_failed` 预置，由 `_close_out` 统一记 Skipped）。
   - 代码证据：`scripts/govd/cli.py:329-331`（失败传播裁决 3）、`scripts/govd/cli.py:486-502`（`_close_out` 的传递闭包计算）。

7. **优先级 + aging：就绪队列按 `priority.weight + waited // AGE_STEP_S` 排序。** `Priority` 四档（`Critical` / `High` / `Medium` / `Low`），权重基数 `3 / 2 / 1 / 0`；每多等一个 `AGE_STEP_S`（5.0 秒）等效优先级上调一档，防止低优先级门在持续高优入流下饿死。aging **只影响待发射的选择**，不抢占运行中的任务。
   - 代码证据：`scripts/govd/model.py:15-37`（`Priority` 枚举与 `_PRIORITY_WEIGHTS`）、`scripts/govd/planner.py:92-105`（`class ReadyQueue` 与 `AGE_STEP_S = 5.0`）、`scripts/govd/planner.py:120-130`（`_scan` 的 aging 计分：`key = (task.priority.weight + age_steps, -index)`）、`scripts/govd/model.py:16-20`（`priority.weight` 的基数自述）。

8. **资源感知 admission：依赖与资源互斥正交。** 任务在 **(a) 全部 `needs` 完成 且 (b) 资源可用**时才发射。资源谓词 `_available` 检查两件事：① `exclusive` 键是否被运行中的门占用；② 组 `group` 的并发 cap 是否已达。**不可用的最高分任务留在队列里继续 aging**，绝不队头阻塞后面的独立任务（谓词式 `pop(available)` 而非队头阻塞）。
   - 代码证据：`scripts/govd/cli.py:376-385`（`def _available`）、`scripts/govd/cli.py:387-394`（`_blocker` 资源等待归因）、`scripts/govd/planner.py:99-102`（谓词式 pop 的理由）、`scripts/govd/planner.py:137-147`（`pop(available)` 的全不可用语义）。

9. **`exclusive` 与 `needs` 正交：needs 管依赖先后，exclusive 管资源互斥。** `exclusive` 是显式资源键（如 `"cargo"`）——同一 `target/` 的并发 cargo 会留下哈希不同的 rlib 并破坏链接（E0460 / E0462 / E0463 / E0786），ADR-300 D4 禁止回归期间并发 cargo，故每个 cargo 门携带 `exclusive = "cargo"`。独占键按**运行中占用**记账（发射时 `_held.add`，完成时 `_held.discard`）。
   - 代码证据：`scripts/govd/model.py:78-95`（`exclusive` 字段与「needs 管依赖先后，exclusive 管资源互斥」说明）、`scripts/govd/cli.py:443-447`（发射时的 `_held.add` 与组计数）、`scripts/govd/cli.py:453-457`（完成时的 `_held.discard` 与组计数递减）。

10. **带 `needs` 边的计划拒绝分片。** round-robin 会把依赖链劈进不同 shard（前置在 1/n、下游在 2/n），下游门会在前置从未跑过的前提下点火，静默把 DAG 降级成无约束并行。`apply_shard` 对含 `needs` 的计划抛 `PlanError`（退 2）。
    - 代码证据：`scripts/govd/planner.py:181-199`（`def apply_shard` 的拒绝条款及其历史说明）。

11. **真实 DAG 关键路径取代近似口径。** `dag_critical_path` 计算最长依赖链的墙钟和（每个已尝试任务的贡献取其实测 `duration_s` 之和，重试按序累加）；未尝试任务（skipped / cancelled）不入链——它们没有墙钟。`needs=0` 时退化为最长单门。
    - 代码证据：`scripts/govd/planner.py:54-89`（`def dag_critical_path` 及其「取代 ADR-332 W-T2 的近似口径……近似在真 needs 图存在时系统性低估」说明）。

12. **进程树取消注册表：登记点唯一、摘除点必在 finally。** 模块级 `_PROCESS_REGISTRY`（`task_id -> Popen`）+ 互斥锁；**只有 `Popen` 成功才登记**，任何 return / 异常路径都在 `finally` 里摘除——不得留孤儿条目。选模块级而非参数下传的理由：`run_attempt` 是 spawn 的唯一咽喉，但注册表要穿过 `_execute_one` / `execute` 两层（改签名会牵连全部既有用例），而 govd 是单进程调度器，模块级字典正是正确的进程内作用域。
    - 代码证据：`scripts/govd/executor.py:254-264`（模块级注册表与「WHY 模块级而不是参数下传」说明）、`scripts/govd/executor.py:267-275`（`_register_process` / `_unregister_process`）、`scripts/govd/executor.py:359-361`（登记点）、`scripts/govd/executor.py:377-384`（finally 摘除）。

13. **跨平台进程树强杀。** Windows 用 `taskkill /F /T /PID`（子树一并强杀）；POSIX 用 `os.killpg(os.getpgid(pid), SIGKILL)`——`run_attempt` 以 `start_new_session` 起子进程 ⇒ 进程组 = 子进程 pid，孙进程默认同组被杀。整体墙钟 `deadline_s`（默认 15.0 秒）：单进程分配剩余预算（`kill_tree` 等待上限 = `min(剩余, 10s)`），超预算的记 `lingering` 并放弃等待——**回收尽力而为，绝不为清理挂死整轮退出**（rc 已由取消路径钉成 2）。
    - 代码证据：`scripts/govd/executor.py:232-251`（`def kill_tree` 的平台分支）、`scripts/govd/executor.py:283-307`（`def kill_registered_tree` 的 deadline 分配与返回值 `(killed, lingering, wait_s)`）、`scripts/govd/executor.py:350-353`（POSIX `start_new_session` / Windows `creationflags`）。

14. **中断的判决语义：被杀 ≠ 门红。** 中断时被杀的任务一律改记 `Cancelled`（五态机的 cancelled 档）——`taskkill` / `killpg` 的 rc 不代表门真红，不能入台账为失败。
    - 代码证据：`scripts/govd/cli.py:466-484`（`def _kill_and_reap`：「rc 来自 taskkill/killpg，不代表门真红——一律改记 Cancelled（中断不是判决）」）。

15. **调度器自检不变量破裂时响亮报错而非静默挂起。** 主循环中「无在跑任务、stop 未置位、队列非空」⇒ `available()` 必为真、泵必已发射；到达此处即不变量破裂，宁可 `RuntimeError` 也不静默挂起整轮 run。
    - 代码证据：`scripts/govd/cli.py:418-425`（不变量破裂的响亮报错）。

## 备选方案

- **维持 ADR-328 的删除（`needs` 继续缺席）**：放弃。删除的是伪实现，不是伪需求；门禁调度器在没有依赖能力的前提下，无法表达「必须在 X 之后跑」这一真实需求。
- **用入列顺序表达依赖（不读依赖列表）**：放弃。这正是 ADR-328 删除 `needs` 的原因——jobs>1 时执行环把 pending 整批 submit 进线程池后不再读依赖，被依赖者与依赖者同时在跑。依赖必须由调度器在**完成事件**上判定。
- **用 `exclusive` 表达依赖（把 B 挂在 A 的资源键上）**：放弃。`exclusive` 是资源互斥语义（同一资源不可并发），与「必须先后」不同源：两个门若都需要资源 A，挂在同一 `exclusive` 键上会互相阻塞而非建立次序。且二者正交是本 ADR 的核心——ADR-300 D4 要求 cargo 门全部 `exclusive = "cargo"`，若 `needs` 也走 `exclusive`，cargo 门会被自己的依赖边挡住。
- **依赖失败时下游直接跳过（不做传递闭包）**：放弃。只跳一层会让孙节点在无前置的情况下点火，破坏「非 OK ⇒ 下游不跑」的不变式。传递闭包是必需的。
- **依赖失败时下游记 FAILED（而非 Skipped）**：放弃。Skipped 是「因前驱失败而不再调度」这一独立语义（`WorkflowNodeState::Skipped` 同款），与「本门自身执行失败」区分开；混同会让失败数虚高、报告口径失真。
- **aging 采用抢占式（提升优先级时中断运行中的低优任务）**：放弃。抢占会破坏「任务已开始即完成」的承诺（cargo 门中断会留下半成品 `target/`），且本仓门禁以「跑完为准」为前提。aging 只作用于**待发射集合**。
- **优先级用 FIFO + 静态权重（不做 aging）**：放弃。持续高优入流会让低优门无限期饿死。aging 是标准解法，且实现成本极低（一个分数偏移项）。
- **取消时逐个 `proc.kill()`（不杀进程树）**：放弃。cargo / bash 门派生大量子进程，父进程被杀后子进程继续写 `target/`，污染后续回归并可能让下一次门禁链接失败（E0460 等）。
- **取消时无限等待所有进程回收**：放弃。一次卡死的门会让整轮 CI 挂死——比「回收尽力而为」更糟。`deadline_s` + `lingering` 记账是显式的取舍：宁可留下 `lingering` 记录，也不为清理挂死退出。
- **注册表随参数逐层下传**：放弃。要穿过 `_execute_one` / `execute` 两层并改其签名（这两层是测试热点 mock 的签名，改签名会牵连全部既有用例）；govd 是单进程调度器，模块级字典的进程内作用域正确且零签名改动。

## 迁移与回滚

- 实现提交 `e3b76b79`（单会话实施）。**清单面为加性**：`gate_manifest.toml` 的 `[[gate]]` 新增 `needs`（缺省 `()` = 无依赖，旧门零改动）与 `priority`（缺省 `Medium` = 旧行为），`model.py` 的 `Task` dataclass 以默认值兜底。既有门在未声明 `needs` 时行为与旧版一致。
- **行为变化（对外可见）**：① 带 `needs` 边的计划**拒绝分片**（`--shard k/n` 对含依赖的计划退 2）——这是有意的拒绝而非静默降级；② 依赖门非 OK 时，下游记 Skipped 而非执行；③ 取消时下游未发射的门记 Cancelled；④ 就绪顺序从「纯清单序」变为「优先级 + aging + 清单序 tie-break」。
- `python` 侧无第三方依赖新增（`heapq` / `threading` / `subprocess` / `signal` 均为标准库）。
- 回滚方式：revert `e3b76b79` 即可回到 ADR-328 删除后的形态。回滚后门禁调度器**重新失去依赖能力**（依赖需求需另寻他法），且取消不再清理进程树（`target/` 污染风险回归）。
- **与 ADR-328 的关系**：本 ADR **取代**（supersede）ADR-328 W-G T-1 对 `needs` 的删除，但不修改 ADR-328 文件本体（追加式治理）；追溯链在 `model.py` 的字段注释与 `adr_index.md` 的登记行中双向可追。

## 后果

- **正向**：门禁调度器获得**真实的依赖能力**——依赖门未 OK 完成时下游绝不发火（执行侧判定，非入列顺序暗示）；依赖图失真（缺目标 / 成环）在**起跑前**红（装载点 + planner 双侧），不再带着坏图跑半个 CI；就绪顺序具备优先级与防饥饿（aging），持续高优入流不会饿死低优门；依赖与资源互斥正交建模，`exclusive` 继续兜底同 `target/` 的 cargo 并发互斥；Ctrl-C 中断时整棵进程树被强杀并按 deadline 回收，`target/` 不被污染，中断任务正确记 Cancelled 而非误报红。
- **负向**：`--shard` 对含依赖的计划退 2（使用者须整轮跑或改写依赖声明）；依赖门失败会连带一批下游记 Skipped（报告体积增大，但语义正确）；调度器的状态空间变大（依赖计数 + 资源谓词 + aging），可观测性相应依赖 `_blocker` 的归因（exclusive / group / queue 三类）。中断清理是**尽力而为**语义——极端情况下可能留 `lingering` 记录与残留进程，需要运维侧知晓。
- **口径提示**：`AGE_STEP_S = 5.0` 与优先级权重（3 / 2 / 1 / 0）是**首版取值**，待真实门禁分布校准；本文不登记经校准的数值。
- **治理提示**：本 ADR 是 L5 波次中唯一的 **Python 侧**决策面——它治理的是门禁调度器（仓库工具），不是 L5 知识层本体；其决策键 `DEC-L5-16` 沿用 L5 波次编号序列，实质归属为收口工具面（ADR-349 决策 4 的同款纪律在门禁面的落地）。
