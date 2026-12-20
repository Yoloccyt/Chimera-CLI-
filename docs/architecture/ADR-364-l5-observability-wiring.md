# ADR-364：L5 可观测性接线——指标注册出口唯一化、审计丢弃可观测与调度 span（DEC-L5-57 ~ DEC-L5-61）

- 状态：Accepted
- 日期：2026-12-11
- 决策键：DEC-L5-57、DEC-L5-58、DEC-L5-59、DEC-L5-60、DEC-L5-61
- 关联：ADR-357（DEC-L5-17 A1 `WikiUpdated` 接组合根共享 bus；本 ADR 不动其接线）、ADR-359（D6/D7 计数口径、D8 读池计数器 `Arc` 池级共享——本 ADR 的 `Arc<AtomicU64>` 丢弃计数沿用同款「与写线程共享同一份」口径）、ADR-347（公开面三态与文档如实纪律——D-17 未闭环按「已就位 / 未接线」两态如实登记）、ADR-361（同波次 P3，`node_errors_by_code` 遥测在本 ADR 的注册名清单内）、ADR-360（同波次 P1）、ADR-362（同波次 P4）、ADR-363（同波次 P6 `ci_gate` 拆分）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（Task 2 / SubTask 2.1~2.4，spec §5.2.5，诊断 N-11 / N-08B）；进展报告 `docs/reports/l5-followup-progress.md`（W-V7：P2 可观测性接线）；契约测试 `crates/repo-wiki/tests/l5_metrics_registration.rs`、`crates/repo-wiki/tests/audit_drop_observable.rs`

## 背景

L5 波次（ADR-340~363）收口后，`repo-wiki` 的**指标面在类型上完整、在装配面上为零**：

- **`WikiMetrics`（`store.rs` 构造）与 `WorkflowTelemetry`（`WikiWorkflowPort` 自建）此前没有任何生产注册调用**。指标只在进程内自增，永远进不了任何 Prometheus registry，运维侧恒为「零指标」。诊断 N-11 的原文就是「指标未注册生产 registry」。
- **审计丢弃静默**。`SqliteAuditWriter` 的写线程在通道满时 `try_send` 失败，ack 被**静默丢弃**，调用方拿到的 `oneshot::Receiver` 只会收到 `Err`；而 `flush_audit` 用 `let _ =` 把结果吞掉 ⇒「审计未落盘」在调用侧**完全不可诊断**。这与诊断 N-08B「审计队列满静默丢弃 + flush 静默降级」逐字对应。
- **调度链路无 tracing span**。`submit` / 节点执行 / `commit` 三段没有任何 span，排队等待（资源门 permit + 启动间隔 limiter）既不进 span 也不进指标 ⇒ 「卡在资源门还是卡在启动间隔」不可回答。
- **P0 溯源（Task 0 SubTask 0.4 已取证，本 ADR 只引用结论）**：生产确实存在一个 registry 实例 —— `crates/event-bus/src/logging.rs:148` 的 `BusLogger` 持**私有** `registry: Registry`（`:162`，per-instance），但其公开面只有 `render_metrics()`（`:237`）与 `register_counter(...)`（`:267`，**仅 Counter**）。L5 存储面必须走 `Collector`（延迟/重建/丢弃是自定义原子量），`register_counter` 表达不了 Gauge / Family / Collector。

**本波次的硬约束**是「不得新增任何依赖、不得造无人消费的 registry、不得扩大公共契约面」。这三条直接决定了 D-17 只能停在「L5 侧出口就位、生产组合根未接线」这一中间态（见 DEC-L5-60）。

## 决策

