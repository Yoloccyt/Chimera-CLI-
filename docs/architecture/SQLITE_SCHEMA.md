# SQLite 持久化 Schema 权威索引

> **定位**：本文件是仓库内 SQLite 落库面的**唯一索引**（表 → 归属 crate → DDL 位置 → 键/索引 → 用途）。
> **此前状态（2026-09-21 复证订正）**：全库 md 内确有 **2 处 DDL 复制**（`docs/architecture/AETHER_NEXUS_FULL_DOCUMENTATION.md` 与根目录 `Chimera_CLI_v3.4.0_omega_统一架构设计…权威版.md:1899`），但**没有任何一份"落库面索引"文档** —— 本文件补的是**索引**这一层，不是首次出现 DDL。
> 那 2 处的复证结论：v3.4 文档的 `experience_cards` 与代码**逐列一致**（保留，属可腐烂的复制，权威源仍是 `experience_card_storage.rs` 的 DDL）；FULL_DOCUMENTATION 的 `wiki_entries` 表**代码里不存在**（真实表是 `entries`），已就地加校正块。
> **反漂移原则**：列级定义**不在此复制**，一律给 DDL 的 `path:line`；改表结构只改代码，本文只登记"表的存在与归属"。
> **检索纪律警示**：本仓库 `*.md` 整体在 `.gitignore` 内，用遵守 gitignore 的搜索工具查 md 会得到**假的"零命中"**。查 md 一律用 `grep -r --include="*.md"`。
> **机器守护（2026-11-21 起）**：本文件 §1 各行的 `path:line` DDL 指针由 G-41（`scripts/check_doc_symbol_claims.py`）附带校验——每个指针必须落在现存文件的 `CREATE [VIRTUAL] TABLE` 行上；指针所指文件被删/搬移而未同步本文即门红（ADR-328 W-G G-5 扩展，selftest 含正负夹具）。

## 1. 表清单（生产建表点）

> **2026-11-21 全量重锚（ADR-328 W2-1/W2-2/W2-3 后）**：`warm_capabilities`/`cold_capabilities`（cmt 四层退场）与 `wal_entries`（scc WAL 面退场）三行删除；新增 `thread_handles`（ADR-294 面）与 `index_meta`（R11 W3b schema 版本面）两行；全部 DDL 指针按现取行号重锚。**同日二次重锚（W5-5/S5-6 行号位移）**：tree.rs 读池插入与 cmt 阻塞桥收敛使 DDL 行号整体位移（171→204 / 223→256 / 539→595 / 549→605 / 562→618），由 G-41 的 DDL 指针校验门捕获并按符号名重锚——门牙按设计生效。
> **三次重锚（2026-11-29 迁移框架落位，L5 W-V1 捕获）**：M-2/M-3 统一迁移框架（nexus-core `run_migrations`）使 repo-wiki 5 表与 session-store 3 表的 DDL 整体迁入各自 `src/schema_migration.rs`，旧 8 条 CREATE TABLE 指针 + 4 条索引指针失效；G-41 DDL 指针校验门捕获后按符号名重锚至迁移文件（entries:102 / wiki_write_receipts:169 / anchors:113 / entry_relations:124 / distilled_insights:137 / segments:84 / events:94 / index_meta:103）——门牙按设计生效。
> **五次补登记（2026-12-10，L5 W-V7 P3 / ADR-361）**：`workflow_node_audit` **新增列 `error_code TEXT`（可空）**，由 `WORKFLOW_MIGRATIONS` v2 以条件 DDL `ALTER TABLE ... ADD COLUMN` 追加，`workflow_schema_version` **1→2**。**新增列不产生新的 `CREATE TABLE` 建表点**，故本节表集合与磁盘的双向差集仍为空；本次只登记列与迁移版本，DDL 指针列保持指向 v1 建表行（v2 是 `ALTER TABLE`，非建表点）。
> **四次补登记（2026-12-03，L5 契约头对拍捕获）**：§1 双向差集自检（对 `crates/*/src` 抽 `CREATE [VIRTUAL] TABLE [IF NOT EXISTS] <name>`，排除 `tests/` 与 bench）发现**三个生产建表点此前未登记** —— repo-wiki 的 `schema_meta`（两个迁移集各建一次：`entries` 迁移集与工作流迁移集，故同名表在同一库内以 `IF NOT EXISTS` 幂等共存）、以及 gsoe-evolution `state.db` 的 `schema_meta` / `state` / `outbox` 三表（此前 §1 完全未收录 GSOE 状态库）。本次补登记并按符号名重锚指针（repo-wiki `schema_meta`:98 与 :297、gsoe `schema_meta`:96、`state`:102、`outbox`:110）。GSOE 三表的**生产消费面为 GATED** —— 仅 chimera-cli `r2_unfreeze` 组合根装配（`composition.rs` 的 `SqliteEvolutionStateStore::open` eager 打开、失败 fail-closed），默认构建零落库。

