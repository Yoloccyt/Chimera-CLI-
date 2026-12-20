# ADR-358（草案）：H6 HNSW 并行插入接线与 rayon 全局池例外重开

> **状态：Draft（待治理侧裁决，不代表已批准；本草案不修改任何生产代码）**
> 日期：2026-12-04
> 基线：`refactor/l2-tool-plane-round2` @ `fc1e515c`
> 关联：ADR-262（D3 双池例外维持，Accepted 2026-11-08）、ADR-289（D-未采纳项「hnsw insert_batch 接线 → 刻意串行，需先建基准」，Accepted）、ADR-295（R11「维持 + 登记重开条件」）、ADR-135（rayon 入 L1 获批）、ADR-192/309（HNSW 分层与计算面迁移）
> 证据链：基准 `crates/nexus-compute/benches/hnsw_parallel_insert.rs`（commit `02067a2a`/`98ef9f72`/`fc1e515c`）；规模基准 `crates/repo-wiki/benches/hnsw_rebuild_scale.rs`；测试 `crates/repo-wiki/tests/hnsw_rebuild_invariants.rs` / `hnsw_rebuild_scale.rs`；报告 `docs/reports/l5-followup-progress.md` W-V4 §2

## 0. 摘要

H6 命题「Rayon 分支零数据并行」已由基准**证实**：`speedup_A_over_B ≈ 7.4`（多轮复现 10K ∈ {6.047, 6.935, 7.347, 7.550, 7.595}，100K ∈ {7.446, 7.520}），远超立项阈值 1.5。本草案**只登记证据与裁决选项**，不自行实施生产变更——因为三条既有 ADR 的裁决边界必须先由治理侧正式重开。

## 1. 证据基线（已核实）

### 1.1 性能证据

| 臂 | 10K | 100K | 语义 |
|---|---:|---:|---|
| A `upsert` 逐条 | 2.7667 s（criterion median） | 36.4674 s（单次采样） | **生产现状**（`store/hnsw.rs:251`） |
| C `insert_batch` | 2.7784 s | 35.1641 s | 生产批量路径，`speedup_A_over_C ≈ 1.00~1.04` ⇒ **与 A 等价** |
| B `parallel_insert` | 0.3939 s | 4.8978 s | `hnsw_rs` 并行 API，裸图 |

- `speedup_A_over_B = 7.024`（同轮 criterion）～ 7.347（单次采样），100K = 7.446
- **B 臂是上界**：不含 `entries`/`id_to_dataid`/墓碑/`RwLock` 四项开销；且 `par_iter()` 走 **rayon 全局池**，不受 `CHIMERA_COMPUTE_THREADS` 约束
- Inline vs Rayon 对照：每条耗时在 10K 边界**无断崖**（Inline 0.331/0.353 ms vs Rayon 0.372/0.374 ms，Rayon **略慢 5.7%~5.9%**）⇒ 现行 `DispatchPlan::Rayon` 分支**零并行收益**

### 1.2 结构性根因

- `crates/repo-wiki/src/store/hnsw.rs:265`：`spawn_compute_batch(kind, vec![build_index])` 传**单闭包**
- `crates/nexus-compute/src/bridge/batch.rs:44`：`n = items.len() = 1`；`:110-111` 的 `pool.scope` 只 spawn 1 个任务
- `crates/nexus-compute/src/vector/hnsw_store.rs:470-495`：`insert_batch` 是单写锁内逐条 `upsert_locked`（`:491-493`），无批量图构建
- `VectorStoreExt::insert_batch` 的契约（`nexus-contracts/src/vector_math/vector.rs:289-301`）本就写「批量构建 HNSW 图，比逐条 upsert 快 10-100x」⇒ 当前实现**未兑现契约**

### 1.3 技术可行性（源码已核实）