1. **DEC-L5-57（指标注册出口唯一 + 幂等 fail-closed）：新增 `crates/repo-wiki/src/metrics/registry.rs`，承载 `register_l5_metrics` / `L5MetricsHandle` / `L5_METRIC_NAMES` / `L5StoreCollector`；`metrics.rs` 只加一行 `pub mod registry;`。**
   - **WHY 唯一出口**：`WikiMetrics` 与 `WorkflowTelemetry` 此前各自分散自增；注册入口收敛为一处后，「哪些指标存在」有单一真值源，且可被测试逐名断言。
   - **幂等语义**：`prometheus-client 0.22.3` 的 `Registry::register` **既不去重也不 panic**（`priv_register` 直接 push），重复注册会静默产出重复 `# TYPE` 行、抓取端解析失败。故注册**之前**先 `encode_registry` 提取已注册描述符名（`registered_descriptor_names`，`crates/repo-wiki/src/metrics/registry.rs:150`），与 `L5_METRIC_NAMES`（`:49`）求交集，非空即返回 `Err(WikiError::InvalidInput)`。**冲突检测先于任何注册动作** ⇒ 失败时不污染 registry。
     **WHY 走文本编码而非内部 API**：`Registry` 的 `metrics` 字段是私有的，0.22 未提供「已注册名」查询面；文本编码是唯一只读且**同时覆盖 `register` 与 `register_collector` 两条注册路径**的公开手段。
   - **命名约定（注册名 ≠ 编码名）**：`prometheus-client` 对 `Counter` 在文本编码时自动追加 `_total`，故 `L5_METRIC_NAMES` 登记的是**注册名**：Counter 类注册名**不得**以 `_total` 结尾（否则编码成 `_total_total`）；Gauge 类两者一致。`wiki_entries_total` 是 Gauge（可增可减），注册名与编码名一致。
   - **存储面走 `Collector` 而非 `register`**：`WikiMetrics` 的延迟/重建/丢弃计数是自定义原子量（`LatencyMetrics` / `RebuildMetrics` / `AtomicU64`），审计丢弃计数更是调用方传入的 `Arc<AtomicU64>`；用 `L5StoreCollector`（`crates/repo-wiki/src/metrics/registry.rs:169`）在**每次抓取时**读当前值 ⇒ 零状态复制、零额外原子量，指标实例与 store 生命周期不分叉。
   - **防漂**：`WorkflowTelemetry::metric_names()`（`crates/repo-wiki/src/workflow/telemetry.rs:126`）与 `L5_METRIC_NAMES` 同源维护。
   - 代码证据：`crates/repo-wiki/src/metrics/registry.rs:49`（`L5_METRIC_NAMES`）、`:96`（`L5MetricsHandle` 三字段 `Arc` 共享）、`:114`（`register_l5_metrics`）、`:120`（冲突检测先于注册）、`:150`（`registered_descriptor_names`）、`:169` / `:174`（`L5StoreCollector` + `impl Collector`）；`crates/repo-wiki/src/metrics.rs:37`（`pub mod registry;`）；`crates/repo-wiki/src/workflow/telemetry.rs:126`（`metric_names()`）。

2. **DEC-L5-58（审计 flush 显式化 + 丢弃可观测）：`WorkflowAuditWriter::flush` 返回 `Result<oneshot::Receiver<()>, WikiError>`；trait 新增 `dropped_counter() -> Arc<AtomicU64>`；`flush_audit` 去掉 `let _ =` 改回 `Result`。**
   - **旧实现的两类静默失败**：① 队列满 ⇒ `try_send` 失败 ⇒ ack 被**静默丢弃**，调用方拿到的 `rx` 只会收到 `Err`；② `flush_audit` 用 `let _ =` 把结果吞掉。
   - **新语义**：队列满时 `flush()` **立即**返回 `Err(WikiError::WorkflowStorage(..))`，**不回传一个注定失败的通道**；计数同步 +1（flush 请求本身也是一次通道丢弃）。
   - **WHY `dropped_counter()` 返回 `Arc` 而非只读快照**：注册出口要求与写线程**共享同一份**计数，抓取期读当前值；只读快照会让指标与真实丢弃数永久分叉（同 ADR-359 D8 读池计数器的 `Arc` 池级共享口径）。
   - **签名收紧是加性的**：旧调用方 `let _ = port.flush_audit().await;` 仍可编译（`Result` 可被忽略），但 `#[must_use]` 语义与显式上抛让新调用点必须处置。
   - 代码证据：`crates/repo-wiki/src/workflow/audit.rs:212`（trait `flush` 签名）、`:219`（trait `dropped_counter`）、`:276`（Sqlite 实现 `flush`）、`:284`（队列满 `dropped.fetch_add`）、`:296` / `:297`（`dropped_counter` 返回 `Arc::clone`）、`:314` / `:324`（Noop 实现）；`crates/repo-wiki/src/workflow/port.rs:256`（`audit_dropped()` 访问器）、`:267`（`flush_audit` → `Result<(), WikiError>`）。

