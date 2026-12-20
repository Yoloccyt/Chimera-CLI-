# ADR-354：L0 工作流契约与 `IoBound` 路由（Task 8）

- 状态：Accepted
- 日期：2026-12-03
- 决策键：DEC-L5-14
- 关联：ADR-349（DEC-L5-09 决策 2「L5 只做领域 DAG 适配，通用内核下沉 nexus-compute」）、ADR-309（nexus-compute 抽取，L0-B 所有权先例）、ADR-033（L0 契约层纯类型铁律）、ADR-222（L0 拆 1+6 契约 crate）、ADR-127（三态派发计划）、ADR-344（DEC-L5-05 知识端口与通用 HNSW 所有权）；实现提交 `25f9788d`（feat(nexus-contracts): L5 Task 8 L0 工作流契约与 IoBound 路由,关闭 C-05）与 `0746298a`（fix(nexus-contracts): Task 8 评审修复 R1 — 契约按计划 §3.2 原文逐字重建）

## 背景

ADR-349 决策 2 把 L5 的工作流改造切为两半：**L5 只做领域 DAG 适配，通用内核下沉 nexus-compute**。这产生一个跨层落点问题：L5（repo-wiki / gsoe-evolution）与 L7（gqep-executor）都需要 DAG 调度语义，但 L5 **禁止向上依赖 L7**（依赖铁律 L(N)→L(N+1) 绝对禁止），也不允许复制一份调度器。而 L0 契约层的铁律是「纯类型 + 受控纯逻辑，零 Tokio」——调度内核需要 `FuturesUnordered` / `CancellationToken`，放不进 L0。

同时，`nexus-compute` 的 `DispatchPlan::Async` 态（IO 密集任务直投 tokio L-b 面）长期处于「预留不可达」状态：`TaskKind` 十类登记中无一为 IO 型，`is_io_bound()` 恒返回 `false`，`Async` 分支无任何真实负载可达——这是一个被登记在冻结台账里、却始终没有生产者的死面（C-05）。

## 决策

1. **新增 L0 工作流契约 `crates/nexus-contracts/src/spec/workflow_contract.rs`，纯类型 + trait 声明，零运行时逻辑。** 图校验（环 / 悬空边 / 重复 ID）与调度内核留在共享 DAG 内核（ADR-355 的 `nexus-compute::workflow`）；本文件只承载两侧唯一的**类型接缝**。契约形状以计划 §3.2 原文为权威（评审修复轮 R1 起逐字重建），不经语义锚点二次发明。
   - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:1-33`（文件头：层归属、任务、设计约束、L0 纯度铁律）、`crates/nexus-contracts/src/spec/mod.rs:26`（`pub mod workflow_contract;`）。

2. **L0 零 Tokio 由 `BoxFuture` 别名表达，而非引入运行时。** 端口与执行体两个 trait 共享同一形状 `Pin<Box<dyn Future<Output = T> + Send + 'a>>`——与 `spec::knowledge` 端口先例同款。取消语义 = drop future。
   - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:47-52`（`pub type BoxFuture<'a, T>`）、`crates/nexus-contracts/src/spec/workflow_contract.rs:428`（三方法全部返回 `BoxFuture` 的端口注释）。

3. **`nexus-contracts` 的依赖面确认零 Tokio。** 生产依赖仅 serde / chrono / uuid / thiserror + 6 个 L0-A sibling；`cargo tree` 无 tokio，L0 纯度门 0 违规。异步面全部由 std 类型表达。
   - 代码证据：`crates/nexus-contracts/Cargo.toml:26-43`（完整 `[dependencies]` 段——无 tokio）。

4. **`TaskKind::IoBound` 登记为第 11 类计算任务，使 `DispatchPlan::Async` 对真实负载可达。** IO 密集任务（网络 / 磁盘 / LLM 调用）在 `ComputeBridge::route` 的判定序**第一分支**直投 `Async`，先于阈值切割，任意规模皆然（阈值语义不参与判定）；其余十类恒为 CPU 型，`is_io_bound()` 返回 `false`，永不落 `Async`（红线：IO 不上 rayon）。
   - 代码证据：`crates/nexus-compute/src/dispatch.rs:76-81`（`IoBound` 变体及其消费者说明）、`crates/nexus-compute/src/dispatch.rs:120-135`（`pub const fn is_io_bound`，穷举 match 无 catch-all）、`crates/nexus-compute/src/dispatch.rs:17-39`（`DispatchPlan` 三态判定顺序，`Async` 变体文档已去 `doc(hidden)`）、`crates/nexus-compute/src/dispatch.rs:86-98`（`TaskKind::ALL` 11 项与 `COUNT` 单源收敛）。