| 表 | crate（层） | DDL 证据 | 键 / 索引 | 用途 |
|----|------------|---------|-----------|------|
| `samples` | chimera-tui (L10) | `src/data/metrics_history.rs:132` | 复合 PK `(unix_ts, metric)` | TUI 指标历史时序 |
| `experience_cards` | cmt-tiering (L3) | `src/experience_card_storage.rs:204` | PK `card_id`；`node_id NOT NULL UNIQUE` | Ω₁₀-Card 经验卡片落盘面 |
| `token_evidence` | cmt-tiering (L3) | `src/experience_card_storage.rs:256` | PK `entry_id` | Token 证据（`payload BLOB`） |
| `session_turns` | mca-gateway (L10, **GATED**) | `src/session.rs:133` | 复合 PK `(session_id, turn_index)` | MCA 会话轮次；仅 `--features mca` 装配 |
| `thread_handles` | mca-gateway (L10, **GATED**) | `src/session.rs:140` | PK `session_id`（`provider` / `provider_thread_id` / `updated_at`） | provider 线程句柄续写面（ADR-292/294） |
| `procedural_memory` | mlc-engine (L2) | `src/l3_procedural.rs:94`（`:116` 同文第二处） | PK `pattern_key` | L3 程序性记忆；值列存 JSON 以免频繁 ALTER |
| `entries` | repo-wiki (L5) | `src/schema_migration.rs:102` | PK `entry_id` + `idx_entries_tags`(`:112`) + Current partial index(`:160`) + invalid temporal partial index(`:162`) | 知识条目主表；`schema_meta.entries_schema_version` 当前为 v4 |
| `wiki_write_receipts` | repo-wiki (L5) | `src/schema_migration.rs:169` | PK `idempotency_key`；entry_id/request_digest/created/changed/reason | 幂等 UPSERT 事务回执；同键不同请求显式冲突 |
| `anchors` | repo-wiki (L5) | `src/schema_migration.rs:113` | PK `anchor_id`（`idx_anchors_entity`/`idx_anchors_layer` `:122-123`） | 代码锚点 |
| `entry_relations` | repo-wiki (L5) | `src/schema_migration.rs:124` | PK `relation_id`（`idx_relations_source/target` `:135-136`） | 条目关系边 |
| `distilled_insights` | repo-wiki (L5) | `src/schema_migration.rs:137` | PK `insight_id` | 蒸馏洞察（保留零写入） |
| `schema_meta` | repo-wiki (L5) | `src/schema_migration.rs:98`（`:297` 同名第二处，工作流迁移集） | PK `key`（`value`） | Wiki 库版本面；`entries_schema_version` / `fts_version` / `workflow_schema_version` 三键并存（工作流键独立，见 §4） |
| `entries_fts` (虚拟表) | repo-wiki (L5) | `src/fts.rs:94`（trigram/unicode61 共用建表点）；名常量 `src/fts.rs:16` | FTS5 外部内容表 + schema/tokenizer/trigger/摘要校验 | CJK 全文检索；查询统一 Current 谓词（§3） |
| `workflow_runs` | repo-wiki (L5) | `src/schema_migration.rs:301` | PK `run_id`；state/started_at/finished_at + 五类节点计数 | 工作流运行状态面（x-23 Task 9）；UPSERT 两写（受理/终态），版本键独立 `workflow_schema_version` |
| `workflow_node_audit` | repo-wiki (L5) | `src/schema_migration.rs:314` | `seq` AUTOINCREMENT PK + `idx_wf_node_audit_run`(`:328`)；**v2 additive 新增列 `error_code TEXT`（可空）**，由 `migrate_workflow_v2` 以 `has_column` 条件 DDL 追加 | 工作流节点审计（append-only，只存 digest/artifact ref/状态/耗时 + 稳定错误码；正文与向量不进审计库）。`error_code` 承接 `ClassifiedError::error_code()` 的编译期字面量（`wiki.*`），与文案列 `error` **并存且互不覆盖**；v1 旧行读出 `NULL`（该行产生时还没有稳定码），非 `WikiError` 归因的失败（取消/超时/内核终止/未派发节点）亦落 `NULL`、**不伪造码**。见 §4 |
| `entries`（**独立库同名表**） | repo-wiki (L5) | `src/agent_grep.rs:190`（`CREATE TABLE`，**无** `IF NOT EXISTS`） | PK `entry_id` | `chimera grep` 专用一次性索引库，与 WikiStore 不共库 |
| `schema_meta`（**独立库同名表**） | gsoe-evolution (L5, **GATED**：`r2_unfreeze` 门后) | `src/state/migration.rs:96` | PK `key`（`value`） | GSOE 状态库版本面（`state.db`）；单键 `schema_version`（值 `1`） |
| `state` | gsoe-evolution (L5, **GATED**：`r2_unfreeze` 门后) | `src/state/migration.rs:102` | PK `id`（`CHECK (id = 1)` 单行快照）+ `revision` CAS 守卫列 | GSOE 进化状态单行快照（`payload` BLOB = MessagePack `EvolutionSnapshot`） |
| `outbox` | gsoe-evolution (L5, **GATED**：`r2_unfreeze` 门后) | `src/state/migration.rs:110` | `seq` AUTOINCREMENT PK + `idx_outbox_unpublished`(`:117`) | 至少一次 outbox 队列（`payload` BLOB = MessagePack `NexusEvent`；未发布事件下次启动重放） |
| `segments` | session-store (L3) | `src/schema_migration.rs:84` | PK `segment_id` + `idx_segments_session`(`:92`) | 会话分段树（ADR-141） |
| `events` | session-store (L3) | `src/schema_migration.rs:94` | 复合 PK `(session_id, offset)` + `idx_events_session_offset`(`:101`) | append-only 会话事件流 |
| `index_meta` | session-store (L3) | `src/schema_migration.rs:103` | PK `key`（`value`） | schema 版本面（R11 W3b，ADR-213 Checkpoint F3 同款模式；首行 `schema_version='1'` 经 `INSERT OR IGNORE` 补记，legacy 库补建后即 v1，无需数据迁移） |

