# ADR-367：L5 指标生产组合根接线——`BusLogger` 暴露 `&mut Registry`、`WikiStore` 暴露 `Arc<WikiMetrics>` 与 fail-closed 注册（DEC-L5-72 ~ DEC-L5-74）

- 状态：Accepted
- 日期：2026-12-11
- 决策键：DEC-L5-72、DEC-L5-73、DEC-L5-74
- 关联：ADR-364（DEC-L5-57 注册出口 / DEC-L5-60 把 D-17 登记为已知缺口并给出三候选方案、**推荐方案 A**；本 ADR 即该方案的落地）、ADR-357（DEC-L5-17 `WikiUpdated` 接组合根共享 bus；本 ADR 不动其接线）、ADR-360（DEC-L5-41 生产 `WikiStore` 打开点统一走配置化入口；本 ADR 的注册点落在 `WorkflowPlane::get()` 即该统一入口的下游）、ADR-362（DEC-L5-53 `assemble_wiki_workflow_plane()` 独立函数 + `build_with_sharding` 零改动纪律，本 ADR 沿用）、ADR-347（公开面三态与文档如实纪律）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（P2 SubTask 2.4，缺口 D-17 / checklist C6）；进展报告 `docs/reports/l5-followup-progress.md`（「W-V7：D-17 组合根 registry 接线（方案 A）」节）；契约测试 `crates/chimera-cli/tests/l5_metrics_composition_root.rs`、`crates/repo-wiki/tests/l5_metrics_registration.rs`（保持绿）

## 背景

ADR-364（P2）收口时，L5 指标面处于**「L5 侧出口就位、生产组合根未接线」**的两态：`crates/repo-wiki/src/metrics/registry.rs` 已有 `register_l5_metrics` / `L5MetricsHandle` / `L5_METRIC_NAMES`（注册名口径，**磁盘实况 34 条**；任务书写的「27 项」与磁盘不符，以 `L5_METRIC_NAMES` 为唯一真值源），但 `crates/chimera-cli/src` 对 `register_l5_metrics` **零调用** ⇒ 指标只在进程内自增，永远进不了任何生产 Prometheus registry（D-17）。

ADR-364 DEC-L5-60 取证的三条阻断事实，本轮**逐条现取复核仍成立**：

1. **L1 公开面不足**：`crates/event-bus/src/logging.rs:148` 的 `BusLogger` 持**私有** `registry: Registry`（`:162`，per-instance），公开面只有 `render_metrics()`（`:237`）与 `register_counter(...)`（`:267`，**仅 Counter**，表达不了 L5 存储面必需的 Gauge / Family / `Collector`）。
2. **L10 缺依赖**：`crates/chimera-cli/Cargo.toml` 无 `prometheus-client` ⇒ 组合根无法命名 `prometheus_client::registry::Registry`。但根 `Cargo.toml:173` 的 `[workspace.dependencies]` **早已声明** `prometheus-client = "0.22"`（`event-bus/Cargo.toml:33` 与 `repo-wiki/Cargo.toml:53` 早已依赖同版本）⇒ 补这条边**不是新增外部依赖**。
3. **L5 缺 `Arc` 出口**：`crates/repo-wiki/src/store.rs:482` 的 `metrics()` 只返回 `&WikiMetrics`，而 `register_l5_metrics` 需要 `Arc<WikiMetrics>` 与写线程共享（字段本身已是 `metrics: Arc<WikiMetrics>`，`:153`）。

**用户裁决：采用 ADR-364 DEC-L5-60 的方案 A**（`BusLogger` 暴露 `&mut Registry` + `chimera-cli` 加 workspace 已声明的 `prometheus-client` + `WikiStore` 暴露 `Arc<WikiMetrics>` + 在组合根调用 `register_l5_metrics`）。

