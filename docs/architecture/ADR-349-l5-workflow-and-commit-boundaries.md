# ADR-349：L5 工作流与提交边界

- Status: Proposed（Task 0 草案；Task 12 统一登记与状态收口）
- Date: 2026-11-30
- Decision key: D-01 / D-02 / D-03 / D-05 / D-06
- Scope: repo-wiki、gsoe-evolution、L0/L0-B 工作流契约与 L10 装配
- 编号分配：`adr_index.md` 与 `docs/architecture/ADR-*.md` 现取最大号均为 348；分配前全仓检索 `ADR-349` 为 0 命中。本任务不更新索引，留给 Task 12。

## 背景

L5 近期已完成 ADR-334~348 的职责与依赖收敛，本轮不再拆 crate，只修复仍存在的提交和调度边界：

- **D-01**：WikiStore 在写线程提交 SQLite 后，才由调用方 future 更新 HNSW epoch、计数和事件。调用方在 oneshot 回执前取消，已提交数据会永久留在旧 dense 索引中。
- **D-02**：`with_read_conn_sync` 向调用方暴露 `&mut Connection`，读连接没有 `query_only` 保护，可绕过唯一写线程。
- **D-03**：`wiki --ingest` 逐条写条目和锚点，Task 锚点的 `entity_id` 与条目 ID 不一致，且中途失败会留下部分状态。
- **D-05**：公开 `evolve_once` 直接提交，绕过 collector、formal gate 与 breaker；配置中的 formal 开关没有形成引擎唯一安全入口。
- **D-06**：GSOE 先修改策略、世代和信号，再 await 事件发布，提交路径存在取消半提交窗口。

计划同时要求 L5 工作流具备真实依赖 DAG，但不能复制 L7 `PlanRunner`，也不能建立第二套 CPU/IO 派发策略。

## 决策

1. **Wiki 提交后果归写线程**。写命令返回 `WriteOutcome { receipt, effect }`；SQLite 事务提交后，由写线程同一后续路径更新 epoch、计数、gauge，并同步发布审计事件。异步 API 只发送命令和等待回执，不在 await 后修改派生状态。取消最多使调用方“结果未知”，不得使 DB 与索引状态分叉。
2. **写队列有界，读连接真正只读**。写通道使用有界 `tokio::sync::mpsc` 并暴露深度/等待/取消指标；所有读连接打开时设置 `PRAGMA query_only=ON`，公共闭包签名收为 `FnOnce(&Connection)`。唯一写入口仍是写线程。
3. **Quest 沉淀是单事务领域操作**。生成确定性 Quest 摘要条目（`entry_id=quest_id`）与 Completed Task 条目（`entry_id={quest_id}::{task_id}`）；Quest/Task 锚点 `entity_id` 与条目 ID 完全一致。一个 `IngestQuest` 写命令在一个事务内提交条目、FTS、锚点和回执，失败全部回滚，重复 ingest 保持幂等。
4. **GSOE 仅保留 guarded 提交入口**。删除公开无门 `evolve_once`，提供注入 collector/breaker 的 `evolve_once_guarded`。proposal、candidate digest、base generation、signal counts 与 evidence 绑定复核先于任何状态变更；Skipped/Violated/breaker 拒绝时策略、世代、信号和 pending proposal 均不提交。紧急回滚不得恢复公共无门入口；确需测试便利时，只允许 `#[cfg(test)]` 内部控制入口，且仍须经过同一 formal gate/breaker。
5. **GSOE 提交点无 await**。`commit_evolution` 改为同步提交，状态变更后使用 `publish_blocking`，消除状态修改与事件发布之间的取消点。持久化阶段再以独立 SQLite snapshot + outbox + revision CAS 恢复状态；pending proposal 不持久化。
6. **计算路由唯一经 ComputeBridge**。通用工作流契约放 L0，通用 DAG 内核从 L7 抽取到 L0-B `nexus-compute::workflow`；L5 `repo-wiki::workflow` 只保留领域 handler、持久化审计和遥测。所有 CPU/IO 执行必须经 `nexus_compute::ComputeBridge::route`，L5 不创建线程池、actor 或第二套派发策略。
7. **L5 领域 DAG 只负责依赖与运行态**。它负责任务依赖、优先级、取消、deadline、有限重试和结果聚合；资源路由仍归 ComputeBridge，工程验证 DAG 仍归 Python `govd`，三者不互相替代。共享内核领域无关，不引用 L5/L7 业务类型。
8. **R2 不扩大**。保持 CLI feature `r2_unfreeze` 默认关闭，不启用 Python RL 训练服务，不增加 R2 冻结范围外能力。formal 门是安全收紧，不构成自动解冻；没有真实观测的属性继续 Skipped 并 fail-closed。

