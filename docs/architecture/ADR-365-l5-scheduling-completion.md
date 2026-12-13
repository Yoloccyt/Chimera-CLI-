# ADR-365：L5 调度补齐——幂等键 / 排队观测 / 重试预算 / per-class 熔断 / CPU 分块可取消 / run 级报告 / 取消终态归一（DEC-L5-62 ~ DEC-L5-68）

- 状态：Accepted
- 日期：2026-12-11
- 决策键：DEC-L5-62、DEC-L5-63、DEC-L5-64、DEC-L5-65、DEC-L5-66、DEC-L5-67、DEC-L5-68
- 关联：ADR-349（取消窗口 / ingest 原子性）、ADR-354（L0 工作流契约与 `WorkflowPortConfig` 资源界语义——本 ADR **不改 L0 trait**）、ADR-355（共享 DAG 内核；本 ADR 的调度语义全部落在 L5 适配层）、ADR-345（取消 drain 与 ResourceGate）、ADR-271（release `panic = "abort"` ⇒ 只承诺协作式取消）、ADR-347（公开面三态与文档如实纪律）、ADR-364（同波次 P2，`permit_wait_ms` span 字段与直方图同口径）、ADR-361（同波次 P3，`error_code` 与审计行同源）、ADR-360（同波次 P1，`workflow_config_to_port_config` 用 `..WorkflowPortConfig::default()` 承接新字段）、ADR-363（同波次 P6）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（Task 5 / SubTask 5.1~5.7，spec §5.2.4，诊断 N-07 / N-08A）；进展报告 `docs/reports/l5-followup-progress.md`（W-V7：P5 调度补齐 5.1+5.2 / 5.5+5.6 / 5.7 补遗三节）

## 背景

L5 波次（ADR-340~364）收口后，`repo-wiki` 的工作流面在**类型与执行**上已完整，但**调度语义**有七处缺口（诊断 N-07 / N-08A）：

- **无提交幂等**：重复提交（网络重试 / 编排层重放）会重复写库、重复发事件、重复计费。
- **排队等待不可观测**：`ResourceGates` 的 permit 等待与启动间隔 limiter 等待既不进 span 也不进指标，「卡在资源门还是卡在启动间隔」不可回答；诊断 N-08「读池 2 vs `db_read_concurrency` 8 不匹配」正需要这条观测才能定档。
- **无 run 级重试预算**：重试只受单节点 `max_attempts` 约束，一个 8 节点 DAG 的最坏重试量是 `8 × max_attempts`，无运行级上界。
- **无 per-class 失败率熔断**：某一资源类别（如 `DbWrite`）持续失败时，后续同类别节点仍会逐个排队、逐个失败。
- **CPU 节点不可取消**：`run_cpu_via_bridge` 把整个节点工作塞进**一个**闭包交给 `bridge().spawn_compute_batch`，该调用**同步阻塞** ⇒ 节点 future 内**没有 await 点** ⇒ 内核 `wrap_node` 的 `tokio::select!` 取消臂无点可折；批完成后也**没有**取消检查，一个已被取消的运行其 CPU 节点仍会返回 `Ok` 并被记为 `Succeeded`。
- **无 run 级聚合报告**：`WorkflowPort::snapshot` 只回「运行终态 + 每节点终态/尝试次数/错误摘要」，回答不了「跑了多久 / 被哪个稳定错误码打掉 / 排了多久资源门 / 产出了什么 digest」；调用方为拿一个耗时必须直读 SQLite。
- **取消终态不一致（缺陷）**：同一个「节点被取消」有两条到达路径，只有一条被正确记账 —— 内核 drop 节点 future 走 `Termination::Cancelled` ⇒ `"cancelled"`；节点 future **自报** `Err(WorkflowError::Cancelled)` 走 `Termination::Completed(Err(Cancelled))` ⇒ 被 `commit` 按信封一律归类为 `"failed"`。于是节点/运行终态**取决于竞态**（`run_cpu_chunked` 的块间 `yield_now().await` 正是两条路径的竞争点），且两条早退路径（重试环顶部、limiter 等待取消）**零终态审计行**。

**本波次的硬约束**是「默认配置下行为与现状逐字等价」+「不改 L0 `WorkflowPort` trait」+「零 crate / 零 feature flag / 零 NexusEvent 变体 / 零 `Cargo.toml` 变更」。**唯一例外是 SubTask 5.7**：它是语义修正，**改变了默认配置下的可观测行为**（见 DEC-L5-68 的显式披露）。

## 决策

