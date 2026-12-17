# ADR-366：L5 `workflow/mod.rs` 模块拆分——单文件下沉为入口 + `config` / `driver` / `port` 三私有子模块（DEC-L5-69 ~ DEC-L5-71）

- 状态：Accepted
- 日期：2026-12-11
- 决策键：DEC-L5-69、DEC-L5-70、DEC-L5-71
- 关联：ADR-363（同波次 P6 的另一半：`ci_gate` 拆分；本 ADR 与其**互不重叠**，两者共同覆盖 Q-10 裁决的「只拆两个」）、ADR-365（同波次 P5，本 ADR 是对 5.1~5.7 落地后 `workflow/mod.rs` 的模块面拆分）、ADR-364（同波次 P2）、ADR-361（同波次 P3）、ADR-360（同波次 P1，`WorkflowPortConfig` 的 `validate()` 随结构体一起迁入 `config.rs`）、ADR-362（同波次 P4）、ADR-347（公开面三态与文档如实纪律）、ADR-226（模型检验别名纪律：被测的必须是生产同一段代码 —— 结构锁重指向时不得复制源码副本）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（Task 6 / SubTask 6.1，spec §6 P6-1，诊断 N-13）；进展报告 `docs/reports/l5-followup-progress.md`（W-V7：P6 模块拆分 6.1 节）；结构锁 `crates/repo-wiki/tests/workflow_limiter_cancellation.rs`

## 背景

L5 波次（ADR-340~365）收口后，`repo-wiki` 的工作流面在 `workflow/mod.rs` 内**堆成了一个巨型文件**：

- `crates/repo-wiki/src/workflow/mod.rs` 在拆分前为 **86,261 B（1,923 行）**，一个文件同时承载：模块 doc、9 条 `pub mod` 声明、`WorkflowPortConfig`（15 个 `pub` 字段 + `Default` + `validate`）、L5 领域驱动（`WikiDriver` + `impl DagDriver` 的 `pick` / `admit` / `execute` / `commit` / `blocked`）、节点执行自由函数群（`breaker_precheck` / `consume_retry_budget` / `record_node_observation` / `cancel_exit` / `run_one_attempt` / `dispatch_chunked` / `ChunkStep` / `run_cpu_chunked` / `run_chunk_via_bridge` / `run_cpu_via_bridge`）、审计出口（`AuditSink` + `record_node`）、两个 task-local（`NODE_CPU_TASK_KIND` / `NODE_ERROR_CODE`）、端口面（`WikiWorkflowPort` + 13 个固有方法 + `impl WorkflowPort`）、以及 `Registration` / `FreshRun` / `drive_run`。
- 拆分前已确认 `scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` = `Total: 0 functions > 200 lines`（L5 无超标函数）⇒ 本项的收益是**模块面可读性与职责边界**，不是函数长度。
- 与 ADR-363 的 `ci_gate` 不同，本文件**没有任何外部字符串级断言**指向 `workflow/mod.rs` 的固定路径 ⇒ 入口文件形态可自由裁决（见 DEC-L5-69 的备选方案）。

**本波次的硬约束**有三条：① **零语义变更** —— `git diff` 只允许「纯移动 + 可见性调整 + `use`/`pub use` 调整」；② **公开面零扩大** —— 拆分前后公开项集合必须一致，只允许 `pub(super)` 收窄与新增 `pub use`；③ **不得为让门变绿而放宽断言** —— 指向旧路径的结构锁必须重指向到代码实际居地，而不是改断言强度。

## 决策

