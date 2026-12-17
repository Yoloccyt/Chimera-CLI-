# ADR-355：共享 DAG 内核抽取（Task 9）

- 状态：Accepted
- 日期：2026-12-03
- 决策键：DEC-L5-15
- 关联：ADR-349（DEC-L5-09 决策 2「L5 只做领域 DAG 适配，通用内核下沉 nexus-compute」）、ADR-354（DEC-L5-14 L0 工作流契约与 `IoBound` 路由，含跨层落点三人评审结论）、ADR-309（nexus-compute 抽取，L0-B 所有权先例）、ADR-271（panic 姿态诚实声明）、ADR-345（DEC-L5-06 统一 ExecPolicy 与资源语义）；实现提交 `7831cfc1`（feat(nexus-compute): 共享 DAG 内核抽取与 gqep 迁移）

## 背景

ADR-354 决策 1 把工作流契约落在 L0-A `nexus-contracts`（纯类型、零 Tokio），并把「图校验与调度内核」显式留在别处。ADR-349 决策 2 同时要求：通用内核（HNSW / KNN / 并行执行 / IO 原语）一律下沉 nexus-compute，L5 只存领域适配。

但在此之前，DAG 调度能力只有一份实现，且落在**错误的一层**：L7 `gqep-executor::toolplan_runner.rs` 的 `PlanRunner` 自带一份图结构（`Graph`）、就绪队列（FIFO）、边表推进与写屏障。这是 ADR-271 记录过的 L7 决策面。新出现的 L5 需求（L5 工作流 DAG：优先级就绪队列 + aging 防饥饿 + 领域节点载荷）若在 L5 自建调度器，则同一仓库出现两份语义近似的 DAG 运行时：

- **就绪序语义会漂移**：gqep 依赖 FIFO 的**写序可复现性**（写屏障语义），L5 需要 Priority + aging。两者的取序规则本质不同，无法共用一套队列实现而不互相污染。
- **失败传播与退避会漂移**：两套实现对「前驱失败 ⇒ 下游如何处置」「重试窗口如何计算」各自演化，最终同一仓库出现两种 DAG 语义。
- **限速器会复制**：`gqep` 已有 `ProviderRateLimiter`（整数 token bucket），L5 的节点级限速需求会诱发第二份实现——两份 token bucket 的「取消是否耗 token」语义极易分歧。

同时，依赖铁律禁止 L5 → L7 的向上依赖，L5 无法直接复用 `PlanRunner`。

## 决策

1. **通用 DAG 内核抽取到 L0-B `nexus-compute::workflow`，作为既有 crate 的子模块（不新建 crate）。** 模块面三块：`graph`（图校验 / 拓扑推进 / 就绪队列）、`runner`（单所有者调度循环 + 领域钩子）、`resource`（执行限速与资源策略）。契约面留在 L0-A（ADR-354）。
   - 代码证据：`crates/nexus-compute/src/workflow/mod.rs:1-33`（模块头：位置裁决「内核放在 `nexus-compute::workflow` 而非 `nexus-contracts`……本内核持 `FuturesUnordered`/`CancellationToken` 等 Tokio 面，compute 是其正确层」+ 模块结构 + 铁律）、`crates/nexus-compute/src/workflow/mod.rs:25-33`（模块声明与 re-export）。

2. **内核零业务类型引用。** 节点 ID / 载荷 / 产出 / 错误全部类型参数化（`DagGraph<I>` / `DagNode<I, T>` / `DagDriver<'a, I, T, O, E>`）；`WorkflowKind`（L5）与 `ToolPlan`（L7）只出现在各自 adapter。节点身份对图而言只是构建期的 `Eq + Hash` 键，运行时一律按下标索引。
   - 代码证据：`crates/nexus-compute/src/workflow/mod.rs:19-23`（铁律「零 L5/L7 业务类型引用」）、`crates/nexus-compute/src/workflow/graph.rs:5-10`（设计约束「零业务类型……运行时一律按下标索引」）、`crates/nexus-compute/src/workflow/runner.rs:37-42`（`struct DagNode<I, T>`）、`crates/nexus-compute/src/workflow/runner.rs:145-151`（`trait DagDriver<'a, I, T, O, E>`）。

