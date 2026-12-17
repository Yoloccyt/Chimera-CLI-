# ADR-370：L5 CPU 分块生产接线——`FitnessEvaluate` 分块执行体、`cpu_chunk_size` 配置映射与等价性硬门（DEC-L5-83~87）

- **状态**：✅ Accepted（2026-12-12，W-V8 P3 收口）
- **涉及 crate**：`chimera-cli`（L10，适配器 + 组合根 + 配置映射）/ `gsoe-evolution`（L5，additive `pub` 入口）/ `repo-wiki`（L5，**零代码改动**，仅契约头与 bench 组）
- **前置**：ADR-365 DEC-L5-66（W-V7 P5 立的 `ChunkedCpuTask` 契约 + `cpu_chunk_size` 默认 0）、ADR-360（L10 配置面收敛）
- **无**：crate 数变化 / feature flag / NexusEvent 变体 / 依赖 / `Cargo.toml`·`Cargo.lock` / 性能阈值 / schema / L0 / `nexus-compute` 变更

---

## 1. 背景

ADR-365 DEC-L5-66 在 L5 `repo-wiki` 内立了分块 CPU 执行契约 `ChunkedCpuTask`
（`kind` / `run_chunk` / `merge` 三方法、对象安全、显式 opt-in、未注册即 fail-closed
`Permanent`），并在 `WorkflowPortConfig` 上加了 `cpu_chunk_size`（**默认 0 = 退化单闭包**）。
该 ADR 的「遗留项 ①」自陈：**分块能力生产零消费者** —— 全仓
`register_chunked_cpu_handler` 调用点全部在测试面，精确接线落点被登记为
「`gsoe-evolution/src/workflow_adapter.rs` 的 `FitnessEvaluateTask::run_cpu` +
`chimera-cli/src/composition.rs` 的 `WorkflowPlane::get` 与 `config_mapping.rs` 映射，
前置条件是配置面与注册面必须同批落地」。

本波次（W-V8 P3）落地该接线。**首要阻塞点**是依赖路径：`ChunkedCpuTask` 是
**repo-wiki** 的 trait，而 `gsoe-evolution` 的 `Cargo.toml`（实读确认）**没有**
`repo-wiki` 依赖；本波次硬约束是**不新增依赖**（`gsoe-evolution/Cargo.toml` 与
`repo-wiki/Cargo.toml` 零改动）。

---

## 2. 决策

### DEC-L5-83（依赖路径：L10 适配器，零新增依赖）

`FitnessEvaluate` 的分块执行体落在 **L10 `chimera-cli`**
（`crates/chimera-cli/src/workflow_chunked.rs`，`#[cfg(feature = "r2_unfreeze")]`）。
理由：`chimera-cli` 是 workspace 内**唯一**同时依赖 `repo-wiki` 与 `gsoe-evolution`
的 crate（两者均 L5，L10→L5 向下在 §2.2 内合法），适配器因此无需任何新依赖边。

领域逻辑仍归 L5：`gsoe-evolution/src/workflow_adapter.rs` 导出三个 **additive `pub`**
入口，适配器只做块切分与块间载体，**不复制任何 digest / mean 公式**：

| 入口 | 职责 | 为什么必须是 `pub` |
|---|---|---|
| `check_entry(&WorkflowContext)` | 取消 / deadline 入口回读 | L10 若另写一份判定，两处对 `cancelled`/`deadline` 的解释一旦漂移，「分块与整体行为一致」静默失效 |
| `parse_fitness_rollouts(&[u8])` | 全量解析 `Vec<GrpoRollout>` | L10 若自己解析，坏输入会在 `cpu_chunk_size = 0` / `> 0` 下报出两种错误信封 |
| `summarize_fitness_reports(Vec<FitnessReport>, &GsoeWorkflowSinks)` | 汇总 → 节点输出 + 写 `sinks.fitness` | **等价性硬门的结构保证**：整体路径 `run_cpu` 与分块 `merge` 调用同一段代码 |

`FitnessEvaluateTask::run_cpu` 同步改为 `check_entry` → `parse_fitness_rollouts` →
`evaluate_population` → `summarize_fitness_reports`，**零行为变更**（同一段表达式搬家）。