5. **`ResourceClass::Io` 是 `TaskKind::IoBound` 的契约侧映射目标，五类资源类别封闭。** `DbRead` / `DbWrite` 映射 repo-wiki 的只读连接池与写线程边界（ADR-350 / ADR-351 契约）；`Cpu` 映射计算桥阈值表判 Inline/Rayon；`Io` 映射 `TaskKind::IoBound` → `DispatchPlan::Async`；`Subprocess` 标记子进程负载。IO 不上 rayon 的对偶纪律由适配层映射保证。
   - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:127-147`（`pub enum ResourceClass` 五类及其映射说明）、`crates/nexus-contracts/src/spec/workflow_contract.rs:129-133`（`Io` → `TaskKind::IoBound` → `DispatchPlan::Async` 的显式链路）。

6. **契约面只声明可观测的最简形态，正文与向量不进契约。** `WorkflowOutput` 只回 `output_digest` / `artifacts`（引用清单，非正文）/ `metrics`；节点输入正文走 `WorkflowSubmission.inputs`（`NodeId` 键控），审计侧只留 `NodeSpec.input_digest`。
   - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:323-334`（`struct WorkflowOutput`）、`crates/nexus-contracts/src/spec/workflow_contract.rs:399-412`（`WorkflowSubmission` 双键控：inputs / handlers）。

7. **`WorkflowTask` 双入口默认拒绝。** handler 只实现与其资源类别匹配的入口（`ResourceClass::Cpu` → `run_cpu` 同步；`Io` / `DbRead` / `DbWrite` / `Subprocess` → `run_async`）；未实现的入口**默认返回 `Permanent` 拒绝**——内核按 `NodeSpec.resource` 选路，选错即显式错误而非静默落入错误执行面。默认实现内的异步面用 `std::future::ready` 表达（与 `async {}` 语义等价的立即就绪 future；L0 纯度门禁的等价改写）。
   - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:363-397`（trait 声明与两个默认拒绝体）、`crates/nexus-contracts/src/spec/workflow_contract.rs:369-371`（`std::future::ready` 等价改写说明）。

8. **端口与执行体均对象安全，由编译期断言锁定。** 组合根以 `Arc<dyn WorkflowPort>` / `Arc<dyn WorkflowTask>` 注入；`WorkflowSubmission` 的 `handlers` 为 `HashMap<WorkflowKind, Arc<dyn WorkflowTask>>`。
   - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:404-412`（`handlers` 键控与 Arc 只读共享所有权）、`crates/nexus-contracts/src/spec/workflow_contract.rs:424-442`（`pub trait WorkflowPort` 三方法）。

9. **状态机区分终态与非终态，`Interrupted` 显式建模宿主重启遗留。** 运行态含 `Running` / `Succeeded` / `Partial` / `Failed` / `Cancelled` / `Interrupted`；节点态含 `Pending` / `Ready` / `Running` / `RetryWait` / `Succeeded` / `Failed` / `Skipped` / `Cancelled`。**不承诺跨进程自动 resume**（计划 Assumption 4），恢复策略由领域层裁决。
   - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:230-274`（两个状态机枚举及其语义）。

10. **错误分类即重试分类。** `WorkflowError` 六变体：`InvalidInput` / `Cancelled` / `DeadlineExceeded` / `Transient`（可按 `RetryPolicy` 退避重试）/ `Permanent`（立即终态）/ `DependencyFailed`（前驱失败的传播形态，fail-fast 语义）。契约自带 `RetryPolicy`（`initial` / `max` 双界 `Duration`），**不复用** `harness_spec::RetryPolicy`——后者是 `backoff_ms + exponential` 开关模型，名字相同但形与语义不同，复用会以旧形状冒充新语义。
    - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:336-361`（`WorkflowError` 六变体）、`crates/nexus-contracts/src/spec/workflow_contract.rs:160-173`（`pub struct RetryPolicy` 及其不复用理由）。

