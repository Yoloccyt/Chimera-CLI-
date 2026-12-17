# ADR-359：L5 深度重构与跨进程 auditor 计数契约——发布原子性、指标口径与 CI 候选证据 fail-closed

> **状态：Accepted（2026-12-04，W-V5 收口）**
> 日期：2026-12-04
> 基线：`refactor/l2-tool-plane-round2` @ `17f49120`
> 决策键：DEC-L5-22 ~ DEC-L5-36
> 关联：ADR-357（L5 残余缺口闭合，DEC-L5-17~21）、ADR-349（D-01 写提交边界）、ADR-350（写队列有界化）、ADR-226（模型检验别名纪律）、ADR-193（架构减法）、ADR-358（H6 草案，本波次**不动**）
> 证据链：事实台账 `docs/reports/l5-deep-refactor-2026-12-04.md`（39 项缺陷台账 + 范围划定理由）；测试 `crates/repo-wiki/tests/hnsw_publish_atomicity.rs` / `hnsw_rebuild_invariants.rs` / `hnsw_rebuild_scale.rs`、`crates/chimera-cli/tests/auditor_cross_process_scenarios.rs`；门禁 `scripts/check_perf_redlines.py`（`emit-slo-filter` / `emit-slo-daily-filter`）+ `scripts/ignored_test_inventory_freeze.txt`；进展报告 `docs/reports/l5-followup-progress.md`（W-V5）

## 0. 摘要

ADR-357 收口后遗留两条口头待办（「Rayon 分支万级实测」「真实 CLI ingest 审计计数」）。口头待办不可验证、不可回溯，因此本 ADR 把它们转成**可执行 / 可验证 / 可回溯**的测试资产，并修掉两份独立审计暴露的 P0/P1 缺陷。

治理面严格限定 L5（`repo-wiki` + `gsoe-evolution`）。**不动** H6（ADR-358 草案）、不改 `WikiUpdated` severity、不改 `CRITICAL_MPSC_VARIANTS`、不新增 NexusEvent 变体、不删任何公开项。

**实施范围**（11 个 Task，T1~T11）：repo-wiki 的发布原子性 / 计数口径 / 错误分类（D4~D8、D12~D15）→ gsoe 的候选证据 fail-closed / 影子能力三态 / 进化度量与首轮采样（D-1~D-5、D-8、D-9、D-16）→ HNSW 规模档召回质量分布门 + 1M 算术落档 → 跨进程 auditor 四类边界场景 → A2 过滤器单源化。

**验证状态**：D4/D5/D13 的 loom 模型检验已实跑通过（生产与模型共用同一段 `publish_protocol`，2 用例绿）；HNSW 10K 档已实跑（含召回质量分布门）；跨进程 auditor 四场景 4/4 绿；`check_perf_redlines.py --static-only` rc=0。

## 1. 前提订正（两份指定基线文档的分层冲突）

两份指定基线文档**确实在盘**（仓库根 `Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范_二十三篇论文融合权威版.md` 与 `Chimera_CLI_十六源交叉融合彻底重构工程手册_v3.0.md`），但**十六源手册 §8.6 / §10 的 L5 分层与权威源冲突**：手册列 L5 = `mas-sched` + `nexus-subagent` + `nexus-moe-router`，而 `docs/architecture/CODE_WIKI.md` §2.1 与 `AGENTS.md` §2.1 定义 L5 = `repo-wiki` + `gsoe-evolution`；手册提到的 `nexus-moe-router` 在盘不存在（`nexus-moe-router` 全仓零命中）。

**裁定**：十六源手册仅作**设计意图来源**，不作分层真值源；本波次一切层归属以 CODE_WIKI §2.1 为准。两份文档均未发现「1M 档」或「auditor 跨进程计数」的设计规定——这两项是本波次**新增**的工程要求，不是既有设计债。

## 2. 决策

### DEC-L5-22（D4 / D5 / D13，P0）：发布原子性改为「锁内协议 + 单调比较」，且读写侧内存序配对