> **表级闭合自检（ADR-328 G-5 / A14 复算）**：对 `crates/*/src` 抽 `CREATE [VIRTUAL] TABLE [IF NOT EXISTS] <name>`（`tests/` 与 bench 不属生产建库面）去重，与本节行集合双向差集必须为空；每个 DDL 指针必须落在现存建表语句上。⚠ **改表或搬行后必须复跑**，且**按 crate 限定解析路径**——本仓库曾有多个同名 `wal.rs`（`scc-cache` 已退场，现存 `quest-engine`/`mcp-mesh/quantum`），只按 basename 匹配会把锚点误判。本自检的机器化执行体 = G-41 的 DDL 指针校验（见文件头「机器守护」）。

## 2. 库文件落点（默认值即代码默认，可被配置覆盖）

| 落点 | 定义处 |
|------|-------|
| `~/.chimera/omega.yaml`（主配置） | `crates/chimera-cli/src/config.rs:35`（`:38-39` 平台展开） |
| `~/.chimera/wiki.db` | `crates/chimera-cli/src/config.rs:281` |
| `~/.chimera/gsoe/state.db` | `crates/gsoe-evolution/src/state/store.rs:190`（env 覆盖 `CHIMERA_GSOE_STATE_DB`，`:75`/`:185`）；仅 chimera-cli `r2_unfreeze` 组合根装配 |
| `~/.chimera/experience_cards.db` | `crates/chimera-cli/src/experience_loop.rs:89-99`（`experience_db_path`；打开失败诚实降级内存态） |
| `~/.aether/memory/procedural.db` | `crates/mlc-engine/src/config.rs:202` |
| repo-wiki / mca-gateway / session-store / chimera-tui 库路径 | **无内置默认**，由调用方传入 |

