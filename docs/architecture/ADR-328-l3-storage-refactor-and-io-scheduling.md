# ADR-328: L3 Storage 层系统性重构与 IO 调度收口（伞决策）

- **编号**：ADR-328
- **日期**：2026-11-20
- **状态**：Accepted（已收口，2026-11-21——W0~W7 全波次 + 治理债 + 工具链尾巴落地，见 D6l 与 `docs/reports/l3-storage-round2-execution-2026-11-21.md`）
- **决策者**：L3 深度重构授权（计划评审通过）
- **取号**：全域 grep `ADR-328` / `ADR-329` / `ADR-330` = **0 命中**（2026-11-20，承 ADR-320/325/326/327 的取号纪律）
- **关联**：ADR-033（L0 契约层）/ ADR-049（L3 内嵌哲学）/ ADR-141（session-store 建 crate 预算批准）/ ADR-193（架构减法）/ ADR-222（L0 两亚层）/ ADR-309（计算面迁出）/ ADR-319（工具链并行调度伞）/ ADR-322（事件目录迁出）/ ADR-323（收口入口并行解锁）/ ADR-325（L2 工具层 Round-2 伞）/ ADR-326（PlanRunner 内核统一）
- **计划**：`docs/reports/l3-storage-round2-plan-2026-11-21.md`（第 0–8 部分完整执行方案，2026-11-21 落盘；原 `artifacts/plan.md`（第 0–8 部分，1,148 行）为本地评审快照，仓库内无 `artifacts/` 目录，该引用自 D6l 登记起作废）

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

### D6c — W2-1/W2-2 施工事实（2026-11-20）

**波次合并**：计划 W2-1（四层退场）与 W2-2（金字塔/回放池/连接池退场）**合并为一个原子 commit**——`pyramid_storage.rs` 依赖 `CmtCoordinator`，二者不可分（分开发布会留下编译不过的中间态）。计划 §5 的波次划分假定二者独立，实际依赖图否定了该假定。

**退场清单**（src 13 文件 + `lsct/` 目录 + 4 个 bench + 14 个 test 文件）：

| 类别 | 内容 |
|---|---|
| 四层机器 | `coordinator.rs`(1243) / `hot.rs`(419) / `warm.rs`(669) / `cold.rs`(703) / `ice.rs`(302) / `migrator.rs`(551) |
| 派生面 | `lsct/`（整目录）/ `lsct_policy.rs` / `pyramid_storage.rs` / `rl_replay_pool.rs` / `rl_migration.rs` / `pool.rs` / `config.rs` |
| 存储实现 | `storage_impl.rs` **保留**（见下） |
| bench | `hot_lru` / `lsct_tiering_benchmark` / `rl_replay_sample` / `rl_migration_bench` |
| test | cmt-tiering 14 个 + 根 E2E `week6_main_flow` / `week7_main_flow`（**LSCT 专测，被测面消失 ⇒ 随面退场**） |

**规模**：cmt-tiering src **8,598 行 / 28 文件 → 1,849 行 / 6 文件（−6,749 行，−78%）**。

**`storage_impl.rs` 保留并升格为活面**：`PragmaConn` 是 `PragmaCapable` 的本 crate 实现（orphan rule 迫使各 crate 各自 newtype），退场前它是**孤儿**（仅 warm/cold 用）；现由 `experience_card_storage` 实际使用 —— 并且顺带补上了该 crate **完全缺失的 PRAGMA**（此前开连接不设 `journal_mode`/`synchronous`/`busy_timeout`，是四套并行 PRAGMA 口径中最薄的一套）。⇒ W3-1「PRAGMA 统一」在 cmt 侧一并落地。

**删除即释放的重复**：`warm.rs` 与 `cold.rs` 各 15 个公共方法逐一平行（≈1,372 行整套双实现）、`coordinator.rs` 与 `migrator.rs` 的 `promote_to_hot` 双实现（源码自陈）—— 随面退场消解，**未新增 trait 抽象**（减法优先序：抽象排最后）。

**测试随被测面退场（不留假绿）**：`week6_setup.rs` / `week7_setup.rs` 是**共享夹具模块**（被 5 个 E2E 目标复用），故**保留文件、剥离 LSCT 部分**；而 `week6_main_flow.rs` / `week7_main_flow.rs` 的被测主体就是 LSCT ⇒ 整体退场并同批删除 Cargo.toml 的 `[[test]]` 登记。

**能力不丢的核对**：`CmtCoordinator::with_card_persistence`（broadcast 单流）被删，但生产接线是 L10 的 `spawn_card_persistence_subscriber`（broadcast + Critical **双流超集**），且守卫测试 `crates/chimera-cli/tests/experience_loop_closure_e2e.rs::experience_loop_closure_end_to_end`（断言「高分卡应经 Critical 通道持久化到 L3」）已存在 ⇒ 删除不丢能力、不丢守卫。