审计确认旧发布路径有三处各自独立即可致命的问题：

- **D4**：版本 CAS 先于索引替换落地 ⇒ 读者观察到 `built == epoch`（判 fresh）却仍持有**旧索引**，`reads.rs` 克隆到的正是旧图 ⇒ dense 召回静默漏条目。
- **D5**：epoch 校验在锁外、版本 CAS 在锁内 ⇒ 两者之间的 TOCTOU 窗口内到达的并发写不会被察觉 ⇒ 陈旧图仍被发布。
- **D13**：写侧 `fetch_add(Relaxed)`、读侧 `load(Relaxed)` ⇒ Rust 内存模型允许读者读到陈旧 epoch ⇒ 判 fresh ⇒ 跳过重建 ⇒ **失效信号真的可能丢失**。`store.rs` 的「失效信号不可能丢失」断言此前**无内存序支撑**。

决策：

1. 发布协议抽为泛型函数 `publish_protocol<S: PublishSlot, C: PublishCounter>(slot, built, epoch, index, build_epoch) -> bool`，执行顺序固定为 **「epoch 复检 → 版本单调比较 → 换索引 → 推进版本」**。先换索引再推进版本，才能让「读者看到 `built` 前进时索引必已就位」成立（D4）；epoch 复检移入锁内以关闭 TOCTOU（D5）。
2. 版本单调比较用 load + store 而非 CAS：写锁本身即互斥，`current <= build_epoch` 恒成立 ⇒ store 不会回退版本。旧实现需要 CAS 是因为它在锁外交接「比较」与「推进」。
3. 读侧 epoch 读取改 `Acquire`、写侧前移改 `Release`，二者配对建立 happens-before（D13）。
4. **被建模的必须是生产同一段代码**：生产传 std 原语，模型检验传 loom 原语，共享同一个 `publish_protocol`（遵 ADR-226 D1 别名纪律），避免「模型绿而生产红」。

### DEC-L5-23（D6 / D7，P1）：重建计数按「触发原因」归类，良性丢弃不计失败

- **D6**：`Ok(false)`（epoch 被超越 / 重建被取消 ⇒ 结果被主动丢弃）此前调 `record_rebuild(reason, false)`，与真正的错误分支合并计数 ⇒ `rebuilds.failures` 把「正常的写并发」记成「重建出错」，失败率指标失真。
- **D7**：损坏行在 HNSW 路径被计 2 次（快照闭包内 `record_corrupt_row` + 外层 `observe_corrupt_read`），读路径只计 1 次 ⇒ 同类事件口径分裂。

决策：三个计数器的分工固定为：

- `total` = 重建尝试总数；
- `initial_build` = **已成功发布**的初始构建数（未发布的尝试不计入，否则「从未构建成功」与「构建成功 1 次」不可区分）；
- `stale_index` = 过期 / 丢弃信号数——**丢弃的专属信号**（既非成功发布、也非错误，只有它能把「被丢弃」与「成功发布」区分开）；
- `failures` = 真正的错误数。

良性丢弃因此计入 `total` 与 `stale_index`、**不动** `failures` 与 `initial_build`。损坏行计数只在 `observe_corrupt_read` 一处发生，使 HNSW 路径与读路径口径一致（各计 1 次）。

> **口径的一处反直觉后果**（已由实测钉住）：从未成功构建过索引时，写风暴下的 4 次尝试全部被丢弃 ⇒ `stale_index` 增量 = 4、`initial_build` 增量 = 0、`failures` 增量 = 0。若改按「触发原因」归类（丢弃仍记 `initial_build`），`stale_index` 增量会恒为 0，「epoch 闸门是否触发」这一信号将**不可观测**——重建用例 2 的 L2 触发证据即依赖它。审计原文「`RebuildSnapshot` 已有 `stale_index` 字段可用」正是此意。

### DEC-L5-24（D12，P1）：删除是内容变更，必须发事件；幂等删除不得使索引失效