### DEC-L5-84（等价性判据 = 硬门，三项逐项相等）

接线前必须证明：整体路径（`cpu_chunk_size = 0`）与分块路径产出
① **完全相同**的 `sinks.fitness`（顺序 + 内容逐项相等）；② **逐字相同**的
`output_digest`；③ **逐项相同**的 `metrics`。附加判据：最终 `artifacts` 亦与整体路径
一致（整体路径恒为空）。

两个必须显式裁决的实现细节：

- **块边界**：`start = chunk_index * chunk_size`（`checked_mul`，溢出视同越界），
  `end = min(start + chunk_size, len)`；`chunk_index > 0 && start >= len` ⇒ `Ok(None)`。
- **第 0 块恒产出（即使输入是空数组）**：整体路径对空 rollouts 走 `reports.is_empty()`
  分支并**成功**返回（`mean = 0.0`、`digest = sha256("")`、`rollouts = 0`）。若第 0 块
  返回 `Ok(None)`，driver 会判 `Permanent(CHUNKED_NO_CHUNKS)` ⇒ **分块与整体不等价**，
  直接违反硬门。故终止信号只从第 1 块起给出。
- **`chunk_size == 0` 显式拒绝**（`InvalidInput`）：driver 恒传 `> 0`，但 trait 是 `pub`
  面；不拒会让 `start` 恒为 0、每块都产出 ⇒ **无限循环**。

### DEC-L5-85（块间载体：`WorkflowOutput.artifacts`，无状态）

`merge` 的签名只收 `Vec<WorkflowOutput>`（**无 input、无 context**），而最终
`output_digest` / `sinks.fitness` 必须由**全部** `FitnessReport` 按原始顺序聚合 ⇒ 块产出
必须自带报告。执行体是端口级**单实例**（`Arc<dyn ChunkedCpuTask>` 跨运行 / 跨节点共享），
内部 `Mutex<Vec<..>>` 累积会让并发节点与重试互相串味；`artifacts: Vec<String>` 是契约里
**唯一**的无状态字符串通道，故块产出把本块报告 JSON 编码进 `artifacts`，`merge` 按 `parts`
序解码拼接。块产出**永不进审计**（driver 只把 `merge` 的返回值交给节点终态记账），
`merge` 返回的最终 `artifacts` 恒为空。

### DEC-L5-86（组合根注册 + L10 配置映射，sinks 同源）

- `WorkflowPlane::get()` 在 `WikiWorkflowPort::open` 之后调用
  `port.register_chunked_cpu_handler(Arc::new(FitnessEvaluateChunked::new(..)))`，
  **注册失败显式上抛**（不静默）。
- `WorkflowConfig` 新增 `cpu_chunk_size: usize`（`#[serde(default)]`，**默认 0**），
  `workflow_config_to_port_config` 映射到 `WorkflowPortConfig.cpu_chunk_size`。
- **sinks 同源**：`GsoeWorkflowSinks` 由 `WorkflowPlane` 持有并经 `gsoe_sinks()` 分发，
  `commands/evolve.rs` 的 `run_evaluation_dag` 改用该句柄构造 handler 注册表。WHY：
  分块执行体在端口打开时**一次性**注册（重复注册被拒），若提交方仍自建 sinks，
  `cpu_chunk_size > 0` 时提交方读到的适应度报告会**静默变空**。
- **零行为变更**：默认 `cpu_chunk_size = 0` ⇒ driver 分派面不进入，运行时仍逐字走
  `run_cpu_via_bridge` 单闭包。

### DEC-L5-87（`SpecValidateTask` 不接线 + G-87 复裁）

- `SpecValidateTask::run_cpu` 加 doc：输入是**单个** `HarnessSpec` 对象、
  `strict_check_auxiliary` 与 `HarnessSpec::validate()` 都是**整体语义**校验，**不可切分**；
  若未来 `cpu_chunk_size > 0` 且该 kind 未注册分块执行体，driver 的 fail-closed
  `Permanent`（`CHUNKED_HANDLER_MISSING_PREFIX`）是**预期行为**，不得静默回退。
  ⚠ 由此产生的运行期后果已如实登记：**开启 `cpu_chunk_size > 0` 会让 `chimera evolve`
  的评估 DAG 在 `spec-validate` 节点上 fail-closed 失败**，直到该 kind 也注册分块执行体。
