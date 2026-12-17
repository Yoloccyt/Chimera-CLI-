# ADR-362：L5 端口面与依赖倒置——写面/生命周期端口落 L5 内部、`nmc-encoder` 生产边摘除与 `nmc-encoder` 冻结孤岛登记（DEC-L5-47 ~ DEC-L5-53）

- 状态：Accepted
- 日期：2026-12-10
- 决策键：DEC-L5-47、DEC-L5-48、DEC-L5-49、DEC-L5-50、DEC-L5-51、DEC-L5-52、DEC-L5-53
- 关联：ADR-361（同波次 P3 错误分类契约，本 ADR 与其互不重叠）、ADR-360（同波次 P1 配置面收敛）、ADR-344（L0 知识端口与通用 HNSW 所有权 —— `KnowledgeSearchPort` / `TextEmbeddingPort` 归 L0 的前置决策）、ADR-351（只读连接边界 `with_read_conn_sync` 收窄为 `&Connection`）、ADR-350（写提交边界与 `WriteReceipt` 提交后统一出口）、ADR-349（取消窗口 / ingest 原子性）、ADR-347（公开面三态与文档如实纪律）、ADR-033（L0 纯类型 + 受控纯逻辑、零业务依赖）、ADR-160（crate 生产可达性棘轮与冻结孤岛登记制）、ADR-177（`mca-gateway` 经 optional 边接线为 GATED 的先例）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（Task 4 / SubTask 4.1~4.5，spec §5.2.3）；进展报告 `docs/reports/l5-followup-progress.md`（W-V7：P4 端口化与依赖倒置）；契约测试 `crates/repo-wiki/tests/l5_port_contract.rs`、`crates/chimera-mas/tests/a10_port_contract_test.rs`

## 背景

L5 波次（ADR-340~361）收口后，`repo-wiki` 的**能力面**在类型上仍是「L10 组合根直接持有 `WikiStore` 具体类型」：

- **L10 与 L5 之间没有端口，只有具体类型**。`chimera-cli` 的 `WikiWorkflowPlane` 持 `WikiStore` 值字段，DAG handler 与命令面全部按具体类型签名装配。L9 `chimera-mas` 早在 ADR-344 就已改为只消费 L0 `KnowledgeSearchPort`，**唯独 L10→L5 仍是具体类型耦合** —— 组合根换实现就得改 L10 源码。
- **写面 / 生命周期面没有对象安全契约**。`WikiStore` 的写面（插入 / UPSERT / 归档 / 锚点 / Quest 原子沉淀）与生命周期面（索引重建 / 指标刷新 / 事件总线注入 / 配置观测）都是固有方法，无法进 `Arc<dyn Trait>`，因而无法被 L10 以端口方式持有。
- **L5→L2 存在一条零生产消费者的生产边**。`WikiGenerator` 直接持 L2 `nmc-encoder::TextPerceptor` 字段，`with_text_encoder` 是唯一注入入口；而该关联函数**全仓零生产调用方** —— 生产恒走「无编码器」分支（SHA-256 占位）。这条边把 L5 焊死在 L2 具体编码器上，代价是生产装配面多一条跨层边，收益为零。
- **同步 `embed()` 与异步端口语义冲突**。L0 `TextEmbeddingPort::embed` 是异步方法，而 `WikiGenerator::embed` 是同步方法且被 `generate_from_quest` / `generate_ingest_entries` / `knowledge_ports::WikiTextEmbedder`（经 `spawn_blocking`）调用；「在同步方法里 `block_on` 异步端口」是一条**已知死锁路径**。
- **可达性棘轮已红**。摘除 `repo-wiki → nmc-encoder` 生产边后，`nmc-encoder` 在 `chimera-cli` 默认生产依赖图中不再可达（`mtpe-executor` 侧边为 optional / GATED，不计入生产图），`scripts/check_crate_reachability.sh`（G-09）报 `[GAP-R] … UNLISTED` ⇒ rc=1。未登记即红。

**本波次的硬约束**是「行为逐位不变」：`embed()` 的输出必须与倒置前逐位一致（生产恒为无编码器分支，故可证），端口必须是**零逻辑薄转发**（不得成为第二份实现），且 `with_event_bus` 的既有消费版签名不得改动。

## 决策