3. **图校验在构建期 100% 拒绝：环 / 重复 ID / 悬空边。** `DagBuildError<I>` 三变体（`DuplicateNodeId` / `UnknownNode` / `Cycle`）；环以 Kahn 放置计数检出（放置数 < 节点数）。gqep 侧 `ToolPlan::validate` 已先行拒绝，内核再查一次属**防御加深**，对合法计划行为零变化。
   - 代码证据：`crates/nexus-compute/src/workflow/graph.rs:21-42`（`DagBuildError` 与 Display/Error 实现）、`crates/nexus-compute/src/workflow/graph.rs:12-13`（环在构建期 100% 拒绝）、`crates/nexus-compute/src/workflow/graph.rs:345`（`pub fn build<I>`）。

4. **每条边计一次，不去重。** 入度 / 后继均按**原始边表的边出现次数**计数（重复边计多次）——与 gqep `Graph` 逐位同语义：重复递减的最后一次跨零才入队，保证下游输入字节与旧实现一致。
   - 代码证据：`crates/nexus-compute/src/workflow/graph.rs:9-11`（「每条边计一次」及其与 gqep `Graph` 逐位同语义的说明）。

5. **就绪队列双形态，运行期不变。** `Fifo`（`VecDeque`，声明序播种 / 边表序推进）——gqep 写屏障的写序可复现性依赖此形态；`Priority`（`BinaryHeap`，`(优先级, 入队时刻, 序号)` 字典序）——L5 工作流；配 `aging_tick_threshold`（等待超时提升一级，单位=调度循环轮数，`None` 关闭防饥饿提升）。
   - 代码证据：`crates/nexus-compute/src/workflow/graph.rs:44-57`（`pub enum ReadyOrderKind` 及两种形态的语义）、`crates/nexus-compute/src/workflow/graph.rs:70-90`（`ReadyEntry` 及其 `Ord` 弹出序：优先级大者先出、同优先级入队时刻早者先出、再同则序号小者先出；`generation` 用于失效旧堆项）。

6. **`ExecutionLimiter` token bucket 自 gqep 逐字下沉，领域无关，且「取消不耗 token」。** 整数 token bucket（纳秒累计精度），返回只有 `Ready` / `Cancelled` / `RetryAt` 三态，由 gqep / L5 adapter 各自映射错误面。取消在取 token **之前**裁决，等待中被取消**不扣减额度**（gqep `a12_rate_limit` 测试语义原样保留）。持锁区间为纳秒级纯算术，**绝不跨 await**——故用 `std::sync::Mutex` 而非 async 信号量，且无 runtime 依赖。
   - 代码证据：`crates/nexus-compute/src/workflow/resource.rs:1-24`（设计说明：逐字下沉、取消不耗 token、WHY Mutex 而非 async 信号量）、`crates/nexus-compute/src/workflow/resource.rs:51-74`（`pub struct ExecutionLimiter` 与 `new`）、`crates/nexus-compute/src/workflow/resource.rs:96-103`（`probe`）、`crates/nexus-compute/src/workflow/resource.rs:105-127`（`acquire`：进入时先裁决取消，等待中 `select!` 取消臂返回且不扣 token）。

7. **`ResourcePolicy` 是 L5 适配层的资源声明，映射关系显式。** `max_concurrent` 映射信号量、`min_start_interval` 映射 `ExecutionLimiter` 启动间隔；`DbWrite` / `Cpu` 默认只限并发，`Io` / `Subprocess` 的启动间隔**待校准**（计划 §3.4）。
   - 代码证据：`crates/nexus-compute/src/workflow/resource.rs:10-13`（`ResourcePolicy` 语义与待校准声明）。