- G-87 复裁：`scripts/compute_offload_reachability_freeze.txt` 的
  `run_chunk_via_bridge` / `run_cpu_chunked` 两行由 `DEAD` 改判 **WIRED_COMPOSITION**
  （W-V7 台账第 (2) 行自陈「一旦出现生产注册方即触发 DEAD_PROMOTED 复裁」）。
  调用点集合零变化（仍 12 条，无 `NEW_ENTRY` / `ENTRY_GONE`），故**未执行
  `--update-baseline`**（它会整表重写并抹掉台账内既有裁决证据注释）。

---

## 3. 备选方案对比

### ① `SpecValidateTask` 为何不接线（不注册分块执行体）

输入是**单个** `HarnessSpec` 对象，不是可按条目切分的数组；两处校验都是整体语义
（引用完整性 / 不可进化面），把对象劈成两半只会让校验失去意义（半截 JSON 解析必失败，
或更糟——解析「成功」却校验了错误的对象）。为它伪造一个「单块」分块执行体等于绕过
driver 的 fail-closed 告警，正是 ADR-365 DEC-L5-66 明令禁止的「静默回退」。故保留为
**显式登记的不可切分 kind**，doc 已写清。

### ② 路径 A（L10 适配器）vs 路径 B（新增 `gsoe-evolution → repo-wiki` 依赖）

| 维度 | A：L10 适配器（**采纳**） | B：新增 L5→L5 依赖 |
|---|---|---|
| 依赖面 | **零新增**（`Cargo.toml` / `Cargo.lock` 零 diff） | 新增一条同层依赖边，违反本波次「不新增依赖」硬约束 |
| 依赖铁律 | L10→L5 向下，§2.2 内合法 | L5→L5 同层合法，但扩大 L5 依赖面 |
| 契约边界 | 领域逻辑仍在 L5（三个 additive `pub` 入口），L10 只做切分与载体 | 执行体落 L5，但把 `repo-wiki` 的调度契约拖进 gsoe |
| 风险 | 需保证 L10 不复制 digest/mean 公式 ⇒ 由「单一真值源入口」结构性保证 | 需改 `Cargo.toml` + `dep_edge_freeze.txt`，本波次无授权 |

### ③ 等价性判据（为何是硬门而非「差不多」）

`output_digest` = 各 `fitness_score` 的 `"{:.6}"` 以 `,` join 后的 SHA-256，
`mean_fitness` = **按报告顺序**的 f64 求和。若分块路径按块各自求均值再平均，浮点求和
顺序改变 ⇒ 均值与 digest 都会漂移，而审计面的 `output_digest` 是「同一份工作单闭包跑出
来的 digest」的可观测锚点。**三项任一不等即不得接线**。

### ④ `cpu_chunk_size` 默认 0 的理由

`0` ⇒ driver 走单闭包路径，与本字段引入前**逐字等价**（零行为变更）；`> 0` 时未注册
分块执行体的 kind 由分派面 fail-closed 拒绝，使「配了分块却没生效」在观测面上可见。
默认关使本波次对既有部署零影响。

### ⑤ 块间载体：内部 `Mutex` 状态 vs `WorkflowOutput.artifacts`（后者采纳）

执行体是端口级单实例且 `&self` 不可变；内部累积状态在并发节点 / 重试场景下会把上一次
运行的报告带进这一次运行（串味），且 `panic = "abort"` 下持锁累积是新的死锁面。
`artifacts` 无状态、可并发、随 `parts` 顺序天然保序。

---

## 4. 后果

### 正面

- `ChunkedCpuTask` 自此有**生产消费者**（ADR-365 遗留项 ① 闭合）；CPU 节点在
  `cpu_chunk_size > 0` 时获得块间取消 / 超时能力。
- 等价性由**结构**保证（两条路径共用 `summarize_fitness_reports`），而非靠对拍运气。
- 零新增依赖、零 crate / feature flag / 事件变体 / schema / L0 变更。