**事件面后果（诚实登记）**：CMT 的 3 个事件变体（`CapabilityTiered` / `CapabilityTierStatsReported` / `LsctTierSwitched`）随退场**失去全部生产构造点**。按硬红线**变体不删**（变体数仍 155），改按仓库既有「零生产者事件归属台账」纪律**登记为无生产构造者**（`scripts/event_ownership_baseline.txt` 同批 +3 行）。副作用：TUI `MemoryPanel` 的四层存储分布一行将恒显 `N/A`（该面板本就以「无事件 ⇒ 诚实显示 N/A，消除虚假数据固化」为设计原则）；面板其余数据源（`state.memory.tier` 等）不受影响。

### D6d — W2-3 施工事实（scc-cache WAL 面整删，2026-11-20）

**退场**：`crates/scc-cache/src/wal.rs`（**1,105 行**：`WalTrait` / `SqliteWal` / `InMemoryWal` / `WalEntry` / `WalOperation`）+ `benches/wal_recovery.rs` + `crates/scc-cache/src/error.rs`（`SccError` 整型）。

**连锁效应（减法优先序的正反馈）**：
1. WAL 面是 scc-cache **唯一**的 rusqlite 使用点（实测退场后 src/ 内 rusqlite 引用 = 0）⇒ `rusqlite` 依赖一并摘除，`BACKEND` 由 `sqlite` 改为 `memory`（`crate_contract.py --check` 机器派生）。
2. `SccError` 的 4 个变体（`CacheMiss` / `PrefetchFailed` / `PatternNotFound` / `WalError`）**全部**零生产构造点 ⇒ 错误类型整型退场（计划 §2.1-D4 预期「收敛为 WalError」，实测 WAL 面先退场 ⇒ 变体集合清空 ⇒ 整型退场，是比计划更彻底的减法）。
3. `scc-cache` src：**4,779 行 / 11 文件 → 3,173 行 / 9 文件（−1,606 行）**。

**根 E2E 同步**：`tests/e2e/week8_final_acceptance.rs` 的「L3 Storage 持久化接口可用」验收项原验 WAL 接口 ⇒ 改为验**精确缓存面**（`SccCache::insert` + `len()`），保住「L3 Storage 可用」这层验收语义不被悄悄丢掉。

**台账同步**：`scripts/bench_inventory_freeze.txt` 的 `scc-cache|wal_recovery` 行随被测面退场删除（否则 bench inventory 门报 STALE：dev-only 条目无对应 bench 文件）。

### D6e — G-172 门在波次推进中的读数（门的自证）

| 时点 | 派生写侧入口 | 已登记 | 未登记 | 门判定 |
|---|---|---|---|---|
| W0-2 后（退场前） | 27 | 7 | 20 | 红（按设计为红，expect=1） |
| W2-1/W2-2 后（CMT 退场） | 14 | 7 | 7 | 红（剩 7 条恰为后续波次面） |
| W2-3 后（WAL 退场） | 10 | 7 | 3 | 红（剩 `AccessPatternLearner::record_access` + `SegmentWriter::{append,append_batch}`） |
| W2-5 后（预取面登记 dormant） | 10 | 8 | 2 | 红（剩 2 条即 `SegmentWriter::{append,append_batch}`，由 W3 消解） |

⇒ **门的未登记项集合与波次计划精确对应**，逐波次收敛；剩余 2 条由 W3 消解（`SegmentWriter` 出 crate 根即不再派生），最后与 G-172 的 `expect` 翻转同批完成。

### D6f — W2-4 / W2-5 施工事实（2026-11-20）

**W2-4（`inject_failure` 移出生产面）——计划前提失效，零施工**：计划据 `session-store` 尸检结论列出「`inject_failure` 需移出生产面」，但现取实况是它**已在 `#[cfg(test)]` 之后**——`crates/session-store/src/segment.rs:313` 的 `#[cfg(test)]` + `:314` 的 `pub fn inject_failure`（文档自陈「仅测试编译，生产不可见」），其两个调用点（`:883` / `:930`）同在该 crate 的 `#[cfg(test)]` 模块内。**代码让位于计划 ⇒ 本工作项判定为「已满足」，不产生任何 diff**（避免为满足一条已失效的工序而制造空提交）。

**W2-5（预取面处置）——登记 `dormant`，不退场**：

1. **现取证据**：`AccessPatternLearner`（`crates/scc-cache/src/prefetch.rs:255`）全仓唯一外部引用是 `crates/gea-activator/tests/e2e.rs`（**测试面**）；`crates/omega-learner/src/s3_prefetch.rs` 只在文档散文里提及它（模块 doc + `S3Learner::current_policy`），**不构成消费者**。⇒ 该类型及其 `record_access` 写侧入口**零生产消费者**，属真死债。
2. **处置选择**（减法优先序：删除 > 合并 > 下沉 > 抽象 > 新增）：
   - **删除整面**：牵连 L0 契约 `nexus-contracts-seams::seams::prefetch::PrefetchPolicy`、`PrefetchLearnerHolder`（`PrefetchPolicy` 的持有者）、`omega-learner` 的 S3 臂产出链——代价远超 L3 局部，且会把 L0 契约面推成更彻底的孤儿；**否决**。
   - **制造消费者接线**：违反「不为凑消费者制造虚假触发路径」红线；**否决**。
   - **登记 `dormant`**（门原生支持的第三态）：**采纳**。它不是静默豁免——`dormant` 行必须带理由（缺理由 ⇒ 门判 UNDECIDABLE 退 2），且门每次运行**反向验证**「确实仍无生产消费者」，一旦消费者出现即报 `[DORMANT-CLAIM-STALE]` 变红。
