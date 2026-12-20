# ADR-372：L5 指标导出闭环——`l5_registry` 接入既有 `CHIMERA_METRICS_DUMP_PATH` 落盘路径、显式降级与落盘失败可观测（DEC-L5-93~98）

- **状态**：✅ Accepted（2026-12-13，W-V8 P5 收口）
- **涉及 crate**：`chimera-cli`（L10，唯一改动 crate）+ `event-bus`（L1，`registry_mut` doc 状态登记，**零代码改动**）
- **前置**：ADR-367 DEC-L5-74（L5 指标注册进平面**自持**生产 registry；其「残留缺口」段登记：`l5_registry` **待未来抓取端编码**）、ADR-364 DEC-L5-60（D-17 组合根接线受阻，如实登记为已知缺口）、ADR-259（U-20 `BusLogger` 导出改判「已接线（env 可选文件 dump）」，**HTTP `/metrics` 端点否决（零端口暴露）**）
- **裁决来源**：spec `refactor-l5-contract-surface-and-safety-closure` Task 5（P5，L5 指标导出闭环）
- **无**：crate 数变化 / feature flag / NexusEvent 变体 / 依赖（`Cargo.toml`·`Cargo.lock` 零 diff）/ 性能阈值 / schema / L0 / `nexus-compute` / 台账变更

---

## 1. 背景

### 1.1 D-17 的两态残留

ADR-367 把 L5 指标（`L5_METRIC_NAMES` 全部注册名，磁盘实况 34 条，`crates/repo-wiki/src/metrics/registry.rs:49`）注册进了 `WikiWorkflowPlane` **自持**的生产 registry，并**自己登记了残留缺口**（ADR-367「残留缺口（如实登记）」段）：

> 当前**无 HTTP 抓取端点**，`l5_registry` 只能由未来抓取端编码

即：注册面**已闭环**（指标进得了生产 registry），**导出面未闭环**（没有任何路径把这份 registry 编码出去）⇒ 运维侧抓到的任何 Prometheus 文本里 L5 指标**恒缺席**。

### 1.2 既有导出路径与它漏掉的东西

`crates/chimera-cli/src/experience_loop.rs` 的可观测装配（`attach_observability` 的 5c 段）自 ADR-191 D1 起就有一条**已经接线**的落盘导出路径：设 `CHIMERA_METRICS_DUMP_PATH` ⇒ 每 5s 把 `bus.logger().render_metrics()` 写该文件。ADR-259 的 U-20 裁决正是把这条路径改判为「已接线（env 可选文件 dump）」。

改动前该路径**只编码 `BusLogger` 那一份 registry**。两份 registry 的关系由 ADR-367 DEC-L5-74 的装配时序论证决定：

| registry | 归属 | 何时出生 | 能否拿到 `&mut` |
|---|---|---|---|
| `BusLogger::registry` | L1 `event-bus`，per-instance 私有 | 组合根装配期 `build_with_sharding`，随即被 `EventBus::set_logger` 以 `Arc` 收编 | 收编后总线侧只剩 `logger() -> Option<&BusLogger>`（**不可变**） |
| `WikiWorkflowPlane::l5_registry` | L5 平面自持 | **惰性** `WorkflowPlane::get()`（`OnceLock`） | 平面内可直接取 |

于是 dump 文件里只有总线指标，**L5 指标注册了却永不被编码** —— 这正是 D-17 在导出面的残留形态。

### 1.3 三项既有事实（逐条实读）

| # | 取证 | 证据 |
|---|---|---|
| ① | `BusLogger` 公开面只有 `render_metrics()` / `register_counter(..)` / `registry_mut()` | `crates/event-bus/src/logging.rs`：`:237` `render_metrics`、`:267` `register_counter`（**仅 Counter**）、`:299` `registry_mut`（ADR-367 DEC-L5-72 新增） |
| ② | `registry_mut` **生产零调用点** | 全仓唯一调用点 = `crates/chimera-cli/tests/l5_metrics_composition_root.rs:99`（测试） |
| ③ | 落盘周期任务的失败是**静默**的 | 改动前 `experience_loop.rs` 5c 段为 `let _ = tokio::fs::write(..)` —— 目录不存在 / 无权限 / 磁盘满一律被吞成静默丢数 |