- `hnsw_rs::parallel_insert`（`hnsw_rs-0.3.4/src/hnsw.rs:1212-1218`）内部 `datas.par_iter().for_each(...)`
- `origin_id` 透传为 `Neighbour.d_id`（`hnsw.rs:1070/1462`），与内部 `PointId` 独立 ⇒ **可预分配连续 dataid**
- 同仓已验证「并行建图 + 串行回填映射」模式：`crates/mlc-engine/src/l2_semantic.rs:178-206` 的 `HnswTier::build`
- 三条不变式位置：单飞 `store/hnsw.rs:92`（async 侧，闭包外）、epoch CAS `:284` + `publish_hnsw :308-331`（闭包后）、取消哨兵 `:241/:248`（闭包内）⇒ **前两者不受内部并行影响；取消哨兵需改 chunk 边界检查**
- `nexus-compute` 的 `[dependencies]` 无 `dashmap`；本方案不需要（映射回填 O(n) 串行）

### 1.4 池例外的事实矛盾（关键裁决输入）

**仓库断言**（`bridge/mod.rs:27-33`）：
> 本桥的 `pool.install`/`scope` **无法将 hnsw_rs 内部的全局池调度排除/归并**（它直接调 rayon 全局 spawn，不继承外层 scope）

**上游源码事实**（`rayon-core-1.13.0/src/thread_pool/mod.rs:143-147`，本地可读）：
> Executes `op` within every thread in the thread pool. Any attempts to use `join`, `scope`, or **parallel iterators** will then operate within that thread pool.

⇒ 仓库断言与 rayon 源码**直接矛盾**。`hnsw_rs` 用的是 `par_iter()`（非 `rayon::spawn`），按 rayon 语义可被 `pool.install()` 纳入 bridge 专用池。

**实测验证（2026-12-04，临时实验 `tmp/h6-pool-probe/`，已删除）**：

```
[current_num_threads] global=16 in_install=2
[par_iter in install] threads = ["probe-pool-0", "probe-pool-1"]
[par_iter in install] ALL in probe pool = true
[par_iter outside install] threads = ["unnamed"]
[hnsw_rs::parallel_insert in install] inserted = 1000
```

- 自建 2 线程池（线程名 `probe-pool-*`），`install` 内 `rayon::current_num_threads()` 从全局 **16** 变为 **2**
- `install` 内 `par_iter()` 实际运行在两个 `probe-pool-*` 线程，无全局池线程
- `hnsw_rs::parallel_insert` 在 `install` 内可正常执行（1000 条插入）

⇒ **仓库 `bridge/mod.rs:30-31` 的「install 无法捕获 hnsw_rs 全局池调度」断言已被实测证伪。选项 B 的技术前提成立。**（实验用精确版本 `rayon =1.12.0` / `hnsw_rs =0.3.4`，与主 workspace 的 Cargo.lock 一致。）

**另有注释漂移**：`bridge/mod.rs:28-29` 仍写「`repo-wiki` `HnswStore` 依赖 hnsw_rs」，而 `repo-wiki/Cargo.toml:53` 明写「HNSW 实现已随 A2 迁至 nexus-compute；本 crate 不再直接依赖 hnsw_rs」。

### 1.5 质量漂移的真实根因：算法固有为主，负载为放大因素

**证据链（已核实）**：

1. **OS 随机层级，无种子注入 API**：`hnsw_rs-0.3.4/src/hnsw.rs:328/343` 的
   `LayerGenerator::new` 用 `StdRng::from_os_rng()`；全 crate grep
   `seed_from_u64|from_seed|set_seed|deterministic` 零命中；`Hnsw::new`
   （`:766-802`）无种子参数，`layer_g` 是 `pub(crate)` 外部不可改
   ⇒ **同一语料两次建图本身就是两张不同的图**。
2. **插入顺序依赖**：`insert_slice`（`:1068-1096`）对 `entry_point` 只取瞬时读快照；
   `generate_new_point`（`:498-512`）的层内 slot 与 `check_entry_point`
   （`:529-552`）的入口点由「谁先到」决定；邻域更新（`:1229-1277`）按插入时序改写
   已插入点的邻居表 ⇒ 并发交错必然改变图结构。
3. **项目早已掌握此机制**：ADR-192:53-60 在 C-121 之前就记录「图层级由 OS 随机种子
   生成，id 制 recall@10 单轮之间 0.95-1.00 波动，首版测试实复现一次 flake」，
   并据此把判据改为分数制三档（0.99/0.95/0.90）。
