# ADR-353：GSOE SQLite 状态持久化与 revision CAS（gsoe-evolution Task 6）

- 状态：Accepted
- 日期：2026-12-03
- 决策键：DEC-L5-13
- 关联：ADR-349（DEC-L5-09 决策 2「L5 只做领域适配」与决策 3「R2 冻结不扩大」）、ADR-352（DEC-L5-12 唯一安全提交，`CommitReceipt` 三段序出口）、ADR-342（DEC-L5-03 正式验证归 L4）、ADR-309（nexus-compute 抽取，L0-B 所有权先例）、ADR-228（修订节只追加不重写的治理先例）；实现提交 `bb4e339e`（Task6 GSOE SQLite 状态持久化、revision CAS 与 outbox）与 `cb908626`（Task6 评审修复轮 R1 — SQL 层原子 CAS 与 outbox 整批置标）

## 背景

ADR-352 把 GSOE 的提交阶段拆成「内存变更」与「事件待发布」两半，并以 `CommitReceipt` 作为持久化路径的出口。但内存态本身在进程重启后全部丢失：进化策略、世代计数、信号计数、SpecRegistry 谱系、通道 B 显著性累积、Ω₉ 历史最佳 checkpoint、RTL Shadow 影子统计——重启即归零。进化系统「保留历史最佳」（Ω₉-Preserve）与「谱系 append-only」的语义在没有持久化时只是运行期约定。

若把状态直接写进 repo-wiki 的知识库，则进化状态与知识条目共享同一 SQLite 文件、两套 schema、两套生命周期——一个库的迁移或重建会连带摧毁进化谱系。状态持久化必须自带**独立存储边界**。

并发面同样需要机器裁决：两个进程（组合根 + 工具进程）共享同一状态文件时，后写者不能覆盖先写者——否则世代号回退、谱系断裂。

## 决策

1. **独立 SQLite 状态库 `~/.chimera/gsoe/state.db`，与 repo-wiki 知识库完全隔离。** 独立文件、独立 schema（三表）、独立生命周期；知识库重建或迁移不触及进化状态，反之亦然。路径由 `default_state_db_path()` 解析：`CHIMERA_GSOE_STATE_DB` 环境变量覆盖优先（集成测试需进程级 hermetic），否则 `~/.chimera/gsoe/state.db`；`~` 展开取 `HOME`（类 Unix）/ `USERPROFILE`（Windows），取不到则返回原字面路径并由 `open` 因目录创建失败而显式报错——**fail-closed，不静默落到进程 CWD**。
   - 代码证据：`crates/gsoe-evolution/src/state/store.rs:74-75`（`STATE_DB_PATH_ENV`）、`crates/gsoe-evolution/src/state/store.rs:183-191`（`pub fn default_state_db_path`）、`crates/gsoe-evolution/src/state/store.rs:193-211`（`fn expand_tilde`）、`crates/gsoe-evolution/src/state/mod.rs:1-21`（模块头「独立 SQLite 状态库……与 repo-wiki 知识库完全隔离」）。

2. **三表 schema：`schema_meta`（版本守卫）+ `state`（单快照行）+ `outbox`（至少一次事件队列）。** `state` 表以 `id = 1` 的 CHECK 约束保证**唯一快照行**；载荷为 MessagePack 编码的 `EvolutionSnapshot`（ADR-004 消息序列化协议）；`outbox.seq` 为 AUTOINCREMENT 主键。
   - 代码证据：`crates/gsoe-evolution/src/state/migration.rs:3-17`（三表 DDL 全文）、`crates/gsoe-evolution/src/state/migration.rs:92-100`（`fn create_v1`）。