1. **DEC-L5-69（保留 `src/workflow/mod.rs` 作模块入口，三分法下沉）：`mod.rs` 由 86,261 B（1,923 行）降至 **2,080 B**，内容仅限原模块 doc（逐字保留）+ 9 条 `pub mod` + 3 条**私有** `mod` + 2 条 `pub use`；`WorkflowPortConfig` 归 `config.rs`、`WikiDriver` 与节点执行面归 `driver.rs`、端口面归 `port.rs`。**
   - **文件尺寸**：`workflow/config.rs` **9,815 B**、`workflow/driver.rs` **46,797 B**、`workflow/port.rs` **29,048 B**；`workflow/mod.rs` **2,080 B**。
   - **符号归属**：
     | 子模块 | 收纳的符号 | 归属理由 |
     |---|---|---|
     | `config.rs` | `WorkflowPortConfig`（15 个 `pub` 字段 + 全部字段 doc 原样）+ `impl Default` + `impl WorkflowPortConfig { pub fn validate }` | 纯配置面，无执行状态；P1 的 inherent `validate()` 随结构体一起迁移 |
     | `driver.rs` | 自由函数 `priority_rank` / `kind_wire` / `resource_wire` / `run_state_wire` / `derive_run_state`；task-local `NODE_CPU_TASK_KIND` / `NODE_ERROR_CODE` + `current_cpu_task_kind` / `record_error_code`；`NodeCtx` / `WikiShared` / `WikiState` / `type DagNodes` / `WikiDriver` + `impl DagDriver`；节点执行自由函数 `breaker_precheck` / `consume_retry_budget` / `record_node_observation` / `cancel_exit` / `run_one_attempt` / `dispatch_chunked` / `ChunkStep` / `run_cpu_chunked` / `run_chunk_via_bridge` / `run_cpu_via_bridge`；`AuditSink` + `record_node` + `impl WikiShared { sink }`；常量 `RETRY_BUDGET_EXHAUSTED` | L5 领域驱动与节点执行面是同一职责簇（共享内核 `DagDriver` 钩子的实现体 + 其记账出口） |
     | `port.rs` | `WikiWorkflowPort` + `impl Debug` + 固有方法 `open` / `in_memory` / `with_audit` / `register_chunked_cpu_handler` / `node_wait_metrics` / `snapshot_of` / `run_report` / `telemetry` / `audit_dropped` / `flush_audit` / `build_graph_and_nodes` / `register_run` + `enum Registration` + `struct FreshRun` + `async fn drive_run` + `impl WorkflowPort { submit / cancel / snapshot }` | 端口面（对外契约实现 + 运行注册与驱动装配） |
   - **技术裁决（与 brief 的差异，如实登记）**：`Registration` / `FreshRun` 未出现在 brief 的收纳表中，但它们只被 `port.rs` 的 `register_run` / `submit` 使用，按「拆分后只在单文件内使用 ⇒ 保持私有」纪律落在 `port.rs`（**私有**），未进 `driver.rs`。
   - **WHY 三个子模块一律私有 `mod`**（`mod config; mod driver; mod port;`）：`pub mod` 会新增 `repo_wiki::workflow::{config,driver,port}` 三条公开模块路径 = **公开面扩大**，并可能触发 pubfn 棘轮；私有 `mod` + 入口 2 条 `pub use` 使 `repo_wiki::workflow::{WorkflowPortConfig, WikiWorkflowPort}` 路径**逐字不变**。
   - 代码证据：`crates/repo-wiki/src/workflow/mod.rs:31`-`:39`（9 条 `pub mod`）、`:41`-`:43`（3 条私有 `mod`）、`:45`-`:46`（2 条 `pub use`）；`crates/repo-wiki/src/workflow/config.rs:10`（`pub struct WorkflowPortConfig`）、`:150`（`pub fn validate`）；`crates/repo-wiki/src/workflow/driver.rs:69`（`NodeCtx`）、`:80`（`WikiShared`）、`:130`（`WikiState`）、`:135`（`type DagNodes`）、`:138`（`WikiDriver`）、`:897`（`AuditSink`）、`:910`（`record_node`）、`:943`（`impl WikiShared`）；`crates/repo-wiki/src/workflow/port.rs:34`（`pub struct WikiWorkflowPort`）、`:277`（`build_graph_and_nodes`）、`:358`（`register_run`）、`:473`（`enum Registration`）、`:481`（`struct FreshRun`）、`:492`（`async fn drive_run`）。