---

## 2. 决策

### DEC-L5-93（复用既有 `CHIMERA_METRICS_DUMP_PATH` 落盘路径，不新增任何导出面）

L5 指标接入**既有**的 5s 周期落盘任务，**不新建**导出机制、不新增子命令、不新增端点、不新增 feature flag。落点：`crates/chimera-cli/src/experience_loop.rs` 新增两个**生产**函数：

- `compose_metrics_dump<W: std::fmt::Write>(out, l5_registry: Option<&Registry>, bus_text: &str) -> Result<(), MetricsDumpError>`（`:542`）
- `dump_metrics_once(nexus_bus: &EventBus, l5_source: Option<&L5RegistrySource>) -> Result<bool, MetricsDumpError>`（`:568`）

**WHY 复用而非另起**：既有路径**已经**被 ADR-259 判为「已接线」、**已经**有回归锁（`u20_metrics_dump_env_path`）、**已经**由 env 开关控制「未设 = 不 spawn、零常态行为变化」。在它上面追加一段编码，是唯一不扩大导出面（不新增端口 / 子命令 / 契约）的路径。

**既有 BusLogger 编码逻辑逐字不变**：`render_metrics()` 一行未改，本 ADR 只在**其外**组合文本。

### DEC-L5-94（L5 段在前，BusLogger 文本在后 —— 由 OpenMetrics `# EOF` 语义决定）

`compose_metrics_dump` 先把 L5 registry 编码进缓冲，再接既有 `bus_text`（`render_metrics()` 的产物末尾带 `# EOF`）。

**WHY 顺序不可颠倒**：`BusLogger::render_metrics()` 走 `encode()`，**末尾带 `# EOF`**。OpenMetrics 要求 EOF 位于整条消息末尾；若把 L5 段追加在 EOF **之后**，严格解析器会在 EOF 处收尾、**静默丢掉**整个 L5 段 —— 等价于没接。故 L5 段必须在 EOF 之前。该不变量由 `l5_metrics_dump.rs` 的 `ok.trim_end().ends_with("# EOF")` 断言钉住。

### DEC-L5-95（只读 `'static` 句柄 `L5RegistrySource`，零 IO、不触发惰性打开）

`crates/chimera-cli/src/composition.rs`：

- `WorkflowPlane.cell` 由 `OnceLock<Arc<WikiWorkflowPlane>>` 改为 `Arc<OnceLock<Arc<WikiWorkflowPlane>>>`（`:732`）；
- 新增 `pub struct L5RegistrySource { cell: Arc<OnceLock<..>> }`（`:747`）及其 `#[must_use] pub fn registry(&self) -> Option<&Registry>`（`:754`）；
- 新增 `WorkflowPlane::l5_registry()`（`:942`，`Option<&Registry>`，不触发 `get()`）与 `WorkflowPlane::l5_registry_source()`（`:948`，零成本克隆句柄）。

**WHY 需要独立句柄**：落盘周期任务是 `'static` 的 `tokio::spawn`，拿不到 `&WorkflowPlane`。

**WHY `Arc<OnceLock<..>>` 而非裸 `OnceLock`**：只有把 cell 放进 `Arc`，才能零成本克隆出一个**只读**句柄交给后台任务；语义不变 —— `OnceLock` 仍保证单次初始化，`get()` 的返回值仍是同一 `Arc<WikiWorkflowPlane>`。

**WHY 句柄而非快照**：平面是**惰性**打开的（`get()` 可能晚于 dump 任务启动）。快照会让「dump 早于首次 DAG 消费」的场景**永远**拿不到 L5 指标；句柄每 tick 现取，平面一旦打开，下一个 tick 自动带上 L5 段。