4. **0.9566 证据强度不足**：commit `c2b125d6`（2026-10-27）原文为
   「真全量 `cargo test --workspace --no-fail-fast --jobs 2` 复跑抖出的一条红…
   隔离复跑 3 次：全部 0.999820~1.000000」。**只有 1 次满载观测**，无「同一语料
   同一 seed 下满载 vs 静默」的受控 A/B；作者将其归因为负载属合理但证据不足。
   全仓 `0.9566` 仅 3 处落点且互为同一 commit 的转述，无专题分析。

**根因判断**：算法固有不确定性（OS 随机层级 + 顺序依赖）是根因，负载是触发/放大因素。
置信度：高（源码直证 + ADR-192 早期实测）。

**分布对拍实测（2026-12-04，新增）**：
`crates/nexus-compute/tests/hnsw_parallel_recall_parity.rs`（非 ignore，默认跑）
用 ADR-192 标定语料（64 簇 / 0.85 簇心 + 0.15 噪声）、1024 条、3 query、
两臂各 5 轮独立建图，对返回的每个 id 重算精确余弦。两轮独立复跑结果：

| 轮次 | serial `id/tol/quality` 均值 | parallel `id/tol/quality` 均值 |
|---|---|---|
| 1 | 0.9933 / 0.9933 / 0.9999 | 0.9933 / 0.9933 / 0.9997 |
| 2 | 0.9933 / 0.9933 / 0.9996 | 0.9933 / 0.9933 / 0.9999 |

30 个样本中 2 次单轮 id/tol-recall=0.9000（**两臂各 1 次**），
跨臂 p5 差值 ≈ 0 ⇒ **并行建图与串行建图的 recall 分布统计等价，
未观察到并行带来的额外质量退化**。

⇒ 对 §4.2 的修正：质量波动确实是算法固有（OS 随机层级），但
**不是并行独有的**；选项 B/C 的质量风险不是「并行 vs 串行」的差异，而是
「HNSW 图生成本身有分布」这一共同前提。治理侧无需因质量理由否决 B。

**对裁决的影响**：
- **「生产单实例安全」推论不成立**：生产路径同样用 `parallel_insert*`
  （`mlc-engine/src/l2_semantic.rs:201`、`memory_graph.rs:261`），无并行测试争抢只
  意味着少了外部噪声，不意味着图确定。
- **B 与 C 的质量风险同源**：B 保留 `parallel_insert`，C 跨 chunk 仍并发写同一张
  `Hnsw`；两者的池边界/交错粒度不同，但都不消除顺序依赖与 OS 随机层级。
- **单次静默态 recall 通过不足以验证质量**：必须做**多次独立建图的分布对拍**（同一
  语料、同一查询集、N 轮、分别记录 id-recall/tol-recall/quality 的分布），
  并把 recall 契约从「单次 ≥0.99」升级为「N 次采样统计门」（如 5th percentile ≥ 阈值）。
- **选项 E（治理目标含质量可复现时）**：需 patch/vendor `hnsw_rs` 注入固定种子，
  或生产建图改单图全串行 + 固定顺序，或接受分布性并改统计门。三者均超出本草案范围，
  须单独立项。

## 2. 既有 ADR 的裁决边界（必须正式重开，不得绕过）

| ADR | 状态 | 原文要点 | 对 H6 的约束 |
|---|---|---|---|
| **ADR-262 D3** | Accepted 2026-11-08 | ❌ `build_global` 统一（零盲改纪律否决）；❌ 迁出 hnsw_rs（无痛点驱动）；✅ 维持长期有界例外（零代码）；义务保持「接线前须显式决定」；重评估触发 = `hnsw_tiered`/`memory_graph_recall_*` 越阈值且池旋钮无法救回 | 选项 A（build_global）**已被否决**，本草案明确不采用 |
| **ADR-289** | Accepted | 「hnsw `insert_batch` parallel_insert 接线 → 刻意串行有注释自辩；**确定性纪律需先建基准**」 | **基准已建**（H6）⇒ 重开条件满足 |
| **ADR-295** | Accepted | 「hnsw insert_batch 接线 → 维持（ADR-289 自辩…确定性纪律需先建基准，投入产出不成比例；**登记重开条件**）」 | 同上；「投入产出不成比例」的投入侧现已被 H6 基准量化 |
| **ADR-135** | Accepted | rayon 入 L1 获批，ComputeBridge 是 L1 最小计算基座 | 任何新增并行须走 bridge（纪律④） |