2. **DEC-L5-70（可见性一律 `pub(super)` 收窄，公开面零扩大）：跨文件后需要被 `port.rs` / `breaker.rs` / `handler.rs` 使用的原本私有项升级为 `pub(super)`（在 `driver.rs` 内解析为 `pub(in crate::workflow)`），**无一处升级成 `pub` 或 `pub(crate)`**。**
   - **收窄或持平清单**：
     | 项 | 原（`mod.rs`） | 现 | 理由 |
     |---|---|---|---|
     | `NodeCtx`（结构 + 4 字段） | 私有 | `pub(super)` | `port.rs::build_graph_and_nodes` 需以结构字面量构造（字段级可见性必需） |
     | `WikiShared`（结构 + 17 字段） | 私有 | `pub(super)` | `port.rs::register_run` 需构造整结构 |
     | `WikiState`（结构 + 1 字段） | 私有 | `pub(super)` | `port.rs::register_run` 需构造 |
     | `type DagNodes` | 私有 | `pub(super)` | `port.rs::build_graph_and_nodes` / `drive_run` 签名使用 |
     | `WikiDriver` | 私有 | `pub(super)` | `port.rs::drive_run` 的 `run_dag::<.., WikiDriver>` 泛型实参 |
     | `AuditSink` / `AuditSink::record_node` / `WikiShared::sink` | 私有 | `pub(super)` | `pub(super) fn sink()` 的返回类型（否则触发 `private_interfaces`）+ `port.rs::drive_run` 保险丝出口记账调用 |
     | `priority_rank` / `kind_wire` / `resource_wire` / `run_state_wire` / `derive_run_state` | 私有 | `pub(super)` | `port.rs` 使用（`resource_wire` 另被 `crates/repo-wiki/src/workflow/breaker.rs:40` 使用） |
     | `current_cpu_task_kind` / `record_error_code` | `pub(super)` = `pub(in crate)` | `pub(super)` = `pub(in crate::workflow)` | 唯一使用方 `handler.rs` 在 `crate::workflow` 内 ⇒ **收窄**，未扩大 |
     | `breaker_precheck` / `consume_retry_budget` / `record_node_observation` / `cancel_exit` / `run_one_attempt` / `dispatch_chunked` / `ChunkStep` / `run_cpu_chunked` / `run_chunk_via_bridge` / `run_cpu_via_bridge` / `RETRY_BUDGET_EXHAUSTED` / 两个 task-local | 私有 | **保持私有** | 拆分后只在 `driver.rs` 单文件内使用 |
     | `Registration` / `FreshRun` | 私有 | **保持私有**（`port.rs`） | 只在 `port.rs` 单文件内使用 |
   - **公开面零扩大证明**：拆分后 `pub`（crate 公开）声明全集 = `config.rs` 的 `pub struct WorkflowPortConfig` + 15 个 `pub` 字段 + `pub fn validate`，加 `port.rs` 的 `pub struct WikiWorkflowPort` + 9 个 `pub fn` / `pub async fn` 固有方法，加 `mod.rs` 原 9 条 `pub mod`；与拆分前 `mod.rs` 的 `pub` 清单**逐项对拍，项数与名字完全一致**，新增的只有入口的 2 条 `pub use`，且 `repo_wiki::workflow::{WorkflowPortConfig, WikiWorkflowPort}` 路径逐字不变。三个新模块以私有 `mod` 声明 ⇒ `scripts/l0_pubfn_freeze.txt` 与 pubfn 棘轮不受影响。
   - 代码证据：`crates/repo-wiki/src/workflow/driver.rs:24` / `:41` / `:61` / `:69` / `:80` / `:130` / `:135` / `:138` / `:897` / `:910` / `:960` / `:970` / `:976` / `:988`（`pub(super)` 项）；`:498` / `:512` / `:547` / `:565` / `:602` / `:632` / `:688` / `:719` / `:745` / `:795` / `:854`（**保持私有**的项）；`crates/repo-wiki/src/workflow/breaker.rs:40`（`use super::driver::resource_wire`）；`crates/repo-wiki/src/workflow/handler.rs:49`（`super::driver::record_error_code`）、`:307`（`super::driver::current_cpu_task_kind`）。