**实施期新发现的装配时序约束（方案 A 原文未覆盖）**：组合根 `crates/chimera-cli/src/composition.rs` 的 `build_with_sharding` 在装配期构造 `BusLogger` 并**立刻** `bus.set_logger(bus_logger)`（`Arc` 收编，此后总线侧只剩不可变借用）；而 `WikiStore` 与 `WikiWorkflowPort` 是在**惰性** `WorkflowPlane::get()`（`OnceLock`，`composition.rs:905`）里才出生的（eager 打开会让 `chimera completions` 等无关命令也付建库 + 审计写线程的税，ADR-362 已定为设计意图）。⇒ **「store/port 都已构造」与「`BusLogger` 的 registry 可变借用可得」在时间上不重叠**，L5 指标无法注册进 `BusLogger` 那份 registry。处置见 DEC-L5-74。

## 决策

1. **DEC-L5-72（L1：新增只读语义的可变借用出口 `BusLogger::registry_mut`）**：`crates/event-bus/src/logging.rs:288` 新增 `pub fn registry_mut(&mut self) -> &mut Registry`。
   - **WHY `&mut` 而非 `&`**：prometheus-client 0.22 的 `Registry::register` / `register_collector` 都收 `&mut self`。
   - **既有行为零变更**：`new()` 的三项注册、`render_metrics()`、`register_counter()` 一行未动；新增出口不改变任何既有字段可见性与签名。
   - **装配时序契约与 `register_counter` 同款**：注册必须先于 `EventBus::set_logger` 的 `Arc` 收编。
   - **依赖面零变化**：`event-bus` 早已依赖 `prometheus-client`（`crates/event-bus/Cargo.toml:33`），本决策**不需要给 event-bus 新增任何依赖**。
   - **L1 不反向依赖 L5**：出口只暴露 prometheus-client 的 `Registry` 类型，零 L5 符号。

2. **DEC-L5-73（L5：新增 `WikiStore::metrics_arc`）**：`crates/repo-wiki/src/store.rs:495` 新增 `#[must_use] pub fn metrics_arc(&self) -> Arc<WikiMetrics>`，只 `Arc::clone(&self.metrics)`。
   - **不改 `metrics()`**：`&WikiMetrics` 的签名与语义逐字不变（既有调用点零改动）。
   - **同源不变量**：两个出口指向**同一份**原子量（`WikiStore::clone` 共享的同一 `Arc`），故注册进 registry 的 `Collector` 读的就是 store 写线程在写的那份状态；`crates/chimera-cli/tests/l5_metrics_composition_root.rs` 的 `wiki_store_metrics_arc_shares_state_with_metrics` 双向断言「改一处两处都变」。
   - **不改 `WikiMetrics` 结构体**。

3. **DEC-L5-74（L10：组合根接线 + fail-closed + 独立生产 registry）**：
   - `crates/chimera-cli/Cargo.toml` 的 `[dependencies]` 新增**唯一一条** `prometheus-client = { workspace = true }`（无 feature、无其它依赖）；`Cargo.lock` 的变化**只有** `chimera-cli` 依赖表新增一行 `"prometheus-client"`，**无新包**。
   - `crates/chimera-cli/src/composition.rs:821` 新增**生产**函数 `pub fn wire_l5_metrics(registry: &mut prometheus_client::registry::Registry, store: &WikiStore, port: &WikiWorkflowPort) -> Result<repo_wiki::metrics::registry::L5MetricsHandle>`：以 `store.metrics_arc()` + `Arc::clone(port.telemetry())` + `port.audit_dropped()` 调 `register_l5_metrics`，失败经 `anyhow!` **显式上抛**（**不 `let _ =`**、不「失败就跳过」）。
   - 接线点 = `WorkflowPlane::get()`（`composition.rs:905`，**生产路径、非 `#[cfg(test)]`**）：store 与 port 都已构造后显式构造 `prometheus_client::registry::Registry::default()`（`:926`）并注册；注册失败 ⇒ `get()` 返回 `Err`（fail-closed，平面不初始化）。
   - `WikiWorkflowPlane` 新增两个公开字段（`composition.rs:807` / `:809`）：`l5_registry: prometheus_client::registry::Registry`（生产 registry，常驻平面）+ `l5_metrics: L5MetricsHandle`；`assemble_wiki_workflow_plane` 相应由 2 参扩到 4 参。
   - **WHY 独立 registry 而非 `BusLogger` 的那份**（与方案 A 原文表述的技术差异，如实登记）：`BusLogger` 在装配期已被 `Arc` 收编，而 L5 平面是惰性打开的（见「背景」），二者不存在「既已构造 store/port、又有 `&mut Registry`」的公共时刻；`EventBus` 只提供 `logger() -> Option<&BusLogger>`（不可变），且订阅器已克隆该 `Arc`，任何 `Arc::get_mut` 路径都不可靠。DEC-L5-72 的出口因此是**装配期通用注册面**（本次未在生产路径被调用，但为后续把 L5 指标并入 `BusLogger` 同一 registry 保留了通道），生产注册落在平面自持的 registry 上。**该 registry 不制造第二真值源**：L5 指标只此一处注册、只此一份状态（`Arc` 与 store/port 同源）。
   - **残留缺口（如实登记）**：当前**无 HTTP 抓取端点**，`l5_registry` 只能由未来抓取端编码；本任务只要求「注册进生产 registry」，不实现端点。