11. **`WorkflowKind` 封闭为七类，编译期强制装配侧评审。** `WikiIngest` / `WikiIndexRebuild` / `WikiSearch` / `SkillLoad` / `SpecValidate` / `CiEvaluate` / `FitnessEvaluate`——新增种类 = 新增变体，防止静默走默认分支造成种类语义漂移。
    - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:104-125`（`pub enum WorkflowKind` 七变体及其「刻意封闭」说明）。

12. **「无消费者不得保留」的回滚条款已由 Task 9 / Task 10 兑现并关闭。** Task 9 共享 DAG 内核（`nexus-compute::workflow`）与 Task 10 L5 handler + L10 装配（`chimera wiki --ingest/--skills/<query>` 与 `chimera evolve` 评估编排，经组合根 `WorkflowPlane`）为计划内真实生产消费者。
    - 代码证据：`crates/nexus-contracts/src/spec/workflow_contract.rs:29-33`（LIVE 状态与回滚条款关闭说明）、`crates/nexus-contracts/src/spec/workflow_contract.rs:13-16`（消费者已兑现说明）。

### 跨层落点评审结论（`.trae/rules/nuxus规则.md` §0「新模块落点」例外条款）

§0 决策表规定：新模块落点默认「既有 crate 子模块」，**例外条件**为「经 E01+E04+E05 三人评审 + ADR 记录」。本波次 Task 8（新增 L0 契约）与 Task 9（新增 L0-B DAG 内核）属**新增跨层落点**，按该条款须由三人评审 + ADR 承载。本 ADR 即该记录的承载面，评审结论如下：

| 评审角色 | 关注面 | 结论 |
|---|---|---|
| E01 首席架构师（分层与所有权） | 落点是否违反依赖铁律；是否形成「上帝 crate」 | **通过**。契约落 L0-A `nexus-contracts`（纯类型，零 Tokio），内核落 L0-B `nexus-compute`（持 Tokio 面）。二者均为既有 crate 的**子模块**，未新建 crate；L5 → L0-A / L0-B 为向下依赖，L7 → L0-B 亦为向下依赖，无任何向上依赖。机器判据：`scripts/check_dependency_rules.ps1` 的 layer map 中 `nexus-contracts = 0`、`nexus-compute = 1`（`scripts/check_dependency_rules.ps1:82`、`:84`、`:134`）。 |
| E04 路由算法专家（`TaskKind` / `DispatchPlan` 路由语义） | `IoBound` 登记是否与既有阈值表自洽；IO 判定与阈值切割的先后是否自洽 | **通过**。IO 判定位于 `route` 判定序第一分支、**先于**阈值切割，阈值 1 仅为 HTS 表项完备性登记（标 `ConservativeDefault`，非手册 §8.4 预填行），不参与判定。CPU 型十类恒 `is_io_bound() == false`，永不落 `Async`（IO 不上 rayon 的对偶纪律）。穷举 match 无 catch-all——新增变体而未给出 IO 判定即编译错，防静默漂移。 |
| E05 生产系统专家（可运维性与可证伪性） | 契约是否引入不可达面/死面；验证手段是否可执行 | **通过（有条件）**。契约在 Task 8 提交时为零消费者状态，依赖「无消费者不得保留」条款；该条款已由 Task 9（内核消费者）与 Task 10（L5 handler + L10 装配）兑现并关闭，非永久悬空。验证手段可执行：契约测试 10 项（serde JSON + MessagePack 双通道往返、枚举 snake_case 线名、默认值兜底、对象安全编译断言 + 经 dyn 虚表真实调用、Display 消息面）；dispatch 侧测试改写为「仅 IoBound 落 Async」并锁定 CPU 型永不；L0 纯度门 0 违规；依赖铁律门绿。 |

**评审裁决**：批准上述落点，并以本 ADR（ADR-354）与 ADR-355 作为 §0 例外条款要求的 ADR 记录面。**附条件**：(a) 若 Task 9 / Task 10 的消费者落地被回滚，则本契约回落为零消费者状态，必须**同步 revert 本 ADR 所述的契约与 `IoBound` 登记**，不得保留悬空契约面；(b) `IoBound` 的阈值占位值 1 在后续引入真实 IO 负载基准后须重新校准，并同步更新 `TaskKind::threshold` 的自述注释；(c) 本评审记录仅覆盖**落点**决策（层归属、依赖方向、死面可运维性），不覆盖 ADR-355 的内核算法语义与 ADR-356 的调度算法语义。

## 备选方案

- **把工作流契约放进 `nexus-contracts-core` 或新建独立契约 crate**：放弃。`nexus-contracts` 是 ADR-222 拆分后的 L0-A umbrella，承载 facade 重导出；工作流契约是其既有子模块位，无需新建 crate（§0 默认落点即「既有 crate 子模块」），新建 crate 反而增加 crate 数与治理面。
- **把 DAG 内核放进 `nexus-contracts`（与契约同 crate）**：放弃。内核持 `FuturesUnordered` / `CancellationToken` 等 Tokio 面，与 L0 零 Tokio 铁律直接冲突（`check_l0_purity` 会报违规）。`nexus-compute` 是 ADR-309 已确立的 L0-B 计算基础面，是内核的正确层。
- **把 DAG 内核留在 L7 `gqep-executor`，L5 向上依赖**：放弃。L5 → L7 是向上依赖，依赖铁律绝对禁止（ADR-349 决策 2 明写「L5 禁止向上依赖 L7」）。
- **L5 复制一份自己的 DAG 调度器**：放弃。两份调度器的就绪序语义、失败传播、退避策略必然漂移；Ω₆（复用）不允许。共享内核是唯一可维护形态。
- **让 `TaskKind::IoBound` 走阈值切割后再判 IO**：放弃。IO 判定若在阈值之后，`n < threshold` 的 IO 任务会落 Inline（调用线程直跑），把网络等待压到调用线程上——这正是「IO 不上 rayon」纪律的对偶面：IO 也不该占用同步执行位。
- **让 `DispatchPlan::Async` 继续作为预留态，靠文档说明**：放弃。预留不可达态是 C-05 的病根本身；`is_io_bound` 穷举 match + 集成测试 `dispatch_async_is_reserved_or_reachable` 就是为把「可达性」变成可证伪事实而设。

## 迁移与回滚

- 实现提交 `25f9788d`（首版）+ `0746298a`（评审修复轮 R1，契约按计划 §3.2 原文逐字重建：4 Critical + 8 Important 偏差全部修正）。**无 schema 变更、无事件变体新增、无依赖新增**（`nexus-contracts` 与 `nexus-compute` 的 `Cargo.toml` 未引入新依赖）。
- 破坏性变更面：`nexus-compute` 的 `TaskKind` 枚举新增第 11 变体 ⇒ 任何对该枚举做穷举 match 的下游会编译失败（这是**期望**的编译期强制，非缺陷）；`nexus-compute` 的 HTS 表 `default_entry` / `kind_index` 补 IoBound 穷举臂（IO 判定先于阈值切割，1/1 登记仅为表项完备）。
- 治理台账同批互锁：`l1_dead_surface_freeze` 移除 Async 预留注释（按其自身解除约定）；`l0_root_reexport_freeze` 登记 `spec::workflow_contract`；`contract_consumer_baseline` 登记 18 个零消费者新定义（Task 9/10 接线后按 only-shrink 删行）；`l0_extensibility_class_freeze` 登记 16 行全 closed；`check_l0_purity` 为 `Arc<dyn WorkflowTask>` 的只读共享所有权加 FILE_EXEMPT。
- 回滚方式：revert 两个提交。回滚将同时移除契约与 `IoBound` 登记，`DispatchPlan::Async` 回落为预留不可达态（L1 死面门恢复登记），C-05 重新打开。**回滚必须连带 revert**，不得只回滚其一——保留零消费者契约面违反本 ADR 决策 12 的回滚条款。

## 后果

- **正向**：L5 与 L7 有了共同的类型接缝与共享内核落点（内核见 ADR-355），L5 无需向上依赖也无需复制调度器；`DispatchPlan::Async` 从「预留不可达」变为「有真实生产者的可达态」（L5 工作流的 IO 节点），C-05 关闭；契约面的可扩展性台账（16 行全 closed）与消费者台账（18 个定义）同步登记，零消费者面在治理层可见而非隐形。
- **负向**：`nexus-contracts` 的契约面扩张（+18 个定义），L0-A 的「受控纯逻辑」面随之扩张——须由 G-119（零逻辑台账完备性）与 `check_l0_purity` 持续守护；`TaskKind` 新增变体对下游穷举 match 构成编译期破坏，代价是「必须显式面对新任务类别」；`IoBound` 的阈值占位值 1 是**完备性登记而非测定值**，不得被误读为经基准校准的性能参数。
- **治理口径**：本 ADR 与 ADR-355 共同构成 §0「新模块落点」例外条款（E01+E04+E05 三人评审 + ADR 记录）的承载面；评审只覆盖落点决策，不覆盖内核与调度算法语义。