### 负面

- 每块重新解析全量输入（`merge` 无 input 通道 + 执行体不可缓存 ⇒ 解析成本随块数线性放大）。
- 块产出把报告 JSON 编码进 `artifacts`，属对该字段「artifact ref、非正文」语义的
  **载体性借用**（块产出不进审计，最终 `artifacts` 恒空）。
- 开启 `cpu_chunk_size > 0` 会让 `chimera evolve` 评估 DAG 在 `spec-validate` 上
  fail-closed（见 DEC-L5-87）。

### 中性

- sinks 生命周期由「每次提交新建」改为「平面持有」（`r2_unfreeze`）；单次 `chimera evolve`
  进程内行为等价；同一进程多次调用 `run_evaluation_dag` 时，`fitness`/`ci` 均为**覆写**
  语义，无累积。

---

## 5. 风险

- **f32 经 JSON 往返**：`FitnessReport` 的 `fitness_score` / `confidence` 是 f32，块载体
  经 `serde_json` 编码/解码。serde_json 用 ryu 输出 f32 最短可往返表示，解析侧先落 f64
  再转 f32；按 Figueroa 条件（中间精度 53 ≥ 2×24+2 = 50）双舍入无害，且 proptest 对拍
  已实证逐项相等。
- **取消只承诺协作式**（ADR-271）：release `panic = "abort"` ⇒ 不承诺 panic 隔离。
- **criterion 读数**：零工作量桩下 8 块分块比单闭包多约 19 µs（≈2.4 µs/块，含
  bridge route + `yield_now` + merge）。这是分块可取消的固定代价，**阈值待校准**，
  未写入 `scripts/perf_thresholds.toml`。

---

## 6. 验证

### 测试（`crates/chimera-cli/tests/fitness_chunked_equivalence.rs`，`#![cfg(feature = "r2_unfreeze")]`）

**落点裁决**：不在 `crates/gsoe-evolution/tests/` —— `gsoe-evolution` 不得新增
`repo-wiki` 依赖（连 dev-dep 亦被禁），放在那里既拿不到 `ChunkedCpuTask` 也拿不到真实
driver，等价性会退化成「测自己的替身」。

9 条用例：空 / 单条 / 恰好等于 chunk_size / 不可整除 四边界 + proptest 24 cases
（随机 rollouts × 随机 chunk_size）三项逐项相等；`Ok(None)` 边界（第 0 块恒产出、
越界块 `None`、`chunk_size = 0` 显式拒绝）；端口级对拍（`cpu_chunk_size = 0` vs `> 0`
的节点 digest 与 sinks 逐字相同）；块间取消（后续块不执行、`merge` 不被调用、sinks 零写入）；
driver fail-closed 未削弱（零块执行体 ⇒ `Permanent(CHUNKED_NO_CHUNKS)`；未注册 ⇒ 显式失败）。

- 红证据：`cargo test -p chimera-cli --features r2_unfreeze --test fitness_chunked_equivalence --no-fail-fast --jobs 2`
  ⇒ **rc=101**，`error[E0432]: unresolved import chimera_cli::workflow_chunked`（`tmp/wv8_p3_red.log`）
- 绿证据：同一命令 ⇒ **rc=0，9 passed / 0 failed / 0 ignored**（`tmp/wv8_p3_green.log`）

### 回归与门禁

