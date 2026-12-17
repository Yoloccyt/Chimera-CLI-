# ADR-361：L5 错误分类契约——重试分类与稳定错误码落 L0、信封映射集中与审计错误码 additive 迁移（DEC-L5-42 ~ DEC-L5-46）

- 状态：Accepted
- 日期：2026-12-10
- 决策键：DEC-L5-42、DEC-L5-43、DEC-L5-44、DEC-L5-45、DEC-L5-46
- 关联：ADR-359（D-15 全变体显式分类无 catch-all、重建 fail-closed 判 `Permanent`；D-8/D-9 错误变体可达性标注）、ADR-354（L0 工作流契约与 `WorkflowError` 六变体「重试分类即错误分类」）、ADR-357（DEC-L5-17~21 观测接线与配置边界）、ADR-353（gsoe 状态库 `RevisionConflict` / `FutureSchema` 语义）、ADR-350（`WriteQueueFull` 有界写队列背压信号）、ADR-347（公开面三态与文档如实纪律）、ADR-033（L0 纯类型 + 受控纯逻辑）、ADR-222（L0 = L0-A 纯契约 + L0-B 核心基础面）、ADR-360（同波次 P1 配置面收敛，本 ADR 与其互不重叠）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（Task 3 / SubTask 3.1~3.4，spec §5.2.1 / §5.2.7 / §9.3）；进展报告 `docs/reports/l5-followup-progress.md`（W-V7：P2 可观测性接线 / W-V7：P3 错误分类统一）；契约测试 `crates/repo-wiki/tests/error_classification_contract.rs`、`crates/gsoe-evolution/tests/error_classification_contract.rs`、`crates/repo-wiki/tests/workflow_error_map_parity.rs`

## 背景

L5 波次（ADR-340~360）收口后，L5 的**错误面**在类型上仍是「每个调用点各自决定语义」：

- **分类信息在 L5→L0 边界丢失**。`repo-wiki` 在 `workflow/handler.rs` 里手写一张 `WikiError → WorkflowError` 映射表，`gsoe-evolution` 在 `workflow_adapter.rs` 里散落 `map_err` 闭包。两张表互不知情，调度器只能靠 `WorkflowError` 的**变体**反推语义；而「背压（应退避）」与「瞬态（可立即重试）」在 `WorkflowError` 里共用 `Transient` 一个变体 —— 分类在跨越 L5→L0 边界时被压扁。
- **无稳定聚合键**。审计只存 `error`（`Display` 文案），遥测只有 `nodes_finished`（`kind` × `state`）。文案会随排障需要改写，改写即让历史告警面板断链；`nodes_finished` 回答不了「哪一类故障在涨」。
- **旧实现用通配臂兜底**。`workflow/handler.rs` 的旧映射以 `other => WorkflowError::Transient(...)` 收尾，把 `TemporalStateRegression` / `Json1Unavailable` / `CorruptEntry` / `IdempotencyConflict` 这类**确定性失败**判成可重试，重试策略于是反复重放必然失败的请求（ADR-359 D-15 已判该兜底为缺陷）。
- **规模事实与任务书不符（磁盘纠漂）**：任务书写 `WikiError` 21 变体 / `GsoeError` 12 变体，**磁盘实为 24 / 13**（`crates/repo-wiki/src/error.rs:12` / `crates/gsoe-evolution/src/error.rs:10`）；另有一个此前未被任何契约覆盖的 `GsoeStateError`（4 变体，`crates/gsoe-evolution/src/state/store.rs:80`）。分类表按磁盘实况建，不按任务书。

**P3 的强制约束是「零行为变更」**：本波次只允许把散落映射**搬运**到集中入口，不允许改变任何可观察语义。因此分类基线**不得由实施者重新设计**，必须以改动前已存在的信封与既有测试为权威（见 DEC-L5-44）。

## 决策