1. **DEC-L5-62（5.1 提交幂等键，**默认关**）：`WorkflowPortConfig.idempotency_enabled` 默认 `false` 且**不进 `validate()`**；`RunRegistry` 增 `by_key` 索引，命中返回既有 `run_id`。**
   - **WHY 默认关**：「同一份提交第二次调用不再产生新运行」对既有调用方是**行为变更**；默认关保证既有行为逐字等价，且默认路径**连摘要都不计算**（`self.config.idempotency_enabled.then(|| IdempotencyKey::from_submission(..))`）。`false` / `true` 都合法，无 fail-closed 需求。
   - **规范化内容** = `spec.id` + 节点（按 `node.id` 字典序）逐个 `id｜kind 线名｜resource 线名｜priority 线名｜排序后 dependencies｜input_digest` + `inputs`（按 `NodeId` 字典序）的**正文 SHA-256**。**WHY 必须哈希正文而不只信 `input_digest`**：后者由调用方自填，可能与真实正文不一致，只信它会把「内容不同但 digest 相同」的两次提交误判为重复（静默丢一次真实执行）；**WHY 必须排序**：`HashMap` 迭代序不稳定；**WHY 必须显式分隔符**（`0x1F` 字段 / `0x1E` 记录）：否则 `("ab","c")` 与 `("a","bc")` 折叠成同一摘要。线名走 `serde_json::to_string` 去引号，不手写映射表（防与 L0 枚举的 `rename_all` 漂移）。
   - **幂等查表与插入同一次持锁内完成，锁内零 await**；`insert_with_key` 驱逐分支**同步摘除 `by_key`**，返回 `Err` 时不留残留（否则去重会返回一个已不在注册表的 `run_id`，随后 `cancel` / `snapshot` 恒 `InvalidInput`）。
   - **命中时**：返回既有 `run_id`、**不**递增 `runs_submitted`、**不**写运行头审计、**不**新建 `RunHandle`/`SnapshotData`、**不** spawn 驱动任务，递增独立计数器 `idempotent_hits`。
   - **已知边界（登记，不改）**：幂等键只覆盖 `spec` + `inputs`，不覆盖 `handlers`（幂等回答「是不是同一件事」，handler 是执行体不是内容）；幂等索引是**进程内内存态**，不跨进程、不跨重启；驱逐策略仍是「已完成优先」非 LRU。
   - 代码证据：`crates/repo-wiki/src/workflow/config.rs:43`（`idempotency_enabled`）、`crates/repo-wiki/src/workflow/registry.rs:53`（`IdempotencyKey`）、`:75`（`from_submission`）、`:187`（`find_by_key`）、`:206`（`insert_with_key`）、`crates/repo-wiki/src/workflow/telemetry.rs:75`（`idempotent_hits`）、`crates/repo-wiki/src/metrics/registry.rs:83`（注册名 `wiki_workflow_idempotent_hits`）。

2. **DEC-L5-63（5.2 排队等待可观测）：`ResourceGates::acquire` 返回 `(OwnedSemaphorePermit, QueueWaitMetrics)`；`execute` 在短临界区写回 `NodeTrack.permit_wait_ms` / `limiter_wait_ms`；新增 inherent `node_wait_metrics`；直方图 `wiki_workflow_permit_wait_ms`（标签 `resource`）桶显式标注**待校准**。**
   - **WHY 返回 `OwnedSemaphorePermit`**：permit 必须覆盖整个节点执行区间且可移入 `'static` 节点 future，借用型 `SemaphorePermit<'_>` 不满足后者。语义与重构前**逐字等价**：先 `acquire_owned()`（`Err` ⇒ `Transient("resource gate closed")`），再 `limiter.acquire(cancel)`（`LimitOutcome::Cancelled` ⇒ `WorkflowError::Cancelled`），两段分别计时。
   - **`total_wait_ms = permit_wait_ms + limiter_wait_ms`（饱和加法）**，并写进既有 tracing span 字段 `permit_wait_ms` ⇒ 保住 P2-4 既有行为，避免「同名指标两种语义」。
   - **`Option<u64>` 区分「未取到 permit」与「等了 0ms」**；节点存在但尚未取到 permit ⇒ 全 0，未知 run / 未知 node ⇒ `InvalidInput`。
   - **WHY 是 inherent 方法而非 L0 trait 方法**：L0 `WorkflowPort` 只有提交/取消/快照三方法且本波次**禁止改 L0**；等待度量是 L5 实现细节。
   - **桶待校准**：排队等待是分布量，「平均等待」会把「偶尔卡 5s」和「一直卡 5ms」压成同一个数；无生产基线 ⇒ **禁止**写入 `scripts/perf_thresholds.toml` 硬门。
   - 代码证据：`crates/repo-wiki/src/workflow/gates.rs:30`（`QueueWaitMetrics`）、`:108`（`acquire`）、`:119` / `:129`（两段计时）、`crates/repo-wiki/src/workflow/port.rs:142`（`node_wait_metrics`）、`crates/repo-wiki/src/workflow/driver.rs:218`（span `record`）、`:219`（`record_permit_wait`）、`:224` / `:225`（短临界区写回 track）、`crates/repo-wiki/src/workflow/telemetry.rs:30`（`PERMIT_WAIT_BUCKETS_MS` **待校准**）、`:80`（`permit_wait_ms` family）、`crates/repo-wiki/src/metrics/registry.rs:84`（注册名 `wiki_workflow_permit_wait_ms`）。

3. **DEC-L5-64（5.3 run 级重试预算，**默认 0 = 不限**）：`WorkflowPortConfig.max_retry_budget` 默认 `0` 且**不进 `validate()`**；`WikiShared.retry_budget: Arc<AtomicU32>` + `retry_budget_limit`；预算耗尽 ⇒ 终态 `Permanent("retry budget exhausted")`。**
   - **WHY 默认 0 = 不限**：默认路径必须与现状逐字等价；上限为 0 时判定条件短路（`retry_budget_limit > 0`），既不计数也不拦截。
   - **预算判定先于记账**：耗尽的最后一跳必须记 `"failed"` 而非 `"retry_wait"`（否则观测面会把一次调度决策误读成「还在等下一次重试」）；`error_code = None`（预算耗尽是调度决策，不是 `WikiError` 归因）。
   - **跨节点共享**：`Arc<AtomicU32>` 挂在 `WikiShared`（run 级），`consume_retry_budget` 为 CAS 递减；`Permanent` 失败**不消耗**预算。
   - 代码证据：`crates/repo-wiki/src/workflow/config.rs:61`（`max_retry_budget`）、`crates/repo-wiki/src/workflow/driver.rs:114`（`retry_budget_limit` 字段）、`:303`-`:308`（判定先于记账 + 短路）、`:498`（`RETRY_BUDGET_EXHAUSTED` 常量）、`:547`（`consume_retry_budget`）、`crates/repo-wiki/src/workflow/port.rs:462`（由 `config.max_retry_budget` 装配）、`crates/repo-wiki/src/workflow/telemetry.rs:86`（`retry_budget_exhausted`）、`crates/repo-wiki/src/metrics/registry.rs:85`（注册名 `wiki_workflow_retry_budget_exhausted`）。