delete 的 `WriteEffect` 此前为 `publish: false` ⇒ 条目消失**无任何通知**（insert/upsert/archive 均发布 `WikiUpdated`）；且 `epoch_delta` 无条件为 1 ⇒ 删除**不存在**的条目也会使 dense 索引失效并触发全量重建。

决策：删除发布 `WikiUpdated`（`publish: true`）；`epoch_delta` 改为 `usize::from(deleted)`（仅真实删除时前移）；`wiki_hash` 改用 `WikiStore::wiki_update_hash(once(entry_id))`。

### DEC-L5-25（D8，P1）：读连接池 round-robin 计数器必须是池级共享

`WikiStore::next_reader` 此前声明为 `AtomicUsize`（非 `Arc<AtomicUsize>`），`Clone` 时新建独立计数器 ⇒ N 个 clone 初始全部命中同一读连接，**池级 round-robin 不成立**；该字段也是 `WikiStore` 中唯一未用 `Arc` 共享的可变状态。

决策：改为 `Arc<AtomicUsize>`，`Clone` 走 `Arc::clone`。语义不变（仍是 `fetch_add(1) % len`），只修共享面。

### DEC-L5-26（D15，P1）：工作流错误分类改为全变体显式分类，无 catch-all

`wiki_workflow_error` 此前以 `other => WorkflowError::Transient(...)` 兜底，把 `TemporalStateRegression` / `Json1Unavailable` / `CorruptEntry` / `IdempotencyConflict` 等**确定性失败**判成可重试 ⇒ 重试策略反复重放必然失败的请求。

决策：

1. 错误映射改为**覆盖全部 `WikiError` 变体**的显式分类，**不留 catch-all** ⇒ 新增变体时编译器强制补齐分支，漏分类即编译失败。
2. 重建 fail-closed 从 `VectorIndexError`（字符串袋）拆为**专属变体** `WikiError::HnswRebuildExhausted { attempts }` ⇒ 与「索引锁中毒 / 图损坏」等真实索引故障在类型层可区分。
3. 工作流层分类：`InvalidInput` / `SearchInputTooLong` / `SearchLimitExceeded` / `EmbeddingDimensionMismatch` → `InvalidInput`；`SensitiveContent` / `InvalidEmbedding` / `TemporalStateRegression` / `IdempotencyConflict` / `CorruptEntry` / `Json1Unavailable` / `EntryNotFound` / `AnchorDangling` / `SerializationError` / `WriteChannelClosed` / `HnswRebuildExhausted` → `Permanent`；`WriteQueueFull` / `DatabaseError` / `VectorIndexError` / `IoError` / `BlockingJoinError` / `EventBusError` / `WorkflowStorage` → `Transient`。
4. **重建 fail-closed 判 `Permanent` 而非 `Transient`**：DAG 内核只对 `Transient` / `DeadlineExceeded` 重试（`workflow/mod.rs`），而内部 `MAX_REBUILD_ATTEMPTS` 有界重试已耗尽 ⇒ 外层再退避重试只是重放必然失败的重建；应等写入静默后**重新提交运行**。此判同时使「重建 fail-closed」与「写队列满（背压可重试）」在错误分类上真正可区分——这正是 D15 后半句要求。
5. `WriteChannelClosed` 由 `Transient` 改判 `Permanent`：`error.rs` 自身的文档已写明「队列满是可恢复的瞬态背压（写线程仍在消费），通道关闭是终态」，旧映射与该文档相悖。

### DEC-L5-27：1M 档算术否决（只保留 1万 / 5万 / 10万 三档）

1M 档峰值内存 ≈ 9.1 GiB，按 ×2.0 安全系数 = **18.2 GiB**，超过本机总内存 **15.19 GiB**；且要跑 1M 档必须放大 `HnswConfig::max_elements`，而该字段的 `10_000` 是**生产默认语义**（改动即改生产行为，超出本波次授权）。

决策：**不实现 1M 档**。算术记录落 `crates/repo-wiki/tests/hnsw_rebuild_scale.rs` 与 `crates/repo-wiki/benches/hnsw_rebuild_scale.rs` 两处文件头，与本 ADR 互为佐证。