## 备选方案对比

- **方案 A（用户裁决，本 ADR 实施）**：`BusLogger` 暴露 `&mut Registry` + `chimera-cli` 加 workspace 已声明的 `prometheus-client` + `WikiStore` 暴露 `Arc<WikiMetrics>` + 组合根调用 `register_l5_metrics`。**采纳**——唯一不制造第二真值源、不新增外部依赖的路径。
- **方案 B（`chimera-cli` 自持进程级 registry + 新增 `chimera metrics` 子命令）**：**否决**。① 与 `BusLogger` 的既有 registry 形成**两个真值源**（同名指标可能只在一侧出现，运维面无法判断该抓哪一份）；② `chimera metrics` 属**新功能面**（新增子命令 + 输出契约），超出「补一条接线」的授权范围；③ 进程级 `static` registry 需要跨组合根生命周期管理，与 `AppContext` 的实例语义冲突。
- **方案 C（维持现状，等未来 `/metrics` 端点所有者统一接线）**：**否决**。D-17 长期不闭环 ⇒ L5 指标面继续「就位但不可抓取」；ADR-364 已把它登记为待裁决项，用户已裁决不再等待。
- **把 L5 指标强行注册进 `BusLogger` 的 registry（方案 A 的字面读法）**：**否决（装配时序不可行）**。`bus.set_logger(bus_logger)` 的 `Arc` 收编发生在 `build_with_sharding`，而 store/port 出生在惰性 `WorkflowPlane::get()`；两者之间不存在「`&mut Registry` 可得」的公共时刻（见 DEC-L5-74）。
- **把 `WorkflowPlane` 改为 eager 打开以便在装配期注册**：**否决**。eager 打开会让 `chimera completions` 等无关命令也创建 wiki DB + 审计写线程，属对既有设计意图（ADR-362 / `WorkflowPlane` 模块头「WHY 惰性」）的行为回归。
- **注册失败时 `let _ =` 吞掉 / 跳过注册**：**否决**。指标面静默缺失比装配失败更难诊断；本 ADR 明确 fail-closed。
- **新增 feature flag / 新 crate / 新 NexusEvent 变体承载该接线**：**否决**。本任务明令不得新增 feature flag / crate / 事件变体。

## 后果