4. **DEC-L5-65（5.4 per-class 失败率熔断，**默认 `None`**）：新增 `crates/repo-wiki/src/workflow/breaker.rs`，`BreakerPolicy` 字段全私有 + `new` 类型级 fail-closed + `validate` 防御性复检；`FailureRateBreaker` per-class 滑动窗口 `Closed`·`Open`·`HalfOpen`，**锁内零 await**。**
   - **前置判定落在 `execute` 内、`gates.acquire(...)` 之前**（非 `gates.rs` 内部 —— `gates.rs` 只管信号量与启动间隔；熔断必须先于 permit，否则熔断期内仍会占住 permit，把「拒绝」变成「排队」）。
   - **每次 handler 尝试后 `breaker.record(class, result.is_ok())`**（**该点在 5.7 后成为遗留项，见 DEC-L5-68**）。
   - **`BreakerOpen` 的 `Display` 稳定前缀 `"breaker open"`** 提为常量，供测试与观测面同源引用。
   - **默认 `None` ⇒ 永不熔断**：默认配置与现状逐字等价（`default_config_never_rejects_even_under_mass_failures` 钉住）。
   - **拒绝路径**：记 `"failed"` 审计行、**无 `retry_wait` 残留**、`error_code = NULL`、**不消耗重试预算**。
   - 代码证据：`crates/repo-wiki/src/workflow/config.rs:74`（`breaker: Option<BreakerPolicy>`）、`crates/repo-wiki/src/workflow/breaker.rs:50`（`BreakerOpen`）、`:94`（`BreakerPolicy`）、`:114`（`new`）、`:134`（`validate`）、`:223`（`FailureRateBreaker`）、`:231`（`new`）、`:293`（`record`）、`crates/repo-wiki/src/workflow/driver.rs:206`（前置判定先于资源门）、`:512`（`breaker_precheck`）、`crates/repo-wiki/src/workflow/telemetry.rs:92`（`breaker_rejections`）、`crates/repo-wiki/src/metrics/registry.rs:86`（注册名 `wiki_workflow_breaker_rejections`）。

5. **DEC-L5-66（5.5 CPU 分块可取消，`cpu_chunk_size` **默认 0 = 退化单闭包**）：新增 `crates/repo-wiki/src/workflow/chunked.rs`（L5 **本地** trait `ChunkedCpuTask`）+ `register_chunked_cpu_handler`；`cpu_chunk_size > 0` 但未注册 ⇒ **fail-closed `Permanent` 拒绝**。**
   - **WHY 必须由执行体显式 opt-in，适配层不得擅自切分**：`WorkflowTask::run_cpu` 的入参是**不透明字节**，既有生产执行体把整体输入当作一个 JSON 数组解析；「哪些条目属于第 N 块 / 块边界怎么切 / 块间是否有状态依赖」只有执行体知道。适配层按字节偏移切分会**把一个完整条目劈成两半后仍然「成功」返回，静默产出错误结果**。
   - **WHY 不上提 L0**：`WorkflowTask` 是 L0 契约且 L0 有「只减不增」棘轮门；分块执行是 L5 调度实现细节，上提会让所有既有 `WorkflowTask` 实现被迫面对新方法。
   - **WHY 需要 `merge`**：块输出如何合成节点最终输出（`output_digest` 怎么算、artifact ref 怎么并）只有执行体知道；适配层臆造合并规则会让审计面 `output_digest` 与「同一份工作单闭包跑出来的 digest」对不上 —— 比「慢」更坏的**静默语义漂移**。
   - **WHY 未注册必须拒绝而不是静默回退单闭包**：静默回退会让「运维配了分块、执行体却没注册」表现为一次**完全正常**的成功运行 —— 指标为 0、无告警、无错误，**没有任何信号能告诉调用方配置没生效**。显式 `Permanent` 把配置错误变成一次可见的节点失败，且 `Permanent` 不进重试环。
   - **块间语义（这是「CPU 节点可取消」的唯一来源）**：块**内**是同步阻塞计算，内核无法抢占；裁决全部落在**块间**：① `context.cancelled.load(Relaxed)` ⇒ `Err(Cancelled)`；② `Instant::now() > context.deadline` ⇒ `Err(DeadlineExceeded)`；③ `tokio::task::yield_now().await` 给内核一个**真实的 await/drop 点**。**不得用 `spawn_blocking` 包 bridge 调用**（会叠加线程池并**绕过** ComputeBridge 的路由语义）；每一块仍经 `bridge().route(kind, chunk_size)` 决定 plan。
   - **块内 `Err` ⇒ 立即上抛**（不吞、不继续后续块）；**第 0 块即 `Ok(None)` ⇒ `Permanent(CHUNKED_NO_CHUNKS)`**（不静默产出空结果）。
   - **重复注册同 kind ⇒ `Err(WikiError::InvalidInput)`，不覆盖**（覆盖等于静默改变节点产出）。
   - **风险注记（ADR-271）**：根 `Cargo.toml` release profile 为 `panic = "abort"` ⇒ 本波次**只承诺协作式取消**（块间取消检查 + 块间 `yield_now`），**不承诺 panic 隔离**；测试文件头已写明，未写任何 panic 隔离断言。
   - 代码证据：`crates/repo-wiki/src/workflow/config.rs:92`（`cpu_chunk_size`）、`crates/repo-wiki/src/workflow/chunked.rs:39`（`CHUNKED_HANDLER_MISSING_PREFIX`）、`:46`（`CHUNKED_NO_CHUNKS`）、`:57`（`ChunkedCpuTask`）、`crates/repo-wiki/src/workflow/port.rs:108`（`register_chunked_cpu_handler`）、`:52`（`chunked: Arc<Mutex<HashMap<..>>>`）、`crates/repo-wiki/src/workflow/driver.rs:632`（`run_one_attempt` 分派规则）、`:688`（`dispatch_chunked`）、`:719`（`ChunkStep`）、`:745`（`run_cpu_chunked`）、`:795`（`run_chunk_via_bridge`）。