**WHY 不触发惰性打开**：指标落盘 / 抓取面**不得**为观测而打开 wiki 库 —— 那会给 `chimera completions` 等非消费者命令付「建库 + 审计写线程」的行为税，与惰性平面「零打开税」的立意（ADR-362）直接冲突。故 `l5_registry()` 在 `get()` 未调用时**必须**返回 `None` 且**不得**触发打开（由 `uninitialized_l5_registry_degrades_explicitly_without_panic` 断言）。

### DEC-L5-96（未初始化时写**显式降级标记**，禁止静默产出不完整文件）

新增 `pub const L5_SECTION_UNAVAILABLE_MARKER`（`experience_loop.rs:507`）：

```
# CHIMERA_L5_SECTION unavailable: WorkflowPlane::get() not called (L5 metrics absent)
```

`l5_registry` 为 `None` 时，`compose_metrics_dump` 写入该标记行（以 `#` 开头，是 Prometheus/OpenMetrics 注释，**不产生 `# TYPE` 行、不干扰解析**），不 panic、不报错、**但也不静默跳过**。

**WHY 标记而非静默跳过**：平面未打开时若只写 BusLogger 文本，运维侧会拿到一个**看起来完整**的 Prometheus 文件而 L5 指标恒缺席 —— 那正是 D-17 的病灶本身，等于把缺口从「没接」升级为「接了但看不出没接」。标记行让「L5 段为什么不在」在文件内**自解释**。

**诚实缺省**：降级路径**不得**凭空产出任何 L5 指标名（`uninitialized_...` 用例逐名断言 `!names.contains_key(name)`），且**不得**丢掉 BusLogger 面（既有行为不变）。

### DEC-L5-97（落盘 / 编码失败由 `let _ =` 改为显式可观测）

新增 `#[derive(Debug, thiserror::Error)] pub enum MetricsDumpError`（`experience_loop.rs:512`）两变体：`Encode(#[from] std::fmt::Error)` 与 `Write { path, source: std::io::Error }`。

周期任务由 `let _ = tokio::fs::write(..)` 改为 `if let Err(error) = dump_metrics_once(..).await { warn!(error = %error, "Prometheus 指标落盘导出失败(本轮跳过)"); }`。

**WHY**：改动前磁盘满 / 目录不存在 / 无权限一律被吞成**静默丢数** —— 运维侧既拿不到文件、也看不到任何告警。显式上抛 + `warn!` 让「导出没成功」在日志面可见。周期任务**不**因单轮失败而退出循环（下一 tick 重试），语义上仍是「本轮跳过」。

**编码失败同样不得吞**：`compose_metrics_dump` 对**任何**写入失败上抛（含降级标记写入本身失败），由 `encode_failure_is_propagated_not_swallowed` 用「写入即失败的 `fmt::Write`」双向断言（失败目标必须 `Err`、可写目标必须 `Ok` —— 证明失败来自 writer 而非编码逻辑本身）。

### DEC-L5-98（additive 入口 `spawn_experience_loop_with_l5_metrics`；既有 5 参签名与全部调用点一字未改）

`experience_loop.rs:204` 新增 `spawn_experience_loop_with_l5_metrics(nexus_bus, engine, enable_strategy_cap, sandbox_owner, evolution, l5_source)`；既有 5 参 `spawn_experience_loop`（`:168`）**签名与全部既有调用点（含 4 个集成测试 target）一字未改**，其函数体改为委托新入口并传 `None`（⇒ 走显式降级）。

生产调用点 `crates/chimera-cli/src/commands/tui.rs:237` 改调新入口并传 `Some(ctx.workflow.l5_registry_source())`。

**WHY 加性入口而非给既有函数加参数**：给 `spawn_experience_loop` 加第 6 个参数会改变**全部**既有调用点的签名 —— 既有调用点面（含 4 个集成测试 target）即回归面。独立入口把回归面压到零：既有调用点一个字节都不用改。

### 2.1 `BusLogger::registry_mut` 处置裁决（保留为接缝）

**裁决：① 保留**，**不删除**、**不加 `#[allow(dead_code)]`**。`crates/event-bus/src/logging.rs:299` 的 doc 已写明「本轮无生产调用点」与取舍理由，并登记为待裁决。

三条可判定的理由：