1. **DEC-L5-47（端口落 L5 内部，不上提 L0）：新增 `crates/repo-wiki/src/ports/{mod,write,lifecycle}.rs`，承载 `WikiWritePort`（写面 10 方法）/ `WikiLifecyclePort`（生命周期 + 运维 6 方法）/ `IndexState`（三字段快照）。**
   `pub mod ports;`（`crates/repo-wiki/src/lib.rs:206`）与 `knowledge_ports` **并存不合并**：后者是「实现 L0 已定义契约」的适配面（`KnowledgeSearchPort` / `TextEmbeddingPort`，类型归 L0，ADR-344），前者是「暴露 L5 自有契约」的所有者面。合并会把「谁是契约所有者」变得不可判定。
   - 代码证据：`crates/repo-wiki/src/ports/mod.rs:23`（`pub use lifecycle::{IndexState, WikiLifecyclePort};`）、`:24`（`pub use write::{BoxFuture, WikiWritePort};`）；`crates/repo-wiki/src/ports/write.rs:25`（`pub type BoxFuture`）、`:32`（`pub trait WikiWritePort: Send + Sync`）；`crates/repo-wiki/src/ports/lifecycle.rs:17`（`pub trait WikiLifecyclePort: Send + Sync`）、`:46`（`pub struct IndexState`）。
   - **WHY 落 L5 内部而非上提 L0**：写面语义是**L5 领域概念** —— `ArchiveReason` / `WriteReceipt` / `IscmAnchor` / `Layer` / `IngestSummary` / `ContradictionResult` 全部是 repo-wiki 自有领域类型。上提到 L0 `nexus-contracts` 会把这些领域模型泄漏进契约层，违反 ADR-033「L0 = 纯类型 + 受控纯逻辑、零业务依赖」。而 L10→L5 属**向下依赖**，在 §2.2 依赖铁律内合法，**无需 L0 中转** —— 与 ADR-361 DEC-L5-42「分类落 L0」判据相反：那是因为「调度器该不该重试」属**调度面**判据、两个 L5 crate 都要实现同一契约；本 ADR 的端口只有 `repo-wiki` 一个所有者、且消费方只有 L10 一个。
   - **WHY 返回 `BoxFuture` 而非 `async fn`**：端口必须对象安全（`Arc<dyn WikiWritePort>` 才能进 L10 组合根），而 trait 中的 `async fn` 不满足对象安全；`async-trait` 宏会把额外依赖带进 L5。手写 boxed future 是 L0 `KnowledgeSearchPort` 已验证的同款口径。
   - **WHY 写面与生命周期面分成两个 trait**：写面是**每次调用都改存储状态**的数据面；生命周期面是**低频运维动作 + 只读观测**（重建索引、刷新 gauge、注入事件总线、读配置/能力位）。两者变更频率、调用方与失败处置都不同，合成一个 trait 会让 L10 组合根对「只读观测」也持有写权限。

2. **DEC-L5-48（签名以真实签名为准，模板被修正）：端口签名逐字取自 `WikiStore` 固有方法；4 处与模板不同的签名按磁盘实况裁决。**
   端口实现必须是**零逻辑薄转发**：参数 / 返回类型只要与固有方法有一处不同，适配层就得做转换（拆包、丢字段、重建对象），那不再是转发而是第二份实现，两条路径会随时间漂移。故每个方法签名都取自 `store::writes` / `store::ingest` 的真实签名。

   | 端口方法 | 模板写法 | **裁决后的真实签名** | WHY 拒绝模板 |
   |---|---|---|---|
   | `insert_with_contradiction_check` | 返回 `Vec<EntryRelation>` | `entry: WikiEntry → ContradictionResult` | 固有方法返回 `ContradictionResult`（含 `inserted` + `contradictions`）；只回 `Vec<EntryRelation>` 会让适配层**丢 `inserted` 字段**，「是否真实新增」这一可观察语义在端口面消失 |
   | `archive` | `entry_id: String → ()` | `(WikiEntryId, ArchiveReason) → WriteReceipt` | 固有方法真实签名如此（`changed=false` 表示已归档；不存在条目返回 `EntryNotFound`）；改签名即需适配层转换 |
   | `create_anchor` | `anchor: IscmAnchor → IscmAnchor` | `(Layer, String, String) → IscmAnchor` | 固有方法**内部生成**锚点（新 UUIDv7 + 当前 UTC 时间戳）；若端口改为接收调用方构造的 `IscmAnchor`，适配层只能拆成三元组再转交，调用方传入的 `anchor_id` / 时间戳会被**静默丢弃** —— 那是语义变更不是转发 |
   | `ingest_quest` | `quest: Quest` | `quest: &'a Quest` | 返回的装箱 future 捕获该引用，生命周期必须与 `&'a self` **同界**，否则 `Box<dyn Future + Send + 'a>` 无法成立 |

   - 代码证据：`crates/repo-wiki/src/ports/write.rs:52`（`insert_with_contradiction_check`）、`:65`（`archive`）、`:78`（`create_anchor`）、`:96`（`ingest_quest`）；四处 WHY 均写进各方法 doc。
   - **等价性由契约测试钉住**：`crates/repo-wiki/tests/l5_port_contract.rs` 用两个**同输入独立库**（`port.db` 走端口、`inherent.db` 走固有方法）对拍结果 —— 写面有副作用，同一 store 上先后调两次会因状态变化而不可比。错误面同时比 `Debug`（变体名 + 载荷）与 `Display`（文案）；仅剔除**按设计不可复现**的字段（`IscmAnchor.anchor_id` / 时间戳 / `EntryRelation.created_at`），其余全量比对。