3. **revision CAS 在 SQL 语句层原子生效，不存在 read-check-write 窗口。** 快照 upsert 使用 `ON CONFLICT (id) DO UPDATE … WHERE state.revision = ?5`——比较与写入合并进单条语句，语句执行期间持有写锁且对**最新已提交行**求值：并发写者后提交时 WHERE 判假 → 0 行 → `RevisionConflict { expected, actual }`。前置快读只用于早退与「空库 + expected ≠ 0」的洞拦截，**不是**并发正确性的依据。
   - 代码证据：`crates/gsoe-evolution/src/state/store.rs:54-72`（`UPSERT_STATE_GUARDED_SQL` 及其原子性说明）、`crates/gsoe-evolution/src/state/store.rs:318-352`（快读 + 语句级守卫 + 冲突错误构造）、`crates/gsoe-evolution/src/state/store.rs:87-97`（`RevisionConflict` 变体）。

4. **快照与 outbox 事件在同一事务内提交。** `save` 在单事务内完成：revision CAS upsert → 逐条插入 outbox 事件行 → `tx.commit()`。崩溃不会产生「状态已存、事件未入箱」的中间态。
   - 代码证据：`crates/gsoe-evolution/src/state/store.rs:329-369`（事务内 upsert → outbox 插入 → 提交）。

5. **outbox 至少一次语义，重复发布由消费方幂等承担。** 正常序：`save(快照+事件)` → 发布事件 → `mark_outbox_published`。「save 后、mark 前崩溃」→ 下次启动 `drain_outbox` 重放；「发布后、mark 前崩溃」→ 事件重复发布。**重复发布是设计内行为而非缺陷**——Exactly-once 需 2PC/事务性消息基础设施，远超首版复杂度预算；事件总线订阅者（parliament / efficiency-monitor / TUI 派生面板）本就须容忍重复（广播语义 + 重启重连）。
   - 代码证据：`crates/gsoe-evolution/src/state/outbox.rs:1-18`（至少一次语义文档）、`crates/gsoe-evolution/src/state/store.rs:20-26`（崩溃语义说明）、`crates/gsoe-evolution/src/state/store.rs:380-420`（`drain_outbox`）、`crates/gsoe-evolution/src/state/store.rs:422-440`（`mark_outbox_published`）。

6. **outbox 整批置标以上界 seq 为准，与 revision 无等值关系。** `SaveReceipt` 携带 `outbox_up_to_seq`（本批最大 seq；无事件时为 0 语义化为「无须 mark」）。调用方按该上界整批标记，**不得**用 revision 代替 seq——每批事件数不定，seq 与 revision 无等值关系（评审 I-2 修复）。
   - 代码证据：`crates/gsoe-evolution/src/state/store.rs:118-129`（`struct SaveReceipt` 及其 WHY 说明）、`crates/gsoe-evolution/src/state/store.rs:362-368`（上界取最后插入行 rowid）。

7. **pending proposal 不持久化，重启后必须重新 propose。** `restore_core_state` 恢复 `policy` / `generation` / `signal_counts`，**刻意不重放** `pending_proposal`（防陈旧 token 跨重启重放——绑定校验虽会拒绝，但失效 token 不应获得第二次验证机会）与 `proposal_sequence`（token 仅进程内唯一，重启归零）。同理，registry candidate 不持久化：候选绑定的 CI 证据物化在临时工作区，重启后证据指纹必然漂移，persist 它只会留下必然失败的 promote 入口。
   - 代码证据：`crates/gsoe-evolution/src/engine.rs:172-202`（`pub fn restore_core_state` 的「刻意不重放」说明）、`crates/gsoe-evolution/src/state/snapshot.rs:14-21`（pending proposal 与 registry candidate 的刻意排除项）。

