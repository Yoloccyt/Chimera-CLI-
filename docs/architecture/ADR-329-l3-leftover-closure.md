# ADR-329: L3 遗留收清批——flush_sync 退役 / scc 预取面整删 / 四变体退役 / 覆盖率阻断登记 / 真并发基准 / O-3 闭环

- **编号**：ADR-329
- **日期**：2026-11-21
- **状态**：Accepted（已收口,当日单会话实施）
- **决策者**：L3 遗留收清批授权（用户四项裁决 AskUserQuestion 落档：flush_sync=删除 / scc 预取面=删除整面 / cmt 三变体=六锁删除 / O-3=授权跨域施工）
- **取号**：全域 grep `ADR-329` 实施前 = 0 命中（本批自产引用除外,承 ADR-328 取号纪律）；现最大主编号 ADR-328
- **关联**：ADR-328（L3 收口伞,本批清偿其 Consequences/负面 5 条与执行报告 §五移交 5 条）/ ADR-197（序数只增不改惯例）/ ADR-312 B5（TokenLedgerRecorded 变体退役先例,序数 143 空洞）/ ADR-193（架构减法）
- **计划**：`docs/reports/l3-leftover-closure-execution-2026-11-21.md`（执行报告）

---

## Context

ADR-328 收口后 L3 在册遗留 15 条（负面 5 + 移交 5 + dormant 2 + 零生产变体 3）。本批经两路侦察取证（flush_sync 影响面 / scc 预取面拓扑 / 覆盖率基建 / 六锁落点 / 真并发可行性）后逐项清偿。

## Decision

### D1 — flush_sync 退役（W-A,`0f720264`）

pub 同步入口零生产调用者（S5-3/4 并行化后）；「无 runtime 同步入口」契约由 `flush()` 的 run_blocking 降级路径**逐环验证完全覆盖**（成功路径）；失败路径组自治 vs 串行回填持久化守恒等价。⇒ 删除优于永久 dormant。7 测试点迁移到 block_on 驱动 flush()（异步路径注入分支获得活覆盖）；G-172 行删 + DERIVED_FLOOR 8→7（fail-closed 地板正确触发于删面,重锚）。

### D2 — scc 预取学习面整面退场（W-B,`4de44666`,30 文件 −3,348 行）

record_access 生产调用全仓零；PrefetchPolicy 消费仅 dormant 面；affinity 活面零耦合；SeamId::S3Prefetch 臂身份保留（LinUCB 臂注册表概念与实现解耦）。**PrefetchStrategy 迁入 seams/rl_types.rs**（RLAction::Prefetch 载荷,RL 域自持——非删除,迁移）。CachePrefetched 变体六锁退役（序数 49 空洞）。G-172 AccessPatternLearner 行删（dormant 全清）+ topk 台账行删 + l0_extensibility PrefetchPolicy 行删/PrefetchStrategy 键改 rl_types。

### D3 — cmt 三变体六锁退役（W-C,`dce08549`+`38522bdb`）

CapabilityTiered / CapabilityTierStatsReported / LsctTierSwitched 随语义载体（CMT 四层机器/LSCT 层,ADR-328 W2-1 删）退役。39 处命中逐文件清偿：types 两域 + registry 三行 + event-bus 三测试 + TUI drift（CONSUMED_NAMES 80→78）/memory.rs:95 消费点（面板恒 N/A）/memory_panel_test 合并 + baseline −3 行（total 155→151）。序数 35/36/69 空洞（143 先例）。

### D4 — 覆盖率 floor：双路皆断,阻断登记（W-D,无 commit）

本机 llvm-cov 插桩构建失败（`--instrument-coverage` 在 proc-macro2/quote build script 即崩——**E0463 家族实证仍成立**,llvm-tools-preview 已装但 profiler runtime 缺）；CI 回填路径 gh 无 auth 阻断。**不造数**：floor 三行不加（defaults.floor=45 兜底继续生效）,遗留保持登记并附尝试日志（execution report §W-D）。