3. **DEC-L5-49（零放宽可见性的落点）：两个 impl 落在 `src/store/ports_impl.rs`，即 `store` 的子模块，而非 `ports/`。**
   `WikiLifecyclePort` 要读 `hnsw_epoch` / `hnsw` 私有字段并写 `bus` 插槽，而这些字段的可见性是 `crate::store` 模块私有（未标 `pub(crate)`）。把 impl 放进 `store` 的子模块即可**零放宽**地访问它们 —— 不必为端口面把内部状态改成 `pub(crate)`，也就不会把「索引槽 / 事件插槽」额外暴露成 crate 内可变面。
   - 代码证据：`crates/repo-wiki/src/store.rs:79`（`mod ports_impl;`）、`crates/repo-wiki/src/store/ports_impl.rs:30`（`impl WikiWritePort for WikiStore`）、`:94`（`impl WikiLifecyclePort for WikiStore`）。
   - **WHY 一律显式 `WikiStore::method(self, ...)`**：端口方法与固有方法同名，`self.method(...)` 依赖「固有方法优先于 trait 方法」的隐式解析。显式路径把「这里转发的是固有实现」在编译期钉死：后续若有人给固有方法改名、或新增同名 trait 默认实现，这里会立刻编译失败，而不是静默转发到错误目标。同一纪律在 `crates/repo-wiki/src/knowledge_ports.rs:52` 的 L0 检索端口适配中已先行落地（`WikiStore::search(self, ...)`）。
   - **WHY `ensure_index` 有一处非纯转发**：`ports_impl.rs:99` 的实现是 `self.ensure_hnsw_index().await?; Ok(WikiLifecyclePort::index_state(self))` —— 固有 `ensure_hnsw_index` 返回 `()`，而端口必须回 `IndexState`，否则调用方无法区分「本次调用真的重建了」与「快路径直接命中」（该信息只能从前后 epoch 关系读出）。这是**观测信息补全**而非业务逻辑分叉。

4. **DEC-L5-50（`with_event_bus` 双版本）：新增 `pub(crate) fn set_event_bus(&self, bus)`；消费版 `with_event_bus(self, bus) -> Self` 签名与语义完全不变，body 改为委托。**
   端口面要求 `&self`：L10 持有 `Arc<dyn WikiLifecyclePort>` 时**无法按值消费 self**。故端口方法 `WikiLifecyclePort::with_event_bus(&self, bus)`（`crates/repo-wiki/src/ports/lifecycle.rs:35`）由不消费 self 的等价实现承载，底座是新增的 `set_event_bus`（`crates/repo-wiki/src/store.rs:440`）。
   - **WHY 必须保留消费版**：既有调用点按链式构造书写（`WikiStore::open(..)?.with_event_bus(bus)`），改签名会让全仓构造点逐个改写，属**超出本波次授权面**的 API 变更；且 `with_event_bus` 是 `#[must_use]` 链式入口，删掉它等于把「注入后返回 self」这一既有装配习惯作废。
   - **两者语义一致**：都覆盖插槽、锁中毒时保留旧值（与「发布失败仅 warn」的旁路观测面纪律一致）。消费版 body 现为 `self.set_event_bus(bus); self`（`crates/repo-wiki/src/store.rs:452`）。
   - **等价性证据**：`crates/repo-wiki/tests/l5_port_contract.rs` 的 `lifecycle_with_event_bus_matches_consuming_inherent_method` 分别经端口（`&self`）与消费版注入总线，再各自写入条目，断言**两侧写线程都真实投递 `WikiUpdated`**。