1. **DEC-L5-42（分类落 L0）：新增 `crates/nexus-contracts/src/spec/l5_error.rs`，承载 `RetryClass` 五分类 + `ClassifiedError` trait；不加 `lib.rs` 根 re-export。**
   `RetryClass` = `Transient` / `Permanent` / `Backpressure` / `Cancelled` / `Deadline` 五变体（封闭枚举）；`ClassifiedError` 声明 `retry_class(&self) -> RetryClass` 与 `error_code(&self) -> &'static str`；`RetryClass::to_workflow_message(self, detail)` 提供「分类 → `WorkflowError` 信封」的集中映射。
   - 代码证据：`crates/nexus-contracts/src/spec/l5_error.rs:32`（`pub enum RetryClass`）、`:46`（`pub trait ClassifiedError`）、`:48`（`retry_class`）、`:51`（`error_code`）、`:57`（`to_workflow_message`）；`crates/nexus-contracts/src/spec/mod.rs:16`（`pub mod l5_error;`）。
   - **L0 纯度自证**：新文件只 `use serde::{Deserialize, Serialize}` + `std::error::Error`，**零 Tokio / 零 IO / 零运行时 / 零共享可变状态**，`crates/nexus-contracts/Cargo.toml` 未改动（无 tokio 依赖）。满足 ADR-033「纯类型 + 受控纯逻辑」与 ADR-222 的 L0-A 定位。
   - **WHY 落 L0 而非 L5 内部**：两个 L5 crate（`repo-wiki` / `gsoe-evolution`）都要实现同一契约，若各自定义则跨 crate 统一性归零，而「调度器该不该重试」是**调度面**的判据、属 L0 工作流契约的语义域（ADR-354 已判 `WorkflowError` 六变体「重试分类即错误分类」）。L5 内部 trait 的退化路径（spec A-02）只保留为被拒时的兜底，未采用。
   - **WHY 不加 `lib.rs` 根 re-export**：G-107 root-surface 是 **only-decrease 棘轮**，新增根导出即净增公开面。消费方一律走 `nexus_contracts::spec::l5_error::{ClassifiedError, RetryClass}` 模块路径（已在 `error.rs` / `error_map.rs` / 三份契约测试中统一）。

2. **DEC-L5-43（两个面分工）：`retry_class()` = 调度重试建议；`workflow/error_map.rs` = 信封映射唯一真值源。二者不可互相替代。**

   | 面 | 宿主 | 回答的问题 | 唯一真值源 |
   |---|---|---|---|
   | 调度重试建议 | `WikiError::retry_class()`（`crates/repo-wiki/src/error.rs:268`） | 调度器该不该重试、该不该退避 | `ClassifiedError` impl |
   | 信封映射 | `wiki_error_to_workflow`（`crates/repo-wiki/src/workflow/error_map.rs:64`） | 跨 L5→L0 边界时 `WorkflowError` 落哪个**变体**、带什么 payload | **该函数** |

   - **WHY 不统一走 `RetryClass::to_workflow_message`**：`RetryClass` 只有五个分类，**在类型上就无法产出 `WorkflowError::InvalidInput`**（`crates/nexus-contracts/src/spec/workflow_contract.rs:345`），而 `InvalidInput` / `SearchInputTooLong` / `SearchLimitExceeded` / `EmbeddingDimensionMismatch` 四个变体的既有信封正是 `InvalidInput`。统一派发会把「提交方输入缺陷」降格成 `Permanent`，丢掉 L10/编排层对「调用方错误 vs 系统故障」的区分能力 —— 属**可观察语义变更**，超出本波次授权面。故 `error_map.rs` **逐变体保留旧信封**，只在旧信封与 `retry_class()` 派发结果的**变体类别本来就一致**时，才经 `to_workflow_message` 集中映射（文案规范化允许）。
   - 代码证据（`error_map.rs` 模块头的分工表与 WHY 段）：`crates/repo-wiki/src/workflow/error_map.rs:9`（分工表）、`:20`（WHY 不统一走 `to_workflow_message`）、`:29`（零行为变更承诺）、`:42`（WHY 无通配臂）；`gsoe` 侧同构的两个集中入口 `crates/gsoe-evolution/src/workflow_adapter.rs:75`（`materialize_error_to_workflow`）与 `:90`（`ci_execute_error_to_workflow`）。
   - **`CiGateError` 不在契约实现面**：`gsoe` 侧两个集中入口的入参是 `CiGateError`（非 `GsoeError`/`GsoeStateError`），其分类**不**经 `retry_class()` 派生，理由同上（`to_workflow_message` 无法产出 `InvalidInput`）。本波次契约实现面为 `WikiError` / `GsoeError` / `GsoeStateError` 三个。