3. **DEC-L5-71（结构锁重指向 `gates.rs` + 注释行号同步 + 未拆登记）：两处测试耦合按「只改指向与注释、断言逐字保留」处理；`spec_registry.rs` / `spec_loader.rs` / `engine.rs` 本波次不拆。**
   - **① 源码结构锁重指向**（`crates/repo-wiki/tests/workflow_limiter_cancellation.rs`）：`limiter_wait_must_not_use_a_never_cancelled_token()` 的读取路径由 `src/workflow/mod.rs` 改为 **`src/workflow/gates.rs`**（limiter 代码现居地，`:111`）；断言语义 `!source.contains("acquire(CancellationToken::new())")` 与错误信息结构**逐字保留**，仅把错误信息里的文件路径同步改为 `gates.rs`（否则失败时指向的文件已不含 limiter 代码）。头注释中失效的行号引用同步更新为 `workflow/gates.rs:123-127` / `:124`（`limiter.acquire(cancel.clone())` 实际行）。
     **WHY 必须重指向而不是删除**：拆分前该锁读 `mod.rs`（已不含 limiter 代码）⇒ **恒真空转**；重指向后重新具备判别力（`gates.rs` 一旦引入永不取消令牌即红）。**WHY 不得复制源码副本**：在 tests/ 里重写一份 limiter 源码再断言，违反 ADR-226「被建模的必须是同一段生产代码」，锁的是副本不是生产。测试**未删除、未弱化**（2 passed）。
   - **② 注释行号引用**（`crates/repo-wiki/tests/workflow_index_rebuild.rs`）：`:13` 的 `crates/repo-wiki/src/workflow/handler.rs:113-147`（`into_registry` 实际位置，替换原 `handler.rs` 旧行号 152-186）；`:16` 的 `crates/repo-wiki/src/workflow/port.rs:280-349`（`build_graph_and_nodes` 实际位置，替换原 `workflow/mod.rs` 旧行号 309-338）。**只改注释，断言一行未动**（3 passed，与基线一致）。
   - **③ 未拆登记（Q-10 裁决「只拆两个」+ `engine.rs` 硬约束）**：
     - `crates/gsoe-evolution/src/spec_registry.rs`（86,976 B）/ `spec_loader.rs`（55,954 B）属 Q-10 可选项，本波次授权面只覆盖 `workflow/mod.rs` + `ci_gate.rs` 两个文件 ⇒ **只登记不执行**。
     - `crates/gsoe-evolution/src/engine.rs`（41,569 B）**不得拆**：`tests/e2e/r2_freeze_violation_e2e.rs:70-82` 与 `:489-501` 对该文件做**字符串级断言**（`R2 冻结声明(ADR-042)` / `FormalVerifier 落地前无条件冻结` / `ADR-042` / `debug_assertions` + `r2_path` / `panic!` / `R2 冻结违反(ADR-042)`），拆分会改变这些断言所依赖的固定路径。与 ADR-363 DEC-L5-55 同理。
     - **后续波次的建议拆分边界（仅登记，未实施）**：`spec_registry.rs` 可沿「注册/谱系/持久化适配/单测」四分；`spec_loader.rs` 可沿「TOML 解析/校验/预算/单测」四分；`engine.rs` 若要拆，**必须先**把 `r2_freeze_violation_e2e.rs` 的两条 `engine.rs` 断言改为指向拆分后仍保留的入口文件，且该改动本身需重走 ADR-363 同款路径契约论证。
   - 代码证据：`crates/repo-wiki/tests/workflow_limiter_cancellation.rs:111`（读取路径 `src/workflow/gates.rs`）、`:116`（断言逐字保留）、`crates/repo-wiki/src/workflow/gates.rs:124`（`limiter.acquire(cancel.clone())`）、`crates/repo-wiki/tests/workflow_index_rebuild.rs:13` / `:16`（注释行号更新）、`crates/repo-wiki/src/workflow/handler.rs:113`（`into_registry`）、`crates/repo-wiki/src/workflow/port.rs:277`（`build_graph_and_nodes`）。

## 备选方案对比

- **把入口改成 `src/workflow/mod.rs` → 删掉 `mod.rs` 改用 `src/workflow/mod.rs` 的反面（即把 9 条 `pub mod` 也下沉到子目录并让 `workflow/` 成为唯一目录）**：否决。`mod.rs` 与 `workflow/*.rs` 并存是 Rust 2018+ 的合法形态；保留 `src/workflow/mod.rs` 让「模块 doc 居所」与既有路径不变，且与 ADR-363 的 `ci_gate.rs` 口径一致（两者同属 P6，口径不统一会让读者以为存在两套规则）。
- **连 `spec_registry.rs` / `spec_loader.rs` / `engine.rs` 一起拆**：否决。`engine.rs` 有 e2e 字符串级断言（见 DEC-L5-71 ③），另两者属 Q-10 可选项而本波次裁决为「只拆两个」；一并拆会同时放大路径契约风险与本波次授权面。
- **子模块用 `pub mod` 声明**：否决。会新增三条公开模块路径 `repo_wiki::workflow::{config,driver,port}`，属公开面扩大，违反「公开面零扩大」硬约束并可能触发 pubfn 棘轮。
- **为跨文件使用把 `NodeCtx` / `WikiShared` 等升级成 `pub(crate)`**：否决。`pub(super)` 在 `driver.rs` 内解析为 `pub(in crate::workflow)`，已足够覆盖 `port.rs` / `breaker.rs` / `handler.rs` 三个使用方；`pub(crate)` 会把「工作流内部状态」额外暴露给 crate 内任意代码，属无收益的可见性放宽。
- **把 `Registration` / `FreshRun` 放进 `driver.rs`**：否决。二者只被 `port.rs` 的 `register_run` / `submit` 使用，放进 `driver.rs` 反而要把它们升级成 `pub(super)`（可见性放宽）才能被 `port.rs` 访问。
- **删除 `workflow_limiter_cancellation.rs` 的结构锁（因为它读的路径已失效）**：否决。拆分前该锁恒真空转，但删除等于**永久放弃**「limiter 不得使用永不取消令牌」这条既有约束；重指向才是恢复判别力的正确处置。
- **在 tests/ 里复制一份 limiter 源码再断言（不改读取路径）**：否决。违反 ADR-226「被建模的必须是同一段生产代码」——锁住的是副本不是生产。
- **顺手重构（改名 / 合并函数 / 调整注释措辞 / 重排字段）**：否决。本项是纯移动，任何逻辑或命名变更都会让「零语义变更」无法被 `git diff` 机械证明。
- **把 `workflow` 整体拆到新 crate**：否决。违反「不新增 crate」，且会把 L5 内部类型提升为跨 crate 公开面。
- **修复 `cargo doc` 新增的 2 条 `unresolved link` warning（改注释文本或为文档链接额外提可见性）**：否决。两者均超出「纯移动 + 原有注释原样搬走 + 不得加 `#[allow]`」的授权范围；已如实登记（见风险节）。

