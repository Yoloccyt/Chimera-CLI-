# ADR-328: L3 Storage 层系统性重构与 IO 调度收口（伞决策）

- **编号**：ADR-328
- **日期**：2026-11-20
- **状态**：Accepted（分批实施中）
- **决策者**：L3 深度重构授权（计划评审通过）
- **取号**：全域 grep `ADR-328` / `ADR-329` / `ADR-330` = **0 命中**（2026-11-20，承 ADR-320/325/326/327 的取号纪律）
- **关联**：ADR-033（L0 契约层）/ ADR-049（L3 内嵌哲学）/ ADR-141（session-store 建 crate 预算批准）/ ADR-193（架构减法）/ ADR-222（L0 两亚层）/ ADR-309（计算面迁出）/ ADR-319（工具链并行调度伞）/ ADR-322（事件目录迁出）/ ADR-323（收口入口并行解锁）/ ADR-325（L2 工具层 Round-2 伞）/ ADR-326（PlanRunner 内核统一）
- **计划**：`artifacts/plan.md`（第 0–8 部分，1,148 行，本地评审快照）

---

## Context

《Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范_二十三篇论文融合权威版》提出对 L3 Storage 层的系统性重构与全工具链并行调度改造。经**全量取证**（层表 / 成员表 / 事件目录 / 门清单 / 8 条门实跑 / 三个 crate 逐文件尸检 / 两轮交叉验证），确立以下事实：

1. **层成员以 `layer_of()` 为唯一权威**：`scripts/check_dependency_rules.sh:91` → `scc-cache|cmt-tiering|session-store` = L3（3 crate）。磁盘 48 目录、`expected_crates=48`、层图六路对拍全绿。
2. **融合文档对 L3 的覆盖几乎为零**：全文对 `scc-cache` 仅 2 处命中（架构图列名 + spawn_blocking 红线表）、对 `session-store` 仅 1 处命中（头部横幅），**无 §8 小节、无职责定义、无接口签名**；其 §20.2 自拟的 ADR-077~095 与 `adr_index.md` **逐号同号异义**（文档第 6 行已自宣告废）。⇒ **本文档降级为愿景参考，L3 重构的一切设计以代码实盘为唯一事实**。
3. **L3 是「已装配但空转」的一层**：`cmt-tiering` 的四层机器（hot/warm/cold/ice + migrator + decay + lsct，≈6,214 行）在 `crates/chimera-cli/src/composition.rs:379/383` 被构造、decay 循环默认开（周期 60s），但**全仓 `cmt.insert(...)` 只出现在 `crates/osa-coordinator/tests/e2e.rs`（测试文件）** ⇒ 生产链零生产者，循环恒空转。
4. **L3 存在真实数据丢失路径**：`crates/session-store/src/writer.rs:330-338` 的 `flush_sync` 用 `std::mem::take` 一次性移出 pending 队列，刷写失败**不回填** ⇒ 该批事件永久丢失；`:666-670` 后台失败仅 `warn!`；`:698-705` `Drop` 时 pending>0 直接丢弃。
5. **并行调度已由既有 ADR 落地**：运行时侧 `PlanRunner::dispatch_kernel`（`crates/gqep-executor/src/toolplan_runner.rs:701`，ADR-326 D1 单内核）、CI 侧 govd 调度器（ADR-323，实测 2.71×）。⇒ **不得重造调度器**。
6. **L3 是 IO 密集，不得进 rayon**：`crates/nexus-compute/src/dispatch.rs:119-121` `TaskKind::is_io_bound` 恒 `false` ⇒ `DispatchPlan::Async`（`:30-40`，`#[doc(hidden)]` 预留态）**不可达**；且 `crates/nexus-compute/src/bridge/mod.rs:12-14` 明令 rayon 闭包内禁 IO/禁 await。

---

## Decision

### D1 — 层成员与权威源

L3 = `scc-cache` / `cmt-tiering` / `session-store` 三 crate，以 `scripts/check_dependency_rules.sh::layer_of()` 为唯一权威。融合权威版 §8（仅覆盖 pyramid_storage / experience_card_storage）与 §20.2（自拟临号）**一律不作依据**。

### D2 — 决策包裁决（按计划 §0.2「不中止原则」与 R5 缓解条款，默认取值获授权推进）