8. **`run_dag` 是单所有者调度循环，在飞集合单点轮询。** 循环形态：窗口未满即从就绪队列取节点派发（不等整层）→ 在飞集合 `FuturesUnordered` 收割完成事件 → `commit` 推进 / 传播 / halt / abort。**无第二线程池、无 actor、无 mpsc 调度器**。派发顶统一裁决取消与 deadline（取消先于 deadline），`age_ready(tick)` 承担防饥饿老化（仅 Priority 形态，Fifo 为 no-op，不影响 gqep 可复现性）。
   - 代码证据：`crates/nexus-compute/src/workflow/runner.rs:249-262`（`run_dag` 的循环伪码与返回约定）、`crates/nexus-compute/src/workflow/runner.rs:263-276`（`pub async fn run_dag` 签名）、`crates/nexus-compute/src/workflow/runner.rs:283-310`（派发顶裁决取消 → deadline → `age_ready` → 窗口填充）、`crates/nexus-compute/src/workflow/mod.rs:22-23`（铁律「无第二线程池/actor/mpsc 调度器」）。

9. **领域差异通过 `DagDriver` 钩子表达，不进内核。** `DagDriver` 提供节点 future 工厂（`type Fut`）、共享面（`type Shared`）、可变记账面（`type State`）、填充窗口挑选（`fn pick`——Fifo 默认实现可直接 `edit.pop()`，gqep 写屏障覆写）、以及 `on_dispatch_top` 等派发顶钩子。
   - 代码证据：`crates/nexus-compute/src/workflow/runner.rs:145-151`（trait 关联类型）、`crates/nexus-compute/src/workflow/runner.rs:153-158`（`fn pick` 及其「gqep 写屏障覆写」说明）、`crates/nexus-compute/src/workflow/runner.rs:303`（`D::on_dispatch_top` 调用点）。

10. **`gqep-executor` 的 `PlanRunner` 复用共享内核，L7 保留领域适配。** `toolplan_runner.rs` 改为从 `nexus_compute::workflow` 引入 `run_dag` / `BoxFuture` / `Commit` / `DagBuildError` / `DagConfig` / `DagDriver` / `DagExit` / `DagGraph` / `DagNode` / `ReadyEdit` / `ReadyOrderKind` / `Termination`，自身的 ToolPlan 解析、写屏障与预算仲裁仍为 L7 领域逻辑。
    - 代码证据：`crates/gqep-executor/src/toolplan_runner.rs:36-39`（`use nexus_compute::workflow::{ ... }`）。

11. **panic 姿态诚实声明，不制造「已隔离」错觉。** L7 的 `PlanRunner` 在 release 档（`panic = "abort"`）**不承诺** panic 隔离，只承诺 Err 级 fail-soft；反向锁 `tests/panic_posture_lock.rs` 断言该声明在场且工具路径**零 `catch_unwind`**。共享内核的引入不改变这一姿态。
    - 代码证据：`crates/gqep-executor/src/toolplan_runner.rs:19-27`（panic 姿态声明与反向锁）。

## 备选方案