## 3. 裁决选项（全部合法，逐条给依据与代价）

### 选项 A — 保持例外 + 显式固定全局池线程上限
- **依据**：ADR-262「有界例外」方向；`mod.rs:33`「固定其线程上限」义务
- **做法**：`ThreadPoolBuilder::global().build_global()` 或 `RAYON_NUM_THREADS`
- **代价/风险**：**ADR-262:35 已明确否决 `build_global`**（影响所有 rayon 用户含测试并行，无收益证据）；全局池一旦初始化不可重配
- **裁决前置**：必须先修订已 Accepted 的 ADR-262 D3
- **本草案立场**：**不推荐**

### 选项 B — 用 `bridge.pool.install()` 包裹 `parallel_insert`
- **依据**：rayon 源码 `install` 文档明确「parallel iterators will operate within that thread pool」；`hnsw_rs` 用的是 `par_iter()` 而非全局 spawn
- **做法**：给 `ComputeBridge` 加内部 `install` 辅助（触及 `l0b_pub_signature_freeze.txt` 若公开），包裹 `hnsw_rs` 的 `parallel_insert` 调用点（`memory_graph.rs:261`、`l2_semantic.rs:201`、新增 `HnswStore` 路径）
- **代价/风险**：
  1. `spawn_compute_batch` 要求 `FnOnce + Send + 'static`，`Hnsw<'_>` 非 `'static` 时需 `Arc<Hnsw<'static,...>>`；先例 `l2_semantic.rs` 的图是 `'static`，可行
  2. **质量风险与 C 同源**（§1.5）：B 仍调用 `parallel_insert`，只是把 `par_iter()` 换到 bridge 池。**池边界改变的是「属于哪个线程池」，不改变「同一图内多线程交错插入 + OS 随机层级」** ⇒ 原草案把质量风险只写在 C 的代价里是逻辑不一致，此处更正
- **裁决前置**：**池归属已实测完成**（§1.4）——`install` 能把 `hnsw_rs::parallel_insert` 的 `par_iter()` 纳入专用池；`bridge/mod.rs:30-31` 的断言是事实错误，须一并订正。仍需治理侧修订 ADR-262 D3 的「不可行」结论（该结论建立在被证伪的前提上）。**质量对拍未完成**（§1.5）
- **本草案立场**：**技术前提已证实，解决纪律④破口与注释事实错误的最简路径；但不得把「质量确定性」列为 B 的收益——B/C 在此风险上等价**

### 选项 C — 在 `HnswStore` 自己实现并行插入，用 `spawn_compute_batch` 分块（绕开 `parallel_insert`）
- **依据**：`Hnsw::insert(&self, …)`（`hnsw_store.rs:517` 在不可变绑定上调用）⇒ `Arc<Hnsw>` 可克隆进 `'static` 闭包；`batch.rs:110` 的 `self.pool.scope` 是 bridge 专用池
- **做法**：`rows` 切 N 个 chunk，`spawn_compute_batch(kind, chunks.map(build_chunk))`；每 chunk 内串行 `hnsw.insert_slice`；每 chunk 入口检查取消哨兵；主线程串行回填映射
- **代价/风险**：改动面最大（两阶段建图 + 串行提交）；质量风险见 §1.5——**与 B 同源**（跨 chunk 仍并发写同一张 `Hnsw`，且 OS 随机层级不变），并非 C 独有
- **裁决前置**：须配套「并行 vs 串行建图 recall **分布**对拍」（§1.5），且需重测生产可达收益（7.4× 是裸图上界）
- **本草案立场**：**纪律④ 完全合规；但 C 的「每 chunk 串行」并不带来质量确定性，只把交错粒度从逐点变逐块。若治理目标含质量可复现，B/C 均不满足，须另立选项 E**