| 命令 | rc | 读数 |
|---|---:|---|
| `cargo test -p gsoe-evolution --no-fail-fast --jobs 2` | 0 | **16 target / 553 passed**（基线 553 逐字不变） |
| `cargo test -p gsoe-evolution --no-fail-fast --features r2_unfreeze --jobs 2` | 0 | **16 target / 559 passed**（基线 559 逐字不变） |
| `cargo test -p repo-wiki --test workflow_cpu_cancel_chunked --no-fail-fast --jobs 2` | 0 | **9 passed** |
| `cargo test -p chimera-cli --test l5_workflow_e2e --no-fail-fast --jobs 2` | 0 | **4 passed** |
| `cargo clippy -p gsoe-evolution -p repo-wiki --all-targets --jobs 2 -- -D warnings` | 0 | 0 warning |
| `cargo clippy -p chimera-cli --all-targets --jobs 2 -- -D warnings` | 0 | 0 warning |
| `cargo clippy -p chimera-cli --features r2_unfreeze --lib --jobs 2 -- -D warnings` | 0 | 0 warning |
| `cargo fmt -p gsoe-evolution -p repo-wiki -p chimera-cli -- --check` | 0 | — |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines` |
| `py scripts/check_lint_ratchet.py` | 0 | 48/48，0 offender |
| `py scripts/check_compute_offload_reachability.py` | 0 | **12 entries**（两行 verdict 复裁后） |
| `py scripts/crate_contract.py --check` | 1 | **5 GAP 零增加**（均非 L5） |
| `py scripts/check_perf_redlines.py --static-only` | 0 | PASS |

### criterion 对拍（dev-only，阈值待校准）

`cargo bench -p repo-wiki --bench workflow_scheduler -- workflow_scheduler_chunked`
（新增组，**未新增 bench 文件、未改 `Cargo.toml`**）：

- `single_closure`：`[15.739 16.161 16.554] µs`
- `chunked_8x1`：`[34.548 35.106 35.753] µs`

判定：分块每块带来约 **2.4 µs** 的固定调度开销（bridge route + `yield_now` + merge），
在零工作量桩下相对值显著、绝对值恒定；真实评估负载下被解析/评估成本摊薄。
**阈值待校准，未写入 `scripts/perf_thresholds.toml`。**

---

## 7. 回滚

### 触发条件（可机械判定）

1. `cargo test -p chimera-cli --features r2_unfreeze --test fitness_chunked_equivalence --no-fail-fast --jobs 2` rc ≠ 0；
2. `cargo test -p gsoe-evolution --no-fail-fast --jobs 2` 或 `--features r2_unfreeze` 出现**新增**失败（553 / 559 基线）；
3. `cargo test -p repo-wiki --test workflow_cpu_cancel_chunked --no-fail-fast --jobs 2` rc ≠ 0；
4. `py scripts/check_lint_ratchet.py` rc ≠ 0；
5. `py scripts/check_compute_offload_reachability.py` rc ≠ 0；
6. `py scripts/crate_contract.py --check` GAP 数 > 5。

### 回滚步骤

1. **配置级（首选，零代码改动）**：把 `workflow.cpu_chunk_size` 置 0（默认即 0）——
   driver 分派面不再进入，运行时逐字回到单闭包路径。
2. **代码级**：`git revert` 本 ADR 对应的三处改动（互相独立）：
   - `crates/chimera-cli/src/workflow_chunked.rs` + `src/lib.rs` 的 `pub mod`（适配器面）；
   - `crates/chimera-cli/src/composition.rs` 的注册 + `gsoe_sinks` 字段/访问器
     与 `src/commands/evolve.rs` 的 sinks 取用；
   - `crates/gsoe-evolution/src/workflow_adapter.rs` 的三个 additive `pub` 入口
     与 `run_cpu` 的委托改写（`run_cpu` 改写是**纯搬家**，revert 后行为逐字不变）。
3. 台账：`scripts/compute_offload_reachability_freeze.txt` 两行 verdict 回改 `DEAD`
   （注册方消失后 `DEAD_PROMOTED` 不再触发）。

---

## 8. 决策键

| 键 | 内容 |
|---|---|
| DEC-L5-83 | 依赖路径 = **L10 适配器**（零新增依赖）；gsoe 导出三个 additive `pub` 入口作单一真值源 |
| DEC-L5-84 | 等价性三项 = **硬门**；第 0 块恒产出；`chunk_size = 0` 显式拒绝 |
| DEC-L5-85 | 块间载体 = `WorkflowOutput.artifacts`（无状态），`merge` 最终 `artifacts` 恒空 |
| DEC-L5-86 | 组合根注册（失败 fail-closed）+ `cpu_chunk_size` 配置映射（默认 0）+ sinks 同源 |
| DEC-L5-87 | `SpecValidateTask` 不可切分、不注册；G-87 两行由 `DEAD` 复裁为 `WIRED_COMPOSITION` |