3. **同批修掉 W0-2 留下的两处缺陷**（均在 `scripts/check_l3_producer_presence.py`）：
   - `DORMANT_REASONS` 原文引用的 **「ADR-328 D12」是悬空引用**——ADR-328 的章节序列为 D1/D2/D2b/D3/D4/D5/D5b/D6/D6c/D6d/D6e/D7，**不存在 D12**。改为本节 D6f。
   - 原文以**行号**（`s3_prefetch.rs:66,433,545`）作证据定位，且这些行号已漂移（现取为 70/73/75/443/558）。按门自身纪律「Evidence keys are FILES, never line numbers」改为**文件 + 符号名**定位。
4. **门的范围边界（诚实登记，不扩门）**：`WRITE_NAMES` 是「数据输出」白名单而非「一切 mutator」，故 `PrefetchLearnerHolder::update_policy`（配置 setter，非数据产出）**不被派生**——这是门的设计边界（脚本自陈「deliberately about DATA OUT, not about mutation in general」），非漏检；本轮不扩门，该面与 `AccessPatternLearner` 同属一个 dormant 预取面，一并在本节登记。

### D6g — W2 退场引发的 8 条下游门同步（2026-11-20）

**背景**：W2-1/W2-2/W2-3 的删除面让 **8 条下游派生物/台账/文档指针门**由基线绿转红。全量门台账读数由基线 `ok=149 / mismatch=11 / env-fail=2 / skip=7` 变为 `ok=141 / mismatch=18 / env-fail=3 / skip=7`。经与基线台账原件（W0-4/W0-6 现取）**逐键对拍**，新增红门恰为 8 条；G-172 基线即 `ok rc=1`（`expect=1` 按设计为红），**非退化**。

| 门 | 根因（现取） | 处置 |
|---|---|---|
| **G-31** | `cmt-tiering` 声明 `nexus-events`，四层/LSCT 退场后生产零引用 | 删依赖；同批删 `scripts/dep_edge_freeze.txt` 的 `cmt-tiering\|nexus-events` 边行（内部边 198→197） |
| **G-41** | `CODE_WIKI.md` 仍主张 6 个已删符号（`ColdTier`/`IceTier`/`WarmTier`/`LsctConfig`/`LsctError`/`LsctCoordinator`） | 改写 §3 的 lsct-tiering / cmt-tiering 条目与 §3.12 登记行 |
| **G-70** | 派生视图 `layer_contracts.txt` 脱离派生源（`cmt-tiering PROD=3→0`、`scc-cache BACKEND sqlite→memory`） | `emit_architecture_views.py --write` 重生成 6 份（派生物不得手改） |
| **G-72** | `CODE_WIKI.md` 3 处死锚点指向已删文件（`lsct/tiering/demoter.rs:53` / `promoter.rs:54` / `lsct_policy.rs:87`） | 同 G-41 改写 |
| **G-73 / G-74** | `tests/e2e/week7_setup.rs` 被判 NEVER_COMPILED | **修判据** + 恢复两个存活文件的 `[[test]]` 登记（详见下） |
| **G-84** | 写敏感插桩门引用 4 个已删写点 + 5 条失效豁免 | 删对应条目（只减不增），存活写面 `experience_card_storage.rs` 仍在册 |
| **G-97** | v3.5 总账 `dqn-trainer` 行的 INV-C 证据指向已删的 `rl_migration.rs:68` | 终判 `LANDED` → **`VOID`**（附理由：载体已退场且本就零生产消费者） |

**两处判据修正（按「修判据 > 加登记豁免」）**：

1. **G-73/G-74 的 `PATH_ATTR_RE` 缺陷**：本仓 4 个文件用 `#[path = "week7_setup.rs"]` + `#[allow(dead_code)]` + `mod setup;` 三行式引入共享夹具，而门要求 `#[path]` **紧邻** `mod` ⇒ 把**确实被编译**的文件误判为 NEVER_COMPILED。假阳性方向尤其有害：门被噪声训练到被忽略。处置是**放宽正则到真实编译语义**（允许中间夹任意属性），而不是登记一条 NEVER_COMPILED 豁免。
2. **G-41 的「表格行内反引号即符号主张」判据**：改写 `CODE_WIKI.md` 时，若在**表格行**内以反引号复述已删符号名，会被该门判为未登记符号主张 ⇒ 本次改写一律**不复述已删符号名**（叙述性提及放正文块，不放表格行）。