3. **DEC-L5-59（调度三段 tracing span + `permit_wait_ms` 口径）：`submit` / 节点执行 / `commit` 各加一个 span，节点 span 携带 `permit_wait_ms`。**
   - `wiki_workflow_submit{dag_id, run_id}`（info 级）：`run_id` 在 future 内生成，故先声明 `Empty` 再 `record`。
   - `wiki_workflow_node{run_id, node_id, kind, resource, attempt, permit_wait_ms}`（debug 级）：静态字段建 span 时写入；`attempt` 与 `permit_wait_ms` 只有进入 future 后才可知，故声明 `Empty` 再动态 `record`。`permit_wait_ms` = 资源门 permit + 启动间隔 limiter 的**总排队等待耗时**（与 SubTask 5.2 落地的 `QueueWaitMetrics.total_wait_ms` 同口径）。
   - `wiki_workflow_commit{run_id, node_id, kind, resource, attempt}`（debug 级）：commit 是同步回调，用 `span.enter()` 覆盖整个记账区间。
   - **加 span 后函数长度仍合规**：`submit` 加 span 后仍 <200 行（L5 `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` = `Total: 0 functions > 200 lines`）。
   - 代码证据：`crates/repo-wiki/src/workflow/port.rs:604`（`wiki_workflow_submit`）；`crates/repo-wiki/src/workflow/driver.rs:193`（`wiki_workflow_node`）、`:198` / `:199`（`attempt` / `permit_wait_ms` 声明为 `Empty`）、`:218`（`record("permit_wait_ms", wait.total_wait_ms)`）、`:240`（`record("attempt", attempt)`）、`:377`（`wiki_workflow_commit`）、`:384`（`span.enter()`）。

4. **DEC-L5-60（D-17 组合根接线受阻，如实登记为已知缺口；给出三候选方案与推荐）：本波次只在 L5 侧暴露 `register_l5_metrics` 出口，**生产组合根未接线**。**
   - **阻断事实（逐条实测）**：
     1. 生产 registry 实例是 `crates/event-bus/src/logging.rs:148` 的 `BusLogger` 的**私有** `registry: Registry`（`:162`，per-instance）；公开面只有 `render_metrics()`（`:237`）与 `register_counter(...)`（`:267`，**仅 Counter**）—— 既拿不到 `&mut Registry`，也没有 `register_collector` 出口，而 L5 存储面必须走 `Collector`。
     2. **`chimera-cli` 无 `prometheus-client` 依赖**（`crates/chimera-cli/Cargo.toml` 检索零命中）⇒ 组合根无法命名 `prometheus_client::registry::Registry` 类型。
     3. `efficiency-monitor` 为**手写文本渲染**（非 prometheus-client registry）；`mca-gateway` 检索零命中。
     4. `WikiStore::metrics()` 现返回 `&WikiMetrics`（`crates/repo-wiki/src/store.rs:482`），而 `register_l5_metrics` 需要 `Arc<WikiMetrics>` 与写线程共享 ⇒ 还缺一个 `Arc` 出口。
   - **三个候选方案（均未实施，待裁决）**：
     - **方案 A（推荐）**：`BusLogger` 暴露 `&mut Registry` / `register_collector` + `chimera-cli` 加 `prometheus-client = { workspace = true }`（**非新外部依赖** —— 根 `Cargo.toml:173` 已声明 `prometheus-client = "0.22"`）+ `WikiStore` 暴露 `Arc<WikiMetrics>`。优点：复用既有 registry 实例与既有抓取面，零新增进程级状态；代价：需改 L1 `event-bus` 公开面（属 L1 面改动，须另立 ADR）。
     - **方案 B**：`chimera-cli` 自持进程级 registry + 新增 `chimera metrics` 子命令。优点：不碰 L1；代价：新增一条与 `BusLogger` 并行的指标通路（两个真值源），且子命令属新功能面。
     - **方案 C**：维持现状，等未来 `/metrics` 端点所有者统一接线。优点：零改动；代价：D-17 长期不闭环，L5 指标面继续「就位但不可抓取」。
   - **推荐 A**，理由：它是唯一不制造第二真值源、且不新增外部依赖的路径；其代价（L1 公开面扩张）可控且可用 `pub(crate)` + 单一 accessor 收敛。**本 ADR 不实施任何一方案**。