1. **删除须同批删除唯一测试引用**：`registry_mut` 的全仓唯一调用点是 `crates/chimera-cli/tests/l5_metrics_composition_root.rs:99` 的断言 2（它验证「L1 出口可用且不破坏既有 Counter」）。删除方法必须同批删掉该断言 —— 那会让 ADR-367 立的「L1 装配期通用注册面」失去**唯一**的行为证据。
2. **它是「合并两份 registry」备选路径的唯一接缝**：见 §3②，本波次不做合并，但该备选未被否决。删除接缝等于把一条未来路径的入口物理焊死，重启时须重新设计 L1 公开面。
3. **`pub` 方法在库 crate 不触发死代码告警**：`registry_mut` 是 `pub` 且 `event-bus` 是库 crate，编译器不报 `dead_code`，**无需** `#[allow]` ⇒ 不新增任何豁免行。

---

## 3. 备选方案对比

### ① 新增 HTTP `/metrics` 抓取端点为何不在本波次

**否**。**ADR-259 已就此裁决并否决**：`docs/architecture/ADR-259-u-item-adjudication.md` §1 的 U-20 行原文为「experience_loop.rs `CHIMERA_METRICS_DUMP_PATH` → 5s 周期 `render_metrics` → `tokio::fs::write`（回归锁实证）；**HTTP `/metrics` 端点否决（零端口暴露）**」。

否决的是**端口暴露**这一安全面结论，不是本波次新增的判断：给 CLI 进程开监听端口会改变进程的**网络暴露面**与攻击面，属安全决策，须独立 ADR + 安全评审；本波次授权范围是「接入既有导出路径」，而既有导出路径（env 可选文件 dump）**正是 ADR-259 为替代端点而选定的形态**。

另注：本 ADR 落档时已在 `crates/chimera-cli/src/composition.rs:854` 就 `l5_registry` 字段 doc 写明「仍无 HTTP 抓取端点（ADR-259 已否决 `/metrics` 端口暴露），该缺口不变」—— 即 **ADR-367 登记的「无抓取端点」缺口在本波次后依然成立**，本 ADR 闭合的是**文件导出面**，不是端点面。

### ② 合并两份 registry 为何不做

**否**。根因是 ADR-367 DEC-L5-74 已论证过的**装配时序不可行**，本波次实读复核仍成立：

- `BusLogger` 在组合根 `build_with_sharding` 构造后**立刻**被 `EventBus::set_logger` 以 `Arc` 收编，此后总线侧只提供 `logger() -> Option<&BusLogger>`（**不可变**借用）；
- L5 的 `WikiStore` / `WikiWorkflowPort` 出生在**惰性** `WorkflowPlane::get()`（`OnceLock`）里 —— eager 打开会让 `chimera completions` 等无关命令也付建库 + 审计写线程的税（ADR-362 已定为设计意图）。

⇒ **「store/port 都已构造」与「`BusLogger` 的 `&mut Registry` 可得」在时间上不重叠**，二者**无 `&mut Registry` 公共时刻**。订阅器已克隆该 `Arc`，任何 `Arc::get_mut` 路径都不可靠。强行合并只有两条路：把平面改 eager（行为回归，见上），或改 `EventBus` 的 logger 持有形态让可变借用可得（改 L1 公开面 + 影响全部既有订阅器，远超授权）。

### ③ `BusLogger::registry_mut` 保留 vs 删除（裁决理由）

见 §2.1。裁决**保留**，三条理由（删除须同批删唯一测试断言 / 是合并备选路径的唯一接缝 / `pub` 方法不触发死代码告警故无需 `#[allow]`）。

### ④ 让落盘任务**主动**调用 `WorkflowPlane::get()` 以保证 L5 段恒在

**否**。这是**为观测而付行为税**：把惰性平面在「只设了 `CHIMERA_METRICS_DUMP_PATH`、但从未跑过任何 DAG」的场景下强行打开，会创建 wiki DB + 审计写线程，违反 ADR-362 的惰性立意。且 DEC-L5-95 的句柄机制已解决时序问题（平面晚开 ⇒ 下一个 tick 自动带上），无需强开。