**连带清理（门未捕获，一并摘除）**：`cmt-tiering` 的 `rand` 依赖在 W2-2 删除 `rl_replay_pool` 后已零引用；G-31 只覆盖**内部** workspace 依赖（脚本自陈外部依赖不在其判据内），故这条外部依赖由本次删除连带发现并一并摘除。

**`[[test]]` 登记的取舍**：W2 只应删除**随文件退场**的 target 登记（`week6_main_flow` / `week7_main_flow`）；`week6_setup` / `week7_setup` 两个**共享夹具本体存活** ⇒ 其登记恢复（本轮一度误删，导致 4 个 `#[tokio::test]` 失去独立 target）。恢复后门解析到 33 个 target。

**派生链顺序（施工期踩到的顺序依赖）**：`crate_contract.py --install`（G-59）会刷新各 crate 的契约头，而契约头**是派生视图的输入** ⇒ 必须「先 `--install`、后 `emit_architecture_views.py --write`」，否则 G-70 会因视图落后于契约头而复红。本轮两轮返工即源于此。

**验证**：全量门台账读数回到基线逐键一致（`ok=149 / mismatch=11 / env-fail=2 / skip=7`，169/169）；`cargo check --workspace --all-targets` EXIT=0（零错零警）。



### D6h — W4-1 施工事实：flush 失败不再丢批（2026-11-20）

**病灶**：`CbmrWriter::flush_sync` 用 `std::mem::take(&mut pending.events)` 取出批次，此后任何失败路径（`?` 提前返回）都让这批事件**永久消失**——而 `append` 已向调用方返回 Ok（「入队成功」）。⇒「append 返回 Ok ⇒ 事件不丢」这条 crate 红线在失败路径上是破的。

**计划处方与实况的偏离（按「修判据 > 加登记豁免」与正确性优先裁决）**：计划 §4.1 写的是「取出 + 失败回填**队头**」，隐含「整批回填」。实测该口径**不安全**：批次可能**部分持久化**（会话 A 已写进段文件，会话 B 失败）⇒ 整批回填会让 A 的事件被**再写一遍** ⇒ 段文件出现重复记录 ⇒ 回放流出现重复事件——**比丢失更糟**（丢失可被审计发现，重复会静默污染回放）。⇒ 裁决为**按持久化边界回填**：只回填「未持久化」的那部分。

| 失败点 | 段文件状态 | 处置 |
|---|---|---|
| 分组 A 的段追加（`open_or_create` / `recover_session_state` / `append_batch`） | A 组未落盘 | A 组 + 其后各组 ⇒ **回填队头** |
| SQLite 索引写入（`insert_flush_batch`） | **全部**事件已在段文件落盘 | **不回填**（回填即重复）；索引缺口由既有「段 fsync 与索引 insert 非原子」约束承接，崩溃后索引重建/续写幂等由 P2-T3 k-way 归并回放承接 |

**同批必须补的第二处（否则回填=重试会写坏段文件）**：`SegmentWriter::rollback_batch` 旧实现只恢复 `next_seq`/`row`，**不动文件**——而 `write_all` 失败可能已写入部分字节，文件里留着半条记录、游标停在其后 ⇒ 同进程重试会把新记录写在残缺记录**之后**，段文件从此损坏（`recover_tail` 的半条截断只在**重开**时兜底，救不了同进程重试）。⇒ 回滚改为**同时截断文件长度并复位游标**（`set_len(start_len)` + `seek(Start(start_len))`，`start_len` 取批次起始时的 `stream_position`）。

**其余三处按计划落实**：①后台刷写循环失败时，未持久化部分已在队列里 ⇒ 下一窗口原样重试（不再"静默失败"，告警文案改为说明已回填）；②`Drop` 时若 pending>0 ⇒ **尽力同步刷写**一次（`flush_sync` 本身是同步的，Drop 不能 await 但可以调它），失败才 warn；③失败计数 `flush_failures: AtomicU64` 可观测。

**测试与变异证明**：
- `prop_flush_failure_retains_batch`（proptest，n∈1..64）：注入整批失败 ⇒ pending 仍持 n 条 ⇒ 重试后段文件**恰好** n 条（同时覆盖不丢与不重）。
- `partial_group_failure_requeues_only_non_durable`：两会话交错 append，在 B 组注入失败 ⇒ 断言 A 组段文件 2 条且**不得**重复、B 组段文件不存在、回填内容**只含 B 组**。
- **变异牙齿证明**：把回填范围放宽成「已落盘的组也回填」（即计划原文的整批口径）⇒ `partial_group_failure_requeues_only_non_durable` 变红（实测：`assertion left == right failed: 只回填未持久化的 B 组(2 条)`）⇒ 该测试确实守住持久化边界。

### D6i — W5-1 施工事实：L1 IO 调度原语落 `nexus-core::io_dispatch`（2026-11-20）