| 包 | 问题 | **裁决** | 依据 |
|---|---|---|---|
| **DP-1** | CMT 四层接生产者 vs 下线 | **C = 删除四层，只留 `ExperienceCardStorage`** | 减法优先序（删除 > 合并 > 下沉 > 抽象 > 新增）；方案 A 会新增一条无证据支撑的生产语义；`Arc<CmtCoordinator>` 已是组合根内局部变量（`composition.rs:390`，不进 `AppContext`） |
| **DP-2** | scc-cache SQLite WAL 面（1,105 行） | **A = 整删**（含 bench/E2E 同批清） | `WalTrait` 跨 crate 生产引用 = 0；`SqliteWal` 唯一「引用」是 mca-gateway 的文档注释 |
| **DP-3** | 生产路径「每回合立即 flush」 | **B = 保留显式 flush 语义，只修丢失路径** | 不改对外 durability 契约；方案 A 属独立行为变更需单独 ADR |
| **DP-4** | L3 事件可观测出口 | **A = 先做结构化日志字段 + L10 聚合**；**B（新增变体）暂缓**，仅在获授权后走六锁同批 | 变体面变更成本高；`nexus-events` 虽在 L1（向下依赖合法），但「零契约成本」路径已足够 |
| **DP-5** | session-store 新增 `nexus-core` 边 | **A = 允许**（新增 1 条向下边 + `dep_edge_freeze.txt` 登记） | 统一 PRAGMA 路径 + 共享 IO 调度原语；L0 禁 tokio 依赖 ⇒ 原语只能落 L1 |
| **DP-6** | 金字塔映射双实现 SSOT | **C = 拆名 + 各自文档锚点 + 交叉不变式测试** | 两者语义确实不同（L0 = 温度**基线**，cmt-tiering = 实际**存储位**），不是「谁对谁错」 |
| **DP-7** | `Tier` / `ArchiveTier` 双枚举 | **A = 下沉统一到 L0**，cmt-tiering 改 `pub use` 别名 | 双枚举是纯负担；L0 已有 `assert_archive_monotonicity` 契约 |
| **DP-8** | loom 准入 | **暂缓**（本轮不引入 dev-dependency） | 准入依赖面需独立 ADR；`check_dev_dep_direction` + `l0b_dep_freeze` 双侧门需先对齐 |

### D2b — 施工期新发现的两项约束（W1-1 实测，2026-11-20）

**约束一：`Tier` 的 serde 形态是磁盘格式，不是自由选择。**

计划 D7（DP-7=A）原表述为「`Tier` 下沉 L0 `ArchiveTier`，`cmt-tiering` 改 `pub use` 别名」，
**未考虑 serde 线格式**。实测结论：

| 事实 | 证据 | 判定 |
|---|---|---|
| `cmt-tiering::Tier` 的 serde 形态是 **PascalCase**（`"Hot"`），且 L0 `ArchiveTier` 原为 **snake_case**（`"hot"`） | `crates/cmt-tiering/src/types.rs`（无 `rename_all`）vs `crates/nexus-contracts-memory/src/memory/archive_monotonicity.rs`（有 `rename_all = "snake_case"`） | 两者不同 |
| **`Tier` 落盘** | `crates/cmt-tiering/src/ice.rs:102` `serde_json::to_vec(&entry)?` —— 含 `tier` 字段的 `CapabilityEntry` 写入 Ice 归档文件 | PascalCase 是**既有磁盘格式** |
| **`ArchiveTier` 不落盘、不进事件** | 全仓生产引用仅在 `chimera-mas` 的 INV-8 判定与 `mlc-engine` 的适配器；**零序列化落盘面**、**零 NexusEvent 载荷面** | snake_case **不是**任何持久格式 |

⇒ 若沿用 L0 原 snake_case 形态，既有 Ice 归档文件将**无法反序列化**（unknown variant `"Hot"`）⇒ **静默数据损坏**。
⇒ **裁决**：L0 `ArchiveTier` 的 serde 规范形态改为 **PascalCase**（与 L3 磁盘格式逐字节一致），并以
`#[serde(alias = "hot")]` 等**兼容旧的 snake_case 输入**；事件载荷 `CapabilityTiered.from_tier`/`to_tier`
仍是 `"Hot"` 这类 PascalCase ⇒ **事件线格式零变化**（不触发 NexusEvent 载荷的六锁同批）。
**方向不可反**：`ArchiveTier` 不落盘 ⇒ 改它零风险；`Tier` 落盘 ⇒ 改它即损坏数据。

**约束二：波次重排 —— W1-2 并入 W2-2。**

