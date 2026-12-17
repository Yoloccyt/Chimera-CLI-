# ADR-350：L5 写提交边界与有界写队列（repo-wiki Task 1）

- 状态：Accepted
- 日期：2026-12-03
- 决策键：DEC-L5-10
- 关联：ADR-349（DEC-L5-09 决策 4「提交边界同一性」）、ADR-334（D-03 前置的 HNSW epoch 修复）、ADR-341（DEC-L5-02 Current-only 与严格 row 解码）；实现提交 `a04681d2`（refactor(repo-wiki): 写提交边界与有界写队列,关闭 D-01/D-04）；契约测试 `crates/repo-wiki/tests/write_cancellation_contract.rs`

## 背景

ADR-349 以红灯契约测试 `write_cancellation_contract` 冻结了 repo-wiki 写路径的失败边界：原实现把 `entry_count` 累加、`hnsw_epoch` 前移与 `WikiUpdated` 事件发布放在**调用方 future 尾部**（await oneshot 回执之后）。写线程已提交 SQLite 事务、调用方在拿到回执前被取消时，派生状态与 SQLite 提交脱钩——惰性 HNSW 索引被判「新鲜」不再重建，dense 检索静默漏掉已提交条目；Prometheus gauge 与沉淀事件同步丢失。这是「已提交但派生状态丢失」的经典分叉，不是时序彩票。

同一写路径还存在第二个缺陷：写通道为无界通道，写入洪峰下队列无限堆积，内存增长无上界且背压信号缺失。

修复必须同时满足三条约束：①派生状态与 SQLite 提交同生共死（取消最多导致「结果未知」，不得「永不分叉」）；②调用方 future 不得再触碰任何派生状态（否则取消窗口只是被推后而非消除）；③写通道必须有界，队列满时显式拒绝而非静默堆积。

## 决策

1. **派生状态的应用点唯一收敛到写线程提交后路径。** 每个 `writer_*` 函数在 SQLite 事务 `COMMIT` 之后、返回之前构造 `WriteOutcome { value, effect }`；写线程主循环的统一出口 `deliver` **先应用 `WriteEffect`，再发送 oneshot 回执**。效应应用全部是原子操作（`AtomicUsize::fetch_add` / gauge `set` / 事件发布），不存在部分失败。
   - 代码证据：`crates/repo-wiki/src/store/writer.rs:189`（`fn deliver`）、`crates/repo-wiki/src/store/writer.rs:213`（`fn apply_effect`）、`crates/repo-wiki/src/store/writer.rs:82`（`deliver(respond, writer_insert(...), &ctx)` 唯一出口形态）、`crates/repo-wiki/src/store/model.rs:30`（`struct WriteEffect`）、`crates/repo-wiki/src/store/model.rs:60`（`struct WriteOutcome<T>`）。

2. **`WriteEffect` 显式承载五项派生增量，调用方永不接触。** `epoch_delta`（HNSW 惰性索引版本前移）、`count_delta`（条目计数净增量，可负）、`wiki_hash`（变更集指纹）、`publish`（是否发 `WikiUpdated`）、`event_delta`（`WikiUpdated.delta` = **真实新增**条目数，UPSERT 命中记 0，避免污染 `efficiency-monitor` 的「经验沉淀」分子口径）。`WriteEffect::none()` 是锚点类操作与幂等重放的统一零效应占位。
   - 代码证据：`crates/repo-wiki/src/store/model.rs:29-41`（`WriteEffect` 字段与语义）、`crates/repo-wiki/src/store/model.rs:43-54`（`fn none`）、`crates/repo-wiki/src/store/writer.rs:227-233`（epoch 前移与事件发布分支）。

3. **调用方 future 在 await 回执后不再触碰派生状态。** 门面只做「入口校验 → 变更集指纹 → 有界队列入队 → await 回执」，回执仅携带业务值（`bool` / `WriteReceipt` / `usize` / `IngestSummary` / `WikiEntry`），**不回传 effect**。调用方 future 被取消时，最坏结果是回执丢失（结果未知），而 SQLite 提交与其派生状态已在写线程内同生共死。
   - 代码证据：`crates/repo-wiki/src/store/writes.rs:41-59`（`insert` / `insert_inner`：await 后仅 `map(|_| ())`）、`crates/repo-wiki/src/store/writes.rs:203-213`（`delete`：真实删除 bool 丢弃，计数/epoch 由写线程应用）、`crates/repo-wiki/src/store/writes.rs:5-13`（模块级职责边界自述）。

4. **回执丢失可观测。** `deliver` 中 `respond.send(result).is_err()`（调用方 future 已 drop）时累加 `metrics.write_receipt_dropped`，使「已提交、回执未消费」这一取消窗口命中在监控面可见，而非静默。
   - 代码证据：`crates/repo-wiki/src/store/writer.rs:201-205`（回执丢弃计数）。

