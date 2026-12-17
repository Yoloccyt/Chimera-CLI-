# ADR-351：L5 只读连接边界与锚点原子沉淀（repo-wiki Task 2+3）

- 状态：Accepted
- 日期：2026-12-03
- 决策键：DEC-L5-11
- 关联：ADR-349（DEC-L5-09 决策 4）、ADR-341（DEC-L5-02 Current-only 与严格数据契约）、ADR-336（repo-wiki 架构减法，skills 面收敛）、ADR-344（DEC-L5-05 知识端口与通用 HNSW 所有权）；实现提交 `ac115879`（只读连接边界与 query_only 钉死,关闭 D-02）与 `1974e626`（Quest 原子沉淀与锚点对齐,关闭 D-03）；契约测试 `crates/repo-wiki/tests/read_only_connection_contract.rs`、`crates/chimera-cli/tests/wiki_ingest_anchor_resolution.rs`

## 背景

ADR-349 以两个红灯契约测试冻结了 repo-wiki 的第二、第三类失败边界：

**其一（D-02）：只读连接名存实亡。** 读连接池以普通 `Connection::open` 构造，`with_read_conn_sync` 把 `&mut Connection` 交付给闭包——INSERT / UPDATE / DELETE / DDL 全部可执行。契约名为「只读」而实现不设防，任何一条误走的写语句都能从读路径改写库内容，且读路径的并发假设（多连接同时读）会被写锁破坏。

**其二（D-03）：ingest 锚点不可解析且半提交。** `WikiGenerator` 生成的条目 entry_id 形态为 `{quest_id}::{task_id}`（摘要条目另计），ingest 却以 entity_id = `quest_id` / `task_id` 建锚；`resolve_anchor` 按 entry_id 精确查找 entries 行，必然 miss 并把锚点懒标记为悬空——沉淀的 Quest 知识全部检索不到。同时，entries 与 anchors 分两段写入，两段之间无事务边界，中途失败留下「已写条目、无锚点」的半提交残留。

两者共同的问题是**只读契约没有机器强制**、**跨表写入没有原子边界**。

## 决策

1. **读连接池在打开即钉死 `PRAGMA query_only = ON`。** SQLite 引擎层直接拒绝一切 INSERT / UPDATE / DELETE / DDL 语句；这是**防呆闸**而非对抗安全边界（`query_only` 可被同连接显式 `query_only=OFF` 关闭，故真正的保障是「合法写一律经有界写队列」的架构约束 + 入口双保险）。写线程持有的写连接**不得**设置本 PRAGMA（否则写会全挂）；迁移走写连接的独立可写路径，不受影响。
   - 代码证据：`crates/repo-wiki/src/store.rs:397-404`（读池每个连接 `conn.pragma_update(None, "query_only", true)?;`）。

2. **读闭包签名由 `&mut Connection` 改为 `&Connection`。** `with_read_conn_sync` 的泛型约束收紧为 `F: FnOnce(&Connection) -> Result<R, WikiError>`；**公开 API 不再暴露任何 `&mut Connection` 可写读连接路径**，编译期即阻断「读路径误写」。异步读路径 `with_read_conn` 同为 `FnOnce(&Connection)`。
   - 代码证据：`crates/repo-wiki/src/store/reads.rs:698-701`（`with_read_conn_sync` 签名）、`crates/repo-wiki/src/store/reads.rs:669-673`（`with_read_conn` 签名）。

3. **入口双保险：每次进入同步读路径再设置一次 `query_only`。** 若连接曾被池外逻辑重置（如未来维护者重开替换池内连接），入口仍能保证只读契约不被静默削弱。
   - 代码证据：`crates/repo-wiki/src/store/reads.rs:708-711`（入口 `conn.pragma_update(None, "query_only", true)?;` 后再 `f(&conn)`）。

