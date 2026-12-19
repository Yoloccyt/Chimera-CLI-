# ADR-349: L5 工作流与提交边界（repo-wiki + gsoe-evolution）

- 状态：Accepted
- 日期：2026-12-03
- 决策键：DEC-L5-09（提交边界与工作流 DAG）
- 关联：ADR-309、ADR-334、ADR-341、ADR-342、ADR-345、ADR-347；Task 0 契约测试（`write_cancellation_contract` / `read_only_connection_contract` / `wiki_ingest_anchor_resolution` / `guarded_commit_contract`）；逐任务 ADR：ADR-350（DEC-L5-10 写提交边界与有界写队列）、ADR-351（DEC-L5-11 只读连接边界与锚点原子沉淀）、ADR-352（DEC-L5-12 GSOE 唯一安全提交与数值边界）、ADR-353（DEC-L5-13 GSOE 状态持久化与 revision CAS）、ADR-354（DEC-L5-14 L0 工作流契约与 `IoBound` 路由）、ADR-355（DEC-L5-15 共享 DAG 内核抽取）、ADR-356（DEC-L5-16 govd 真依赖 DAG）

## 背景

L5 层重构（repo-wiki + gsoe-evolution 的提交边界 / 持久化 / 工作流 DAG 改造）进入实施前，Task 0 以四个红灯契约测试冻结后续 Task 1/2/3/5 的失败边界，全部只依赖当前已存在的公开 API：

1. **写取消窗口**（repo-wiki）：`insert_inner` 将 `entry_count` 累加、`hnsw_epoch` 前移与 `WikiUpdated` 发布放在 oneshot 回执之后（调用方 future 内）。写线程已提交 SQLite 事务、调用方在拿到回执前取消时，派生状态与 SQLite 提交脱钩：惰性 HNSW 索引被判「新鲜」不再重建，dense 检索静默漏掉已提交条目；gauge 与事件同步丢失。测试用「`Waker::noop` 手动 poll + 写线程 FIFO 探针（`create_anchor`）」确定性命中「已提交、回执未消费」窗口，非时序彩票。
2. **只读连接非只读**（repo-wiki）：读连接池以普通 `Connection::open` 构造，`with_read_conn_sync` 交付 `&mut Connection`，INSERT/UPDATE/DELETE/DDL 全部可执行，只读契约名存实亡。
3. **ingest 锚点不可解析 + 半提交**（chimera-cli → repo-wiki）：`WikiGenerator` 生成条目 entry_id = `{quest_id}::{task_id}`，ingest 却以 entity_id = `quest_id` / `task_id` 建锚，`resolve_anchor` 按 entry_id 精确查找必然 miss 并懒标记悬空；且 entries 与 anchors 两段写入之间无事务边界，中途失败留下已写条目。
4. **guarded commit 取消语义**（gsoe-evolution）：mock `FormalEvidenceCollector` 可经公开 trait 注入（按组合根 `EvolutionOrchestrator::step()` 同序协议 propose → collect → commit 驱动）；「状态变更后、事件发布前」的字面取消窗口当前不可达（`EventBus::publish` 为 `unused_async` 纯同步投递，`commit_evolution` 一次 poll 即完成），故以取消 all-or-nothing 结构锁表达，窗口随未来真实 await 的引入自然复活。

## 决策