5. **DEC-L5-61（其它未落地项如实登记，不静默省略）：**
   - **span 无运行时断言**：`repo-wiki` dev-deps 无 `tracing-test`（检索零命中），且本波次**禁新增依赖** ⇒ span 只做静态接线（编译 + clippy + 全量测试绿），无运行时断言。
   - **`workflow_permit_wait_seconds` 未新建 histogram**：由 span 字段 `permit_wait_ms` 承载；直方图载体 `wiki_workflow_permit_wait_ms`（标签 `resource`）在 SubTask 5.2 落地，桶 `PERMIT_WAIT_BUCKETS_MS` 自注**待校准**。
   - **`wiki_search_latency_seconds` 未落地**：需新建 histogram 载体，本波次不新增状态故未做。
   - **工作流遥测沿用既有 `wiki_workflow_*` 注册名**，未改成 spec §5.2.5 示例的 `workflow_*`；除 P3 的 `wiki_workflow_node_errors_by_code` 外未新增指标。
   - **`L5_METRIC_NAMES` 登记的是注册名**（34 条），与 spec §5.2.5 的示例清单（编码名口径）有差异。

## 备选方案对比

- **在 `chimera-cli` 组合根直接 `register_l5_metrics(...)` 接线（本波次原计划，SubTask 2.4 实施期受阻）**：否决（**受阻**，非技术否决）。阻断事实见 DEC-L5-60；强行接线需新增 `prometheus-client` 依赖并改 L1 `BusLogger` 公开面，两者均超出本波次授权面（「不得新增依赖」「不得扩大公共契约面」）。
- **为 L5 自建一个进程级 `Registry`（`static LazyLock<Registry>`）并让 L5 自己渲染 `/metrics`**：否决。这会造出「无人消费的 registry」（本波次明令禁止），且与 `BusLogger` 的既有 registry 形成两个真值源。
- **把 L5 指标改造成 `BusLogger::register_counter` 能吃的 Counter**：否决。存储面延迟三元组是 Gauge（累计/最大耗时）与 Counter（calls）混合，丢弃计数是调用方传入的 `Arc<AtomicU64>`；全压成 Counter 会丢失「当前值」语义（队列深度、条目总数可增可减）。
- **注册时不做冲突检测（依赖 `Registry::register` 的既有行为）**：否决。`prometheus-client 0.22.3` 的 `register` 既不去重也不 panic，重复注册会静默产出重复 `# TYPE` 行、抓取端解析失败 —— 这是一次**静默**故障。
- **冲突检测改为「注册后回读校验」**：否决。会先污染 registry 再报错，回滚成本高且并发下有窗口。
- **`flush()` 保持返回通道、仅在 `flush_audit` 层上抛**：否决。队列满时通道注定失败，回传它等于把失败信号延迟到调用方 await，而调用方在停机/测试路径上最需要**立即**可诊断的 `Err`。
- **`dropped_counter()` 返回 `u64` 快照**：否决。快照会让注册进 registry 的指标与写线程的真实丢弃数永久分叉。
- **span 用 `#[instrument]` 宏**：否决。`attempt` / `permit_wait_ms` 只有进入 future 后才可知，`#[instrument]` 的静态字段签名表达不了「先 `Empty` 再 `record`」；且宏会改写函数签名行（本波次对 `submit` 有行数约束）。
- **新增 `tracing-test` dev-dep 以获得 span 运行时断言**：否决。本波次硬约束「不得新增任何依赖」。
- **把 `L5_METRIC_NAMES` 登记为编码名（含 `_total`）**：否决。注册时用的是注册名，登记编码名会让幂等冲突检测永远失配。
- **把 L5 指标注册出口上提 L0 `nexus-contracts`**：否决。注册依赖 `prometheus-client` 的 `Registry` / `Collector` 具体类型，L0 是「纯类型 + 受控纯逻辑、零业务依赖」（ADR-033）；上提会把运行时依赖带进契约层。