## 后果

- **正向**：`workflow/mod.rs` 从 86,261 B 单文件变为 2,080 B 入口 + 3 个职责单一的子模块；配置面 / 领域驱动与节点执行面 / 端口面三者边界清晰；既有公开路径与全部测试零变化。
- **负向**：跨文件后出现 `pub(super)` 可见性标注（原本同文件内天然可见），读者需理解「子模块私有 + 入口 re-export」的两层结构；`cargo doc` 新增 2 条 `unresolved link` warning（见风险节）。
- **口径提示**：本 ADR **不登记**任何易漂计数（crate 数 / 事件数 / 测试总数以权威源现取为准）。文件字节数（86,261 → 2,080 / 9,815 / 46,797 / 29,048）是**本次决策所依据的磁盘实况**。
- **无 NexusEvent 变体变更、无性能阈值变更、无 crate 数变更、无 schema 变更、无 `Cargo.toml` 变更、无 feature flag 变更、无 L0 变更、无 `nexus-compute` 变更。**

## 风险

- **结构锁路径漂移风险（已规避）**：`workflow_limiter_cancellation.rs` 已重指向 `gates.rs`；若后续波次再次移动 limiter 代码，该锁会立刻红 —— 这是**期望行为**（fail-closed）。
- **公开面漂移风险（已规避）**：私有 `mod` + 入口 `pub use` 使公开路径集合与拆分前逐字相同；任何把子模块改成 `pub mod` 的后续改动都会扩大公开面并被 pubfn 棘轮捕获。
- **可见性误升级风险（已规避）**：本次仅出现 `pub(super)`，无一处 `pub` / `pub(crate)`；`current_cpu_task_kind` / `record_error_code` 的作用域由 `pub(in crate)` **收窄**为 `pub(in crate::workflow)`。
- **`cargo doc` 新增 2 条 `unresolved link` warning（已登记，未改）**：`crates/repo-wiki/src/workflow/config.rs:78` 的 `[`run_cpu_via_bridge`]` 与 `:84` 的 `[`ChunkedCpuTask`]` 由「同模块内可解析」变为「跨模块不可解析」。修复需改注释文本或为文档链接额外提可见性/加导入，两者均超出授权范围。`cargo doc -p repo-wiki --no-deps` rc 仍为 **0**，且全仓无门禁执行 `cargo doc`（已检索 `.github/workflows/*` 与 `scripts/*`，零命中）。
- **既有红不加剧**：本项未修任何前序既有红（`audit_fnlen.py --check` 全仓 rc=1 的 3 条全在 `chimera-cli`、G-78 / G-105 / G-33 既有红），本任务净影响 0。

## 验证