### ⑤ 未初始化时**报错**（`Err`）而非写显式降级标记

**否**。平面未打开是**正常状态**（非消费者命令永不打开平面），不是故障。报错会让周期任务每 5s 产一条错误噪声，而真实故障（磁盘满 / 无权限）反而被淹没。显式降级标记（DEC-L5-96）既不制造噪声、又让缺口在文件内自解释。

### ⑥ 新建 bench 文件承载 dump 编码基准

**否**。新建文件必须改 `crates/chimera-cli/Cargo.toml` 的 `[[bench]] harness = false`，而本波次**禁止改 `Cargo.toml`**；且四态门会对新 bench 判 `unknown` 报红。故并入既有 dev-only 登记的 `composition_root_bench`（`scripts/bench_inventory_freeze.txt`），新增 group `metrics_dump_encode`。

---

## 4. 后果

### 正面

- **D-17 导出面残留闭合**：L5 指标（`L5_METRIC_NAMES` 全部注册名）首次进入运维侧可抓取的 Prometheus 文本；注册面（ADR-367）+ 导出面（本 ADR）合起来让 D-17 在**文件导出**口径下闭环。
- 落盘 / 编码失败由**静默丢数**改为**显式可观测**（`warn!` + 结构化错误）。
- 未初始化时写**显式降级标记**，杜绝「看起来完整的不完整文件」。
- 既有 `spawn_experience_loop` 5 参签名与全部既有调用点**零改动**（additive 入口）。

### 负面

- **可观察行为变更（已在 CHANGELOG 显式披露）**：设 `CHIMERA_METRICS_DUMP_PATH` 且 L5 平面已打开时，dump 文件内容由「仅 BusLogger 段」变为「L5 段 + BusLogger 段」—— 文件**变大**、新增 `wiki_*` 指标族。**未设该 env 时零变化**（周期任务不 spawn）。
- **仍有缺口（ADR-367 残留不变）**：**无 HTTP 抓取端点**（ADR-259 已否决端口暴露）；抓取需读文件。
- 两份 registry 仍是两份实例（ADR-367 已登记），本 ADR **不合并**（§3②）。

### 中性

- `EventBus::set_logger` / `BusLogger::render_metrics` / `register_counter` 一行未改；`registry_mut` 仅 doc 状态登记、代码零改动。
- `Cargo.toml` / `Cargo.lock` 零 diff；无 crate 数 / feature flag / 事件变体 / 性能阈值 / schema / L0 / `nexus-compute` / 台账变更。

---

## 5. 风险

- **重复 `# TYPE` 行风险（已规避）**：若每轮 append 而非整文件覆写，或同一 registry 被编码两次，Prometheus 解析会失败。缓解：`dump_metrics_once` 每次 `tokio::fs::write` **整文件覆写**；`compose_metrics_dump` 对每份 registry **只编码一次**；由 `repeated_dump_does_not_duplicate_type_lines` 连跑 3 轮逐名断言「每个 L5 名恰好一次」。
- **L5 段被 `# EOF` 截断风险（已规避）**：L5 段在前（DEC-L5-94），由 `ok.trim_end().ends_with("# EOF")` 断言钉住。
- **为观测而打开平面风险（已规避）**：`l5_registry()` / `L5RegistrySource::registry()` 均**不**触发 `get()`，由 `uninitialized_...` 用例断言 `l5_registry().is_none()` 且句柄同为 `None`。
- **降级标记被误当指标风险（已规避）**：标记以 `#` 开头，是 OpenMetrics 注释，**不产生 `# TYPE` 行**。
- **周期任务单轮失败后静默退出风险（已规避）**：`warn!` 后继续循环，下一 tick 重试。
- **双 registry 口径漂移风险（ADR-367 已登记，本 ADR 未消除）**：抓取端若只编码 `BusLogger` 会漏 L5 指标。本 ADR 让文件导出同时编码两份，但**端点面仍缺**（§3①）。

---

## 6. 验证

### 测试（`crates/chimera-cli/tests/l5_metrics_dump.rs`，4 用例）