8. **快照预算为显式拒绝边界，绝不静默截断谱系。** `MAX_SNAPSHOT_BYTES`（8 MiB）与 `MAX_SPEC_VERSIONS`（10,000）超限返回 `GsoeStateError::BudgetExceeded`——截断会破坏谱系完整性（rollback / lineage 依赖完整 parent 链），违背 Ω₉-Preserve 与 append-only 审计语义。预算预检在事务外先做（早失败，不写库）。
   - 代码证据：`crates/gsoe-evolution/src/state/snapshot.rs:31-36`（预算常量与「绝不静默截断谱系」理由）、`crates/gsoe-evolution/src/state/snapshot.rs:46-50`（常量定义）、`crates/gsoe-evolution/src/state/store.rs:99-106`（`BudgetExceeded` 变体）、`crates/gsoe-evolution/src/state/store.rs:314-315`（事务外预检）。

9. **schema 版本守卫保证回滚安全：旧二进制绝不打开新文件。** `SCHEMA_VERSION`（当前 v1）写在 `schema_meta`；打开时读到**大于**当前代码的版本即返回 `FutureSchema` 拒绝打开；载荷内 `schema_version` 另有一次双保险检查（`load` 侧）。
   - 代码证据：`crates/gsoe-evolution/src/state/migration.rs:19-25`（版本守卫语义）、`crates/gsoe-evolution/src/state/migration.rs:31-35`（`SCHEMA_VERSION` 与递增规则）、`crates/gsoe-evolution/src/state/migration.rs:48-71`（`fn migrate_and_guard`）、`crates/gsoe-evolution/src/state/store.rs:281-287`（载荷级双保险）、`crates/gsoe-evolution/src/state/store.rs:108-115`（`FutureSchema` 变体）。

10. **持久化机制与领域编排解耦：本模块只提供机制，不提供编排。** 「提交前 load、提交后 save」的三段序编排位于 L10 组合根 `chimera-cli::composition::EvolutionOrchestrator`（`r2_unfreeze` feature 门后），store 经 `with_state_store` 注入。端口为**对象安全 trait**（方法返回 boxed future），组合根以 `Option<Arc<dyn EvolutionStateStore>>` 注入——**默认无 store**（非 r2_unfreeze 装配）时引擎行为与 Task 5 之前完全一致（纯内存态），`save`/`load` 从不被调用；有 store 时 `open` 失败**fail-closed 上抛**，绝不静默退回内存态。
    - 代码证据：`crates/gsoe-evolution/src/state/store.rs:3-11`（端口语义与两种装配形态）、`crates/gsoe-evolution/src/state/store.rs:131-170`（`pub trait EvolutionStateStore` 的实现约束）、`crates/gsoe-evolution/src/state/mod.rs:16-21`（接线位置说明）。

11. **rusqlite 全部经 `spawn_blocking`，锁不跨 await。** `std::sync::Mutex<Connection>` 的临界区全部在 blocking 闭包内获取与释放；`open` 保持同步（仅文件创建 + 迁移 + 版本守卫，亚毫秒），使组合根可在 sync 的 `build()` 内 fail-closed。
    - 代码证据：`crates/gsoe-evolution/src/state/store.rs:28-34`（异步边界裁决）、`crates/gsoe-evolution/src/state/store.rs:264-299`（`load` 的 spawn_blocking）、`crates/gsoe-evolution/src/state/store.rs:316-377`（`save` 的 spawn_blocking）。

## 备选方案