**为什么落 L1 而不是 L0**：L0 是纯类型契约面、**禁 tokio 依赖**（ADR-033），而 IO 调度原语必须能 `spawn_blocking` ⇒ 只能落 L1（L1 → L0 恒允许，L3 → L1 向下合法，依赖铁律 §2.2 无新增向上边）。**不新增 crate**。

**原语清单（6 项公开面 + 3 个 NexusError 变体）**：

| 原语 | 语义 | 为什么需要它 |
|---|---|---|
| `IoBudget` + `IoPermit` | 有界 IO 额度 + **背压**（额度耗尽时 `acquire` **等待**，不丢、不无界排队、不阻塞 async worker） | 并行写路径最常见的病灶是「并发度无上界 ⇒ 连接/IO 风暴」 |
| `OrderedCollector<T>` | 按**提交序号**归位乱序完成的 IO 结果；序号有缺口 ⇒ `IoSequenceGap` 显式报错 | 并行 IO 的完成序不确定，但业务语义要求按提交序落盘/回放（session-store 权威序 = `Offset.seq`） |
| `BatchOutcome` | 守恒判据（成功 + 失败 == 总数），构造即校验 | 派发数/成功数/失败数不守恒 ⇒ 有子任务**去向不明**，在并发写路径里等价于数据丢失 |
| `run_blocking` | 统一的「阻塞 IO 离开 async worker」入口：有 runtime 走 `spawn_blocking`，**无 runtime 降级同步** | L3 三处**各自手写**同一套降级逻辑（session-store 自带 `run_blocking`、cmt-tiering 直接 `spawn_blocking`）⇒ 收敛为 L1 单一真值源 |
| `IoDispatchError<E>` | **泛型**错误：业务错误按调用方类型原样透传，只有 join 失败是原语自身的失败 | 若把错误类型钉死成 L1 的 `NexusError`，调用方只能做**有损**映射（结构化错误降级成字符串）⇒ 原语反而不会被采用 |

**同批的依赖与台账变更**：
- `nexus-core` 的 `tokio` 依赖**重新入列**（L1-R1 曾作为孤儿依赖摘除；现由 `io_dispatch` 的 `spawn_blocking` + 信号量背压需要），依赖文件注释同步更正。
- `scripts/l1_surface_freeze.txt`：nexus-core 行 `pub_items 14→20 / pub_fns 5→6 / error_variants 6→11`，并按既有先例追加**表面增长授权说明**（换来的对价：L3 三处手写降级逻辑收敛 + 首次给出三个并发正确性原语）。
- `scripts/l1_dead_surface_freeze.txt`：`IoBudget` / `IoPermit` / `OrderedCollector` 三项登记为**零装配面**（本批只建原语），并写明**解除条件**（W5-5 接线落地后同批删行）。

**零装配登记是过渡态，不是终点**：W5-5（session-store 写路径挂额度 + 按 `Offset.seq` 归位 + 批量守恒判据）落地时，三行登记**同批删除**（接线即 live ⇒ 门会报 STALE）。

### D6j — W3-1 施工事实：PRAGMA 统一 + SegmentWriter 出 crate 根 + G-172 翻绿（2026-11-20）

**一、PRAGMA 路径统一（L3 内部）**

| 项 | 事实 |
|---|---|
| 现取 | `crates/session-store/src/tree.rs :: TreeIndex::init` 此前逐条手写 3 条 PRAGMA（`journal_mode=WAL` / `synchronous=NORMAL` / `busy_timeout=5000`） |
| 处置 | 性能 PRAGMA 改调 L1 单一真值源 `nexus_core::apply_performance_pragmas`（synchronous / cache_size / mmap_size / temp_store / wal_autocheckpoint 五条）；**`journal_mode=WAL` 与 `busy_timeout=5000` 仍在本处直设** |
| WHY 保留这两条 | 二者**不在** L1 的五条之内：`journal_mode=WAL` 是本 crate 红线（且必须经 `pragma_update` 而非 `execute` 拼 SQL），`busy_timeout` 是并发读者的写锁等待语义（属本 crate 的并发策略，不是通用性能 pragma） |
| 依赖边 | `session-store|nexus-core` 新增（L3→L1 向下依赖，依赖铁律 §2.2；DP-5 已授权），同批登记 `scripts/dep_edge_freeze.txt`（内部边 197→198） |
| newtype | 本 crate 自定义**私有** `PragmaConn<'a>`：`PragmaCapable` 属 L1、`rusqlite::Connection` 属外部 crate ⇒ Rust coherence（孤儿规则）禁止直接 impl，故每个用 rusqlite 的 crate 各自定义薄 newtype（ADR-006 方案 E；cmt-tiering 侧同款）。**wrapper 重复是 orphan rule 的结构性后果，不可消除**；可消除的是 PRAGMA **内容**的重复 ⇒ 已消除 |

**二、SegmentWriter 出 crate 根**