6. **DEC-L5-67（5.6 run 级聚合报告，**inherent 方法，不改 L0 trait**）：新增 `crates/repo-wiki/src/workflow/state.rs`（`NodeReport` / `RunReport`，全 `pub` 字段 + `#[derive(Debug, Clone, PartialEq)]`）；`WikiWorkflowPort::run_report` 以 inherent 方法提供。**
   - **报告是快照/审计的投影，不是第二个真值源**：`error_code` / `duration_ms` / `output_digest` 由 `record_node_observation` 与 `sink.record_node` 收**同一组实参**成对写入，报告面与审计面不各自推断。
   - **节点恒按 `node_id` 字典序**（与既有 `snapshot` 同款确定性理由：观测面会被 diff / 落盘 / 对拍，`HashMap` 迭代序不稳定会让同一份运行两次读出两份不同顺序的报告）。
   - **未知 `run_id` ⇒ `InvalidInput`**；`total` 恒等于 `nodes.len()`；四类终态计数（`succeeded` / `failed` / `skipped` / `cancelled`）与节点终态逐一对拍。
   - **`snapshot_of` 抽函数**：`snapshot` / `node_wait_metrics` / `run_report` 三处共用「锁注册表 → 克隆 `Arc` → 释放」段，写三遍必然漂移。
   - **`node_wait_metrics` 与 `run_report` 并存**：后者是前者的超集；前者因既有测试与调用方按单节点取数而保留，是否退役**待裁决**。
   - 代码证据：`crates/repo-wiki/src/workflow/state.rs:27`（`NodeReport`）、`:54`（`RunReport`）、`crates/repo-wiki/src/workflow/port.rs:168`（`snapshot_of`）、`:198`（`run_report`）、`crates/repo-wiki/src/workflow/driver.rs:565`（`record_node_observation`）。

7. **DEC-L5-68（5.7 取消终态一致性修正 —— **改变了默认配置下的可观测行为**）：新增统一出口 `cancel_exit`；`commit` 把 `Completed(Err(WorkflowError::Cancelled))` 归一为 `"cancelled"` + `Commit::Halt` 且**不补行**；`execute` 的 `AuditSink` 改走 `shared.sink()` 消除重复构造。**
   - **缺陷事实（复现证据）**：`cargo test -p repo-wiki --no-fail-fast --jobs 2` 连续 4 次中 1 次 `thread 'cancel_between_chunks_stops_the_remaining_chunks' panicked at` `crates/repo-wiki/tests/workflow_cpu_cancel_chunked.rs:447:5`（原始 panic 行用 Windows 反斜杠路径；断言 `node_state(...) == Cancelled`，实得 `Failed`）。
   - **BEFORE / AFTER**：
     | 面 | BEFORE | AFTER |
     |---|---|---|
     | `commit` 终态归类 | `Completed(Err(Cancelled))` ⇒ `("failed", Some(error.to_string()))` + `Commit::PropagateFailure` | ⇒ `("cancelled", None)` + 快照 `track.state = Cancelled` + `Commit::Halt`；**不补审计行**（终态行由节点 future 侧 `cancel_exit` 负责，避免双写） |
     | 重试环 Err 分支 | `Cancelled` 与其它错误同路：可能消耗 run 级预算、可能记 `retry_wait`、可能退避 | `matches!(error, WorkflowError::Cancelled)` ⇒ 直接 `return cancel_exit(..)`：记 `"cancelled"` 行、`error = None`、`error_code = None`、**不消耗重试预算**、**不进退避**、**不递增 `retry_budget_exhausted`** |
     | 重试环顶部早退 | **零审计行** | `cancel_exit(&sink, &spec, attempt - 1)` ⇒ 恰好一条 `"cancelled"` 终态行 |
     | limiter 等待取消 | **零审计行** | `gates.acquire` 的 `Err(Cancelled)` 臂 ⇒ `cancel_exit(&sink, &spec, 0)` |
     | `derive_run_state` | 已正确（`node_cancelled > 0 ⇒ Cancelled`） | **不改** |
   - **载荷口径**与内核 `Termination::Cancelled` 分支**逐字同款**：`output` / `duration_ms` / `error` / `error_code` 皆 `None`，`attempts` 取 `.max(1)`。
   - **不变量**：取消路径**不得**产生 `retry_wait` 残留行、**不得**递增 `retry_budget_exhausted`；**每个已进入执行面的节点恰好一条终态审计行**。
   - **⚠️ 显式披露 —— 本项改变了默认配置下的可观测行为**（**语义修正，非零行为变更项**）：
     - 节点**自报** `Err(WorkflowError::Cancelled)` 的节点终态：`Failed` → **`Cancelled`**；
     - 运行终态：`Failed` / `Partial`（取决于竞态）→ **`Cancelled`**；
     - 审计行：两条早退路径由**零行** → 恰好一条 `state = "cancelled"`（`error IS NULL`、`error_code IS NULL`）；另两条由 `state = "failed"` → `state = "cancelled"`；
     - 遥测 `wiki_workflow_nodes_finished{kind,state}`：`(kind, "failed")` → `(kind, "cancelled")`。
     - **不受影响**：`Err(Transient(_))` / `Err(Permanent(_))` / `Err(DeadlineExceeded)` 的记账逐字不变；内核 drop 路径（`Termination::Cancelled`）逐字不变。
   - **两项遗留（如实登记，未改）**：
     1. **`execute` 在 `match result` 之前的 `breaker.record(spec.resource, result.is_ok())` 仍会把「自报取消」记成一次熔断失败样本**。既有注释自陈「内核级 Deadline / Cancelled 终止不经本路径……否则取消会伪装成下游劣化」—— 自报取消此前同样伪装成下游劣化，但本项只裁决终态一致性，**未授权改熔断窗口语义**，故保持原状并登记**待裁决**。
     2. **`run_report` / 快照侧对取消节点的 `duration_ms` / `error_code` / `output_digest` 沿用内核 `Termination::Cancelled` 分支的口径（不写）**；多跳节点在取消后 track 可能保留上一跳的观测值，与内核 drop 路径同款。
   - 代码证据：`crates/repo-wiki/src/workflow/driver.rs:602`（`cancel_exit`）、`:214`（limiter 取消出口）、`:237`（重试环顶部早退出口）、`:289`（重试环 Err 分支出口）、`:395`（`commit` 归一）、`:411`（快照 `track.state = Cancelled`）、`:420`（`Commit::Halt` 且不补行）、`:262`（**遗留** `breaker.record`）。