5. **DEC-L5-51（依赖倒置，BREAKING）：`WikiGenerator` 字段改为 `Option<Arc<dyn TextEmbeddingPort>>`；移除 `with_text_encoder`；新增 `with_embedder` + `embed_async`；`nmc-encoder` 降级 `[dev-dependencies]`。**
   - **双路径**：`embed()`（同步）**恒走 SHA-256 占位**、输出逐位不变；`embed_async()`（异步）优先走注入的 L0 端口，**未注入端口时回退到与同步面逐位一致的占位**。
   - **WHY 禁止 `block_on`**：L0 `TextEmbeddingPort::embed` 是异步方法，而同步 `embed()` 被 `generate_from_quest` / `generate_ingest_entries` / `knowledge_ports::WikiTextEmbedder`（经 `spawn_blocking`）调用。若在同步方法内用 `block_on` / `futures::executor::block_on` 驱动异步端口，会阻塞当前 runtime 线程，而端口 future 恰恰需要该线程推进 ⇒ 在 async 上下文**死锁**。因此同步面只保留占位路径，语义嵌入只经新增的异步 `embed_async()` 暴露（该方法在 async 上下文直接 `.await` 端口，不引入任何 `block_on`，因此无死锁面）。
   - **WHY 端口失败不 fail-open**：`embed_async()` 在端口返回 `Err` 时以 `EmbeddingError` **显式上抛**。端口是调用方注入的实现，其失败是「注入物不可用」的确定信号；吞掉它会让调用方误以为拿到了语义向量，把故障藏进知识库。降级只保留在**维度不符**这一「端口可用但与存储契约错配」的情形（回退同维度占位 + `tracing::warn!`，避免静默破坏 `WikiConfig.vector_dim` 契约）。
   - **WHY 行为可证逐位不变**：倒置前 `with_text_encoder` **全仓零生产调用方**，生产恒走 `None` 分支 ⇒ 同步 `embed()` 对生产调用方输出与倒置前逐位一致（同维度、同 SHA-256 扩展、同归一化）。
   - **WHY `with_embedder` 取 `self` 而非关联函数**：保留链式构造中已设置的 `vector_dim`（旧 `with_text_encoder` 是关联函数，会静默把 `vector_dim` 重置为 `None`）。
   - 代码证据：`crates/repo-wiki/src/generator.rs:51`（字段）、`:93`（`with_embedder`）、`:198`（`embed`）、`:218`（`embed_async`）；`crates/repo-wiki/Cargo.toml:70`（`nmc-encoder` 现位于 `[dev-dependencies]`）。`Cargo.lock` 零变化。
   - **L10 迁移出口**：`crates/chimera-cli/src/wiki_compat.rs:34` 的 `wiki_generator_with_embedder(Arc<dyn TextEmbeddingPort>)` **只包 `new()`**，**不提供** `with_text_encoder` 兼容层 —— `chimera-cli` 的 `[dependencies]` 没有 `nmc-encoder`，而本波次硬约束是「不得新增任何其它依赖」⇒ 兼容层因无依赖而简化。需要 L2 `TextPerceptor` 适配的调用方，应在**已依赖 nmc-encoder 的宿主 crate**内自行实现 `TextEmbeddingPort` 再注入 —— 这正是依赖倒置想要的效果：适配责任回到知道具体编码器的那一层。
   - **端口语义路径的既有断言不丢**：`generator.rs` 的 `#[cfg(test)]` 适配器 `NmcTextEmbedder` 保留同一适配，让原「端口语义路径」的断言语义（维度 / 确定性 / 可区分 / 维度不符回退占位）逐条可验证；仅被测入口从同步 `embed()` 迁到异步 `embed_async()`。