| # | 用例 | 对应 checklist |
|---|---|---|
| 1 | `dump_file_contains_bus_logger_and_every_l5_metric_name` —— 导出文件同时含 `nexus_event`（BusLogger 面）与 `L5_METRIC_NAMES` **每一个**注册名（逐名断言，非「至少一个」） | F1 |
| 2 | `repeated_dump_does_not_duplicate_type_lines` —— 连跑 3 轮后无任何描述符重复，且每个 L5 名**恰好一次** | F2 |
| 3 | `uninitialized_l5_registry_degrades_explicitly_without_panic` —— `get()` 未调用 ⇒ `l5_registry()` 与句柄均为 `None`（不触发惰性打开）、dump 不 panic 且不报错、文件含显式降级标记、BusLogger 面仍在、**L5 名一个都不得凭空出现** | F3 |
| 4 | `encode_failure_is_propagated_not_swallowed` —— 编码失败 ⇒ `Err(MetricsDumpError::Encode)`；可写目标必须 `Ok`（证明失败来自 writer）；降级标记写入失败同样上抛 | F4 |

**红 → 绿证据**：

- 红：`cargo test -p chimera-cli --test l5_metrics_dump --no-fail-fast --jobs 2` ⇒ **rc=101**，5 条编译错误：`error[E0432]: unresolved imports chimera_cli::experience_loop::{compose_metrics_dump, dump_metrics_once, MetricsDumpError, L5_SECTION_UNAVAILABLE_MARKER}` + 4 处 `error[E0599]: no method named l5_registry_source / l5_registry found for struct WorkflowPlane` ⇒ **全部为目标 API 未实现，非测试写错**（日志 `tmp/wv8_p5_red.log`）
- 绿：同一命令 ⇒ **rc=0，`4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out`**（日志 `tmp/wv8_p5_green.log` / `tmp/wv8_p5_test_dump.log`）

### 回归与门禁（2026-12-13 本轮实跑）

| 命令 | rc | 读数 |
|---|---:|---|
| `cargo bench -p chimera-cli --bench composition_root_bench -- metrics_dump_encode` | 0 | **真实计时行已产出**：`bus_logger_only time: [2.0284 µs 2.0499 µs 2.0740 µs]`；`l5_plus_bus_logger time: [4.9595 µs 4.9925 µs 5.0299 µs]`（首跑 `[2.0170 2.0313 2.0464]` / `[5.1792 5.2267 5.2764]`）⇒ L5 段追加编码开销约 **+2.9 µs**。**阈值待校准，未写入 `scripts/perf_thresholds.toml`** |
| `cargo test -p chimera-cli --test l5_metrics_dump --no-fail-fast --jobs 2` | 0 | **4 passed / 0 failed / 0 ignored** |
| `cargo test -p chimera-cli --test l5_metrics_composition_root --no-fail-fast --jobs 2` | 0 | **4 passed / 0 failed / 0 ignored**（4 passed 基线逐字不变 ⇒ `registry_mut` 保留未破坏 ADR-367 断言） |
| `cargo test -p chimera-cli --no-fail-fast --jobs 2` | 101 | **61 个 `test result:` 行 / 668 passed / 1 failed / 0 ignored**；唯一失败 = **既有红** `tool_plane::process::tests::cancellation_kills_process_tree_and_restores_sandbox_owner`（`crates/chimera-cli/src/tool_plane/process.rs:302`，`left: Unknown / right: Completed`，伴随 `ERROR: The process "NNNNN" not found.` = 已知 Windows `taskkill` exit 128 症状）⇒ **零新增失败** |
| `cargo clippy -p chimera-cli -p repo-wiki -p event-bus --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning / 0 error** |
| `cargo fmt -p chimera-cli -p repo-wiki -p event-bus -- --check` | 0 | 三包全干净 |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines` |
| `py scripts/check_lint_ratchet.py` | 0 | `crates scanned: 48; opted in: 48; ledger: 48`，`0 offenders` |
| `py scripts/check_compute_offload_reachability.py` | 0 | `RESULT: OK (12 entries, anchors live, dead chains still dead)` |
| `py scripts/crate_contract.py --check` | 1 | **5 GAP 零增加**（`chimera-cli` BACKEND / `faae-router` CONSUMERS / `nexus-compute` CONSUMERS / `nexus-contracts` CONSUMERS / `nexus-contracts` MATURITY，**均非 L5**） |
| `py scripts/check_l0_pubfn_ratchet.py` | 1 | **6 条既有红零增加**（`spec/workflow_contract::as_str` ×3 / `::new` ×3；`live=344 listed=338`） |
| `git diff --stat -- Cargo.toml Cargo.lock` | 0 | **零 diff**（输出 0 字节） |