## 备选方案对比

- **5.1 幂等键默认开**：否决。默认开会让既有调用方「第二次相同提交不再产生新运行」成为行为变更；默认关保证逐字等价且默认路径零摘要开销。
- **5.1 幂等键只哈希调用方自填的 `input_digest`**：否决。会把「内容不同但 digest 相同」的两次提交误判为重复 —— 静默丢一次真实执行，是最坏的一类去重 bug。
- **5.1 幂等键不排序 / 不加显式分隔符**：否决。`HashMap` 迭代序不稳定会让同一提交两次求键不同（去重恒不命中）；无分隔符会让 `("ab","c")` 与 `("a","bc")` 折叠成同一摘要。
- **5.2 等待度量塞进 L0 `WorkflowPort` trait**：否决。本波次禁止改 L0；且等待度量是 L5 实现细节，进契约层会让其它端口实现被迫补齐。
- **5.2 只记平均等待**：否决。「偶尔卡 5s」与「一直卡 5ms」会被压成同一个数；必须用直方图。
- **5.2 直方图桶直接写进 `scripts/perf_thresholds.toml`**：否决。无生产基线；且重定桶等于换一条新时间序列（旧样本不迁移）。
- **5.3 重试预算默认非 0**：否决。会把默认路径的最大重试量从「单节点 `max_attempts`」静默收紧。
- **5.3 预算耗尽后记 `retry_wait`**：否决。观测面会把一次调度决策误读成「还在等下一次重试」；判定必须先于记账。
- **5.4 熔断判定放在 `gates.rs` 内部**：否决。`gates.rs` 只管信号量与启动间隔；熔断若在 permit 之后判定，熔断期内仍会占住 permit，把「拒绝」变成「排队」。
- **5.4 熔断默认开启（保守阈值）**：否决。默认配置必须与现状逐字等价。
- **5.5 适配层按字节偏移切分输入**：否决。会改坏执行体的解析语义，**最坏情况把一个完整条目劈成两半后仍然「成功」返回**。
- **5.5 `ChunkedCpuTask` 上提 L0**：否决。L0 有「只减不增」棘轮门；上提会让所有既有 `WorkflowTask` 实现被迫面对新方法。
- **5.5 未注册分块执行体时静默回退单闭包**：否决。「配了分块却没生效」在观测面上完全不可见（运行成功、指标为 0、无告警）。
- **5.5 用 `spawn_blocking` 包 bridge 调用以获得取消点**：否决。会叠加一层线程池并**绕过** ComputeBridge 的路由语义（`route` 决策 + 饱和三态分流 + 专用池），违反「ComputeBridge 唯一路由入口」铁律。
- **5.5 承诺块内 panic 隔离**：否决。release profile 为 `panic = "abort"`（ADR-271），`spawn_compute_batch` 的逐项 `catch_unwind` 在该档不生效；只承诺协作式取消。
- **5.6 把报告加进 L0 `WorkflowPort` trait**：否决。本波次禁止改 L0；报告是 L5 观测面的投影。
- **5.6 报告字段由报告面自行推断（不从审计/track 同源取）**：否决。会形成第二个真值源，报告与审计随时间漂移。
- **5.7 取消终态不一致不改（维持现状）**：否决。节点/运行终态**取决于竞态**，且两条早退路径零终态审计行 —— 后者与 P2 可观测性目标直接冲突。
- **5.7 `commit` 侧补一条 `"cancelled"` 审计行**：否决。节点 future 侧的 `cancel_exit` 已写终态行，`commit` 再补会造成同一节点两行终态。
- **5.7 顺带修 `breaker.record` 的取消样本口径**：否决（**未授权**）。本项只裁决终态一致性；改熔断窗口语义属独立变更，混进来会把「语义修正」与「熔断口径变更」绑成一个不可单独 revert 的提交。已登记为待裁决。

## 后果

- **正向**：七项调度语义缺口全部关闭；默认配置与现状**逐字等价**（除 5.7 的显式行为修正）；四项能力默认关闭/默认不限（`idempotency_enabled=false` / `max_retry_budget=0` / `breaker=None` / `cpu_chunk_size=0`）⇒ 每项都可独立上线、独立回滚；`run_report` 让调用方不必为拿一个耗时去直读 SQLite。
- **负向**：**5.5 生产零消费者**（`ChunkedCpuTask` 无生产注册，见风险节）；**5.7 改变了默认配置下的可观测行为**（自报取消由 `failed` 改 `cancelled`）；`node_wait_metrics` 与 `run_report` 并存；`PERMIT_WAIT_BUCKETS_MS` 待校准；幂等索引是进程内内存态、不跨重启。
- **口径提示**：本 ADR **不登记**任何易漂计数（crate 数 / 事件数 / 测试总数以权威源现取为准）。
- **无 NexusEvent 变体变更、无性能阈值变更、无 crate 数变更、无 schema 变更、无 `Cargo.toml` 变更、无 feature flag 变更、无 L0 变更、无 `nexus-compute` 变更。**