> **2026-11-21 订正**：cmt-tiering 的 `~/.aether/memory/cmt_warm.db` / `cold/` / `ice/` 三落点随四层机器退场（`config.rs` 整删）；scc-cache 已无任何库文件（W2-3 后 BACKEND=memory，从「无内置默认」名单移除）。历史上 `~/.aether/` 前缀与 `~/.chimera/` 并存的产品现状仅余 `procedural.db` 一处。

## 3. PRAGMA 基线与 FTS 策略

- **统一基线 5 项**（L1 单一真值源 `nexus_core::apply_performance_pragmas`，`crates/nexus-core/src/storage_traits.rs:77-82`）：`synchronous=NORMAL`、`cache_size=-65536`(64 MB)、`mmap_size=268435456`(256 MB)、`temp_store=MEMORY`、`wal_autocheckpoint=1000`。ADR-328 W3-1 起 session-store/cmt-tiering 均经该真值源设置（L3 内不再手写这五条）。
- **WAL 按库各设**（不在 L1 五条内，逐库直设）：`chimera-tui/src/data/metrics_history.rs:125`、`cmt-tiering/src/experience_card_storage.rs:152`（`apply_pragmas` 内，先于 L1 基线）、`mlc-engine/src/l3_procedural.rs:87`、`repo-wiki/src/store.rs:249/:287`（writer 连接与读连接分别设置，保证 journal_mode 一致）、`session-store/src/tree.rs:514`（W3-1 注记 `:513-529` 说明保留理由）、`mca-gateway/src/session.rs:131`（`.ok()` 容忍失败——只读/临时目录场景）。
  > 另有 3 处 `journal_mode=WAL` 落在 `#[test]`/bench 夹具内（`cmt-tiering/src/storage_impl.rs:41`、`mlc-engine/src/storage_impl.rs:41`、`cmt-tiering/benches/pragma_capable_bench.rs:33`），**不属生产建库路径**，故不入上列清单。
- **红线**：PRAGMA 必须走 `pragma_update` / `pragma_update_*`，不得 `execute_batch("PRAGMA …")`（`crates/nexus-core/src/storage_traits.rs` 提供 `PragmaCapable` trait；`sqlite-vec` 因违反 `forbid(unsafe_code)` 永久禁用，向量检索走 `nexus-compute` 的 HNSW，见 ADR-005 降级与 ADR-344）。
- **busy_timeout**：session-store 直设 `busy_timeout=5000`（`tree.rs:538`，并发读者的写锁等待语义，属本 crate 并发策略，非通用性能 pragma，W3-1 注记）。
- **FTS5 双 tokenizer**：`init_fts_table` 先试 `trigram`（SQLite 3.34+，bundled 3.43+ 支持），失败降级 `unicode61`；选 trigram 是为免 `libicu` 编译依赖 + CJK 三字以上子串命中，代价是 <3 字符查询无收益（`crates/repo-wiki/src/fts.rs:23-38,56-58`）。

## 4. 迁移框架与现状