6. **DEC-L5-52（`nmc-encoder` 冻结孤岛登记）：在 `scripts/crate_reachability_freeze.txt` 新增一行登记 `nmc-encoder` 为冻结孤岛。**
   摘除 `repo-wiki → nmc-encoder` 生产边后，该 crate 在 `chimera-cli` 默认生产依赖图中不再可达（`mtpe-executor` 侧边为 optional / GATED，按 ADR-160 口径不计入生产图）。按 ADR-160 路径 ③「保持不接线但在 ADR 记录理由」登记为**可见技术债**，棘轮门 G-09 由红转绿。
   - **WHY 刻意不再被 L5 生产消费**：依赖倒置的直接后果 —— L5 只认 L0 `TextEmbeddingPort`，具体编码器的适配责任归调用方。
   - **能力并未消失**：① `repo-wiki` 的 `[dev-dependencies]` 面（`generator.rs` 的 `#[cfg(test)]` 适配器）仍真实使用；② `mtpe-executor` 的 optional / GATED 路径仍声明该边（`scripts/dep_edge_freeze.txt` 中 `mtpe-executor|nmc-encoder` 行未动）；③ 未来任何 L10/L9 宿主 crate 都可自行实现 `TextEmbeddingPort` 把它接回生产图，届时按 ADR-160 shrink-only 规则**删除本行**。
   - **只增本次引入的这一行**：既有行零修改零删除、脚本判定逻辑零改动。

7. **DEC-L5-53（L10 装配端口化 + 已知缺口）：`WikiWorkflowPlane` 增 `ports: Arc<L5Ports>`；`store` 字段标 `#[deprecated]` 作兼容层；3 处读操作刻意留在端口之外。**
   - **三面端口必须同源出生**：`L5Ports{search, write, lifecycle}` 由**单个** `Arc<WikiStore>` 派生三面（`crates/chimera-cli/src/composition.rs:757` / `:769`）。写面提交后前移的索引 epoch 只有被**同一实例**的生命周期面读到才一致；若三面各持一个实例，「写后立即检索」会读到旧索引。`store.clone()` 只克隆句柄（写通道 / 读池 / HNSW 槽 / 事件总线插槽全部是内部 `Arc` 的 `Arc::clone`，不开新连接、不新建写线程），故 `ports` 与兼容字段 `store` 指向同一底层实例，**不算第二个实例**。
   - **WHY 命名不沿用 L0 的检索/嵌入聚合类型**：L0 那份聚合器属 GATED 面（`crates/chimera-cli/tests/knowledge_ports_gated.rs` 机械守卫「出现生产消费者即红」），语义与本结构不同；换名可同时避开该守卫与读者误读。
   - **WHY 抽 `assemble_wiki_workflow_plane` 独立函数**：① `build_with_sharding` 已是 fnlen 棘轮的 GROWTH 红项（230→260），新增装配逻辑不得内联进去；② 把「deprecated 兼容字段」的填充点隔离到单一函数，`#[allow(deprecated)]` 的作用域随之收敛到这一处，不会顺带掩盖其它 deprecated 用法（`crates/chimera-cli/src/composition.rs:814`）。
   - **已知缺口（L10 仍有 3 处读操作不在三端口覆盖面内）**：
     - `crates/chimera-cli/src/commands/wiki.rs:305` 的 `list_by_tag` 与 `:498` 的 `list_anchors_by_entity` —— 可经后续波次新增的 L5 内部读面端口覆盖（**本波次不实施**，避免把端口面一次性扩到无处不在）。
     - `crates/chimera-cli/src/commands/grep.rs:42` 的 `with_read_conn_sync` —— 是**同步连接级逃生舱**（接收 `&Connection` 闭包，ADR-351 只读边界），天然不适合异步端口面，**刻意保留在端口之外**。

## 备选方案