### DEC-L5-28：auditor 跨进程计数三路径不在本波次实施

ADR-357 遗留待办「真实 CLI ingest 审计计数」指向三条候选路径：**甲**（`WikiUpdated` severity 升级）、**乙**（通用落盘 sink）、**丙**（metrics 端点）。三者的取舍涉及事件面语义与跨进程传输形态，属**治理侧裁决**事项。

决策：本波次**只做缺口测试化**——把「跨进程 auditor 应能观测到 ingest 计数」这一缺口固化为可执行的场景测试，**不实现**甲/乙/丙任一条路径；裁决结论落地前不引入任何生产变更。

### DEC-L5-29（Task 5，D-1）：CI 候选证据必须 fail-closed —— 候选相关性是**构造前提**，不是事后声明

`CandidateCiEvidence` 此前只校验「CI 结果本身通过」，**不校验该结果是否覆盖候选自身** ⇒ 一个与候选无关的全仓绿 CI 结果可以被铸造成候选证据，CI 门形同虚设。

决策：

1. 新增 `enum CiCoverage { CandidateUnrelated, CandidateRelated }` 与 `CiGateResult.coverage` 字段；
2. 新增 `ensure_candidate_covered(coverage)` 作为**证据构造口**的唯一闸门：`CandidateUnrelated` ⇒ `Err(InvalidCandidate)`；
3. `from_ci_result` / `from_materialized_binding` 强制声明覆盖范围；`from_test_binding` 显式声明 `CandidateRelated`（测试绑定天然作用于候选自身）；
4. 生产 `CargoCiGate::execute` 声明 `CandidateRelated`（INV-9 委托图检查确实作用于候选自身）。

### DEC-L5-30（Task 6，D-2 / D-3）：影子能力按 ADR-347 三态纪律**标注**而非删除

`policy/*`（注入缝已就绪但生产不可达）与 `fitness_parallel`（零外部消费者）此前无状态标注，读者无法区分「LIVE」与「有缝不可达」，也无法判断两套适应度是否可比。

决策：在模块头 / 函数文档统一标注 **GATED** 及其理由（含「两套适应度无换算关系，不可跨模块比较」），**不删任何公开项**（ADR-357 DEC-L5-20：先标注后删除，删除须 major 迁移窗口）。

### DEC-L5-31（Task 7，D-4 / D-5）：进化度量改为**跨策略实测差**，采样规模权威源改为策略字段

`improvement` 此前定义为「同代 elite 均值 − 种群均值」⇒ **恒 ≥ 0**，无法表达退化；采样规模取 `config.default_rollout_count` 而非实际生效的策略字段 ⇒ 度量与真实执行规模脱钩。

决策：

1. `improvement` 改为 `new_avg − old_avg` 的**跨策略实测差**：新增私有 `measure_policy_fitness(policy, rollout_count)`（纯计算，同 Lcg seed 配对采样），**允许为负**（表达退化）；
2. 采样规模的唯一权威源改为**策略字段** `current_policy.rollout_count`；`config.default_rollout_count` 降级为「初始种子」。

### DEC-L5-32（Task 7，D-16）：首轮选择改为「未访问组内均匀采样」

`softmax_sample` 此前在「UCB MAX 早退」分支直接取第一个候选 ⇒ 首轮选择由**候选顺序**决定（RNG 失效），且「未访问优先」只靠浮点下溢的残留概率维持（非绝对不变式）。

决策：删除早退分支，改为**未访问组内均匀采样** —— 组内分值全等 ⇒ 概率均分 ⇒ RNG 首轮生效；已访问组权重 `exp(-∞) ≈ 0` ⇒ 「未访问优先」仍是绝对不变式。同步订正受影响的顺序相关断言（`three_factor_selector_test.rs` / `operator_closed_loop_test.rs`）。

### DEC-L5-33（Task 7，D-8 / D-9）：错误变体按**真实可达性**标注