- **L1 通用契约**：`nexus_core::schema_migration::{Migration, MigrationConnection, run_migrations}` 提供后端无关的迁移注册表、严格连续版本校验、单事务执行、成功后写版本与失败回滚。L1 不依赖 rusqlite；具体连接适配留在 L3/L5。
- **repo-wiki**：`REPO_WIKI_MIGRATIONS` 当前 v1–v4，版本镜像是 `schema_meta.entries_schema_version`。v1 建基础表，v2 补 `temporal_meta`，v3 安装 archived→Current 回归触发器与 Current/invalid partial index，v4 建幂等写回执表。FTS5 虚拟表在迁移成功后由 `init_fts_table` 独立初始化/修复，其版本与 digest 仍写 `schema_meta`。
- **repo-wiki 工作流审计（x-23 Task 9）**：`WORKFLOW_MIGRATIONS` 当前 **v1–v2**，版本镜像为**独立键** `schema_meta.workflow_schema_version`（`WorkflowMigrationConnection`）。v1 建 `workflow_runs` + `workflow_node_audit`（append-only）；**v2（`workflow-node-audit-error-code-v2`，2026-12-10，ADR-361 / W-V7 P3）为 additive 迁移**：`migrate_workflow_v2`（`crates/repo-wiki/src/schema_migration.rs:362`）先以 `has_column("workflow_node_audit", "error_code")` 探测，再执行 `ALTER TABLE workflow_node_audit ADD COLUMN error_code TEXT`（`:364`），版本键 **1→2**。**WHY additive 而非重建表**：审计面是 append-only，历史行是已发生的运行事实，任何 `DROP`/`RENAME`/改类型都会让「旧运行为什么失败」在升级瞬间归零；`ADD COLUMN` 是纯元数据操作（O(1)、不重写数据页），既有行新列一律 `NULL` —— 正好表达「该行产生时还没有稳定错误码」，无需回填、不需要影子表 + 数据搬迁。**WHY 条件 DDL**：与 entries 侧 `migrate_v2` 补 `temporal_meta` 同款，迁移幂等语义不依赖「版本号一定落后」这一前提（库被更高版本二进制写过又回滚、或手工补列后，重复 `ADD COLUMN` 会以 `duplicate column name` 让整批迁移回滚）。**读/写路径兼容**：新列可空、读取侧一律按 `Option<String>` 取值；旧二进制读新库时多余列不影响按原列名 SELECT，旧二进制不写该列则新列保持 `NULL`。独立键的 WHY：entries 版本不随审计表升级，旧 repo-wiki 二进制打开新库仍可正常回滚（其 `current_version` 只读 `entries_schema_version`，新表/新列对其不可见亦不构成阻碍）。
- **session-store**：`SESSION_STORE_MIGRATIONS` 当前 v1，版本镜像为 `index_meta.schema_version`；v1 创建 `segments`/`events`/`index_meta`。
- **gsoe-evolution**（L5，`state.db`）：**不走** `nexus_core::run_migrations` 通用框架，自带 `crates/gsoe-evolution/src/state/migration.rs::migrate_and_guard`（v1 建 `schema_meta`/`state`/`outbox`）；版本镜像为 `schema_meta.schema_version`（值 `1`）。版本守卫语义与通用框架**不同向**：此处是「库版本 **>** 代码 `SCHEMA_VERSION` ⇒ 返回 `FutureSchema` 拒绝打开」，旧二进制绝不打开新 schema 文件（保证降级回滚安全）；≤ 当前版本一律可读（同构 schema 内新增字段以 serde 默认值兼容）。生产 store 仅在 chimera-cli `r2_unfreeze` 组合根装配（`composition.rs` 的 `SqliteEvolutionStateStore::open` eager 打开、失败 fail-closed），默认构建无此库。
- **兼容语义**：旧库版本不高于迁移表时只执行缺失步骤；数据库版本高于迁移表或版本文本非法时显式拒绝。任一步骤失败回滚 schema 与版本，禁止部分升级。
- **易误认点**：`cmt-tiering` 已无 `migrator.rs`；`faae-router/src/routing_history.rs` 的 `schema_version` 是记录体格式版本，不是数据库 schema 版本。`index_meta.schema_version` 现在是真实迁移分支判据，不再是占位。

## 5. 扩展指引（新增一张表时）

1. 建表 DDL 放该 crate 的 `open`/`new` 路径内，`IF NOT EXISTS` 幂等，并在 `.await` 之前完成（rusqlite 必须 `spawn_blocking`，见 `.trae/rules/nuxus规则.md` §4.4-2）。
2. 时间列统一 ISO 8601 `TEXT`（`experience_cards` 现状）或毫秒 `INTEGER`（`samples`）；新表择一并沿用。
3. 表结构演进不得静默改列：新增 `Migration` 步骤，条件 DDL 使用 `MigrationConnection::has_column` 探测，版本号由框架在事务内写入。
4. **回填本文件 §1/§2**：新增表与新增默认落点必须同 PR 登记，否则本索引失去权威源地位；G-41 的 DDL 指针校验会把未登记/失效指针判红。