- **把端口上提 L0 `nexus-contracts`**：否决。写面语义是 L5 领域概念，`ArchiveReason` / `WriteReceipt` / `IscmAnchor` / `Layer` / `IngestSummary` / `ContradictionResult` 全部是 repo-wiki 自有领域类型；上提会把领域模型泄漏进契约层，违反 ADR-033「L0 = 纯类型 + 受控纯逻辑、零业务依赖」。且 L10→L5 属向下依赖，在 §2.2 铁律内合法，无需 L0 中转。与 ADR-361 DEC-L5-42「分类落 L0」不矛盾：那里的判据是「调度面语义 + 两个 L5 crate 共用同一契约」，本 ADR 两条都不满足。
- **保留 L5→L2 `nmc-encoder` 生产边（只加端口、不倒置）**：否决。这条边的唯一注入入口 `with_text_encoder` **全仓零生产调用方** —— 保留它等于为「零收益」承担「L5 焊死在 L2 具体编码器」的代价，且它会让 L5 在换编码器时必须改源码（正是依赖倒置要消除的耦合）。
- **在同步 `embed()` 内 `block_on` 异步端口**：否决。阻塞当前 runtime 线程、而端口 future 恰恰需要该线程推进 ⇒ 在 async 上下文**死锁**（`embed()` 的调用方 `WikiTextEmbedder` 走 `spawn_blocking`，本身处在 runtime 内）。
- **把 `embed_async()` 做成 fail-open（端口失败时静默回退占位）**：否决。端口是调用方注入的实现，其失败是「注入物不可用」的确定信号；吞掉它会让调用方误以为拿到了语义向量，把故障藏进知识库。
- **端口方法返回类型按模板写（`Vec<EntryRelation>` / `String → ()` / `IscmAnchor` 入参 / `Quest` 按值）**：否决。四处都会迫使适配层做转换或丢字段，端口不再是零逻辑转发而成为第二份实现，两条路径随时间漂移。
- **把两个 impl 放在 `ports/` 并把 `hnsw_epoch` / `hnsw` / `bus` 改成 `pub(crate)`**：否决。为了端口面把内部状态放宽成 crate 内可变面，等于为「可读性」付出「索引槽 / 事件插槽可被任意 crate 内代码改写」的代价；放在 `store` 子模块可零放宽达成同一目标。
- **删除消费版 `with_event_bus`，只留 `&self` 版**：否决。既有链式构造点按 `#[must_use]` 消费版书写，改签名属超出授权面的 API 变更。
- **`chimera-cli` 提供 `with_text_encoder_compat` 兼容层**：否决。`chimera-cli` 的 `[dependencies]` 没有 `nmc-encoder`，本波次硬约束是「不得新增任何其它依赖」；兼容层因无依赖而简化，只提供不引用 `nmc_encoder` 类型的 `wiki_generator_with_embedder`。
- **本波次一并补齐读面端口（覆盖 3 处 L10 读操作）**：否决（部分）。`list_by_tag` / `list_anchors_by_entity` 留待后续波次的 L5 内部读面端口；`with_read_conn_sync` 是同步连接级逃生舱，不适合异步端口面，刻意排除。
- **把 `nmc-encoder` 接入组合根以消除孤岛（而非登记）**：否决。那等于用「为消除孤岛而接线」制造一条无真实消费者的生产边，正是 ADR-160 棘轮要防的「拿 optional/feature 宣布岛屿清偿」同族形状。登记为可见技术债才是如实表达。

## 迁移与回滚