## 备选方案

- **调用方取消后补偿重建/回滚**：拒绝。取消可能发生在任意 poll 边界，补偿 future 本身也可能被取消；已广播事件亦无法收回。
- **只给读连接加文档约束或保留 `&mut Connection`**：拒绝。类型和 SQLite 双层约束都比调用方自律更可靠。
- **ingest 失败后逐条反向删除**：拒绝。删除可能再次失败，且不能恢复 FTS、回执和外部观测，单事务才是原子边界。
- **保留 `evolve_once` 作为内部/测试便捷入口**：公共入口拒绝；如确需测试便利，仅接受 `#[cfg(test)]` 内部控制入口且复用 formal gate/breaker，不得以内部名义保留可被生产调用的无门旁路。
- **在 L5 复制 PlanRunner 或新建调度线程池**：拒绝。会形成平行调度器并违反 L5→L7 依赖方向。
- **让 ComputeBridge 负责节点依赖 DAG**：拒绝。资源路由与任务依赖是不同职责，混合会破坏唯一路由边界。
- **用本 ADR 自动解冻 R2**：拒绝。提交安全与工作流重构不等于 R2 治理签署或影子期完成。

## 后果

- Wiki 的 DB、HNSW、计数和事件在取消后仍最终一致；读连接不再能绕过写线程。
- ingest 成功时锚点可解析，失败时零条目、零锚点；CLI 输出反映真实提交结果。
- GSOE 拒绝路径零状态污染；公开 API 收紧为显式安全入口，旧测试/bench 需要迁移。
- L5 获得可验证 DAG，同时保持 ComputeBridge 唯一计算路由；通用内核抽取增加一次跨 L7 回归面。
- 有界写队列会引入背压；`query_only` 会使依赖可变读连接的旧调用点编译失败。二者是有意的契约收紧。
- D-06 的异步发布取消窗口在单元层可能被当前同步总线实现掩盖；本 ADR 仍以同步提交作为结构化保证，不以“今天不会挂起”作为永久安全论证。

## 回滚

1. 代码回滚按 D-01/D-02、D-03、D-05/D-06、工作流契约/共享内核的逆序逐文件 revert；但 formal gate/breaker 与“状态提交后不得 await”属于安全收紧，紧急回滚必须保留。若旧测试依赖公共无门 `evolve_once`，只改为 `#[cfg(test)]` 内部控制入口并复用完整 guard；不得恢复公共无门 API 或读连接写旁路作为兼容垫片。
2. Wiki 本次提交边界与 ingest 事务不新增 schema；回滚后旧数据库仍可打开。如后续持久化批次新增独立 GSOE `state.db`，旧二进制不打开该文件，新文件保留备查。
3. 共享 DAG 内核回滚时，L7 恢复原实现，L5 工作流入口同时撤回；不得留下 L5 对临时候选内核的引用。
4. 任一回滚保持 `r2_unfreeze` 默认关闭与 R2 冻结红线，不改变已发布事件或已提交数据的事实。

## 验证

Task 0 先建立以下失败契约，后续任务负责转绿：

- `repo-wiki/tests/write_cancellation_contract.rs`：oneshot 已唤醒、continuation 尚未 poll 时取消写入，dense search 不得返回陈旧索引。
- `repo-wiki/tests/read_only_connection_contract.rs`：INSERT/UPDATE/DELETE/DDL 均被拒绝。
- `chimera-cli/tests/wiki_ingest_anchor_resolution.rs`：每个锚点解析到对应条目；中途写失败后条目与锚点均为零。
- `gsoe-evolution/tests/guarded_commit_contract.rs`：mock collector 的 Skipped/Violated 证据保持策略、世代、信号不变；公开无门入口必须被拒绝；guarded commit 在一次 poll 内完成，且 `commit_evolution` 不含状态提交后的 await。

后续完整验收还包括：写队列满/取消/幂等/batch/archive/delete；pool=1/2 与 Current-only；HNSW 并发重建；proposal/digest/generation/signal 错配；breaker、NaN/Inf、rollout 上限；DAG 环/缺失依赖/取消/deadline/失败传播；ComputeBridge 路由唯一性；`r2_unfreeze` feature 矩阵与 R2 静态门。