5. **写通道改为有界 `tokio::sync::mpsc`，容量来自 `WikiConfig.write_queue_capacity`。** 默认 1024（初版估值，待基准校准）。`enqueue` 以 `try_send` 同步入队：队列满返回 `WikiError::WriteQueueFull { capacity }` 并累加 `metrics.write_queue_full`、把 `write_queue_depth` 置为满容量；通道关闭返回 `WikiError::WriteChannelClosed`。**绝不无界堆积**。容量 0 在 tokio mpsc 是 rendezvous 语义、`try_send` 几乎必然 Full，故 clamp 到 1 并 `warn` 告警（配置边界校验）。
   - 代码证据：`crates/repo-wiki/src/store.rs:359-368`（容量 clamp 与 `mpsc::channel(queue_capacity)`）、`crates/repo-wiki/src/store/writes.rs:322-345`（`fn enqueue` 的三态背压）、`crates/repo-wiki/src/types.rs:79-80` 与 `crates/repo-wiki/src/types.rs:93-96`（`write_queue_capacity` 字段与默认值）、`crates/repo-wiki/src/config.rs:95-102`（builder 方法 `write_queue_capacity`）。

6. **写线程为同步上下文，禁止 `.await`。** 事件发布用 `EventBus::publish_blocking`（§4.4 反模式 8：`tokio::spawn` 在 `#[test]` 无 runtime 会 panic）；发布失败仅 `warn`——条目已落库，通知是旁路观测面，不得因广播通道满把成功的写入报成失败。`publish_wiki_updated` 在取 `bus` 锁后立即 `drop(guard)`，不持锁跨发布。
   - 代码证据：`crates/repo-wiki/src/store/writer.rs:246-262`（`fn publish_wiki_updated`）、`crates/repo-wiki/src/store/writer.rs:75`（`rx.blocking_recv()` 主循环）。

7. **队列深度的入队观测点固定在 `enqueue` 内。** 深度取 `max_capacity() - capacity()`（已占用槽数），成功入队即刷新；队列满时置为 `max_capacity()`，使 `write_queue_depth` 语义在两条路径上一致。
   - 代码证据：`crates/repo-wiki/src/store/writes.rs:326-327`（深度计算）、`crates/repo-wiki/src/store/writes.rs:334-336`（满队列深度置位）。

## 备选方案

- **调用方重试/补偿取消窗口**：放弃。派生状态的一致性责任被推给每个调用方，各自实现必然漂移；且「SQLite 已提交、派生状态丢失」的窗口依旧存在，只是换了个触发方式。
- **回执里带上 effect，由调用方应用**：放弃。effect 一旦交到调用方 future，取消窗口原样复现（调用方可能在 apply 之前被取消），且违反「派生状态生死收敛到写线程」的核心约束。
- **先发回执、后应用 effect（收窄窗口）**：放弃。「回执先到、效应后到」是更窄但同样真实的竞态，且调用方拿到回执即认为写入完成、可能立即发起依赖该写入的读——读到的仍是旧派生状态。
- **用 outbox 关联提交序号做异步补偿**：放弃（本期）。需要额外的持久化表与重放器，超出单 crate 提交边界修复的复杂度预算；且派生状态本身是内存态（`AtomicUsize` + gauge），outbox 语义更适用于跨进程事件（该模式在 ADR-353 的 GSOE 状态库中另有其形）。
- **写通道保留无界，改用信号量限并发**：放弃。信号量只限「同时在跑」，不限制「已入队未执行」的堆积量；洪峰下内存增长仍无上界。容量有界的 mpsc 同时给出「排队深度」这一可观测量。

## 迁移与回滚

- 本 ADR 对应实现提交 `a04681d2`，为纯重构：SQLite schema 零变更，既有读写 API 签名不变（`insert` / `upsert_current` / `insert_batch` / `delete` / `archive` / `create_anchor` / `resolve_anchor` / `mark_dangling` 的对外签名与语义保持）。
- `write_queue_capacity` 是**加性**配置字段（`#[serde(default = "default_write_queue_capacity")]`），旧配置文件反序列化自动取 1024，无需迁移脚本；回滚只需移除字段与默认值即可回到旧行为。
- 队列语义变化：写满时**从「阻塞等待」变为「显式失败」**。这是对外可见的行为变化，调用方需处理 `WikiError::WriteQueueFull`；默认容量 1024 与既有写入速率相称，现网不会触发。
- 回滚方式：revert `a04681d2` 即可，无实现代码外溢（不涉及其他 crate、不涉及 schema）。回滚将重新引入 D-01/D-04 取消窗口与无界堆积，ADR-349 的 `write_cancellation_contract` 契约测试会随之转红——该测试是本决策的回归锁，不得删除。

## 后果

- **正向**：repo-wiki 写路径获得「SQLite 提交 ↔ 派生状态」强一致性——`hnsw_epoch`、条目计数 gauge、`WikiUpdated` 事件三者不再可能与 DB 分叉；dense 检索不再静默漏条目；取消窗口从「静默数据不一致」降级为「结果未知但状态自洽」，且回执丢失有独立计数可观测。写通道有界后，写入洪峰获得显式背压信号（`write_queue_full` / `write_queue_depth`）而非无声的内存膨胀。
- **负向**：写满队列时写入失败（`WriteQueueFull`）而非无限等待，调用方需具备重试或降级路径；写线程成为派生状态的唯一写入点，未来的派生状态扩展（如新的索引版本号）必须经 `WriteEffect` 扩展而不能由调用方私改，否则一致性纪律即被绕过。
- **口径提示**：`write_queue_capacity` 的默认值 1024 是**初版估值**，待基准校准（`crates/repo-wiki/src/types.rs:77-78` 与 `crates/repo-wiki/src/config.rs:97` 均自陈「待基准校准,Task 12 收口时定稿」）。本文不登记经校准的数值。