3. **DEC-L5-44（分类基线以既有 doc/测试为权威）：分类不得与改动前的既有信封互斥；`error_code()` 必须是逐变体 `&'static str` 字面量。**
   本实现是**事后**收敛的分类面：改动前 `workflow/handler.rs` 的私有映射已把每个变体钉死在一个 `WorkflowError` 信封上，并有既有测试断言。分类若与既有信封互斥，等于在没有 ADR 的情况下单方面改动 L5→L0 的可观察语义。
   - **`HnswRebuildExhausted` → `Permanent`**：变体 doc（`crates/repo-wiki/src/error.rs:57`）明写「有界重试耗尽且索引从未成功构建」；`crates/repo-wiki/src/error.rs:235` 的 impl doc 进一步写明「内部 `MAX_REBUILD_ATTEMPTS` 有界重试已耗尽，外层再退避重试只是重放必然失败的重建（应等写入静默后重新提交运行）」；`workflow/handler.rs` 的既有测试断言其信封为 `WorkflowError::Permanent`（「重建 fail-closed 是闸门拒绝，不是背压」，`crates/repo-wiki/src/workflow/handler.rs:762`），确定性失败循环的 `Permanent` 断言在 `:749`。判 `Transient` 会让 `RetryPolicy` 反复重放同一必然失败的重建。
   - **`DatabaseError`（全部，含忙/锁）/ `VectorIndexError` / `IoError` / `EventBusError` → `Transient`**：改动前映射对这四个变体**无条件**走 `WorkflowError::Transient`，因此**不**按 `is_sqlite_busy` 分流 —— 分流会把非忙/锁的 SQLite 失败从改动前的 `Transient` 翻成 `Permanent`，属语义变更。`is_sqlite_busy`（`crates/repo-wiki/src/error.rs:217`，按类型化 `rusqlite::ErrorCode::DatabaseBusy | DatabaseLocked` 判定、覆盖扩展码）**保留但标注 `#[allow(dead_code)]`**：它是「按类型化 ErrorCode 判定」的唯一实现，删除或改成比较 5/6 魔数都会丢掉扩展码覆盖，留待独立 ADR 下恢复分流时复用。
   - **`WriteQueueFull` → `Backpressure`**：有界写队列满而写线程**仍在消费**，是显式背压信号；与 `WriteChannelClosed`（写线程已退出 = 终态）必须分开，否则调用方会把终态当成可退避重试。
   - **`BlockingJoinError` → `Transient`**：`spawn_blocking` 任务被取消或 panic 属执行面抖动；**`WorkflowStorage` → `Transient`**：审计库打开/迁移/落盘抖动，与条目库归因独立。
   - **`GsoeError`（13 变体）只有 `CiGateExecutionFailed` → `Transient`**：其余每一个变体都是**裁决结果**而非执行面故障（熔断永久跳闸 / 绑定校验失败 / 形式化门否决 / 参数越界），对同一候选重放必然得到同一结论（`crates/gsoe-evolution/src/error.rs:171`）。**`GsoeStateError`（4 变体）**：`Unavailable` / `RevisionConflict` → `Transient`（并发与存储抖动），`BudgetExceeded` / `FutureSchema` → `Permanent`（确定性拒绝 + 绝不静默截断谱系 / 旧二进制不打开新文件是回滚安全设计，`crates/gsoe-evolution/src/state/store.rs:136`）。
   - **`error_code()` 逐变体字面量，零 `format!`**：格式 `"<domain>.<variant_snake_case>"`（`wiki.*` / `gsoe.*` / `gsoe_state.*`）。用 `format!` 动态生成会让码随文案演进漂移、历史面板静默断链；`&'static str` 在编译期固定。跨变体唯一性由契约测试断言（`crates/repo-wiki/tests/error_classification_contract.rs:27`、`crates/gsoe-evolution/tests/error_classification_contract.rs:22`）。
   - **零构造点变体保留分类、不删变体**：`IoError` / `EventBusError` 等零生产构造点变体保留分类但**不删** —— 删除属破坏性 API 变更，须独立 ADR（ADR-347 三态纪律）。