计划 W1-2（金字塔映射拆名：`ArchiveTier::from_pyramid_baseline` + cmt 侧 `storage_route_tier` +
交叉不变式测试）所针对的 cmt 侧映射位于 `crates/cmt-tiering/src/pyramid_storage.rs`，而该文件
**零跨 crate 生产消费者**、将在 W2-2 被整体删除。⇒ 按减法优先序（删除 > 合并 > 下沉 > 抽象 > 新增），
**冲突由减法消解而非改名**：W2-2 删除 cmt 侧后，L0 的 `From<MemoryPyramidLevel> for ArchiveTier`
成为**唯一**映射（其使用方实测只有测试，无生产调用），并在同批补「温度基线」语义锚点。
**先改名再删除 = 两提交内做无用功**，故重排。

### D3 — 并行调度边界（承 ADR-319 D2-1 / ADR-325 D3，不重造调度器）

- L3 **不接入** L7 `PlanRunner`（L3→L7 是向上依赖，Check B 机检 `[GAP-B]`）。
- CPU 工作继续走既有唯一计算池 `nexus_compute::bridge::spawn_compute_batch`（`block_in_place` 桥接）。
- IO 工作走 **L1 `nexus-core` 新增的 `io_dispatch` 模块**：`IoBudget`（有界额度 + 背压）、`OrderedCollector`（按提交序号有序重组）、`run_blocking`（统一 `spawn_blocking` + 无 runtime 降级）、`BatchOutcome`（守恒判据）。**不新增 crate**。
- 结果归因沿用既有先例：按**提交序号**（session-store = `Offset.seq`）而非完成序——理由见计划 §4.3.4。

### D4 — 类型下沉

| 类型 | 目标 |
|---|---|
| `Tier`（cmt-tiering） | 下沉 L0 `nexus-contracts-memory::ArchiveTier`，cmt 改 `pub use` 别名 |
| 淘汰策略（3 处各自实现） | 下沉 L1 `nexus-core::eviction`（单一 `EvictionPolicy` + `LogicalClockLru`） |
| IO 调度原语（3 处各自实现） | 下沉 L1 `nexus-core::io_dispatch` |
| PRAGMA（4 处并行路径） | 统一走 L1 `nexus_core::apply_performance_pragmas` |
| `SessionEvent` / `SessionId` / `Offset` / `CacheStats` / `CapabilityEntry` | **留 L3**（L3 内部协议，非跨层契约） |

### D5 — 硬红线遵守

- 全 crate `#![forbid(unsafe_code)]`；禁新增 crate、禁新增跨层直连、禁半层。
- 禁删 NexusEvent 变体（本轮变体数 155 **不变**）；本轮不新增变体。
- 双运行时：tokio 负责 IO、rayon 负责计算；**sqlite 与一切阻塞 IO 永不进 rayon**。
- 禁 GPU/wgpu/着色器、禁手写 SIMD intrinsics、禁 R2/RL 解冻、禁新增 Python/Node 实体。
- 台账只减不增，优先「减条目」而非「改条目」；行号键 re-key 视为缺陷复发。

### D5b — W1-3 施工期的接口偏离（淘汰策略下沉 L1）

计划 §3.2(1) 的字面签名是「trait `EvictionPolicy` + `candidates: &[(String, u64, u64)]` + `pinned: &dyn Fn(&str) -> bool`」。实作改为
**泛型自由函数 + 泛型键**，四处偏离及理由：

| # | 偏离 | 理由 |
|---|---|---|
| 1 | trait → **泛型自由函数** | trait 版本要求 `String` 键；泛型版让 L3 精确缓存**零分配**地传 `ContextId`（策略本身不复制键）。WHY 关键：精确缓存在高频插入路径上每次插入都要选一次受害者，`String` 键 = 每次插入 256 次分配，纯浪费。**决策本身（单一真值源 / 三态语义 / 不变量锁定）逐字保留** |
| 2 | `EvictionReason` 增 **`NoCandidate`** | 计划的三变体未覆盖「候选表为空」；把「没有候选」读成「全被钉住」会让诊断日志误导排障方向。**加性**，不改动计划指定的三个变体语义 |
| 3 | 并列时增加**候选表位置**兜底 | 调用方给的候选顺序本身不确定（L3 的 DashMap 扫描）；若主/次判据并列而无位置兜底，同一逻辑时钟值的多个候选会被随机选中 ⇒ 淘汰行为不可复现 |
| 4 | `prefetch.rs::LruPatternMap` **不并入**同一模块 | 它是**访问模式索引自身**的有界 LRU（被驱逐的是「模式」），与「缓存条目淘汰」是两个关注点；并入会把两个抽象混成一个。二者共享「LRU」这个词，不是同一份实现 |