## 后果

- **正向**：L5 指标首次有**唯一注册出口**且注册幂等 fail-closed；审计丢弃从「静默」变为「可计数 + 可抓取 + flush 立即 `Err`」；调度三段可被 tracing 定位，排队等待可回答「卡在资源门还是卡在启动间隔」。
- **负向**：**D-17 未闭环** —— L5 侧出口就位但生产组合根未接线，运维侧仍抓不到 L5 指标（这是本 ADR 必须如实表达的两态，不记为「已接线」）；`flush_audit` 签名由 `()` 变 `Result` 属加性收紧，新调用点必须处置；`L5_METRIC_NAMES` 的注册名口径与 spec 示例清单不同，后续波次复核时不得按编码名对拍。
- **口径提示**：本 ADR **不登记**任何易漂计数（crate 数 / 事件数 / 测试总数以权威源现取为准）。`L5_METRIC_NAMES` 的 34 条注册名是**本次决策所依据的磁盘实况**（P2 落地 29 条 + P3 `node_errors_by_code` + P5 的 `idempotent_hits` / `permit_wait_ms` / `retry_budget_exhausted` / `breaker_rejections` 各 1 条），后续增删须同步 `l5_metrics_registration.rs` 的逐名断言。
- **无 NexusEvent 变体变更、无性能阈值变更、无 crate 数变更、无 schema 变更、无 `Cargo.toml` 变更、无 L0 变更、无 `nexus-compute` 变更。**

## 风险

- **D-17 长期不闭环风险（已登记，未规避）**：若后续波次无人认领组合根接线，L5 指标面将长期停留在「就位但不可抓取」。缓解：本 ADR 把三个候选方案与推荐写明，并要求在收口报告中列为待裁决项。
- **注册名口径漂移风险（已规避）**：`L5_METRIC_NAMES` 与 `WorkflowTelemetry::metric_names()` 同源维护，且由 `l5_metrics_registration.rs` 逐名断言；新增指标若只改一侧会立刻红。
- **flush 签名收紧的调用点遗漏风险（已规避）**：全仓调用点已同步（`audit.rs` crate 内单测 ×2、`workflow/port.rs` 的 `flush_audit`、`tests/workflow_dag_contract.rs` ×3、`chimera-cli/src/composition.rs`）；benches 零调用点。回滚只需 revert 调用点。
- **span 字段口径歧义风险（已规避）**：`permit_wait_ms` 在 span 与直方图里都是「permit + limiter 合计」，分段值保留在 `NodeTrack.permit_wait_ms` / `limiter_wait_ms`；不存在「同名指标两种语义」。
- **既有红不加剧**：本波次未修任何前序既有红（`audit_fnlen.py --check` 全仓 rc=1 的 3 条全在 `chimera-cli`、G-78 / G-105 / G-33 既有红），本任务净影响 0。

## 验证