4. **DEC-L5-45（零行为变更证明）：新增「新旧映射对照表」测试，旧实现以逐字副本作 oracle。**
   `crates/repo-wiki/tests/workflow_error_map_parity.rs` 三重锁：① `legacy_wiki_workflow_error`（`:28`）是改动前实现的**逐字副本**（oracle）—— 期望值是「我以为的旧行为」，副本才是「真正的旧行为」，两者对拍才能证明搬运没有夹带语义变更；② `expected_tag`（`:61`）是**无通配臂** `match`，新增变体即编译失败，强制补对照行；③ 26 条样本（`:161`）逐条断言「变体类别相等」且「payload 逐字相等」。
   - **唯一文案豁免**：`WriteQueueFull` 走 `RetryClass::Backpressure`，经 `to_workflow_message` 后仍落 `Transient` **变体**（类别不变），仅在文案前加 `backpressure: ` 前缀以便与真瞬态区分；比对前统一剥离该前缀，另有专测断言「该前缀只允许出现在 `WriteQueueFull`」。
   - **夹具噪声归一**：`BlockingJoinError` 的 `JoinError` Display 含 runtime 递增分配的 `task <id>`，旧/新两侧各自构造样本必然拿到不同 id，属夹具噪声而非语义变更；只对这一行归一 task id，不削弱其余变体的逐字比对。
   - gsoe 侧同构：`centralized_ci_gate_error_map_matches_legacy`（`crates/gsoe-evolution/src/workflow_adapter.rs:468`）以旧闭包副本对拍两个集中入口（6 变体 × 两面）。