## 风险

- **5.5 生产零消费者（已登记，未规避）**：分块能力**已就位、生产零消费者**。当前没有任何生产 `WorkflowTask` 注册 `ChunkedCpuTask`（全仓 `register_chunked_cpu_handler` 调用点**全部在 `crates/repo-wiki/tests/workflow_cpu_cancel_chunked.rs`**），且 `cpu_chunk_size` 默认 `0` ⇒ 生产 CPU 节点逐字走现状单闭包路径。**精确接线落点**（后续波次按此三处一次性落地）：
  1. `crates/gsoe-evolution/src/workflow_adapter.rs:310` —— `FitnessEvaluateTask::run_cpu` 改为按 `chunk_index` / `chunk_size` 切片评估（`Ok(None)` 表示越界）；`SpecValidateTask::run_cpu`（`:196`）因输入是单个 spec、无分块语义，**不接线**。
  2. `crates/gsoe-evolution/src/workflow_adapter.rs:141` —— `GsoeWorkflowHandlers::into_registry` 需**同时**产出 `Arc<dyn ChunkedCpuTask>`（复用同一 `sinks`，`merge` 汇总各块并沿用现有 `sha256_hex` digest 口径）。
  3. `crates/chimera-cli/src/composition.rs:881` —— `WorkflowPlane::get` 内 `WikiWorkflowPort::open(...)` 之后调用 `port.register_chunked_cpu_handler(..)`；同时 `crates/chimera-cli/src/config_mapping.rs:175` 的 `workflow_config_to_port_config` 需新增 L10 `WorkflowConfig.cpu_chunk_size` 映射（当前靠 `..WorkflowPortConfig::default()` 落 `0`）。
  **接线前置条件**：接线后 `cpu_chunk_size > 0` 而执行体未注册会**直接 fail-closed 拒绝节点**，故配置面与注册面必须**同批**落地。
- **5.7 遗留：取消仍会 `breaker.record(class, false)`（已登记，待裁决）**：`crates/repo-wiki/src/workflow/driver.rs:262` 在 `match result` 之前记录熔断样本，自报取消被计为一次失败。默认 `breaker = None` ⇒ 默认配置下零影响；仅当后续波次启用熔断时才会把取消计入失败率窗口。
- **5.5 块内 panic 不可隔离（ADR-271）**：若生产执行体存在 panic 风险，须先在执行体侧自证不 panic；分块**不提供**隔离保证。
- **5.1 幂等索引跨重启失效**：重启后重复提交会重新执行；若需跨进程幂等须引入持久层（超出本波次范围）。
- **5.2 `PERMIT_WAIT_BUCKETS_MS` 重定桶成本**：重定桶等于换一条新时间序列（旧样本不迁移），须先有真实分布。
- **既有红不加剧**：本波次未修任何前序既有红（`audit_fnlen.py --check` 全仓 rc=1 的 3 条全在 `chimera-cli`、G-78 / G-105 / G-33 既有红），本任务净影响 0。

## 验证