L1 公开面台账同批增长（`nexus-core pub_items 9→14, pub_fns 3→5`，计划 §7.3 已授权「+N」）：换来的是 scc-cache 内**三套**各自演化的淘汰判定收敛为单一真值源。

### D6 — 波次与原子提交

8 波（W0 基线 / W1 契约收敛 / W2 死面删除 / W3 存储面统一 / W4 数据正确性 / W5 并行调度 / W6 可观测性 / W7 收口），每波 ≤8 工作项，**每项 = 单个可独立 revert 的原子 commit**。关键路径：W0 → W1 → W2 → W3 → W4 → W5 → W6 → W7（W5 与 W6 可并行）。

### D7 — 治理门

- L3 硬约束面 = **15 条 Tier-A 门**（脚本本体点名 L3 crate）：G-08 / G-30·31 / G-51·53 / G-66·67 / G-77·78 / G-84·92 / G-93·94 / G-148·149（宽口径 48 条）。
- 新增 2 门：**G-172**「L3 生产者存在性」、**G-173**「L3 锁粒度与并行度」，各带 `--selftest` 正负夹具 + 变异牙齿证明。
- 门清单 168 → 170。

---

## Consequences

### 正面

- L3 源码净减 **≥3,000 行**（目标）：CMT 四层 + LSCT + 金字塔 + 回放池 + scc-cache WAL 面退场。
- 消除「已装配但零生产者」的空转机器：CMT 只保留唯一活面 `ExperienceCardStorage`（12 处生产引用）。
- 消除 `flush_sync` 的真实数据丢失路径，并以 proptest `flush_failure_retains_batch` 锁定「失败不丢事件」硬不变量。
- 段写入从「跨会话全局串行」改为「同会话串行 + 跨会话并行」，SQLite 读从并发度 1 提升到分片数。
- 淘汰策略、IO 调度、PRAGMA 三处真重复收敛为单一实现（下沉 L1，不新增 crate）。

### 负面 / 约束

- **删除面大**：W2-1 一次删约 6,214 行，必须单 commit 以便整体回退；`crates/chimera-mas/tests/` 等外部测试若依赖被删面需同批迁移。
- **L3 事件面仍为零**：DP-4 采 A 方案 ⇒ `session-store` 仍 `PRODUCERS: 0`，只有结构化日志出口；完整事件面需后续授权走六锁同批。
- **L3 无逐 crate 覆盖率 floor**：本机不可代跑 `cargo llvm-cov`（E0463，缺 profiler runtime），floor 抬升延后到 CI nightly 产物回填。
- **既有红门 G-57**（`check_gated_wiring_substance.py` EXIT=1，`nexus-hook|PARTIAL` 台账过期）非本轮引入，验收时按「读数不变」单列区分。
- **性能收益未实测**：W5-7 基准首轮只记录不设门；任何加速比数字在实测前一律标【待验证】。

---

## Rollback

逐波 `git revert`（每工作项单 commit）。逃生门：
- `CHIMERA_CMT_DECAY_DISABLED=1` / `CHIMERA_CMT_LSCT`（CMT 接线 env 面；W2-1 删除后自然消失）
- `CHIMERA_INDEX_PROBE`（session-store 索引探针）
- `CHIMERA_COMPUTE_THREADS`（计算面线程数）

---

## Evidence

| 事实 | 证据（文件 + 符号） |
|---|---|
| L3 层成员 | `scripts/check_dependency_rules.sh::layer_of()`（`:91`）；`check_layer_map_parity.py` 六路对拍 EXIT=0 |
| 事件变体 155 | `crates/nexus-events/src/types/*.rs` 分域计数（9/12/37/29/23/16/29） |
| 门 168 → 170 | `scripts/gate_manifest.toml` `[[gate]]` 计数；`run_gate_manifest.py:660-668` 记账不闭合退 2 |
| CMT 零生产者 | `crates/cmt-tiering/src/coordinator.rs::insert`；全仓 `cmt.insert` 仅 `crates/osa-coordinator/tests/e2e.rs` |
| flush 丢批 | `crates/session-store/src/writer.rs::flush_sync`（`mem::take` 无回填） |
| warm/cold 双实现 | `crates/cmt-tiering/src/warm.rs` / `cold.rs` 各 15 个公共方法逐一同构（≈1,372 行） |
| 金字塔映射冲突 | `crates/cmt-tiering/src/pyramid_storage.rs::pyramid_to_tier` vs `crates/nexus-contracts-memory/src/memory/memory_pyramid.rs`（2/4 层不一致） |
| `Async` 不可达 | `crates/nexus-compute/src/dispatch.rs::TaskKind::is_io_bound`（恒 `false`） |
| 调度内核既有 | `crates/gqep-executor/src/toolplan_runner.rs::dispatch_kernel`；`scripts/govd/cli.py::ThreadPoolExecutor` |
| 测试基线 | `docs/reports/toolchain-r11-three-domain-execution-2026-11-14.md:65`（570 targets / 12,389 passed / 2 failed） |
| 机器可检判据 | `check_dependency_rules.sh` / `check_l3_producer_presence.py`（新增 G-172）/ `check_l3_lock_granularity.py`（新增 G-173）/ `check_l1_surface.py` / `check_event_ownership.py` |