5. **DEC-L5-46（审计错误码 additive 迁移 + task-local 传播链 + L0 台账登记）。**
   - **审计列 additive**：`NodeRecord` 增 `error_code: Option<String>`（`crates/repo-wiki/src/workflow/audit.rs:97`；用 `String` 而非 `&'static str`，因该字段要落盘并可反序列化，`'static` 借用会把它绑死在写入线程的栈帧生命周期上）；`WORKFLOW_MIGRATIONS` **追加** v2 `workflow-node-audit-error-code-v2`（`crates/repo-wiki/src/schema_migration.rs:333` / `:340`），迁移体 `migrate_workflow_v2`（`:362`）以 `has_column` 条件 DDL 执行 `ALTER TABLE workflow_node_audit ADD COLUMN error_code TEXT`（`:364`）；`workflow_schema_version` **1→2**。
     **WHY additive 而非重建表**：`workflow_node_audit` 是 **append-only 审计面**，历史行是已发生的运行事实，任何 `DROP`/`RENAME`/改类型都会让「旧运行为什么失败」这一审计能力在升级瞬间归零。SQLite 的 `ALTER TABLE ... ADD COLUMN` 是纯元数据操作（O(1)、不重写数据页），既有行的新列一律 `NULL` —— 正好表达「该行产生时还没有稳定错误码」，无需回填、不需要影子表 + 数据搬迁。**WHY 条件 DDL**：与 `migrate_v2`（entries 补 `temporal_meta`）同款，迁移幂等语义不依赖「版本号一定落后」这一前提（库被更高版本二进制写过又回滚、或手工补列后，重复 `ADD COLUMN` 会以 `duplicate column name` 让整批迁移回滚）。**读路径兼容**：新列可空，读取侧一律按 `Option<String>` 取值，旧行读出 `None`。
   - **传播链走 task-local 旁路**：新增 `NODE_ERROR_CODE: Arc<Mutex<Option<&'static str>>>`（`crates/repo-wiki/src/workflow/mod.rs:444`）+ `record_error_code()`（`:468`）；handler 侧 `record_and_map(e)`（`crates/repo-wiki/src/workflow/handler.rs:48`）**先记码、再原样委托** `wiki_error_to_workflow(e)`；`execute` 在节点 future scope **外** `.take()` 读回（`crates/repo-wiki/src/workflow/mod.rs:662`）。
     **WHY 必须走旁路**：L0 `WorkflowTask` 的返回类型固定为 `Result<WorkflowOutput, WorkflowError>`，信封**不携带**稳定码；`error_map.rs` 受零行为变更承诺约束（parity 逐变体对拍 payload），不允许把码塞进 payload；`WorkflowContext` 同为 L0 契约，没有本层可用的槽位。于是码只能在 handler 侧 `WikiError` 仍存活的那一刻登记。载体复用既有 `NODE_CPU_TASK_KIND` 先例；**每跳新建槽**（`:621`）防重试环串码；用 `try_with` 而非 `with` ⇒ rayon 线程 / 直接单测等无作用域场景**静默降级为「无码」而非 panic**；非 `WikiError` 归因（取消/超时/内核终止/保险丝出口/未派发节点 `blocked()`）一律 `None`，**不伪造码**（`crates/repo-wiki/src/workflow/mod.rs:805`）。
   - **遥测按码分桶**：`node_errors_by_code: Family<[(String, String); 1], Counter>`（标签 `error_code`，`crates/repo-wiki/src/workflow/telemetry.rs:35`）+ `record_node_error_code()`（`:110`）；注册名 `wiki_workflow_node_errors_by_code`（`:58`，**注册名口径，不带 `_total`** —— Counter 编码时自动追加），并同步进 `L5_METRIC_NAMES`（`crates/repo-wiki/src/metrics/registry.rs:81`）。**WHY 单列一簇而非并进 `nodes_finished`**：`nodes_finished` 的标签是「哪类节点、哪个终态」，回答不了「哪一类故障在涨」；仅在有码时打点，避免造出 `unknown` 这类既非稳定码又无诊断价值的标签值。
   - **L0 台账登记（只增本次引入条目，既有行零修改零删除、脚本判定逻辑零改动）**：`scripts/l0_pubfn_freeze.txt` +1 行 `spec/l5_error::to_workflow_message`；`scripts/l0_extensibility_class_freeze.txt` +1 行 `ENUM | type=spec/l5_error::RetryClass | class=closed` + CLAIM 头刷新 `types=297→298`（该行现为 `types=298 listed=298 open=67 closed=231`）。**WHY `class=closed`**：新增分类会破坏 L5 错误实现与调度策略的穷尽 match，且 `error_map.rs` 的信封映射逐变体钉死，不允许静默扩档。

## 备选方案