| 命令 | rc | 结果 |
|---|---:|---|
| `cargo test -p repo-wiki --test workflow_idempotency --test workflow_queue_wait_metrics --no-fail-fast` | 0 | **7 + 4 = 11 passed / 0 failed** |
| `cargo test -p repo-wiki --test workflow_retry_budget --test workflow_breaker --no-fail-fast` | 0 | **7 + 15 = 22 passed / 0 failed** |
| `cargo test -p repo-wiki --test workflow_cpu_cancel_chunked --test workflow_run_report --no-fail-fast` | 0 | **9 + 10 = 19 passed / 0 failed** |
| `cargo test -p repo-wiki --test workflow_cancel_terminal_parity --no-fail-fast --jobs 2` | 0 | **7 passed / 0 failed / 0 ignored** |
| `workflow_cpu_cancel_chunked` + `workflow_cancel_terminal_parity` × **20**（竞态消除证明） | 0 | **20 次全绿 / 0 次失败** |
| `cargo test -p repo-wiki --no-fail-fast --jobs 2`（5.7 收口时点） | 0 | **47 target / 465 passed / 0 failed / 8 ignored** |
| `cargo test -p repo-wiki --no-fail-fast --jobs 2`（8.1 后终值） | 0 | **48 target / 501 passed / 0 failed / 8 ignored** |
| `cargo test -p chimera-cli --test l5_config_mapping_contract --no-fail-fast` | 0 | **12 passed / 0 failed**（加 4 个字段未破坏 P1 契约；`workflow_config_to_port_config` 用 `..WorkflowPortConfig::default()`） |
| `cargo check --workspace --jobs 2` | 0 | 通过 |
| `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning**（未加任何 `#[allow]`） |
| `cargo fmt -p repo-wiki -- --check` | 0 | 通过 |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines`（`execute` 中途曾达 212 行，抽 `breaker_precheck` / `run_one_attempt` / `record_node_observation` 后回到红线内） |
| `py scripts/audit_fnlen.py --check` | 1 | **既有红**：NEW/GROWTH 与基线逐字一致（3 条全在 `chimera-cli`），未加剧 |

**红 → 绿证据**：实现前各 target 的红因全部为「目标 API 未实现」（`E0432 unresolved import repo_wiki::workflow::{registry,gates,chunked,state,breaker}`、`E0560 no field idempotency_enabled / max_retry_budget / breaker / cpu_chunk_size`、`E0599 no method named node_wait_metrics / run_report / record_permit_wait / register_chunked_cpu_handler`）；5.7 的红为**终态断言不符**（4 条 `left: Failed / right: Cancelled`），用例 5~7（既有语义基线）在实现前即绿、实现后仍绿。

## 回滚

- **5.1 ~ 5.6 各自独立可回滚**：每项对应一组新增文件 + `config.rs` 的一个字段 + `driver.rs` / `port.rs` 的若干调用点；回滚某一项只需 revert 该项文件组。**或**仅把配置改回默认值（`idempotency_enabled=false` / `max_retry_budget=0` / `breaker=None` / `cpu_chunk_size=0`）即逐字等价现状。
- **5.7 可独立回滚**：`git revert` 本项改动即回到「自报取消记 `failed`、两条早退路径零审计行」形态；无 schema 变更、无数据迁移成本。**注意**：回滚 5.7 会恢复竞态（`workflow_cpu_cancel_chunked` 的 `cancel_between_chunks_stops_the_remaining_chunks` 会重新变为 flaky）。
- **测试**：删除 `crates/repo-wiki/tests/workflow_{idempotency,queue_wait_metrics,retry_budget,breaker,cpu_cancel_chunked,run_report,cancel_terminal_parity}.rs`（**不得**在回滚时保留它们）。
- **文档**：revert `docs/architecture/adr_index.md` 的 ADR-365 行、`CHANGELOG.md` 的 P5 条目、`docs/reports/l5-followup-progress.md` 的 W-V7 P5 三节。
- **无台账需同步回滚**：本 ADR 未改 `scripts/*` 任何基线文件。

### 回滚触发条件（2026-12-11 追加）

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定，禁止「视情况」这类空泛表述）：

1. `cargo test -p repo-wiki --test workflow_idempotency --test workflow_queue_wait_metrics --test workflow_retry_budget --test workflow_breaker --test workflow_cpu_cancel_chunked --test workflow_run_report --test workflow_cancel_terminal_parity --no-fail-fast` 退出码 ≠ 0（5.1~5.7 任一能力契约破）。
2. `cargo test -p repo-wiki --test l5_contract --no-fail-fast` 退出码 ≠ 0（取消 / 超时 / 背压的全局守恒与非终态零残留破）。
3. `cargo test -p repo-wiki --test workflow_dag_contract --test workflow_cancellation --test workflow_limiter_cancellation --test workflow_index_rebuild --no-fail-fast` 出现**新增** failed（默认配置下与重构前不再逐字等价）。
4. 默认配置（`breaker = None`）下指标 `wiki_workflow_breaker_rejections_total` 出现 > 0 样本（熔断器在未启用时被误触发）。
5. 默认配置（`max_retry_budget = 0` = 不限）下审计表 `workflow_node_audit.error` 列出现 `retry budget exhausted` 文案行（预算路径在上限为 0 时未短路）。
6. 默认配置（`cpu_chunk_size = 0`）下出现 `CHUNKED_HANDLER_MISSING_PREFIX` 前缀的 `Permanent` 失败（分块分派在未启用时被误走）。

## 附：代码证据锚点漂移注（W-V8 H11，2026-12-13）

> **追加口径**：本小节由 W-V8 波次「`driver.rs` 行号锚点漂移处置」于 2026-12-13 **在文件末尾追加**；本 ADR 的**任何既有段落、表格、决策键与验证记录均未修改、未删除、未重排**。本节只登记正文所引 `crates/repo-wiki/src/workflow/driver.rs` 行号锚点的现势位置与漂移来源，**不改写正文里的锚点文字**。
>
> **取证口径**：现势 = 实读工作树 `crates/repo-wiki/src/workflow/driver.rs`（2026-12-13 现取：1,331 行 / 57,709 B / LF）；「拆分前」= `tmp/wv8_h11_driver_BEFORE.rs`（H11 拆分前工作树快照，1,178 行）；另参照 `git show HEAD:crates/repo-wiki/src/workflow/driver.rs`（`cd95734d`，1,132 行）。
>
> **漂移来源判定**：**H11 拆分** = 该锚点在 H11 之前逐字指向所声明内容、位移由 H11 拆分造成；**拆分前已陈旧** = 该锚点在 H11 之前的快照里已不指向所声明内容，且所指内容在 H11 前后行号未变；**两者兼有** = 拆分前已陈旧，且所指内容亦被 H11 位移。

| 原锚点 | 原指向内容 | 现势行号 | 漂移来源 | 现势证据片段 |
|---|---|---|---|---|
| `driver.rs:218`（§5.2） | span `record` | `:575`（`record_queue_wait` 内） | 两者兼有（拆分前 `:654`） | `575` = `span.record("permit_wait_ms", wait.total_wait_ms);` |
| `driver.rs:219`（§5.2） | `record_permit_wait` | `:576` | 两者兼有（拆分前 `:655`） | `576` = `telemetry.record_permit_wait(&resource_wire(spec.resource), wait.total_wait_ms);` |
| `driver.rs:224` / `:225`（§5.2） | 短临界区写回 track | `:578`-`:581` | 两者兼有（拆分前 `:657`-`:660`） | `578` = `let mut data = snapshot.lock().unwrap_or_else(\|e\| e.into_inner());`；`580` = `track.permit_wait_ms = Some(wait.permit_wait_ms);` |
| `driver.rs:114`（§5.3） | `retry_budget_limit` 字段 | `:116` | 拆分前已陈旧（拆分前亦为 `:116`；HEAD `:114`） | `116` = `pub(super) retry_budget_limit: u32,` |
| `driver.rs:303`-`:308`（§5.3） | 判定先于记账 + 短路 | `:1302`-`:1316`（判定 `:1306`、耗尽出口 `:1307`-`:1315`） | 两者兼有（拆分前 `:265`-`:283`） | `1306` = `if retryable && !exhausted && retry_budget_limit > 0 && !consume_retry_budget(retry_budget) {` |
| `driver.rs:498`（§5.3） | `RETRY_BUDGET_EXHAUSTED` 常量 | `:369` | 两者兼有（拆分前 `:448`） | `369` = `const RETRY_BUDGET_EXHAUSTED: &str = "retry budget exhausted";` |
| `driver.rs:547`（§5.3） | `consume_retry_budget` | `:463` | 两者兼有（拆分前 `:542`） | `463` = `fn consume_retry_budget(budget: &AtomicU32) -> bool {` |
| `driver.rs:206`（§5.4） | 前置判定先于资源门（`breaker_precheck` 调用点） | `:200` | 拆分前已陈旧（拆分前亦为 `:200`；HEAD `:198`） | `200` = `if let Err(error) = breaker_precheck(breaker.as_ref(), &spec, &telemetry, &sink) {` |
| `driver.rs:512`（§5.4） | `breaker_precheck` | `:383` | 两者兼有（拆分前 `:462`） | `383` = `fn breaker_precheck(` |
| `driver.rs:632`（§5.5） | `run_one_attempt` 分派规则 | `:725`（fn 定义）/ `:741`-`:755`（分派规则） | 两者兼有（拆分前 `:804` / `:821`-`:833`） | `742` = `if cpu_chunk_size > 0 {`；`743` = `dispatch_chunked(`；`754` = `run_cpu_via_bridge(cpu_task_kind, handler, input, context).await` |
| `driver.rs:688`（§5.5） | `dispatch_chunked` | `:781` | 两者兼有（拆分前 `:860`） | `781` = `async fn dispatch_chunked(` |
| `driver.rs:719`（§5.5） | `ChunkStep` | `:812` | 两者兼有（拆分前 `:891`） | `812` = `enum ChunkStep {` |
| `driver.rs:745`（§5.5） | `run_cpu_chunked` | `:838` | 两者兼有（拆分前 `:917`） | `838` = `async fn run_cpu_chunked(` |
| `driver.rs:795`（§5.5） | `run_chunk_via_bridge` | `:888` | 两者兼有（拆分前 `:967`） | `888` = `async fn run_chunk_via_bridge(` |
| `driver.rs:565`（§5.6） | `record_node_observation` | `:481` | 两者兼有（拆分前 `:560`） | `481` = `fn record_node_observation(` |
| `driver.rs:602`（§5.7） | `cancel_exit` | `:695` | 两者兼有（拆分前 `:774`） | `695` = `fn cancel_exit(` |
| `driver.rs:214`（§5.7） | limiter 取消出口 | `:208` | 拆分前已陈旧（拆分前亦为 `:208`；HEAD `:206`） | `208` = `Err(WorkflowError::Cancelled) => return cancel_exit(&sink, &spec, 0),` |
| `driver.rs:237`（§5.7） | 重试环顶部早退出口 | `:1215`-`:1218` | 两者兼有（拆分前 `:220`-`:222`） | `1217` = `return AttemptOutcome::Terminal(cancel_exit(sink, spec, attempt - 1));` |
| `driver.rs:289`（§5.7） | 重试环 Err 分支出口 | `:1297`-`:1299` | 两者兼有（拆分前 `:259`-`:260`） | `1298` = `return AttemptOutcome::Terminal(cancel_exit(sink, spec, attempt));` |
| `driver.rs:395`（§5.7） | `commit` 归一 | `:266` | 两者兼有（拆分前 `:345`） | `266` = `Termination::Completed(Err(WorkflowError::Cancelled)) => ("cancelled", None),` |
| `driver.rs:411`（§5.7） | 快照 `track.state = Cancelled` | `:282` | 两者兼有（拆分前 `:361`） | `282` = `"cancelled" => track.state = WorkflowNodeState::Cancelled,` |
| `driver.rs:420`（§5.7） | `Commit::Halt` 且不补行 | `:291` | 两者兼有（拆分前 `:370`） | `291` = `Termination::Completed(Err(WorkflowError::Cancelled)) => Commit::Halt,` |
| `driver.rs:262`（§5.7 / §8 遗留项） | 遗留的内联 `breaker.record(class, false)` 调用点 | 调用点 `:1237`（已改为 `record_breaker_outcome`）；`breaker.record` 实现体 `:447` / `:452` | 拆分前已陈旧（该内联点已由 ADR-371 DEC-L5-90 抽取；拆分前 `:262` 实为 `last_error = error.clone();`） | `1237` = `record_breaker_outcome(breaker.as_ref(), spec.resource, &result);`；`447` = `Ok(_) => breaker.record(resource, true),` |

**补充说明**：

- 「拆分前已陈旧」的 3 条（`:114` / `:206` / `:214`）所指内容在 H11 前后行号**未变**（`:116` / `:200` / `:208`），即 H11 未位移它们；其陈旧来自更早的批次（文件头部 +2 行与 `execute` 内联抽取）。
- `driver.rs:262` 的原指向内容（内联 `breaker.record`）已**不存在**：ADR-371 DEC-L5-90 已把该调用点抽取为 `record_breaker_outcome`，本表按「调用点现势 `:1237` + 实现体 `:447` / `:452`」如实登记，不臆造「同一语句仍在 `:262`」。
- 同名锚点亦镜像于 `docs/architecture/adr_index.md` 的 ADR-365 行；索引文件本次**未改**（处置口径见 `docs/reports/l5-followup-progress.md` 的 `## W-V8：P9 代码证据锚点漂移处置` 节）。
- 本节**不改变**本 ADR 任何决策（DEC-L5-62~68）与其验证记录；锚点现势仅供读者回读代码。