- **把进化状态写进 repo-wiki 知识库**：放弃。两个域共享一个 SQLite 文件 ⇒ 共享 schema 迁移、共享备份/重建生命周期、共享锁竞争；知识库的一次重建即抹掉进化谱系。Ω₉（保留历史最佳）与知识沉淀的存储需求完全不同。
- **用 JSON 文件存快照**：放弃。并发写者无原子 CAS 机制（需自己实现文件锁 + 原子替换），无事务边界（快照与 outbox 无法同事务），且「快照 + 事件队列」双结构在单文件里无法保证「状态已存、事件未入箱」不可达。
- **乐观锁用「读 revision → 比较 → 写」三步实现**：放弃。三步之间存在 TOCTOU——两个写者都读到 revision=1、都判定「可写」，后者覆盖前者。本批已通过把比较下沉进 SQL 语句（`WHERE state.revision = ?5`）消除该窗口，并有专项回归测试（`cas_guard_is_atomic_under_interleaved_transactions`）锁定。
- **outbox 恰好一次（Exactly-once）**：放弃。需 2PC 或事务性消息基础设施，超出首版预算；且事件总线订阅者本就容忍重复。改为在文档中**显式声明**重复是设计内行为，把幂等责任显式落到消费方。
- **持久化 pending proposal 以支持「跨重启续提」**：放弃。proposal token 的安全性完全依赖其绑定（proposal_id / candidate_digest / generation / signal_counts / 证据绑定）；跨重启后 generation 与 signal_counts 都可能已变，重放旧 token 只会得到一次必然失败的提交尝试，却让「失效 token 获得第二次验证机会」成为可能。
- **把 store 直接内联进 `GsoeEvolutionEngine`（而非对象安全端口）**：放弃。引擎不应依赖具体存储介质；端口形态让「无 store 装配」（默认）成为零成本选项，也让 SQLite 实现成为可替换的适配器。

## 迁移与回滚

- 实现提交 `bb4e339e`（首版）+ `cb908626`（评审修复轮 R1：SQL 层原子 CAS 与 outbox 整批置标）。**这是新建能力，不改任何既有 schema**——repo-wiki 的知识库 schema 与 GSOE 的状态库 schema 完全独立。
- 状态库**首次创建**为加性迁移：目录 `~/.chimera/gsoe/` 由 `open` 自动创建，三表在单个事务内建立并登记 `schema_version = 1`。
- 升级规则：任何不兼容载荷变更（删字段 / 改类型 / 改语义）必须 `SCHEMA_VERSION += 1`，且打开侧的 `FutureSchema` 拒绝逻辑保持生效；同构 schema 内新增字段以 serde 默认值兼容。
- 回滚安全：**旧二进制不打开新文件**（`FutureSchema` 拒绝）⇒ 版本升级后的状态库不会被旧二进制误解码。反向回滚（代码回退到旧版本）时，旧代码读到 `schema_version = 1` 的文件仍可读（v1 即当前版），无数据损失。
- 回滚方式：revert 两个提交即可（状态库文件留在磁盘上无害——不被任何代码读取；如需彻底清理，删除 `~/.chimera/gsoe/state.db` 即可，代价是进化谱系归零）。

## 后果

- **正向**：GSOE 的进化状态跨进程重启可恢复（策略、世代、信号、谱系、显著性、历史最佳）；两个共享状态文件的进程并发写时后写者**显式失败**（`RevisionConflict`）而非静默覆盖，世代号不回退、谱系不断裂；「状态已存、事件未发布」的崩溃窗口由 outbox 重放兜底；旧二进制不会被新 schema 文件误解码（回滚安全）。pending proposal 不持久化杜绝了跨重启的 token 重放。
- **负向**：多进程共享同一状态文件时，后写者必须处理 `RevisionConflict` 并重试（当前组合根为单进程装配，无实际冲突面，但端口语义已就位）；outbox 语义为至少一次，消费方（事件总线订阅者）须容忍重复投递——这是显式声明的设计内行为，不是缺陷；状态库引入了一个新的、有状态的磁盘文件，需要备份策略纳入运维口径。
- **口径提示**：`MAX_SNAPSHOT_BYTES`（8 MiB）与 `MAX_SPEC_VERSIONS`（10,000）是**首版值**，待真实 `~/.chimera` 数据校准（`crates/gsoe-evolution/src/state/snapshot.rs:46-50` 自陈「待真实 `~/.chimera` 数据校准」）。本文不登记经校准的数值。
- **R2 冻结不变**：本 ADR 只提供持久化**机制**；组合根的接线路径仍在 `r2_unfreeze` feature 门后（ADR-352 决策 10、ADR-349 决策 3），冻结边界未扩大。