- **把稳定码塞进 `WorkflowError` payload（如 `Transient(detail)` 里拼 `code=…`）**：否决。① `error_map.rs` 受零行为变更承诺约束、parity 逐变体对拍 payload，塞码即让对照表恒红，等于用「可观察语义变更」换一条本可走旁路的通道；② payload 是给人看的 `Display` 文案，塞入机器码后 L10/编排层的错误呈现与既有日志解析全部受影响；③ `WorkflowError` 是 L0 契约，改它的 payload 语义属跨层契约变更，超出本波次授权面。改为 task-local 旁路（DEC-L5-46）后，信封面一个字节未改。
- **让 `error_map.rs` 直接用 `retry_class()` 派发（统一走 `to_workflow_message`）**：否决。`RetryClass` 五分类在类型上无法产出 `WorkflowError::InvalidInput`，而四个变体的既有信封正是 `InvalidInput`；统一派发会把「提交方输入缺陷」降格成 `Permanent`，属可观察语义变更。
- **分类基线按实施者直觉重新设计（如 `DatabaseError` 按忙/锁分流、`HnswRebuildExhausted` 判 `Transient`）**：否决。这正是本波次**最初**的基线，且已被证为**臆断** —— 它与既有信封在 7 组变体上互斥。分类若与既有信封互斥，等于在没有 ADR 的情况下单方面改动 L5→L0 的可观察语义。改为以既有 doc/测试为权威（DEC-L5-44）。
- **把 `ClassifiedError` 定义在 L5 内部（`repo_wiki::error::RetryClass`）**：否决（spec A-02 的退化路径）。两个 L5 crate 各自定义则跨 crate 统一性归零，而「调度器该不该重试」属调度面判据、语义域在 L0 工作流契约。
- **在 `nexus-contracts` `lib.rs` 加根 re-export（`pub use spec::l5_error::*;`）**：否决。G-107 root-surface 是 only-decrease 棘轮，新增根导出即净增公开面。
- **审计表重建（`DROP` + `CREATE` 带 `error_code`）或 `RENAME` + 影子表搬迁**：否决。append-only 审计面的历史行是已发生的运行事实，重建会让「旧运行为什么失败」在升级瞬间归零；`ALTER TABLE ADD COLUMN` 是纯元数据操作且旧行 `NULL` 语义正好。
- **回填旧行 `error_code`（用 `error` 文案反推）**：否决。旧行的 `error` 是 `Display` 文案、并非稳定码，反推等于伪造审计事实；`NULL` 正好表达「该行产生时还没有稳定错误码」。
- **新增 `WorkflowError` 变体承载稳定码（如 `WorkflowError::Classified { code, detail }`）**：否决。`WorkflowError` 是 L0 六变体封闭契约（ADR-354），新增变体会让全仓所有穷尽 match 编译失败，属跨层破坏性变更；且它解决的是「信封」问题，而本波次要的是「不改信封也能拿到码」。
- **错误码用 `format!` 动态生成（如 `format!("wiki.{}", variant_name)`）**：否决。码会随文案/变体名演进漂移，历史告警面板静默断链；逐变体 `&'static str` 字面量在编译期固定。
- **删掉零构造点的 `IoError` / `EventBusError` 变体（既然分类表已覆盖）**：否决。删除属破坏性 API 变更，须独立 ADR（ADR-347 三态纪律）；本波次只**保留分类**。
- **把 `is_sqlite_busy` 删掉或改成比较魔数 5/6**：否决。libsqlite3-sys 的 `Error::new(result_code)` 先做 `result_code & 0xff` 再映射枚举，故**扩展码**（`SQLITE_BUSY_SNAPSHOT` / `SQLITE_LOCKED_SHAREDCACHE`）也落进 `DatabaseBusy` / `DatabaseLocked`；比魔数会漏掉整族扩展码。保留 + `#[allow(dead_code)]` 标注。

## 迁移与回滚

- **L0 面（加性）**：新增 `crates/nexus-contracts/src/spec/l5_error.rs` + `spec/mod.rs` 加一行 `pub mod l5_error;`；**无 `Cargo.toml` 变更、无新依赖、无新 crate**。回滚：删该文件 + revert `mod.rs` 一行。
- **错误面（零行为变更）**：三个 `impl ClassifiedError` 是**纯新增 trait 实现**（不改动任何既有变体/签名/Display）；`error_map.rs` 是把 `handler.rs` 的私有函数**搬运**为集中入口，`handler.rs` 4 处 `map_err` 改调它；gsoe 侧两处散落 `map_err` 改为模块级函数。回滚：revert 这几处即回到散落形态，**`WorkflowError` 变体类别与 payload 逐字不变**（parity 测试即回滚安全性的机器证据）。
- **审计面（additive 迁移）**：`workflow_node_audit` 新增 `error_code TEXT`（可空）；`workflow_schema_version` **1→2**；v1 条目与既有 DDL **零改动**（`schema_migration.rs` 四条 G-41 DDL 指针 `:297` / `:301` / `:314` / `:328` 实测未位移）。**旧库无损升级**：`SqliteAuditWriter::open` 触发 v1→v2，旧行保留且 `error_code == None`，新行带稳定码且与文案列 `error` 并存。**旧二进制读新库**：SQLite 允许多余列，旧二进制按原列名 SELECT 不受影响；旧二进制不写该列 ⇒ 新列保持 `NULL`。
- **遥测面（加性）**：新增 `node_errors_by_code` Family 与注册名 `wiki_workflow_node_errors_by_code`；`L5_METRIC_NAMES` 同步 +1。既有 `wiki_workflow_*` 注册名零改动。
- **台账面**：`scripts/l0_pubfn_freeze.txt` / `scripts/l0_extensibility_class_freeze.txt` 各 +1 行（只增本次引入条目，既有行零修改零删除）。回滚时须同步删这两行，否则棘轮门会因「台账声明 > 代码实况」判红。
- **无破坏性 API 变更、无 NexusEvent 变体变更、无性能阈值变更、无 crate 数变更。**