- 现取：`SegmentWriter` 从 crate 根重导出，但**仓外零消费者**（唯一调用方是 crate 内的 `CbmrWriter`）⇒ 其 `append` / `append_batch` 两个公开写入口成为 G-172 记的死债。
- 处置：**从 crate 根的重导出清单里摘除**（`pub use segment::{…}` 不再含 `SegmentWriter`），仓内 4 处引用（`src/replay.rs` / `src/lib.rs` 测试模块 / `benches/session_store_bench.rs` / `tests/index_probe.rs`）改走模块路径 `crate::segment::SegmentWriter`。
- **WHY 模块保持 `pub mod segment`（未降为私有）**：段文件格式与 `SegmentMeta` 是跨 crate 的公开契约面，模块路径 `session_store::segment::*` 仍需可达；施工期实测「模块整体私有」会让 `SegmentWriter` 的 5 个 `pub` 方法变成 dead code（零告警要求下会红）⇒ 只摘根重导出，判据口径与 G-172 的「crate-root only」一致。

**三、G-172 翻绿（与最后一债消解同批）**

| 时点 | derived | registered | unregistered | 判定 |
|---|---|---|---|---|
| W0-2 后 | 27 | 7 | 20 | 红（按设计为红，expect=1） |
| W2-3 后 | 10 | 8 | 2 | 红 |
| W2-5 后 | 10 | 8 | 2 | 红 |
| **W3-1 后** | **8** | **8**（wired=5 / internal=2 / dormant=1） | **0** | **绿（expect=0）** |

⇒ `scripts/gate_manifest.toml` 的 G-172 `expect` 由 1 翻 0，**与 `SegmentWriter` 出 crate 根（最后一债消解）同一批次**，不留孤儿登记。此后任何新增公开写入口都必须登记，否则该门立即变红。

### D6k — W4-3 / W4-4 / W4-5 施工事实补登（2026-11-21）

> 本节补登三个已落地但此前未回写施工事实的波次（提交均在 2026-11-20 落，D6h/D6i 更新时漏记）。全部证据以符号名定位。

**W4-3（`428601f2`）统计快照漏刷修复**：`crates/scc-cache/src/cache.rs :: SccCache::get_or_prefetch` 的快照更新判定（`is_multiple_of(100)`）原先写在 match 的命中分支内部，第 100 次访问落在未命中分支时快照不刷新（命中率被高估）。修复=判定提到 match 之外，命中/未命中共用同一访问窗口。同批新增 `test_stats_snapshot_updated_on_miss_path` + 观测面期望 `cache_stats_face_snapshot_updates_on_miss_path`（负控：判定改回命中分支 ⇒ 两测试均红，具备判别力）。实测 `cargo test -p scc-cache` 127 passed / 0 failed。

**W4-4（`8330cb8f`）预取返回语义拆分**：`crates/scc-cache/src/prefetch.rs :: AccessPatternLearner::{prefetch, prefetch_with_policy}` 返回类型改为 `(predicted, warmed)` 二元组（predicted=概率达阈值的候选；warmed=实际预热成功的子集）。预热改同步执行（新增私有 helper `warm_candidates`，`warm_entry` 是微秒级纯内存操作，spawn 后台任务不降单次代价却让 warmed 不可知）；`CachePrefetched` 事件改由 `warm_candidates` 走 `publish_blocking`（本 crate 同步方法统一口径）。同步订正 4 处与实现不符的注释。测试 8 处调用点适配；127 passed / 0 failed。

**W4-5（`380cce18`）语义缓存 CLV 维度入口校验**：`crates/scc-cache/src/semantic_cache.rs :: SemanticResponseCache::insert` 此前不校验 CLV 维度，而余弦实现按 `min(len)` 静默截断 ⇒ 维度不一致时产生「看似正常」的错误检索。新增 thiserror 错误类型 `SemanticCacheError`（单变体 `InvalidClvDimension { expected, actual }`，与唯一构造点同处；不复活已退场的 `SccError`——那是死错误类型，本错误有活构造点，性质不同）；维度常量取 L1 真值源 `CLV::DIMENSION`（512，`crates/nexus-core/src/clv.rs`）；新增严格入口 `try_insert -> Result<(), _>`（非法维度拒绝且不写索引），兼容入口 `insert` 保持原签名（非法输入拒绝写入+error 日志——签名改 Result 会在仓外消费者 `mca-gateway/src/adapters.rs` 产生 unused_must_use，跨 crate 改动不在本项授权内）；查询侧对非法维度 query_clv 按 miss 处理。

### D5c — W5-4 接口偏离登记（读连接池，2026-11-21 Approved 裁决）

原 Consequences 措辞「SQLite 读并发度 1 提升到**分片数**」。实作取**读连接池**而非
文件分片（用户裁决），偏离一处、理由如下：

| 项 | 文件分片（原文措辞暗示的形态） | 读连接池（实作） |
|---|---|---|
| 读并发 | 分片数 | 池深（`StoreConfig.read_pool_size`,默认 4【待验证】） |
| schema/迁移 | segments.db.0..N-1 多文件 + 跨片合并 | **零变更**（同库文件,WAL 多读单写） |
| 启动修复 | 跨片化 | 不变（单库探针/重建原样） |
| 写并发 | 跨片并行 | 不变（单写者——写侧本就有段文件主存兜底） |