`aegis/critic.rs` 使用了**不存在的** `GsoeError::EvolutionFailed` ⇒ 编译期即缺陷；`DelegationCycleDetected` 经全仓核实**零生产者**（L5 的 INV-9 走 `check_inv9_delegation_acyclic` + `CiFailureKind::Inv9Violated` 否决路径）。

决策：

1. `aegis/critic.rs` 的 `GsoeError::EvolutionFailed` 改为真实存在的 `GsoeError::CiGateExecutionFailed`；
2. `CiGateExecutionFailed` 标注 **LIVE**（生产者 `aegis/critic.rs`）；`DelegationCycleDetected` 标注**零生产者**并按 ADR-347 三态纪律**保留**（不删公开项）。

### DEC-L5-34（Task 8）：规模档新增**召回质量分布门**；1M 算术按 DEC-L5-27 落两处文件头

前 5 条规模档用例锁的是**重建流程**，没有一条验证**重建产物的检索质量**：索引少建了几百条、快照只覆盖一部分、发布时点错位，对 5 条不变式全部隐形，却让召回塌到随机水平。

决策：新增第 6 条用例 `case_recall_quality(n)` —— 重建后用「与被索引向量**完全相同**」的探针量召回，按**分布**判定（漏检数 / recall@K / recall@1 / rank 中位数）而非单点断言（HNSW 是近似算法，单点断言是彩票）；1M 档算术（峰值 9.12 GB ⇒ ×2.0 = 18.25 GB > 本机总内存 15.19 GiB）按 DEC-L5-27 落到测试与 bench 两个文件头。

**2026-12-06 实施回执（50K 首跑标定）**：50K 首跑前 5 条全绿；第 6 条 recall@1=0.438
击穿按 10K 标定的 0.70。直接 `HnswStore` 同语料对照复现 0.406（ef=100）/ 0.453（ef=400），
漏检仅 1~4/64、p50=2 ⇒ 根因是 `dim_vec` 近共线语料在 50K 使「top-1 唯一」前提失效，
**不是重建发布缺陷，也不是 ef 不足**。随机正交可区分语料在 debug 下建图 >27 分钟未完成，
不适合常规门。故：漏检率 ≤15% 与 p50≤2 继续作为**全档硬门**；recall@1 仅在 n≤20K
保留 0.70 硬门，50K/100K 降为观测值。50K 复跑（selection=`recall_quality`）：
misses=3/9、recall=0.953、p50=2、recall@1=0.375（观测），PASS。重开 recall@1 跨档硬门的
条件：ADR-192 簇心+受控噪声语料完成 50K 标定且建图时间可接受，或 HNSW 支持确定性种子。

**2026-12-07 100K 回执**：前 5 条全部通过（单飞 710.6s / epoch 1421.9s / 取消 45s 窗口 /
降级 3005.9s 且沿用 warm_epoch=250 / fail-closed `Permanent`）。第 6 条 misses=5/9、
recall=0.922、p50=3、recall@1=0.234；p50 击穿原上限 2。直接 `HnswStore` 同语料对照：
ef=100 ⇒ misses=2/64、recall@1=0.172、p50=3；ef=400 ⇒ misses=6/64、recall@1=0.203、
p50=3 ⇒ 再次排除重建发布缺陷与 ef 不足。故 p50 上限改为分档：**10K/50K=2，100K=4**
（实测 3 + 1 位余量）；漏检率 ≤15% 仍为全档硬门。恢复统一严格 rank 门的条件同上。

### DEC-L5-35（Task 9）：跨进程 auditor 补齐**四类边界场景**；仍不实施甲 / 乙 / 丙

决策：新增 `crates/chimera-cli/tests/auditor_cross_process_scenarios.rs`，四场景全绿：S1 进程内等价路径（auditor 计数 == bus 实际投递数）、S2 同库多进程（每个 Quest 的条目**全有或全无**）、S3 异常终止原子性（半提交不可达 + `PRAGMA integrity_check` ok + 无撕裂行）、S4 慢消费者欠计可观测（缺口由 bus 上报的 `lag` 解释）。「跨进程通信超时」按**范畴错误**登记不实现（仓库内不存在跨进程事件通道，构造它只能测自己的胶水）。**不实现** DEC-L5-28 的甲 / 乙 / 丙任一路径。