4. **同步读路径的调用纪律不变：async 上下文调用方必须自行 `spawn_blocking` 包裹本方法本身**（CLI grep 命令即如此），方法本身保持同步（锁内执行闭包）。
   - 代码证据：`crates/repo-wiki/src/store/reads.rs:695-697`（约束自述）。

5. **ingest 的「条目 + FTS5 + 锚点」写入收敛为写线程内单事务。** `WriteOp::IngestQuest` 携带预生成的条目与锚点载荷，由写线程在**单一 IMMEDIATE 事务**内执行：逐条 UPSERT ingest 条目（数据库触发器在同一事务内同步 FTS5）→ 逐个创建锚点（写锁内复验 entity 是否已有锚点行）。任一步失败整体回滚 ⇒ 零条目零锚点，半提交不可达。
   - 代码证据：`crates/repo-wiki/src/store/writer.rs:824-885`（`fn writer_ingest_quest`）、`crates/repo-wiki/src/store/writer.rs:833`（`transaction_with_behavior(TransactionBehavior::Immediate)`）、`crates/repo-wiki/src/store/writer.rs:845-851`（写锁内锚点存在性复验，幂等跳过）。

6. **IMMEDIATE 而非默认 DEFERRED 事务的必要性。** 条目写入与锚点存在性复验必须持锁串行，否则两个并发 ingest 可互相穿透门面的预检，各建一条同 entity 锚点，幂等被破窗。
   - 代码证据：`crates/repo-wiki/src/store/writer.rs:831-833`（WHY Immediate 注释 + 事务开启）。

7. **锚点与条目的对齐关系在门面侧一次构造、写线程侧只信任。** Quest 锚点 `entity_id = quest_id` → 解析到摘要条目（`entry_id = quest_id`）；Task 锚点 `entity_id = {quest_id}::{task_id}` → 解析到任务条目（`entry_id = {quest_id}::{task_id}`）。**非 Completed Task 不建锚点**（与条目的 Completed 过滤同口径）。`crate_name` 记 `"repo-wiki"`——锚点自此由 repo-wiki 写线程内核创建（chimera-cli 只是调用方），审计归属以真实生产者为准。
   - 代码证据：`crates/repo-wiki/src/store/ingest.rs:68-88`（`fn build_ingest_plan`）、`crates/repo-wiki/src/store/writer.rs:812-820`（写线程侧的锚点对齐语义自述）。

8. **门面侧只做「计划生成 + 整批守卫 + 幂等预检 + 入队」。** ① 逐条 `validate_entry_for_write`（embedding 维度 + 敏感扫描，与 `insert` 同口径），**任一条拒绝则整批不入队**，存储侧天然零残留；② 读池快照查询已存在锚点的 entity 并从载荷剔除（预检命中时调用方零写线程占用），写线程持写锁后再复验，消除预检到提交间的 TOCTOU。
   - 代码证据：`crates/repo-wiki/src/store/ingest.rs:130-134`（整批守卫）、`crates/repo-wiki/src/store/ingest.rs:136-164`（幂等预检与载荷剔除）、`crates/repo-wiki/src/store/ingest.rs:166-179`（入队与 await 回执）。

9. **ingest 回执只报真实写入数。** `IngestSummary { quest_id, entries_written, anchors_written }` 中，UPSERT 命中的条目与已存在的锚点均不计数 ⇒ 重复 ingest 同一 Quest 是安全空操作（计数全零、派生状态零扰动）。
   - 代码证据：`crates/repo-wiki/src/store/ingest.rs:41-49`（`struct IngestSummary`）、`crates/repo-wiki/src/store/writer.rs:835-868`（计数只累加真实新增）。

## 备选方案