> **注**：`check_l0_pubfn_ratchet.py` 的 rc=1 与 `crate_contract.py --check` 的 rc=1 均为**既有红**，本波次**未修**且**条目数零增加**。`cargo test -p chimera-cli` 的 rc=101 同样由**唯一既有红**（`taskkill` exit 128）导致。

### 6.1 收口期发现并修复的新增红（不得隐瞒）

首轮 `cargo clippy` **rc=101**，报 3 条 `clippy::await_holding_lock`：**`crates/chimera-cli/tests/l5_metrics_dump.rs` 的 env 串行闸 `env_guard()` 用 `std::sync::Mutex`，其 `MutexGuard` 被跨 `.await` 持有**（`:70`/`:117`/`:160` 三处 `let _env = env_guard();`，await 点在 `:80`/`:89`/`:123`/`:175`）。

- **判定**：这是 **5.1 引入的新增红**，**不是**既有红基线条目（既有红清单不含 `await_holding_lock`）。
- **处置**：按硬约束「**禁止加 `#[allow]`、禁止弱化测试**」，采用 clippy 自身给出的处方 —— `env_guard` 改用**异步感知** `tokio::sync::Mutex`（`async fn env_guard() -> MutexGuard<'static, ()>`，`LOCK.get_or_init(|| Mutex::new(())).lock().await`）。**串行语义逐字等价**（仍是进程内单闸、仍跨整个异步用例体持有），**四条断言一条未改、未放宽、未删除**，**未新增任何 `#[allow]` / 豁免行**。
- 修复后复跑：clippy **rc=0 / 0 warning**；`l5_metrics_dump` **4 passed / 0 failed**；fmt 修到三包干净（rc=0）；全量 `chimera-cli` 复跑仍**只有**那 1 条既有红。

---

## 7. 回滚

### 触发条件（可机械判定）

1. `cargo test -p chimera-cli --test l5_metrics_dump --no-fail-fast --jobs 2` rc ≠ 0；
2. `cargo test -p chimera-cli --test l5_metrics_composition_root --no-fail-fast --jobs 2` rc ≠ 0（4 passed 基线被破坏 ⇒ `registry_mut` 或 L5 注册面被动）；
3. `cargo test -p chimera-cli --no-fail-fast --jobs 2` 出现**新增**失败（基线：61 `test result:` 行 / 668 passed / **1 failed**（既有 `taskkill` exit 128）/ 0 ignored）；
4. `cargo clippy -p chimera-cli -p repo-wiki -p event-bus --all-targets --jobs 2 -- -D warnings` rc ≠ 0；
5. `cargo fmt -p chimera-cli -p repo-wiki -p event-bus -- --check` rc ≠ 0；
6. `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` 输出非 `Total: 0`；
7. `py scripts/check_lint_ratchet.py` rc ≠ 0；
8. `py scripts/check_compute_offload_reachability.py` rc ≠ 0；
9. `py scripts/crate_contract.py --check` GAP 数 > 5；
10. `py scripts/check_l0_pubfn_ratchet.py` 条目数 > 6；
11. `git diff --stat -- Cargo.toml Cargo.lock` 输出非空；
12. dump 文件出现**重复 `# TYPE` 行**，或 `# EOF` **不在**文本末尾（L5 段被截断）—— 由 `repeated_dump_does_not_duplicate_type_lines` 与 `ok.trim_end().ends_with("# EOF")` 断言机械判定。

### 回滚步骤