- **内核留在 L7，L5 通过事件总线间接使用**：放弃。跨层通信只走 Event Bus，而「调度内核」不是事件——用事件驱动一张 DAG 会把「派发顺序」变成不可控的时序，且给每个节点派发引入一次跨层序列化。ADR-349 决策 2 明确「通用内核下沉 nexus-compute」。
- **内核放进 L0-A `nexus-contracts`（与契约同 crate）**：放弃。内核持 Tokio 面，违反 L0 零 Tokio 铁律（ADR-354 决策 2）。
- **新建独立 crate 承载内核**：放弃。`.trae/rules/nuxus规则.md` §0 默认落点为「既有 crate 子模块」，新建 crate 需额外治理面（crate 计数、可达性棘轮、依赖映射）；`nexus-compute` 已是 ADR-309 确立的计算基础面，属内核的正确既有落点。
- **两套内核并存（gqep 保留原实现，L5 用新内核）**：放弃。这正是本 ADR 要消除的漂移源——就绪序、失败传播、限速语义各有两份实现。
- **把 FIFO 与 Priority 统一为单一队列策略**：放弃。gqep 依赖 FIFO 的写序**可复现性**（写屏障语义要求），L5 需要优先级 + aging；强行统一会让其中一方的语义被破坏。内核以「构建期选定、运行期不变」的双形态容纳二者。
- **限速器留在 gqep、L5 自建**：放弃。两份 token bucket 的「取消是否耗 token」语义极易分歧；且 gqep 的 `ProviderRateLimiter` 本就领域无关（只返三态），下沉是纯搬运而非改写。
- **内核用 `async` 信号量替代 `std::sync::Mutex` 实现 token bucket**：放弃。token 计量是两段纯算术（读时填充 + 尝试扣减），持锁区间纳秒级、绝不跨 await；`std::sync::Mutex` 更简单且无 runtime 依赖（与 gqep 原实现同款）。
- **内核引入第二线程池并行执行节点**：放弃。内核是**单所有者调度循环**，并行度由在飞窗口（`max_parallel`）控制而非由额外线程池提供——后者会引入第二套并发语义与第二处取消传播点。

## 迁移与回滚

- 实现提交 `7831cfc1`。**行为等价性**是本 ADR 的首要迁移约束：gqep 侧迁移后，其 ToolPlan 的执行语义（拓扑序、写屏障顺序、失败传播、限速行为）**逐位保持**——内核的边计数（重复边计多次）、Fifo 播种/推进序、取消先于 deadline 的裁决序，都是照抄 gqep 原实现的设计约束。
- **依赖面变更**：`gqep-executor` 新增对 `nexus-compute` 的生产依赖。方向为 L7 → L0-B，向下依赖，合法（机器判据：`scripts/check_dependency_rules.ps1` 的 layer map 中 `nexus-compute = 1`、`gqep-executor = 7`）。**无 schema 变更、无事件变体新增、无新外部依赖**（`nexus-compute` 已有 Tokio / futures / tokio-util 依赖面）。
- 内部可见性变更：gqep 原先私有的图结构与就绪队列实现迁至 `nexus-compute::workflow`，gqep 侧改为适配器形态（`DagDriver` 实现）。这是 crate 内部重构，不影响 gqep 的公开 API。
- 回滚方式：revert `7831cfc1` 即可恢复 gqep 的内联实现。回滚后 C-08（L5 需要 DAG 但禁止向上依赖 L7/复制调度器）重新打开，且 ADR-354 决策 1 所述的「内核在共享内核」前提失效——**回滚必须连带复核 ADR-354 的契约与 `IoBound` 登记是否仍成立**（两者不互相依赖，但 ADR-354 决策 12 的「消费者已兑现」条款在无共享内核时不再成立）。

## 后果

- **正向**：DAG 运行时在仓库内**唯一**：图校验、就绪序、失败传播、限速、取消语义各一份实现，L5 与 L7 共享。gqep 的写序可复现性由 `Fifo` 形态显式承载（而非「恰好如此」），L5 的优先级 + aging 由 `Priority` 形态承载，两者在同一内核内并列而不互相污染。`ExecutionLimiter` 下沉后，「取消不耗 token」的语义有唯一权威实现。内核的类型参数化形态使「不持锁跨 await」「无第二线程池/actor/mpsc 调度器」两条铁律在类型与结构上可检查。
- **负向**：`gqep-executor` 新增一条向下生产依赖边（合法但计入依赖面）；gqep 的 ToolPlan 执行路径改为经适配器驱动，调试栈比内联实现深一层；`ResourcePolicy` 中 `Io` / `Subprocess` 的启动间隔**待校准**——这两个类别当前无基准支撑，标为待校准而非填写臆测值。
- **复用面提示**：`nexus-compute::workflow` 是 **L0-B 公共基础面**，新增消费者（L5 之外的层）须评估「零业务类型」铁律是否仍成立——内核不引用业务类型是它能被多方共享的前提。