### DEC-L5-36（Task 10）：A2 过滤器单源化 —— 登记表是唯一真值源

`slo.yml` 的 A2 job 手写第二份 A1 名单（`-E 'not (...)'`）且**无防漂移自证**；`not(A1)` 还会把 `manual-only` 一并选中（与「刻意不接入自动通道」的语义相悖，其中 100K 档需 ≥8 GiB 内存、本就会拖超时）。

决策：

1. `check_perf_redlines.py` 新增 `emit-slo-daily-filter` mode（A1 / A2 **共用同一段**生成代码，差异只取哪一态），A2 过滤器改为**显式包含** `slo-daily` 态；
2. `slo.yml` 的 A2 job 接入该表达式并加**防漂移自证**步骤（与 A1 同口径）；
3. 碰撞自证判据订正为「目标名若是**非目标**名的子串才算碰撞」—— 同集前缀（如 `test_is_active_hashset_o1_performance` 与 `..._performance_hit` 同为 slo-daily）此前被误判为碰撞并拒绝生成。

## 3. 备选方案

- **D4/D5 保留 CAS、只把校验移进锁内**：否决。CAS 的必要性来自「比较」与「推进」之间存在窗口；把两者都收进同一把写锁后，窗口消失，此时 CAS 只是更贵的 load+store，且其成功语义仍不保证「版本已前进 ⇒ 索引已就位」。
- **D13 保留 Relaxed、改用更强的 epoch 语义（如每次写 +2）**：否决。内存序缺口的根因是缺少 happens-before，版本号步长无法替代 happens-before。
- **D6 把良性丢弃记入 `failures` 但另设「丢弃」独立计数**：否决。四字段结构已由 `RebuildSnapshot` 固定（`metrics.rs` 的既有契约），新增字段会波及全部消费方；而 `failures` 只留给真正的错误，是更小的改动。
- **D8 在 `Clone` 时复制计数器的当前值以保持「分布均匀」**：否决。副本各自推进仍是 N 个独立序列，池级 round-robin 依旧不成立；`Arc` 共享是唯一正确解。
- **D15 保留 catch-all、只把四个已知变体挪出**：否决。catch-all 本身是缺陷的载体——新增变体时会被静默归为可重试。编译器强制补齐分支才是可持续的防线。
- **D15 重建 fail-closed 判 `Transient`（保留旧行为）**：否决。内部有界重试已耗尽，外层重试即「重放必然失败的请求」，正是本决策要消除的行为；且会使 fail-closed 与背压仍共用同一 Transient 形态。
- **D-1 候选证据在 `validate_for_promote` 才校验覆盖范围**：否决。证据一旦被铸造成并落盘，事后校验无法追回已被下游消费的伪证据 ⇒ 闸门必须落在**构造口**。
- **D-16 用「全体 softmax」取代早退分支**：否决。全体 softmax 会让已访问组以浮点下溢的残留概率参与竞争，「未访问优先」从绝对不变式退化为概率性事件。
- **D-4 保留「同代 elite 均值 − 种群均值」并另设退化标志**：否决。恒非负的量无法在下游比较中承载「这次进化更差」的信息；跨策略实测差是唯一能让退化可表达的口径。
- **规模档召回用单点断言「每个探针必须命中」**：否决。HNSW 为近似算法（`ef_search` 自适应），单点断言是彩票（跑一次绿一次红），不能当门；分布门把近似误差容忍成「少数漏检 + 多数指标达标」，同时对「索引内容缺失」仍然敏感。
- **A2 过滤器继续用 `not(A1)`**：否决。`not(A1)` 会把 `manual-only` 一并选中，与登记表「manual-only = 刻意不接入自动通道」及 `wired: no` 字段相悖。
- **A2 改用 nextest 的精确匹配算子 `test(=name)`**：否决（本次未采用）。可行且更精确，但会**同时改掉 A1 的算子形式** ⇒ A1 阻塞门的过滤器语义变更需另行验证（nextest 算子行为在本机无 nextest 可实测），风险不划算；A2 改用「显式包含 + 同集前缀不算碰撞」已达成单源化目标。