### 选项 D — 只补治理账，不改运行时
- **依据**：ADR-262:41-43「义务保持 / 重评估触发」；ADR-202:202「该红线无机器门」
- **做法**：把「有界」显式化为 runbook 约定 + debt ledger 登记 + 加门禁禁止新增 `parallel_insert`/`par_iter` 调用点
- **代价/风险**：未真正固定数值上限；H6 的性能收益无法兑现
- **本草案立场**：**若治理侧否决 A/B/C，此为兜底**

## 4. 建议的裁决顺序

1. ~~先实测选项 B 的技术前提~~ **已实测完成**（§1.4）：`pool.install()` 能捕获 `hnsw_rs::par_iter()`，且 `current_num_threads` 从 16 变为专用池的 2。
2. **技术层面采用 B 最简**：修订 ADR-262 D3 的「不可行」结论（其前提已被证伪），同步订正 `bridge/mod.rs:27-33` 的断言与漂移的 repo-wiki 引用。**但这只解决池治理，不解决质量**。
3. 若治理侧因其他理由否决 B：采用 C（纪律合规）亦可；**C 并不比 B 更确定**（§1.5），改动面反而更大。
4. 无论 B/C：均须在 ADR 中明确「固定线程上限」的具体数值与登记载体（ADR 附录 / debt ledger / runbook）。
5. **无论 B/C：均须配套「并行 vs 串行建图 recall 分布对拍」**（§1.5）——不是单次静默态通过，而是 N 轮独立建图分别记录三档指标分布 + 跨臂差值分布。
6. **若治理目标包含质量可复现**：B/C 均不满足，须单独立项选项 E（固定种子 / 全串行 / 统计门三选一）。

## 5. 不变式保持要求（任何选项都必须满足）

| 不变式 | 位置 | 要求 |
|---|---|---|
| 单飞 | `store/hnsw.rs:92` | 并行化在 `build_index` 闭包内、锁之下，**零改动** |
| epoch CAS | `:284` + `:308-331` | 严格时序「并行建图 → 取消检查 → epoch 校验 → CAS → 发布」，**零改动** |
| 取消哨兵 | `:241/:248` | 逐条检查改为 **chunk 边界检查**（响应延迟有界）；保留发布前检查 |
| 原子性 | `hnsw_store.rs:470-495` | 整体校验先行 + 单写锁覆盖整个批次；失败零副作用 |
| 图质量 | §1.5 + `hnsw_tiered.rs:234-245` + ADR-192:53-60 | **已交付** `nexus-compute/tests/hnsw_parallel_recall_parity.rs`（2/2 绿，两臂分布统计等价，见 §1.5）。判据作用在 N 轮均值 + 跨臂 p5 差值，非单轮 —— 单轮 0.9 是 OS 随机层级的固有波动，两臂各出现 1 次 |

## 6. 未决问题（须治理侧回答）

1. 是否修订 ADR-262 D3 以允许选项 B？（ADR-262 的「install 无法捕获」结论**已被实测证伪**，见 §1.4）
2. 例外的线程上限**具体数值**与登记载体？
3. `hnsw_tiered` 门槛当前实际为 8ms（`perf_thresholds.toml:225`），而 ADR-262:39 引用的是 2ms —— 是否收回 2ms，或承认证据过期？
4. `bridge/mod.rs:27-33` 的注释漂移（repo-wiki 引用）是否随本 ADR 一并订正？
5. **治理目标是否包含「质量可复现」**？若是，B/C 均不满足，须立项选项 E（§1.5）。若否，接受分布性并把 recall 契约改为统计门即可。
6. 0.9566 的因果归因（负载 vs 随机层级尾部）是否需要受控 A/B 复现后再写入治理记录？当前仅有 1 次满载观测，§1.5 已标注证据强度不足。

## 7. 本草案不做什么

- 不修改任何生产代码
- 不修订任何已 Accepted ADR
- 不声称 H6 已获批实施
- 不改变 `TaskKind::Generic` 阈值、不改 `WikiUpdated` severity、不解冻 R2