- **正向**：D-17 闭环 —— L5 指标（`L5_METRIC_NAMES` 全部注册名）首次进入**生产** Prometheus registry；注册幂等 fail-closed；`WikiStore` 多一个与 `metrics()` 同源的 `Arc` 出口；L1 多一个装配期通用注册出口。
- **负向**：① 新增一条 **L10 → 外部 crate 依赖边**（`chimera-cli` → `prometheus-client`；**无新包、无 feature flag、无 crate 数变化、无事件变体变化、无性能阈值变化、无 schema 变化、无 L0 变更、无 `nexus-compute` 变更**）；② `WikiWorkflowPlane` 公开面 +2 字段；③ `BusLogger` 公开面 +1 方法。
- **可观测面口径提示**：`l5_registry` 与 `BusLogger` 的 registry 是**两份实例**（同一进程内 L5 指标与总线指标分属两个 registry）——这是装配时序约束下的必然结果，已在 DEC-L5-74 与 CODE_WIKI 登记；未来接入抓取端时须同时编码两份。
- **本 ADR 不登记易漂计数**（crate 数 / 事件数 / 测试总数以权威源现取为准）；`L5_METRIC_NAMES` 的 34 条注册名是磁盘实况（与 ADR-364 口径一致），后续增删须同步两处逐名断言测试。

## 风险

- **双 registry 口径漂移风险（已登记）**：L5 指标与总线指标分属两份 registry，抓取端若只编码 `BusLogger` 会漏掉 L5 指标。缓解：`l5_registry` / `l5_metrics` 是 `WikiWorkflowPlane` 的公开字段，且缺口在 ADR + CODE_WIKI + 进展报告三处登记。
- **注册名口径漂移风险（已规避）**：`register_l5_metrics` 自带冲突检测（先 `encode_registry` 再比对 `L5_METRIC_NAMES`），重复注册返回 `Err` 且**不污染 registry**；`l5_metrics_composition_root.rs` 逐名断言「生产 registry 含全部注册名且各恰好一次」。
- **惰性平面上的注册失败风险（已规避）**：注册在 `get()` 内、`OnceLock` 初始化**之前**完成，失败即 `Err` 上抛，平面不被半初始化；并发 `get()` 各自持有独立 registry，不会互相污染出假失败。
- **L1 公开面扩张风险（已收敛）**：只加一个 accessor，既有 API 与行为零变更；出口语义与 `register_counter` 同款（装配期一次性）。
- **既有红不加剧**：本轮未修任何既有红；`audit_fnlen.py` L5 侧仍 `Total: 0`，`composition.rs::build_with_sharding` 行数零增长（实测 260，与本轮改动前同值）。

## 验证