1. **ComputeBridge 是计算资源路由唯一入口。** L5 两个 crate 的 CPU / 并行 / 内核调度一律经 nexus-compute `ComputeBridge`，不得自建并行面或旁路池化（对齐 ADR-309 nexus-compute 所有权与 ADR-328 D3「CPU 走 nexus-compute 唯一计算池」先例）。
2. **L5 只做领域 DAG 适配，通用内核下沉 nexus-compute。** repo-wiki / gsoe-evolution 保留领域语义层——写路径事务边界、取消窗口的派生状态一致性（outbox / 回执重放 / epoch 写线程内化，由 Task 1 选型）、ingest「条目 + 锚点」单事务原子性、guarded commit 的 propose → collect → commit 门控序列；通用内核（HNSW / KNN / 并行执行 / IO 原语）一律下沉 nexus-compute，L5 仅存领域适配。
3. **R2 冻结不扩大。** 本次重构不触碰 R2 解冻边界：`r2_unfreeze` feature 仍是进化写总开关（ADR-340 / ADR-347 口径），guarded commit 的生产接线维持门控，evolve 裸路径不因此批改造而获得任何绕过 formal gate 的新通道。
4. **提交边界同一性。** 「SQLite 事务提交」与「其派生状态（HNSW epoch、计数 gauge、WikiUpdated 事件）」必须同生共死；ingest 必须原子（零条目零锚点或全有）；读连接池 `query_only` 化。四个契约测试红灯转绿是 Task 1/2/3/5 的完成判据，实现变更不得修改测试语义。
5. **测试先行纪律。** 本 ADR 登记的四测试即契约本体：后续任务只允许以「实现转绿」收编，不允许以「修改测试」放行；确需调整契约语义时必须先修订本 ADR 并重新评审。

## 备选方案

- **调用方重试补偿取消窗口**（ingest / 写路径失败后由调用方清理重试）：放弃。一致性责任推给调用方，「SQLite 已提交、派生状态丢失」的窗口仍在，且每个调用方各自实现补偿必然漂移。
- **只读连接另建只读连接池**（与写路径分离的独立 pool）：放弃。连接数翻倍、WAL 读写并发优势受损；在读池连接上施加 `query_only` 即可达到同等契约。
- **取消窗口以超时轮询修补**（await 带超时限后重查写线程进度）：放弃。时序彩票，违测试稳定性纪律；正确方向是把派生状态更新移入写线程提交路径或以 outbox 关联提交序号。
- **ingest 保留两段式写入并补事后对账**：放弃。对账只能发现半提交，不能把契约收紧为原子；契约要求是「失败即零残留」。

## 迁移与回滚

- Task 0 提交 = 4 个契约测试 + 本 ADR + adr_index 一行；回滚 = 逐文件 revert 该提交，无实现代码牵连。
- 后续每个 Task 的实现提交独立原子化；任一契约测试转绿须以 `cargo test` 定向输出为证据登记于执行报告。
- 红灯长期无法转绿时，选择是「修实现」或「修订本 ADR 重新评审」，不允许删除测试。

## 后果

- 四个契约测试由红转绿成为 Task 1/2/3/5 的验收门；repo-wiki 写路径获得「提交-派生状态」一致性，ingest 获得原子性与锚点可解析性，guarded commit 获得 all-or-nothing 结构锁。
- `with_read_conn_sync` 消费方（AgentGrep 知识通道等）获得可依赖的只读契约。
- **收口判据已满足，本 ADR 于 2026-12-03 由 Proposed 转 Accepted**：四项契约测试均以「实现转绿」方式通过（**未修改测试语义**，符合决策 5）——`write_cancellation_contract`（Task 1，提交 `a04681d2`）、`read_only_connection_contract`（Task 2，提交 `ac115879`）、`wiki_ingest_anchor_resolution`（Task 3，提交 `1974e626`）、`guarded_commit_contract`（Task 5，提交 `d1f69f1b`）。
- 逐任务决策的落档载体：ADR-350（DEC-L5-10，Task 1 写提交边界与有界写队列）、ADR-351（DEC-L5-11，Task 2+3 只读连接边界与锚点原子沉淀）、ADR-352（DEC-L5-12，Task 5 GSOE 唯一安全提交与数值边界）、ADR-353（DEC-L5-13，Task 6 GSOE 状态持久化与 revision CAS）、ADR-354（DEC-L5-14，Task 8 L0 工作流契约与 `IoBound` 路由，含跨层落点三人评审结论）、ADR-355（DEC-L5-15，Task 9 共享 DAG 内核抽取）、ADR-356（DEC-L5-16，Task 11 govd 真依赖 DAG）。
- 若后续任一契约语义被证伪，按决策 5 走修订流程（先修订本 ADR 并重新评审），**不允许以修改测试放行**。