### D5 — 读池真并发基准：负向发现终局（W-E,`bcf7003a`）

multi-thread runtime + 4 会话并发 replay（pool1 vs pool4 同轮配对）：**1.4622ms vs 1.4815ms——差 1.3%（噪声内）,读池在真并发回放负载下同样无收益**。ADR-328 D5c 负向发现（单任务轮询慢 2.4×）升级为终局：根因推测 = replay 主耗时在段文件 IO,索引读占比小 ⇒ 池深不改墙钟。处置：实测登记；read_pool_size 默认值（4）重审列遗留（改默认=行为变更,不擅动——池存在无害,开销噪声内）。

### D6 — O-3 doctor 跨域闭环（W-F,`f721820e`）

**进程边界是本项的设计核心**：FlushObservability 三字段是 writer 进程本地计数,doctor 独立进程读不到 serve 长驻进程的计数 ⇒ 诚实双面交付：(a) `AppServer::store_observability()` getter 供**宿主进程内**消费者（serve 健康端点）,灰度两向夹具；(b) doctor 探针 11 `session_store` 交付**文件级**健康（真值源 session_store_dir + DB/WAL/段文件计数）——跨进程唯一诚实面。连带：TUI memory.rs 派生逻辑随变体退役收敛恒 N/A。

### D7 — 红线突破授权登记

「禁删 NexusEvent 变体」硬红线经用户显式授权（AskUserQuestion 落档）对 **4 个具名变体**（CachePrefetched/CapabilityTiered/CapabilityTierStatsReported/LsctTierSwitched）撤销适用；其余 151 变体红线不动。序数空洞 35/36/49/69 沿 TokenLedgerRecorded(143) 先例（ADR-197 惯例）。后续任何变体删除仍须单独立 ADR。

## 台账变更（只减为主）

- **减**：G-172 TABLE 8→6 行（flush_sync/AccessPatternLearner）；DERIVED_FLOOR 8→6（两次删面重锚）；event_ownership_baseline −3 行（total 155→151）；VARIANT_COUNT_LOCK 155→151、NORMAL_LOCK 122→118（序数空洞 35/36/49/69）；TUI CONSUMED_NAMES 80→78；topk 台账 −1 行（prefetch.rs 随面消失）；l0_extensibility PrefetchPolicy 行删。
- **迁移（非增非减）**：PrefetchStrategy seams/prefetch → seams/rl_types（l0_extensibility 键改）。
- **增（约束类）**：doctor PROBE_COUNT 11→12（探针注册序审计锁同步 12）。

## 验证

- flush_sync：session-store 85/0（净 -1=测试合并）；G-172 derived=7/registered=7。
- W-B：8 crate check 零错零警；7 crate 测试全绿；seams doctest 39/0（迁移后 PrefetchStrategy）；G-172 derived=6/registered=6 dormant=0（dormant 全清）；G-21 rc=0。
- W-C：5 crate 测试全绿（event-bus 32 result 行、tui 88 行、drift 4/0、memory_panel 合并测绿）。
- W-E：criterion 同轮配对 pool1=1.4622ms/pool4=1.4815ms。
- W-F：nexus-app-server getter 灰度两向 1/0；chimera-cli doctor 16/0（twelve_probes 断言 12）。
- 全量回归：见执行报告 §四（磁盘清理后重建基线）。

## 遗留（下一批接续）

1. coverage floor 三行：待 CI nightly artifact 回填或本机 profiler runtime 修复（双路阻断已实证登记）。
2. read_pool_size 默认值重审：真并发无收益实证后,默认 4 → 0（纯内存池移除）属行为变更,需独立 ADR。
3. doctor session-store 探针的 host 端 FlushObservability 暴露（serve 健康端点）属 AppServer 域。
4. omega-learner S3 臂的 LinUCB 臂集收敛（SeamId::S3Prefetch 臂保留但实现面已删——臂集语义空置登记）。