- **只读连接另建独立只读连接池**（与写路径物理分离）：放弃。连接数翻倍，WAL 的读写并发优势受损；在既有读池连接上施加 `query_only` 即可达到同等契约。
- **保留 `&mut Connection` 仅靠 `query_only` 兜底**：放弃。`query_only` 是 SQLite PRAGMA，可被同连接的显式设置关闭；把可写句柄交给闭包，等于把「忘记关 PRAGMA」这类维护失误的后果放大为数据损坏。类型层面收窄是编译期保证，不依赖运行期状态。
- **ingest 保留两段式写入并补事后对账**：放弃。对账只能发现半提交，不能把契约收紧为原子；契约要求是「失败即零残留」。
- **ingest 用 DEFERRED 事务 + 唯一索引兜底幂等**：放弃。`anchors` 表的 `entity_id` 只有**非唯一索引**（唯一性由应用层保证），DEFERRED 事务下两个并发 ingest 的复验与插入之间存在窗口，唯一索引也拦不住同 entity 多行。
- **在 facade 层（chimera-cli）自建事务**：放弃。跨 crate 的 SQLite 事务边界不可跨连接维护；写线程的单连接纪律（单写者）正是 ADR-350 的前提。

## 迁移与回滚

- Task 2（`ac115879`）为**纯边界收紧**：SQLite schema 零变更；既有 `with_read_conn_sync` 闭包若曾依赖 `&mut Connection` 需改为 `&Connection`（`crates/repo-wiki/tests/a5_hardening.rs:370-371` 已同步改写：读连接只交付 `&Connection`（query_only=ON），不再能提供 `&mut`——测试改为直连库文件设置 authorizer，拦截行为断言不变；authorizer 与 query_only 是两道互补的闸）。
- Task 3（`1974e626`）为**写路径重组**：新增 `WriteOp::IngestQuest` 变体与 `IngestSummary` 回执类型，不改 SQLite schema（anchors / entries 表结构不变），幂等口径由「写前查后写」改为「写锁内复验」。
- 旧行为回滚：revert `ac115879` 恢复 `&mut Connection` 签名（并需同步回退 `a5_hardening.rs` 的断言改写）；revert `1974e626` 恢复两段式写入。两者回滚后 `read_only_connection_contract` 与 `wiki_ingest_anchor_resolution` 两个契约测试转红——不得删除测试作为「回滚」手段。
- **回滚顺序约束**：Task 3 的 ingest 路径依赖 Task 1 的写队列与写线程内核（`WriteOp` 变体 + `deliver` 统一出口）；单独回滚 Task 3 而保留 Task 1 是安全的（写队列仍工作），单独回滚 Task 1 而保留 Task 3 则不成立（`IngestQuest` 变体无处投递）。

## 后果

- **正向**：`with_read_conn_sync` 的消费方（如 AgentGrep 知识通道、CLI `chimera grep`）获得**可依赖的**只读契约——不是「约定不要写」而是「写不动」；读路径的并发假设不再可能被误写的写锁破坏。ingest 获得真正的原子性：失败即零残留，且锚点**必可解析**——沉淀的 Quest 摘要与 Task 条目能被 `resolve_anchor` 命中，不再出现「写进去了但检索不到、并被懒标记悬空」的静默知识丢失。
- **负向**：`with_read_conn_sync` 的闭包签名收紧为破坏性变更，既有依赖 `&mut Connection` 的调用点须改写（已在 Task 2 内完成，改写面受限于读路径消费方）。ingest 的 IMMEDIATE 事务在写线程上串行化，比两段式写入占用写锁更久——但写线程本就是单写者串行模型，不引入新的并发瓶颈。
- **审计口径变化**：锚点的真实生产者从「chimera-cli」变为「repo-wiki」（`crate_name = "repo-wiki"`）。这是**纠正**而非退化——审计归属本应以真实生产者为准。
- **残留语义**：锚点解析失败时仍会懒标记 `is_dangling = 1`（`crates/repo-wiki/src/store/writer.rs:941-953`）。对齐修复后该路径在正常流程不可达，但它作为「实体被删除后的自愈」机制继续保留，是有意保留的兜底而非缺陷。