1. **配置级（首选，部分缓解）**：不设 `CHIMERA_METRICS_DUMP_PATH` ⇒ 周期任务不 spawn，导出面**逐字回到改动前**（无 L5 段、无降级标记、无 `warn!`）。适用于「只想停止行为变更、不想动代码」的场景。
2. **代码级（完整回滚）**：`git revert` 本 ADR 对应的改动（互相独立）：
   - `crates/chimera-cli/src/experience_loop.rs`：`L5_SECTION_UNAVAILABLE_MARKER` / `MetricsDumpError` / `compose_metrics_dump` / `dump_metrics_once` / `spawn_experience_loop_with_l5_metrics`（并把 `spawn_experience_loop` 的函数体改回内联），`attach_observability` 的 `l5_source` 参数与 `let _ = tokio::fs::write(..)`；
   - `crates/chimera-cli/src/composition.rs`：`L5RegistrySource` + `WorkflowPlane::l5_registry()` / `l5_registry_source()` + `cell` 回到裸 `OnceLock`；
   - `crates/chimera-cli/src/commands/tui.rs`：调用点改回 5 参 `spawn_experience_loop`；
   - `crates/chimera-cli/tests/l5_metrics_dump.rs`（新增测试 target）；
   - `crates/chimera-cli/benches/composition_root_bench.rs` 的 `bench_metrics_dump_encode`（新增 group）。

   **回滚后果（有意）**：D-17 导出面残留**重新打开** —— dump 文件退回只含 BusLogger 段，L5 指标再次恒缺席；落盘失败重新变回静默丢数；未初始化时退回静默跳过（不写降级标记）。
   **`registry_mut` 的 doc 状态登记可独立保留或回退**（本 ADR 对该方法**零代码改动**，回滚不影响其可用性）。
3. 台账：本 ADR **无台账变更**（未动任何 `scripts/*_freeze*.txt` / `perf_thresholds.toml` / `bench_inventory_freeze.txt`），回滚无需同步台账。

---

## 8. 决策键

| 键 | 内容 |
|---|---|
| DEC-L5-93 | 复用既有 `CHIMERA_METRICS_DUMP_PATH` 5s 周期落盘路径追加编码 `l5_registry`；新增生产函数 `compose_metrics_dump`（`:542`）/ `dump_metrics_once`（`:568`）；**既有 BusLogger 编码逻辑逐字不变**；不新增导出面 / 子命令 / 端点 / feature flag |
| DEC-L5-94 | 组合顺序 = **L5 段在前 + BusLogger 文本在后**（`render_metrics()` 末尾 `# EOF`，追加在 EOF 之后会被严格解析器静默丢弃）；由 `ok.trim_end().ends_with("# EOF")` 断言钉住 |
| DEC-L5-95 | `WorkflowPlane.cell` 改 `Arc<OnceLock<..>>` + 新增只读 `'static` 句柄 `L5RegistrySource`（零 IO、**不触发惰性打开**、每 tick 现取而非快照）+ `l5_registry()` / `l5_registry_source()` |
| DEC-L5-96 | 未初始化 ⇒ 写**显式降级标记** `L5_SECTION_UNAVAILABLE_MARKER`（`#` 注释行，不产生 `# TYPE`）；不 panic、不报错、**不静默产出不完整文件**、**不凭空产出 L5 名**、不丢 BusLogger 面 |
| DEC-L5-97 | 落盘 / 编码失败由 `let _ =` 改为显式 `MetricsDumpError::{Encode, Write}` 上抛 + `warn!`（本轮跳过、下一 tick 重试）；降级标记写入失败同样上抛 |
| DEC-L5-98 | 新增 **additive** 入口 `spawn_experience_loop_with_l5_metrics`（`:204`）；既有 5 参 `spawn_experience_loop` 签名与全部既有调用点**一字未改**（委托新入口传 `None` ⇒ 显式降级）；生产调用点 `commands/tui.rs:237` 传 `Some(ctx.workflow.l5_registry_source())`；`BusLogger::registry_mut` **保留为接缝**（不加 `#[allow]`、登记待裁决） |