| 命令 | rc | 结果 |
|---|---:|---|
| `cargo check -p repo-wiki --all-targets` | 0 | 通过 |
| `cargo test -p repo-wiki --no-fail-fast --jobs 2`（6.1 收口时点） | 0 | **47 target / 465 passed / 0 failed / 8 ignored**（与拆分前基线逐字相同） |
| `cargo test -p repo-wiki --no-fail-fast --jobs 2`（8.1 后终值） | 0 | **48 target / 501 passed / 0 failed / 8 ignored** |
| `cargo test -p chimera-cli --test l5_config_mapping_contract --test wiki_ingest_e2e --test wiki_skills_e2e --test l5_workflow_e2e --no-fail-fast` | 0 | **23 passed / 0 failed**（12 + 4 + 5 + 2） |
| `cargo check --workspace --jobs 2` | 0 | 通过 |
| `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning**（多余 `use` 全部删除，**未加任何 `#[allow]`**） |
| `cargo fmt -p repo-wiki -- --check` | 0 | 通过 |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines` |
| `cargo doc -p repo-wiki --no-deps` | 0 | 生成成功（13 条 warning 中 2 条由本次拆分新增，见风险节） |
| `cargo test -p repo-wiki --test workflow_limiter_cancellation --test workflow_index_rebuild` | 0 | **2 + 3 = 5 passed / 0 failed**（结构锁重指向后仍绿；断言语义逐字未变） |

**改动前基线复现（同一工作树、拆分前）**：`cargo test -p repo-wiki --no-fail-fast --jobs 2` = 47 target / 465 passed / 0 failed / 8 ignored；`cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` rc=0；`cargo fmt -p repo-wiki -- --check` rc=0；`audit_fnlen.py` = `Total: 0`；`l5_config_mapping_contract` = 12 passed。

**机械对拍证据**：`git diff --stat` 显示纯移动 + re-export；`pub`（crate 公开）声明集合与拆分前**项数与名字完全一致、零增减**；`workflow_limiter_cancellation.rs` 的断言字符串 `!source.contains("acquire(CancellationToken::new())")` 逐字未改。

## 回滚

- **代码**：`git revert` 即可 —— 纯移动 + 可见性调整 + `use`/`pub use` 调整，无运行时影响。回滚后 `src/workflow/{config,driver,port}.rs` 三个文件消失，`src/workflow/mod.rs` 回到 86,261 B 单文件。
- **结构锁读取路径**：`crates/repo-wiki/tests/workflow_limiter_cancellation.rs:111` 须同步改回 `src/workflow/mod.rs`；**断言字符串不得改**。
- **注释行号引用**：`crates/repo-wiki/tests/workflow_index_rebuild.rs:13` / `:16` 须同步回 `crates/repo-wiki/src/workflow/handler.rs` 旧行号 152-186 / `crates/repo-wiki/src/workflow/mod.rs` 旧行号 309-338（仅注释，不影响断言）。
- **文档**：revert `docs/architecture/adr_index.md` 的 ADR-366 行、`CHANGELOG.md` 的 P6 条目、`docs/reports/l5-followup-progress.md` 的 W-V7 P6 6.1 节。
- **无台账需同步回滚**：本项未改 `scripts/*` 任何基线文件（`l0_pubfn_freeze.txt` / `dep_edge_freeze.txt` / `crate_reachability_freeze.txt` / `doc_count_freeze.txt` 全部零改动）。

### 回滚触发条件（2026-12-11 追加）

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定，禁止「视情况」这类空泛表述）：

1. `cargo test -p repo-wiki --no-fail-fast` 出现**新增** failed（与回滚前基线逐 target 对比，新增数 > 0）。
2. `cargo test -p repo-wiki --test workflow_limiter_cancellation --no-fail-fast` 退出码 ≠ 0（结构锁断言 `!source.contains("acquire(CancellationToken::new())")` 破）。
3. `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` 输出由 `Total: 0 functions > 200 lines` 变为 `Total: N`（N > 0）。
4. `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` 退出码 ≠ 0（拆分后出现 ≥1 条新 warning）。
5. `py scripts/check_lint_ratchet.py`（G-82）退出码由 0 变 1。
6. `cargo check -p chimera-cli --all-targets` 退出码 ≠ 0 且红因落在 `repo_wiki::workflow::` 公开路径（`repo_wiki::workflow::*` 公开路径不再保持不变）。

## 附：代码证据锚点漂移注（W-V8 H11，2026-12-13）

> **追加口径**：本小节由 W-V8 波次「`driver.rs` 行号锚点漂移处置」于 2026-12-13 **在文件末尾追加**；本 ADR 的**任何既有段落、表格、决策键与验证记录均未修改、未删除、未重排**。本节只登记正文所引 `crates/repo-wiki/src/workflow/driver.rs` 行号锚点的现势位置与漂移来源，**不改写正文里的锚点文字**。
>
> **取证口径**：现势 = 实读工作树 `crates/repo-wiki/src/workflow/driver.rs`（2026-12-13 现取：1,331 行 / 57,709 B / LF）；「拆分前」= `tmp/wv8_h11_driver_BEFORE.rs`（H11 拆分前工作树快照，1,178 行）；另参照 `git show HEAD:crates/repo-wiki/src/workflow/driver.rs`（`cd95734d`，1,132 行）。
>
> **漂移来源判定**：**H11 拆分** = 该锚点在 H11 之前逐字指向所声明内容、位移由 H11 拆分造成；**拆分前已陈旧** = 该锚点在 H11 之前的快照里已不指向所声明内容，且所指内容在 H11 前后行号未变；**两者兼有** = 拆分前已陈旧，且所指内容亦被 H11 位移。

| 原锚点 | 原指向内容 | 现势行号 | 漂移来源 | 现势证据片段 |
|---|---|---|---|---|
| `driver.rs:69`（DEC-L5-69 代码证据） | `NodeCtx` | `:71` | 拆分前已陈旧（拆分前亦为 `:71`；HEAD `:69`） | `71` = `pub(super) struct NodeCtx {` |
| `driver.rs:80`（DEC-L5-69） | `WikiShared` | `:82` | 拆分前已陈旧（拆分前亦为 `:82`；HEAD `:80`） | `82` = `pub(super) struct WikiShared {` |
| `driver.rs:130`（DEC-L5-69） | `WikiState` | `:132` | 拆分前已陈旧（拆分前亦为 `:132`；HEAD `:130`） | `132` = `pub(super) struct WikiState {` |
| `driver.rs:135`（DEC-L5-69） | `type DagNodes` | `:137` | 拆分前已陈旧（拆分前亦为 `:137`；HEAD `:135`） | `137` = `pub(super) type DagNodes = Vec<DagNode<NodeId, NodeCtx>>;` |
| `driver.rs:138`（DEC-L5-69） | `WikiDriver` | `:140` | 拆分前已陈旧（拆分前亦为 `:140`；HEAD `:138`） | `140` = `pub(super) struct WikiDriver;` |
| `driver.rs:897`（DEC-L5-69） | `AuditSink` | `:990` | 两者兼有（拆分前 `:1069`；HEAD `:1023`） | `990` = `pub(super) struct AuditSink {` |
| `driver.rs:910`（DEC-L5-69） | `record_node` | `:1003` | 两者兼有（拆分前 `:1082`；HEAD `:1036`） | `1003` = `pub(super) fn record_node(` |
| `driver.rs:943`（DEC-L5-69） | `impl WikiShared` | `:1036` | 两者兼有（拆分前 `:1115`；HEAD `:1069`） | `1036` = `impl WikiShared {` |
| `driver.rs:24`（DEC-L5-70 `pub(super)` 项） | `priority_rank` | `:26` | 拆分前已陈旧（拆分前亦为 `:26`；HEAD `:24`） | `26` = `pub(super) fn priority_rank(priority: TaskPriority) -> u8 {` |
| `driver.rs:41`（DEC-L5-70） | `current_cpu_task_kind` | `:43` | 拆分前已陈旧（拆分前亦为 `:43`；HEAD `:41`） | `43` = `pub(super) fn current_cpu_task_kind() -> TaskKind {` |
| `driver.rs:61`（DEC-L5-70） | `record_error_code` | `:63` | 拆分前已陈旧（拆分前亦为 `:63`；HEAD `:61`） | `63` = `pub(super) fn record_error_code(code: &'static str) {` |
| `driver.rs:960`（DEC-L5-70） | `pub(super)` 项，**原文未点名**；按本行锚点序列与 HEAD 逐项 −126 偏移对位 = `kind_wire` | `:1053` | 两者兼有（拆分前 `:1132`；HEAD `:1086`） | `1053` = `pub(super) fn kind_wire(kind: WorkflowKind) -> String {` |
| `driver.rs:970`（DEC-L5-70） | 同上对位 = `resource_wire` | `:1063` | 两者兼有（拆分前 `:1142`；HEAD `:1096`） | `1063` = `pub(super) fn resource_wire(class: ResourceClass) -> String {` |
| `driver.rs:976`（DEC-L5-70） | 同上对位 = `run_state_wire` | `:1069` | 两者兼有（拆分前 `:1148`；HEAD `:1102`） | `1069` = `pub(super) fn run_state_wire(state: WorkflowRunState) -> &'static str {` |
| `driver.rs:988`（DEC-L5-70） | 同上对位 = `derive_run_state` | `:1081` | 两者兼有（拆分前 `:1160`；HEAD `:1114`） | `1081` = `pub(super) fn derive_run_state(` |
| `driver.rs:498`（DEC-L5-70 保持私有项） | `RETRY_BUDGET_EXHAUSTED`（与 ADR-365 `:498` 同名同义） | `:369` | 两者兼有（拆分前 `:448`；HEAD `:447`） | `369` = `const RETRY_BUDGET_EXHAUSTED: &str = "retry budget exhausted";` |
| `driver.rs:512`（DEC-L5-70） | `breaker_precheck` | `:383` | 两者兼有（拆分前 `:462`；HEAD `:461`） | `383` = `fn breaker_precheck(` |
| `driver.rs:547`（DEC-L5-70） | `consume_retry_budget` | `:463` | 两者兼有（拆分前 `:542`；HEAD `:496`） | `463` = `fn consume_retry_budget(budget: &AtomicU32) -> bool {` |
| `driver.rs:565`（DEC-L5-70） | `record_node_observation` | `:481` | 两者兼有（拆分前 `:560`；HEAD `:514`） | `481` = `fn record_node_observation(` |
| `driver.rs:602`（DEC-L5-70） | `cancel_exit` | `:695` | 两者兼有（拆分前 `:774`；HEAD `:728`） | `695` = `fn cancel_exit(` |
| `driver.rs:632`（DEC-L5-70） | `run_one_attempt` | `:725` | 两者兼有（拆分前 `:804`；HEAD `:758`） | `725` = `async fn run_one_attempt(` |
| `driver.rs:688`（DEC-L5-70） | `dispatch_chunked` | `:781` | 两者兼有（拆分前 `:860`；HEAD `:814`） | `781` = `async fn dispatch_chunked(` |
| `driver.rs:719`（DEC-L5-70） | `ChunkStep` | `:812` | 两者兼有（拆分前 `:891`；HEAD `:845`） | `812` = `enum ChunkStep {` |
| `driver.rs:745`（DEC-L5-70） | `run_cpu_chunked` | `:838` | 两者兼有（拆分前 `:917`；HEAD `:871`） | `838` = `async fn run_cpu_chunked(` |
| `driver.rs:795`（DEC-L5-70） | `run_chunk_via_bridge` | `:888` | 两者兼有（拆分前 `:967`；HEAD `:921`） | `888` = `async fn run_chunk_via_bridge(` |
| `driver.rs:854`（DEC-L5-70） | 保持私有项，**原文未点名**；按 DEC-L5-70 清单余项与文件序对位 = `run_cpu_via_bridge` | `:947` | 两者兼有（拆分前 `:1026`；HEAD `:980`） | `947` = `async fn run_cpu_via_bridge(` |
| `workflow/driver.rs` **46,797 B**（DEC-L5-69 文件尺寸行，**非行号锚点**） | 拆分当时的 `driver.rs` 字节数 | 现势 **57,709 B**（1,331 行 / LF）；HEAD blob **50,227 B** | 文件尺寸声明与两处实测均不符（如实登记，未改写正文） | 现势 `crates/repo-wiki/src/workflow/driver.rs` = 57,709 B；`git cat-file -s HEAD:crates/repo-wiki/src/workflow/driver.rs` = 50,227 B |

**补充说明**：

- **原文未点名的 5 条**（`:960` / `:970` / `:976` / `:988` / `:854`）按**可核验的对位规则**定位、非猜测：① `:897` / `:910` / `:943` 三个**原文已点名**的锚点与 HEAD 恰为 **−126** 偏移（HEAD `1023` / `1036` / `1069`），同偏移下 `kind_wire` / `resource_wire` / `run_state_wire` / `derive_run_state` 的 HEAD 行 `1086` / `1096` / `1102` / `1114` 减 126 恰为 `960` / `970` / `976` / `988`；② 保持私有项的 11 个锚点中 10 个由 ADR-365 逐条点名，余项按 DEC-L5-70 清单与文件序唯一落为 `run_cpu_via_bridge`（`:854`）。
- 「拆分前已陈旧」的 8 条（`:24` / `:41` / `:61` / `:69` / `:80` / `:130` / `:135` / `:138`）所指内容在 H11 前后行号**未变**，其陈旧来自文件头部相对 HEAD 的 +2 行位移（HEAD 与 H11 前工作树之间）。
- 同名锚点亦镜像于 `docs/architecture/adr_index.md` 的 ADR-366 行；索引文件本次**未改**（处置口径见 `docs/reports/l5-followup-progress.md` 的 `## W-V8：P9 代码证据锚点漂移处置` 节）。
- 本节**不改变**本 ADR 任何决策（DEC-L5-69~71）与其验证记录；锚点现势仅供读者回读代码。