| 命令 | rc | 结果 |
|---|---:|---|
| `cargo test -p chimera-cli --test l5_metrics_composition_root --no-fail-fast` | 0 | **4 passed / 0 failed / 0 ignored**（生产路径逐名注册 + 每名恰好一次 + `BusLogger::registry_mut` 不破坏既有 Counter + `metrics_arc` 与 `metrics()` 同源 + 重复注册 fail-closed） |
| `cargo test -p repo-wiki --no-fail-fast --jobs 2` | 0 | **48 target / 504 passed / 0 failed / 8 ignored**（含 `l5_metrics_registration` 2 passed，零回归） |
| `cargo test -p event-bus --no-fail-fast --jobs 2` | 0 | **33 target / 487 passed / 0 failed / 0 ignored**（含 Doc-tests；零新增失败） |
| `cargo test -p chimera-cli --test l5_config_mapping_contract --test wiki_ingest_e2e --test wiki_skills_e2e --test l5_workflow_e2e --no-fail-fast` | 0 | **4 target / 23 passed / 0 failed**（12 + 4 + 5 + 2） |
| `cargo check --workspace --jobs 2` | 0 | 通过 |
| `cargo clippy -p chimera-cli -p repo-wiki -p event-bus --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning**（未加任何 `#[allow]`） |
| `cargo fmt -p chimera-cli -p repo-wiki -p event-bus -- --check` | 0 | 通过 |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines` |
| `py scripts/audit_fnlen.py crates/chimera-cli/src` | 0 | `build_with_sharding` = **260 行**（与本轮改动前同值，**零增长**） |
| `bash scripts/check_dependency_rules.sh` | 0 | `[C] disk crates scanned: 48, layer map entries: 48 (expect 48/48)`；all pass |
| `bash scripts/check_crate_reachability.sh` | 0 | `reachable=38 frozen=2 new_gaps=0` |
| `py scripts/check_lint_ratchet.py` | 0 | `ledger == opt-ins, every registered crate measures 0 offenders`（48/48） |
| `py scripts/check_compute_offload_reachability.py` | 0 | `RESULT: OK (12 entries)` |
| `git diff --stat -- crates/chimera-cli/Cargo.toml Cargo.lock` | 0 | `Cargo.lock +1`（`chimera-cli` 依赖表新增 `"prometheus-client"`）/ `Cargo.toml +5`；**无新包** |

**红 → 绿证据（实现前实跑）**：`cargo test -p chimera-cli --test l5_metrics_composition_root --no-fail-fast` ⇒ **rc=101**，5 条编译错误：`E0432 no wire_l5_metrics in composition` / `E0609 no field l5_registry` / `E0609 no field l5_metrics` / `E0599 no method registry_mut found for struct BusLogger` / `E0599 no method metrics_arc found for struct WikiStore` ⇒ **全部为目标 API 未实现，非测试写错**。实现后同命令 rc=0 / 4 passed。

## 回滚

- **源码**：revert 本 ADR 的三处改动 —— `crates/event-bus/src/logging.rs` 的 `registry_mut`（删除方法即可，既有 API 零影响）；`crates/repo-wiki/src/store.rs` 的 `metrics_arc`（删除方法即可，`metrics()` 不动）；`crates/chimera-cli/src/composition.rs` 的 `wire_l5_metrics` + `WikiWorkflowPlane` 两字段 + `assemble_wiki_workflow_plane` 回到 2 参 + `WorkflowPlane::get()` 的三行注册；`crates/chimera-cli/Cargo.toml` 删 `prometheus-client` 一行（`Cargo.lock` 随之少一行）。⇒ 回到 ADR-364 收口态「L5 侧出口就位、生产组合根未接线」。
- **测试**：删除 `crates/chimera-cli/tests/l5_metrics_composition_root.rs`（其断言依赖被 revert 的 API）。
- **文档**：revert `docs/architecture/adr_index.md` 的 ADR-367 行、`CHANGELOG.md` 的本条目、`docs/architecture/CODE_WIKI.md` 的两行、`crates/chimera-cli/src/lib.rs` 的依赖面段、`.trae/specs/.../checklist.md` 的 C6 证据行与汇总节计数、`docs/reports/l5-followup-progress.md` 的 W-V7 D-17 节。
- **无台账需同步回滚**：本 ADR 未改 `scripts/*` 任何基线文件（`dep_edge_freeze.txt` / `crate_reachability_freeze.txt` / `doc_count_freeze.txt` / `fnlen_baseline.txt` / `lint_ratchet_crates.txt` 全部零改动）；**无 schema 变更 ⇒ 无数据迁移回滚成本**。

### 回滚触发条件

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定）：

1. `cargo test -p chimera-cli --test l5_metrics_composition_root --no-fail-fast` 退出码 ≠ 0（生产 registry 逐名注册 / 每名恰好一次 / fail-closed 断言破）。
2. `cargo test -p repo-wiki --no-fail-fast --jobs 2` 出现**新增**失败（`metrics_arc` 破坏既有 `metrics()` 语义或 store 指标共享性）。
3. `cargo test -p event-bus --no-fail-fast --jobs 2` 出现**新增**失败（`registry_mut` 破坏既有 Counter 注册 / `render_metrics()`）。
4. `cargo clippy -p chimera-cli -p repo-wiki -p event-bus --all-targets --jobs 2 -- -D warnings` 退出码 ≠ 0（新增 ≥1 条 warning）。
5. `py scripts/audit_fnlen.py crates/chimera-cli/src` 报 `build_with_sharding` 行数 > 260（接线内联进红项函数）。
6. `bash scripts/check_dependency_rules.sh` 或 `bash scripts/check_crate_reachability.sh` 退出码 ≠ 0。
7. 生产 `WorkflowPlane::get()` 因 L5 注册失败而对**合法**装配返回 `Err`（注册面误报阻塞正常命令）。