| 命令 | rc | 结果 |
|---|---:|---|
| `cargo test -p repo-wiki --test l5_metrics_registration --test audit_drop_observable --no-fail-fast` | 0 | **2 + 1 = 3 passed / 0 failed**（注册逐名完整 + 重复注册 `Err` 不 panic + 队列满 `dropped` 递增且 `flush` 显式 `Err`） |
| `cargo test -p repo-wiki --no-fail-fast`（P2 收口时点） | 0 | **378 passed / 0 failed / 8 ignored**，37 个 target 各有 `test result:`（基线 373/0/8 + 新增 5 测试，零回归） |
| `cargo test -p repo-wiki --no-fail-fast --jobs 2`（8.1 后终值） | 0 | **48 target / 501 passed / 0 failed / 8 ignored** |
| `cargo test -p chimera-cli --test l5_workflow_e2e --test wiki_updated_delivery --no-fail-fast` | 0 | **4 + 2 = 6 passed / 0 failed** |
| `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning**（未加任何 `#[allow]`） |
| `cargo fmt -p repo-wiki -- --check` | 0 | 通过 |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines`（加 span 后仍合规） |
| `py scripts/audit_fnlen.py --check` | 1 | **既有红**：NEW/GROWTH 与基线逐字一致（3 条全在 `chimera-cli`，本波次改动文件零命中） |

**红 → 绿证据（实现前实跑）**：`cargo test -p repo-wiki --test l5_metrics_registration --test audit_drop_observable` ⇒ rc=101，红因 `E0432 repo_wiki::metrics::registry` 不存在 / `E0599 dropped_counter` 不存在 / `E0599 flush()` 仍返回 `oneshot::Receiver` ⇒ **全部为目标 API 未实现，非测试写错**。

**D-17 复核（8.3 全量回归重跑时点）**：结论仍成立、**非回归**（`chimera-cli` 仍无 `prometheus-client` 依赖；`BusLogger` 公开面未变）。

## 回滚

- **源码**：`git revert` Task 2 提交组即可 —— 新增 `crates/repo-wiki/src/metrics/registry.rs` + `metrics.rs` 一行 + `audit.rs` 的 `flush` 签名 / `dropped_counter` trait 方法 + `workflow/port.rs` 的 `flush_audit` / `audit_dropped` + `workflow/driver.rs` / `port.rs` 的三个 span + 两个新增测试文件 ⇒ 回到「指标零注册、审计丢弃静默、调度无 span」形态。**无 schema 变更 ⇒ 无数据迁移回滚成本。**
- **调用面**：`flush_audit` 由 `()` 改 `Result` 属加性收紧；回滚时须同步 revert 全部调用点（`audit.rs` 内单测、`tests/workflow_dag_contract.rs`、`chimera-cli/src/composition.rs`）。
- **测试**：删除 `crates/repo-wiki/tests/l5_metrics_registration.rs` 与 `crates/repo-wiki/tests/audit_drop_observable.rs`（**不得**在回滚时保留它们 —— 它们的断言依赖被 revert 的 API）。
- **文档**：revert `docs/architecture/adr_index.md` 的 ADR-364 行、`CHANGELOG.md` 的 P2 条目、`docs/reports/l5-followup-progress.md` 的 W-V7 P2 节。
- **无台账需同步回滚**：本 ADR 未改 `scripts/*` 任何基线文件（`l0_pubfn_freeze.txt` / `dep_edge_freeze.txt` / `crate_reachability_freeze.txt` / `doc_count_freeze.txt` 全部零改动）。

### 回滚触发条件（2026-12-11 追加）

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定，禁止「视情况」这类空泛表述）：

1. `cargo test -p repo-wiki --test l5_metrics_registration --no-fail-fast` 退出码 ≠ 0（`L5_METRIC_NAMES` 逐名注册 / 重复注册返回 `Err` 断言破）。
2. `cargo test -p repo-wiki --test audit_drop_observable --no-fail-fast` 退出码 ≠ 0（队列满 `dropped` 递增 / `flush` 显式 `WorkflowStorage` 错误断言破）。
3. `cargo test -p repo-wiki --test l5_contract --no-fail-fast` 中 `spans::submit_node_and_commit_spans_carry_their_contract_fields` 失败（`submit` / `execute` / `commit` 三个 span 的字段契约破）。
4. 稳态负载下 `wiki_workflow_audit_dropped_total` 持续增长（单次运行丢弃数 > 0 且随运行数线性增长）—— 审计通道背压，观测面开始丢事实。
5. `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` 退出码 ≠ 0（新增 ≥1 条 warning）。
6. `py scripts/check_lint_ratchet.py`（G-82）退出码由 0 变 1。

## 附：代码证据锚点漂移注（W-V8 H11，2026-12-13）

> **追加口径**：本小节由 W-V8 波次「`driver.rs` 行号锚点漂移处置」于 2026-12-13 **在文件末尾追加**；本 ADR 的**任何既有段落、表格、决策键与验证记录均未修改、未删除、未重排**。本节只登记正文所引 `crates/repo-wiki/src/workflow/driver.rs` 行号锚点的现势位置与漂移来源，**不改写正文里的锚点文字**。
>
> **取证口径**：现势 = 实读工作树 `crates/repo-wiki/src/workflow/driver.rs`（2026-12-13 现取：1,331 行 / 57,709 B / LF）；「拆分前」= `tmp/wv8_h11_driver_BEFORE.rs`（H11 拆分前工作树快照，1,178 行）；另参照 `git show HEAD:crates/repo-wiki/src/workflow/driver.rs`（`cd95734d`，1,132 行）。
>
> **漂移来源判定**：**H11 拆分** = 该锚点在 H11 之前逐字指向所声明内容、位移由 H11 拆分造成；**拆分前已陈旧** = 该锚点在 H11 之前的快照里已不指向所声明内容，且所指内容在 H11 前后行号未变；**两者兼有** = 拆分前已陈旧，且所指内容亦被 H11 位移。

| 原锚点 | 原指向内容 | 现势行号 | 漂移来源 | 现势证据片段 |
|---|---|---|---|---|
| `driver.rs:193` | `wiki_workflow_node` span | `:507`（`node_span` 内） | 两者兼有（拆分前 `:586`） | `507` = `"wiki_workflow_node",` |
| `driver.rs:198` | `attempt` 声明为 `Empty` | `:512` | 两者兼有（拆分前 `:591`） | `512` = `attempt = tracing::field::Empty,` |
| `driver.rs:199` | `permit_wait_ms` 声明为 `Empty` | `:513` | 两者兼有（拆分前 `:592`） | `513` = `permit_wait_ms = tracing::field::Empty,` |
| `driver.rs:218` | `record("permit_wait_ms", wait.total_wait_ms)` | `:575`（`record_queue_wait` 内） | 两者兼有（拆分前 `:654`） | `575` = `span.record("permit_wait_ms", wait.total_wait_ms);` |
| `driver.rs:240` | `record("attempt", attempt)` | `:1220`（`run_attempt` 内） | 两者兼有（拆分前 `:225`） | `1220` = `span_inner.record("attempt", attempt);` |
| `driver.rs:377` | `wiki_workflow_commit` span | `:248`（`commit` 内） | 两者兼有（拆分前 `:327`） | `248` = `"wiki_workflow_commit",` |
| `driver.rs:384` | `span.enter()` | `:255` | 两者兼有（拆分前 `:334`） | `255` = `let _span_guard = span.enter();` |

**补充说明**：

- 本 ADR 全部 7 个 `driver.rs` 锚点在 H11 之前的快照里**已不指向所声明内容**（span 构造与排队等待记账已先一步抽取为 `node_span` / `record_queue_wait`，`record("attempt", …)` 当时位于 `:225`），H11 拆分又进一步移动了其中 6 个 ⇒ 记为「两者兼有」。
- 同名锚点亦镜像于 `docs/architecture/adr_index.md` 的 ADR-364 行；索引文件本次**未改**（处置口径见 `docs/reports/l5-followup-progress.md` 的 `## W-V8：P9 代码证据锚点漂移处置` 节）。
- 本节**不改变**本 ADR 任何决策（DEC-L5-59/60）与其验证记录；锚点现势仅供读者回读代码。