---

## 附录 A · 重构前基线读数（W0-4 / W0-6，2026-11-20 现取）

> 本附录是**对照基线**：后续每一波次都必须与它逐项比对，**不得把既有红记成本轮回归**。

### A.1 L3 三 crate 测试基线

`cargo test -p scc-cache -p cmt-tiering -p session-store` ⇒ **604 passed / 0 failed / 5 ignored**（31 个 test target）。

### A.2 全仓门基线（新增 G-172 后共 169 门）

`python scripts/run_gate_manifest.py --no-fail-fast --jobs 4` ⇒
**`[SUM] ok=149 mismatch=11 env-fail=2 unknown=0 skip=7 -- total 169/169`**（**记账闭合**，`run_gate_manifest.py:660-668` 不闭合即退 2）。

**11 条 mismatch（全部为既有红）**：G-44 `check_entry_contract`、G-48 `test_fnlen_smoke`、G-53 `check_impl_maturity_claims`、G-57 `check_gated_wiring_substance`、G-91 `check_contract_consumers`、G-123/G-124 `check_contract_zero_consumers`、G-143 `check_executor_side_effect_forwarding`、G-147 `govd/tests/test_govd`、G-148/G-149 `check_tool_plane_contract`。

> **归属判定方法（可复核）**：在重构前基线 worktree（`git worktree add --detach tmp/l3-baseline 6608fbed`）逐条直跑，**9 条 suspect 门全部 rc=1**（G-44/G-53/G-57/G-91/G-123/G-143/G-148/G-147）；G-48 在基线与主树**输出逐字相同**（`[NEW] tui.rs::execute_with_ctx|214` + 两处 `[GROWTH]`，全部来自本分支 L2 线既有提交，非 L3 改动）。⇒ **11 条 mismatch 与 L3 重构无因果关系**，系 `refactor/l2-tool-plane-round2` 分支的既有红。

**2 条 env-fail（既有红，与 L3 无关）**：
- **G-117** `check_immutable_surface_parity` ⇒ rc=2 `[TOOL-ERROR] input not found: crates/event-bus/src/bus.rs` —— **输入路径漂移**：该路径已随 ADR-322 由文件迁为目录（`crates/event-bus/src/bus/`），脚本未同步。
- **G-160** `check_exclusive_mutex_negative` ⇒ rc=0（**负控门按设计即以「1 failure」自证有牙**），但 govd 分类器因输出含 `FAILED (failures=1)` 字样将其归入 env-fail。

### A.3 G-57 既有红（W0-6 登记，本轮**不修**）

`scripts/gated_wiring_baseline.txt` 的 `nexus-hook|PARTIAL` 行**已过期**：nexus-hook 现判 **WIRED（cfg=9, ci=5, via r2_island_repayment,hooks）**，门输出
`[FAIL] 1 ledger row(s) with no matching debt -- delete them: [STALE] nexus-hook|PARTIAL`。

**不修的理由**：nexus-hook 治理线**不属 L3**；擅自修会把另一条治理线拖进 L3 重构，扩大范围。**处置：登记为「重构前既有红」，验收时以「读数不变」证明非本轮引入**；修复留待 nexus-hook 自身的批次。

### A.4 基线对照件

- 重构前基线 worktree：`tmp/l3-baseline`（`git worktree add --detach tmp/l3-baseline 6608fbed`）——**临时对照件，收口时移除**。
- 全量门台账存档：`tmp/l3_baseline_ledger.txt`（`--no-fail-fast --jobs 4` 原始输出，本地件不入库）。

---

*本 ADR 的全部计数、行号、符号名均来自 2026-11-20 现取。改动手线后请按符号名重定位。*