反事实：分片的全部增量收益在写侧（读侧与池等效），而写侧引入 SQLITE_BUSY 面、
跨片一致性面与旧库迁移三重复杂度——读池以零 schema 代价交付同等读并发。
`TreeIndex` 增 `readers: Box<[Arc<Mutex<Connection>>]>` + `rr` 轮询;内存库恒空池
（独立内存库互不可见）;`read_pool_size=0` = 读写共用单连接（旧行为,双向夹具看守）。
**诚实负向记录（W5-7 同轮配对）**：单任务轮询读下 pool4（1.23ms）比 pool1
（0.50ms）慢 2.4×——读者连接各自冷页缓存 + 轮询切换开销;读池的收益面是
**并发读者**（多会话同时回放）,该场景正确性由 `read_pool_concurrent_reads_all_consistent`
锁定,吞吐收益【待验证】需真并发负载基准——这正是 :305「首轮只记录不设门」
裁决的有效性证明。

### D6l — 剩余波次工作项枚举（2026-11-21，与计划文档对齐）

> 原计划快照 `artifacts/plan.md` 不在仓库（D1 核验），本节是**剩余工作项的唯一在库枚举**；完整第 0–8 部分方案见 `docs/reports/l3-storage-round2-plan-2026-11-21.md`（Approved）。编号沿用已知锚（W5-1/W5-5/W5-7 已在本文出现），空号按下表填充。

| 波次 | 工作项 | 目标 | 状态 |
|---|---|---|---|
| W3 | —— | W3-1 后 G-172 未登记项清零（D6j），**W3 波次关闭** | ✅ 已关闭 |
| W4 | —— | W4-1（D6h）+ W4-3/4/5（D6k），**W4 波次关闭** | ✅ 已关闭 |
| W5′ | S5-1 | `StoreConfig` 加性字段 + `CbmrWriter` 挂 `IoBudget`（暂串行派发） | ✅ `58ebebae`（IoBudget/IoPermit 两行死装配登记同批删） |
| W5′ | S5-2 | flush 走 L1 `io_dispatch::run_blocking`（本地 helper 删,错误映射薄适配） | ✅ `7b33721c` |
| W5′ | S5-3+S5-4（合并原子提交,依赖图要求——归位/守恒仅在并行执行体上有意义） | 跨会话并行 flush + `OrderedCollector` 提交序归位 + `BatchOutcome` 守恒 + **组自治回填**（并行正确性关键裁决）;施工期抓获并修复「producer 循环先 acquire 后 push ⇒ 单线程 runtime 饥饿死锁」 | ✅ `d144ab47`（OrderedCollector 行同批删,三原语全部 live） |
| W5′ | S5-5（=W5-4，见 D5c） | `TreeIndex` 读连接池（writer + readers[N] + 轮询），读并发度 = 池深 | ✅ `189823d1` |
| W5′ | S5-6 | cmt-tiering 11 处阻塞桥收敛 L1 `run_blocking`（label 保留 per-site 诊断）;生产面 tokio 依赖摘除迁 dev-deps | ✅ `ac3c1946` |
| W5′ | S5-7（=W5-7） | criterion 基准补录（`bench_microbatch_parallel` / `bench_read_pool_read` 同轮配对） | ✅ `1de192e7`（配对数字见 D5c 与执行报告;不设门） |
| W5′ | S5-8 | 派生链同步 | ✅ 验证式空操作（contract-check/consumers-parity/views-check 三校验全绿 ⇒ 无漂移,install/write 产出零 diff;Mimosa 对写面派生脚本误报,改走只读校验路径,登记于执行报告） |
| W6 | O-1/O-2 | `FlushObservability` 快照 + 失败路径 tracing 字段化 | ✅ `1654eaa9` |
| W6 | O-3 | doctor 聚合 | ⚠ **按预案降级**：句柄需穿 AppServer 私有字段（跨 crate API 面）,超出 L3 轮授权;纯 tracing 聚合为终态,doctor 段留 AppServer 域批次 |
| W6 | O-4 | 口径入报告 | ✅ 见执行报告 |
| W7 | F-1~F-6 | 全量回归 + 门台账终态 + 收口态 + worktree 移除 + 执行报告 + 记忆 | ✅ 本节 + `docs/reports/l3-storage-round2-execution-2026-11-21.md` |
| 治理债 | G-1~G-8 | D6k/D6l 补登（`0927177c`）、D7b 勘误（`d7064453`）、CHANGELOG 补登（本地件,按 .gitignore 政策不入库,不产生 commit）、CODE_WIKI scc 条目（`07c0f3a8`）、SQLITE_SCHEMA 重锚入库 + G-41 扩 DDL 指针校验（`d03e29bb`）、census 钉点（`bf994dd7`）、G-117 路径（`e57d5f3a`）、osa stale dev-dep + G-84 note（`438004f2`） | ✅ 全部落地 |
| 工具链 | T-1~T-5 | W3a needs 整键删除（`bc01c612`,-134 行）、governance-shadow 退役（条件 (b) 满足:27 条 ci_exempt 使两侧面边界不同,`9107d375`）、cron 04:00→04:30（`9229ec9a`）、CI 残留串行步裁决登记（同 `9107d375`）、外溢核对（L3 台账零变化） | ✅ 全部落地 |