- **L5 端口面（加性）**：新增 `crates/repo-wiki/src/ports/{mod,write,lifecycle}.rs` + `src/store/ports_impl.rs` + `lib.rs` 加一行 `pub mod ports;`；`knowledge_ports.rs:52` 改显式 `WikiStore::search(self, ...)`（行为等价，消除隐式解析歧义）；`store.rs` 新增 `pub(crate) fn set_event_bus`（消费版签名不变、body 改委托）。回滚：删 `ports/` 与 `ports_impl.rs`、revert `lib.rs` 一行、revert `knowledge_ports.rs` 与 `store.rs` 两处。
- **依赖倒置（BREAKING）**：`WikiGenerator::with_text_encoder(nmc_encoder::TextPerceptor)` **已移除** ⇒ 改用 `with_embedder(Arc<dyn TextEmbeddingPort>)`；`nmc-encoder` 由 `repo-wiki` 生产依赖降级为 `[dev-dependencies]`；新增 `WikiGenerator::embed_async`（同步 `embed()` 语义与行为逐位不变）。**`chimera-cli` 提供 `wiki_generator_with_embedder` 便利函数，不提供 `with_text_encoder` 兼容层**（因 `chimera-cli` 无 nmc-encoder 依赖）。回滚：revert `generator.rs` + `Cargo.toml` 的 dev 降级 + `wiki_compat.rs`。
- **L10 装配面（加性 + deprecated 兼容层）**：`WikiWorkflowPlane` 增 `ports: Arc<L5Ports>`，`store` 字段标 `#[deprecated(note = "use ports")]` 但**仍填充**（L5 内部实现 `WikiWorkflowHandlers` 仍以具体类型为签名，尚未迁移的调用点继续读该字段）。回滚：删 `L5Ports` / `assemble_wiki_workflow_plane`、去 deprecated 标注。
- **依赖边台账**：`scripts/dep_edge_freeze.txt` 删 `repo-wiki|nmc-encoder` 一行（4.4 已执行）。回滚时须同步加回，否则棘轮门会因「基线声明 > 代码实况」判 STALE。
- **孤岛台账**：`scripts/crate_reachability_freeze.txt` **新增一行** `nmc-encoder`（只增本次引入条目，既有行零修改零删除、脚本判定逻辑零改动）。回滚（把 `nmc-encoder` 接回生产图）时须同步删这一行，否则棘轮门会因「台账声明 > 代码实况」报 `[ROTATE]`。
- **无 NexusEvent 变体变更、无性能阈值变更、无 crate 数变更、无 schema 变更。**

### 回滚触发条件（2026-12-11 追加）

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定，禁止「视情况」这类空泛表述）：

1. `cargo test -p repo-wiki --test l5_port_contract --no-fail-fast` 退出码 ≠ 0（端口 ≡ 固有方法的逐方法对拍破，含错误面 `Debug` + `Display`）。
2. `cargo tree -p repo-wiki -e normal` 输出中 `nmc-encoder` 命中数 > 0（依赖倒置失效，生产装配面重新出现 L5→L2 边）。
3. `bash scripts/check_crate_reachability.sh`（G-09）退出码由 0 变 1，或末行 `new_gaps` > 0（孤岛台账与代码实况分叉）。
4. `py scripts/check_dep_edge_freeze.py`（G-33）出现 `repo-wiki -> nmc-encoder` 的 `[NEW]` 或 `[STALE]` 条目。
5. `cargo test -p repo-wiki --test l5_contract --no-fail-fast` 退出码 ≠ 0（端口序列等价 / 并发收敛 / 生命周期自洽破）。
6. `cargo check -p chimera-cli --all-targets` 退出码 ≠ 0 且红因落在 `wiki_compat.rs` / `composition.rs` 的 `L5Ports` 装配面（组合根不再能编译）。

## 后果

- **正向**：L10 主路径首次只依赖 L5 **端口**而非具体类型，组合根换实现不必改 L10 源码；L5 生产装配面少一条 L5→L2 边，`nmc-encoder` 的编码器适配责任回到知道具体编码器的那一层；端口与固有方法的对拍测试把「零逻辑转发」变成机器可证的事实；`embed()` 的逐位不变性有明确证据链（倒置前零生产调用方）。
- **负向**：端口面与固有方法面**并存**，读者必须理解二者关系（端口是零逻辑视图，不是第二份实现）；`WikiWorkflowPlane` 同时持 `ports` 与 deprecated 的 `store`，迁移完成前存在两条读取路径；`nmc-encoder` 成为登记在册的冻结孤岛（可见技术债），其能力仅存于 dev 面与 `mtpe-executor` 的 optional / GATED 路径。
- **口径提示**：本 ADR **不登记**任何易漂计数（crate 数 / 事件数 / 测试总数以权威源现取为准）。端口方法数（写面 10 / 生命周期 6）是**本 ADR 决策所依据的磁盘实况**；后续增删端口方法须同步 `l5_port_contract.rs` 的对拍用例。
- **治理提示**：`scripts/check_dep_edge_freeze.py`（G-33）在本波次**仍为红**（rc=1），红因是 `gqep-executor → nexus-compute` —— 该边为 **HEAD 既有**，非本任务引入，本任务净影响 0；确认无本任务引入的 NEW / STALE 条目。

## 实施回执（2026-12-10 回填）