### 回滚触发条件（2026-12-11 追加）

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定，禁止「视情况」这类空泛表述）：

1. `cargo test -p repo-wiki --test workflow_error_map_parity --no-fail-fast` 退出码 ≠ 0 —— 本 ADR 的**零行为变更承诺**被破坏（`WorkflowError` 变体类别或 payload 与改动前不再逐字等价）。
2. `cargo test -p repo-wiki --test error_classification_contract --no-fail-fast` 或 `cargo test -p gsoe-evolution --test error_classification_contract --no-fail-fast` 退出码 ≠ 0（分类 / 稳定码 / 穷举断言破）。
3. `cargo test -p repo-wiki --test l5_contract --no-fail-fast` 退出码 ≠ 0（分类—信封交叉一致性或例外集合完备性破）。
4. `py scripts/check_l0_surface.py`（G-99）`purity` 子模式退出码由 0 变 1（L0 新增文件不再零 Tokio / 零 IO）。
5. `py scripts/check_l0_pubfn_ratchet.py`（G-105）或 `py scripts/check_l0_extensibility_class_freeze.py`（G-115）条目数**超过回滚前基线**（台账声明 > 代码实况）。
6. `cargo test -p repo-wiki --test schema_migration_e2e --no-fail-fast` 退出码 ≠ 0（`error_code` additive 迁移或「旧二进制读新库」任一向破）。

## 后果

- **正向**：L5 错误面首次具备**跨 crate 统一的分类契约**与**跨版本可比的稳定聚合键**；调度器可据 `retry_class()` 区分「可退避重试 / 应立即终态 / 背压」，不再靠 `WorkflowError` 变体反推；审计与遥测按稳定码分桶，文案改写不再让历史面板断链；映射收敛为单一入口后，「哪些错误可重试」一眼可读，新增变体漏分类即编译失败。
- **负向**：分类面与信封面**并存**，读者必须理解二者分工（`retry_class()` 只是建议、`error_map.rs` 才是信封真值源），误用 `retry_class()` 反推信封会得到错误的 `InvalidInput` 归类；`error_code` 在旧审计行恒为 `NULL`，按码聚合的历史曲线在升级点有一段「无码」缺口（这是如实表达，不是缺陷）；`is_sqlite_busy` 保留为死代码（标注而非删除）。
- **口径提示**：本 ADR **不登记**任何易漂计数（crate 数 / 事件数 / 测试总数以权威源现取为准）。`WikiError` 24 变体 / `GsoeError` 13 变体 / `GsoeStateError` 4 变体是**本 ADR 决策所依据的磁盘实况**，与任务书所写 21/12 不符处已在背景节登记；后续新增变体必须同时补分类、码与对照行。
- **治理提示**：`CiGateError` 不在本契约实现面内（其分类不经 `retry_class()` 派生）；`check_contract_zero_consumers.py` 的 CLAIM 刷新**未执行**（其 `--write` 是整表重建，会删既有 STALE 行并新增非本次引入的零消费者 def，等于洗白预存违规），该门保持既有红、未恶化。

## 实施回执（2026-12-10 回填）