**W5-5 的原始定义（D6i）**：「session-store 写路径挂额度 + 按 `Offset.seq` 归位 + 批量守恒判据」落地时，`l1_dead_surface_freeze` 的 `IoBudget`/`IoPermit`/`OrderedCollector` 三行登记**同批删除**（接线即 live ⇒ 门会报 STALE）。本枚举的 S5-1~S5-3 即该定义的逐步落地，S5-4/S5-5 为其并行化延伸（Consequences 正面承诺项）。

### D7 — 治理门

- L3 硬约束面 = **15 条 Tier-A 门**（脚本本体点名 L3 crate）：G-08 / G-30·31 / G-51·53 / G-66·67 / G-77·78 / G-84·92 / G-93·94 / G-148·149（宽口径 48 条）。
- 新增 1 门：**G-172**「L3 生产者存在性」（`--selftest` 正负夹具；D6f 修两处自身缺陷；D6j 翻绿 `expect=0`）。
- 门清单 168 → 169（终态，见 D7b）。

### D7b — G-173 勘误撤销（2026-11-21，Approved 裁决）

原文（上一节改动前形态）声称「新增 2 门：G-172 + G-173『L3 锁粒度与并行度』，门清单 168→170」。实盘核验（2026-11-21，A 级）：`gate_manifest.toml` 全文 `G-173` **0 命中**、`check_l3_lock_granularity.py` 不在 `scripts/`（NOT-FOUND）、`[[gate]]` 总数 **169** —— 落档先于实现，实现被 G-172 优先级挤占后未回写。**裁决：勘误撤销，不补实现**，理由三条：

1. **判据重复**：锁跨 await 不变量已由 G-27 族双门全量覆盖 —— `scripts/check_await_across_guard.py`（`ALLOWLIST`=await_guard_allowlist.txt 与 `FREEZE_TABLE`=lock_await_freeze.txt 键集 1:1 机械复核；第二条规则=DashMap 同图重入自锁**零容差且无登记册**）+ `scripts/check_lock_await.sh`（bash 侧镜像）。两表现均**无 L3 条目**（现存 L3 代码合规）。新增第三门 = 重复判据的维护负担，违反台账只减不增。
2. **「锁粒度」无可靠静态判据**：粒度问题（如 `Arc<Mutex<Connection>>` 持锁跨整批 flush 的跨会话串行化）是设计语义而非文本模式，Python 启发式扫描必然高误报；真正的粒度治理由本轮 S5-4/S5-5 重构本身完成，其机器裁决面是测试矩阵（计划文档 §6(a) 的并发/序/守恒断言），不是又一个 grep 门。
3. **门清单终态 = 169**；`scripts/govd/tests/test_govd.py` census 钉点按 169 校正（G-6 同批）。

Evidence 表同步：移除 `check_l3_lock_granularity.py` 引用行（见下）。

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
| 门 168 → 169（终态，D7b 勘误） | `scripts/gate_manifest.toml` `[[gate]]` 计数（2026-11-21 现取 169=162 light+7 heavy）；`run_gate_manifest.py:660-668` 记账不闭合退 2 |
| CMT 零生产者 | `crates/cmt-tiering/src/coordinator.rs::insert`；全仓 `cmt.insert` 仅 `crates/osa-coordinator/tests/e2e.rs` |
| flush 丢批 | `crates/session-store/src/writer.rs::flush_sync`（`mem::take` 无回填） |
| warm/cold 双实现 | `crates/cmt-tiering/src/warm.rs` / `cold.rs` 各 15 个公共方法逐一同构（≈1,372 行） |
| 金字塔映射冲突 | `crates/cmt-tiering/src/pyramid_storage.rs::pyramid_to_tier` vs `crates/nexus-contracts-memory/src/memory/memory_pyramid.rs`（2/4 层不一致） |
| `Async` 不可达 | `crates/nexus-compute/src/dispatch.rs::TaskKind::is_io_bound`（恒 `false`） |
| 调度内核既有 | `crates/gqep-executor/src/toolplan_runner.rs::dispatch_kernel`；`scripts/govd/cli.py::ThreadPoolExecutor` |
| 测试基线 | `docs/reports/toolchain-r11-three-domain-execution-2026-11-14.md:65`（570 targets / 12,389 passed / 2 failed） |
| 机器可检判据 | `check_dependency_rules.sh` / `check_l3_producer_presence.py`（新增 G-172）/ `check_await_across_guard.py`+`check_lock_await.sh`（G-27 族，锁不变量唯一裁决面，D7b）/ `check_l1_surface.py` / `check_event_ownership.py` |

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