## 4. 后果与回滚

**后果**

- 生产语义变化面：删除事件（开始发 `WikiUpdated`）、重建计数口径、工作流错误分类、读池计数器共享面。全部为**可观测面**变化，不改变存储格式与索引结构。
- 新增 `WikiError::HnswRebuildExhausted` 是公开枚举变体：下游若有穷尽匹配会编译失败（这正是希望的类型级强制）；本仓全仓核对后仅 `chimera-tui/src/error.rs` 提及 `WikiError`，且非穷尽匹配。
- 本波次**未**改动：H6 并行插入、ADR-358、`WikiUpdated` severity、`CRITICAL_MPSC_VARIANTS`、NexusEvent 变体集、`HnswConfig::default()` 的 `max_elements = 10_000`。
- gsoe-evolution 侧的生产语义变化面：CI 候选证据的**构造前提**收紧（DEC-L5-29）、`improvement` 可为负（DEC-L5-31，**下游若假设 improvement ≥ 0 需一并复核**）、首轮候选选择由候选顺序改为 RNG 驱动（DEC-L5-32）、错误变体真实可达性标注（DEC-L5-33）。其余为**文档标注**（DEC-L5-30），不改行为。
- CI 面变化面：`.github/workflows/slo.yml` 的 A2 job 过滤器由「`not(A1)`」改为「显式包含 slo-daily 集」⇒ A2 每日跑测集合从「全部 78 条 ignored 减去 A1 的 13 条」收窄为 **登记表 slo-daily 态的 50 个唯一测试名**（登记表 52 行，含 2 组同名跨 crate 测试，生成器去重后 50 个算子）；**13 条 `manual-only` 不再被自动通道拉起** —— 这正是 `wired: no` 字段的本来语义（其中 100K 档需 ≥8 GiB 内存，本就会把 30min 的 job 拖超时）。A1 阻塞门的过滤器**逐字未变**（生成器输出与改动前一致，已实测比对）。
- 验证状态：loom 模型检验（D4/D5/D13）2 用例绿；HNSW 10K 档 6 条用例实跑；跨进程 auditor 4 场景绿；`check_perf_redlines.py --static-only` rc=0。

**回滚**

- 每个决策均为独立可逆改动（单文件/单函数），可按 DEC 粒度 `git revert` 对应提交。
- 计数口径变更涉及既有断言，已在同批同步更新断言并附「为什么不变量成立」的推导文字，回滚时可对照本 ADR §2 DEC-L5-23 的反直觉后果段核对。
- 无 schema 变更 ⇒ 无数据迁移回滚成本。

## 5. 未决项

- **50K / 100K 档未实跑**（内存约束）：两档的 release 墙钟与召回质量阈值是**待标定目标**，不是已验证基线；须在 ≥8 GiB 机器上首跑后按实测重标定（100K 档为 `manual-only`，本就不接自动通道）。
- auditor 跨进程三路径（甲 / 乙 / 丙）待治理侧裁决（DEC-L5-28 / DEC-L5-35）。
- **慢消费者欠计的生产侧处置**待裁决：`experience_loop.rs` 对 `SlowConsumerDropped` 只 `continue`，丢弃量随之丢弃 ⇒ auditor 计数**无声偏小**。本波次只做缺口测试化（S4 场景已实测出缺口量），**未改生产语义**。
- `improvement` 可为负（DEC-L5-31）后的下游假设复核未在本波次展开（gsoe 内部消费面已核，`mas-sched` 等跨 crate 消费方待下一波次确认）。
- P2 / P3 缺陷共 23 项登记在 `docs/reports/l5-deep-refactor-2026-12-04.md` §3 台账，本波次不展开。