| 决策 | 实施偏差与证据 |
|---|---|
| DEC-L5-42（分类落 L0） | `crates/nexus-contracts/src/spec/l5_error.rs` 落地（`RetryClass` 五变体 + `ClassifiedError` + `to_workflow_message`），仅 `std::error` + serde，**零 Tokio/IO**，`Cargo.toml` 未动；`spec/mod.rs:16` 加 `pub mod l5_error;`，**刻意不加 lib.rs 根 re-export**（G-107 only-decrease 棘轮）。红因已取证：实现前 `error[E0599]: no method named error_code / retry_class` rc=101。 |
| DEC-L5-43（两个面分工） | 分工表与 WHY 写进 `error_map.rs` 模块头（`:9` / `:20` / `:29` / `:42`）；`handler.rs` 4 处 `map_err` 改调 `wiki_error_to_workflow`；gsoe 侧两处散落 `map_err` 改为模块级 `materialize_error_to_workflow` / `ci_execute_error_to_workflow`。 |
| DEC-L5-44（基线权威） | **裁决 A（分类基线纠错）**：最初给出的基线是**臆断**，与既有语义在 7 组变体上互斥；已按既有 doc/测试修正（`HnswRebuildExhausted`→Permanent、`DatabaseError` 全部→Transient、`WriteQueueFull`→Backpressure、其余 Permanent）。`is_sqlite_busy` 保留 + `#[allow(dead_code)]`。三个 impl 落地：`WikiError`（24 变体）/ `GsoeError`（13 变体）/ `GsoeStateError`（4 变体），`error_code()` 全部逐变体 `&'static str` 字面量、零 `format!`。 |
| DEC-L5-45（零行为变更） | 新增 `crates/repo-wiki/tests/workflow_error_map_parity.rs`（旧实现逐字副本 oracle + 无通配臂 `expected_tag` + 26 条样本）；gsoe 侧 `centralized_ci_gate_error_map_matches_legacy`（6 变体 × 两面）。 |
| DEC-L5-46（审计 + 台账） | `NodeRecord.error_code` + `WORKFLOW_MIGRATIONS` v2（`workflow_schema_version` 1→2）+ task-local `NODE_ERROR_CODE` 传播链 + `node_errors_by_code` 遥测；`error_map.rs` **一个字节未改**。**裁决 B（L0 台账）**：只新增本次引入条目 ⇒ **G-115 extensibility 由红转绿（rc 1→0，含 `--selftest`）**；G-105 pubfn-ratchet 由 7 违规回到变更前的 6（预存）。 |

**验证汇总（均已实跑）**：`cargo test -p repo-wiki --no-fail-fast` ⇒ rc=0，**39 target / 391 passed / 0 failed / 8 ignored**（改动后；冷重建基线复跑 **39 target / 387 passed / 0 failed / 8 ignored**，与清理前逐字一致，基线成立才动手）；`schema_migration_e2e` 9/0、`workflow_cancellation` 3/0、`workflow_dag_contract` 9/0、`workflow_error_map_parity` 4/0；`cargo test -p gsoe-evolution --no-fail-fast` ⇒ **16 target / 553 passed / 0 failed**（默认）/ **559 passed**（`--features r2_unfreeze`）；`cargo check --workspace` ⇒ rc=0；clippy 三 crate（含 `r2_unfreeze`）`-D warnings` ⇒ **0 warning**；`cargo fmt` ⇒ rc=0；L5 fnlen `Total: 0`；`py scripts/audit_fnlen.py --check` 的 NEW/GROWTH **与基线逐字一致**（本次文件零命中）。

**既有红登记（非本波次引入，未修、未恶化）**：`py scripts/audit_fnlen.py --check` ⇒ rc=1（`evolve.rs::execute|202`、`mod.rs::dispatch|242`、`composition.rs::build_with_sharding 230->260`）；`cargo test -p chimera-cli --lib` ⇒ 1 failed（`tool_plane::process::tests::cancellation_kills_process_tree_and_restores_sandbox_owner`，`crates/chimera-cli/src/tool_plane/process.rs:302`，Windows `taskkill` 对已退出 PID 返回 128 被误判失败）；G-78 `check_sqlite_blocking.py` ⇒ rc=1（9 GAP 全在 `chimera-cli` / `gsoe-evolution`，**repo-wiki 零命中**；G-77 `--selftest` 0）；G-105 pubfn-ratchet 6 条预存；`dep-surface`（nexus-compute 新增 futures/tokio-util 未登记）；`check_contract_consumers.py` 26 GAP + 16 STALE；`check_contract_zero_consumers.py` 13 violations（**CLAIM 刷新未执行**，理由见后果节）。

**未验证/待办**：`is_sqlite_busy` 的忙/锁分流恢复（须独立 ADR）；`CiGateError` 是否纳入契约实现面；零构造点变体 `IoError` / `EventBusError` 的删除裁决（破坏性 API 变更，须独立 ADR）；`check_contract_zero_consumers.py` 台账的整表重建口径（会洗白预存违规，须先裁决门口径）。