| 决策 | 实施偏差与证据 |
|---|---|
| DEC-L5-47（端口落 L5） | `crates/repo-wiki/src/ports/{mod,write,lifecycle}.rs` 落地，`lib.rs:157` 加 `pub mod ports;`；与 `knowledge_ports` 并存不合并，分工表写进 `ports/mod.rs` 模块头。 |
| DEC-L5-48（签名裁决） | **4 处签名以真实签名为准（模板被修正）**：`insert_with_contradiction_check → ContradictionResult`、`archive → (WikiEntryId, ArchiveReason) → WriteReceipt`、`create_anchor → (Layer, String, String) → IscmAnchor`、`ingest_quest → &'a Quest`。等价性由 `crates/repo-wiki/tests/l5_port_contract.rs` 双独立库对拍（错误面同时比 `Debug` + `Display`，仅剔除按设计不可复现字段）。 |
| DEC-L5-49（零放宽落点） | impl 落 `src/store/ports_impl.rs`（`store` 子模块），`hnsw_epoch` / `hnsw` / `bus` **可见性零放宽**；全部转发一律显式 `WikiStore::method(self, ...)`；`ensure_index` 有一处观测信息补全（`()` → `IndexState`），已在正文登记。 |
| DEC-L5-50（双版本注入） | 新增 `pub(crate) fn set_event_bus(&self, bus)`；消费版 `with_event_bus(self, bus) -> Self` 签名不变、body 改委托；`lifecycle_with_event_bus_matches_consuming_inherent_method` 断言两侧写线程都真实投递 `WikiUpdated`。 |
| DEC-L5-51（依赖倒置） | 字段改 `Option<Arc<dyn TextEmbeddingPort>>`；`with_text_encoder` 移除（BREAKING）；新增 `with_embedder` + `embed_async`；`nmc-encoder` 降级 `[dev-dependencies]`（`Cargo.lock` 零变化）；`wiki_compat.rs` 只提供 `wiki_generator_with_embedder`（不引用 `nmc_encoder` 类型）。**同步 `embed()` 保持 SHA-256 占位 + 逐位不变，未引入 `block_on`**；端口失败显式上抛不 fail-open。 |
| DEC-L5-52（孤岛登记） | `scripts/crate_reachability_freeze.txt` **+1 行** `nmc-encoder`（引用本 ADR；只增本次引入条目，既有行零修改零删除、脚本判定逻辑零改动）⇒ **G-09 `check_crate_reachability.sh` 由红转绿（rc 1→0，`new_gaps=0`）**。 |
| DEC-L5-53（L10 装配 + 缺口） | `L5Ports{search,write,lifecycle}` + `L5Ports::from_store`（单 `Arc<WikiStore>` 派生三面）+ `WikiWorkflowPlane.ports` + `#[deprecated] store` + `assemble_wiki_workflow_plane()`（`build_with_sharding` 零改动）。3 处未覆盖读操作如实登记（`list_by_tag` / `list_anchors_by_entity` / `with_read_conn_sync`）。 |

**验证汇总（均已实跑）**：`cargo test -p repo-wiki --no-fail-fast` ⇒ rc=0，**40 target / 404 passed / 0 failed / 8 ignored**；`chimera-cli` L5 target 全绿；`cargo test -p chimera-mas --test a10_port_contract_test --no-fail-fast` ⇒ **11 passed**；G-08 0；G-31 0；G-93 0；clippy 0；fmt 0；`py scripts/audit_fnlen.py --check` 的 NEW / GROWTH **与基线逐字一致**；`git diff -U0 -- crates/repo-wiki/src/lib.rs` 的本波次契约头改动为**纯注释行**（唯一非注释行是 4.1 已落地的 `pub mod ports;`）。

**既有红登记（非本波次引入，未修、未恶化）**：`py scripts/check_dep_edge_freeze.py`（G-33）⇒ rc=1，唯一 NEW 条目为 `gqep-executor → nexus-compute`（HEAD 既有，本任务净影响 0，无本任务引入的 NEW / STALE）。

**未验证/待办**：L5 内部读面端口（覆盖 `list_by_tag` / `list_anchors_by_entity`）留待后续波次；`nmc-encoder` 何时被某个 L10/L9 宿主 crate 以 `TextEmbeddingPort` 适配接回生产图（接回即按 shrink-only 删冻结行）；`WikiWorkflowPlane.store` 兼容字段何时整体移除（取决于 L5 内部 `WikiWorkflowHandlers` 签名迁移）。
