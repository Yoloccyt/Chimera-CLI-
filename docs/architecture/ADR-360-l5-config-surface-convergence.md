# ADR-360：L5 配置面收敛——存储/端口参数可配化、旧键死字段化与生产打开点统一（DEC-L5-37 ~ DEC-L5-41）

- 状态：Accepted
- 日期：2026-12-10
- 决策键：DEC-L5-37、DEC-L5-38、DEC-L5-39、DEC-L5-40、DEC-L5-41
- 关联：ADR-357（DEC-L5-19 `WikiConfig::validate()` fail-closed 先例，本 ADR 在其上补维度与 HNSW 边界）、ADR-350（`write_queue_capacity` 加性配置字段与有界写通道）、ADR-354（L0 工作流契约与 `WorkflowPortConfig` 资源界语义）、ADR-349（D-01 写提交边界 / 计算资源路由唯一入口）、ADR-347（公开面三态与文档如实纪律）、ADR-226（模型检验别名纪律：被测的必须是生产同一段代码）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（Task 1 / SubTask 1.1~1.4）；进展报告 `docs/reports/l5-followup-progress.md`（W-V7：P1 配置面收敛）；契约测试 `crates/chimera-cli/tests/l5_config_mapping_contract.rs`

## 背景

L5 波次（ADR-340~359）收口后，L5 存储面与端口资源界在**代码侧**已具备完整配置结构与 fail-closed 校验，但 **L10 配置面与 L5 之间没有任何映射边**：

- L10 `RepoWikiConfig` 只有 `auto_generate` / `db_path` / `embedding_dim` / `auto_update_on_commit` 四个键，而真正决定 L5 行为的 8 项（`vector_dim` / `wal_enabled` / `read_pool_size` / `fts_enabled` / `hnsw` / `hybrid_search` / `write_queue_capacity`）全部锁死在 `WikiConfig::default()` 里。用户改 `omega.yaml` 无效 —— 这是**配置面谎报**，不是「暂未接线」。
- L5 端口资源界（`WorkflowPortConfig` 的 10 项可调字段）在生产侧由 `composition.rs` 硬编码常量驱动，配置面完全不可见。
- L5 侧 `validate()` 只覆盖 `read_pool_size` / `write_queue_capacity`（ADR-357 DEC-L5-19），**维度与 HNSW 参数无任何上界**：维度被笔误放大一位数字时，HNSW 向量载荷线性放大到 GB 级，失效点远晚于配置加载。

**P0 溯源（Task 0 SubTask 0.3 已闭环，本 ADR 只引用结论）**：`embedding_dim` 唯一历史读取是 `commands/wiki.rs` 的展示性 `println!`（`a80753eb` 引入、`a5f92b97` 随 `wiki.rs::execute` 重写删除），与 L5 `vector_dim` **从未建立任何映射**；`auto_generate` 仅 2 处测试断言；`auto_update_on_commit` 零读取 ⇒ **三者均为死配置**。

**关键实测（本波次实施期）**：本机 `~/.chimera/omega.yaml` 存在 `embedding_dim: 256`。这使「旧键 alias 到 `vector_dim`」的原方案从「向后兼容」变成**数据级不兼容**——生产会改以 256 维开库，而既有 SQLite 库与测试夹具是 512 维 ⇒ `BLOB length mismatch`。

## 决策

1. **DEC-L5-37（口径 B，否决 alias）：`vector_dim` 不加 `#[serde(alias = "embedding_dim")]`；旧键降级为独立死字段。**
   `RepoWikiConfig.vector_dim` 默认 512（`DEFAULT_VECTOR_DIM`）；`embedding_dim: Option<u32>` **只承接旧配置里的键、绝不参与映射**，仅用于冲突检测与废弃告警。判定规则唯一实现点 `resolve_vector_dim` 四条：① 两键并存且**不等** ⇒ `ChimeraCliError::ConfigError` 显式失败；② **仅**旧键存在（`vector_dim` 缺省）⇒ **忽略旧键**取 512 并 `tracing::warn!` 一次（与重构前行为逐字等价）；③ 仅新键存在 ⇒ 生效；④ 两者都缺省 ⇒ 512。两键并存且**相等**不构成冲突、也不告警。
   - 代码证据：`crates/chimera-cli/src/config_types.rs:221`（`DEFAULT_VECTOR_DIM`）、`:253`（`#[serde(from = "RepoWikiConfigWire")]`）、`:260`（`vector_dim`）、`:266`（死字段 `embedding_dim`）、`:287`（私有 `vector_dim_explicit`）、`:301`（`RepoWikiConfigWire` 以 `Option<u32>` 承接两个维度键）、`:342`（`unwrap_or(DEFAULT_VECTOR_DIM)`）、`:351`（`vector_dim_explicit = wire.vector_dim.is_some()`）、`:359`（`vector_dim_is_explicit`）；`crates/chimera-cli/src/config_mapping.rs:130`（`resolve_vector_dim` 唯一实现）、`:142`（规则 2 的 `tracing::warn!`）。
   - **WHY 必须用 `from = RepoWikiConfigWire`**：派生 `Deserialize` 的容器级 `#[serde(default)]` 会把「`vector_dim` 缺省」与「显式写出 512」压成同一个 `u32`，这条信息在加载边界就丢了；而规则 1 与规则 2 的处置**完全相反**（一个显式失败、一个忽略旧键），没有它就无法区分。

2. **DEC-L5-38（L5 边界 fail-closed）：`MAX_VECTOR_DIM = 4096` + 三个模块私有 HNSW 上界，`validate()` 增补维度与 HNSW 校验。**
   `vector_dim ∈ 1..=4096`；`hnsw.max_nb_connection ∈ 1..=64`；`hnsw.max_layer ∈ 1..=64`；`hnsw.ef_construction ∈ 1..=4096`；`hnsw.ef_search = Some(n)` 时 `n ∈ 1..=4096`（`None` = 自适应模式，是既有合法语义，**不校验**）。**不给 `hnsw.max_elements` 加界**——该字段语义是「预分配容量提示，非硬性限制」，加界会把超范围行为变更引入本批次，超出授权面。越界一律 `WikiError::InvalidInput` 显式失败，**零静默 clamp**。
   - 代码证据：`crates/repo-wiki/src/types.rs:48`（`MAX_VECTOR_DIM`）、`:56` / `:62` / `:69`（三个模块私有上界常量）、`:254`（`validate()`）、`:267`（维度区间）、`:274` / `:280` / `:286` / `:294`（HNSW 四项区间）、`:251`（不校验 `max_elements` 的理由）。
   - **WHY 4096**：全仓检索确认无既有维度上界可复用——`crates/nexus-core/src/clv.rs:30` 的 `DIMENSION = 512` 是**定值不是上界**；`crates/nmc-encoder/src/config.rs:198` 强制 `clv_dim == CLV::DIMENSION`（同样不是上界）；`crates/nexus-compute/src/vector/hnsw_store.rs:166` 的 `with_dim` 无上界。4096 = 8 × CLV，覆盖现网 512 / 384 / 256 并留余量；超限的失效模式是「配置写错 ⇒ 建图期 OOM 且失效点远晚于配置加载」，必须在校验面拦下。
   - **WHY 三个上界私有**：它们只服务 `WikiConfig::validate`，不是配置面可调项，不应被外部当作契约常量引用。

3. **DEC-L5-39（映射唯一出口 + 先构造后校验）：新增 L5 纯数据映射面与 L10 具名映射出口。**
   L5 侧新增 `WikiConfigParts` + `WikiConfig::from_parts`（**先构造后 `validate()`**，把「构造 + 校验」绑成一步，映射点自身即 fail-closed）；`WorkflowPortConfig` 新增 inherent `validate()`（**不移动结构体**，其文件迁移属后续波次范围）。L10 侧新增 `config_mapping` 模块，导出 `repo_wiki_config_to_wiki_config` / `repo_wiki_config_to_wiki_config_with_db_path` / `workflow_config_to_port_config`，两条 wiki 出口**共用** `resolve_vector_dim`（不存在「一条判冲突、一条不判」的分叉）。
   - 代码证据：`crates/repo-wiki/src/config/mapping.rs:34`（`WikiConfigParts`）、`:68`（`from_parts`）、`:79`（`config.validate()?`）；`crates/repo-wiki/src/config.rs:16`（`pub mod mapping;`）；`crates/repo-wiki/src/lib.rs:148`（`pub mod config;`）；`crates/repo-wiki/src/workflow/mod.rs:109`（`impl WorkflowPortConfig`）、`:130`（`validate()`）；`crates/chimera-cli/src/lib.rs:73`（`pub mod config_mapping;`）；`crates/chimera-cli/src/config_mapping.rs:61` / `:76` / `:175`（三条出口）、`:189`（`..WorkflowPortConfig::default()` 兜底非配置字段）。
   - **WHY 用具名结构而非 8 个位置参数**：8 位置参数触发 `clippy::too_many_arguments`（默认阈值 7）；且 `wal_enabled` 与 `fts_enabled` 同型、`read_pool_size` 与 `write_queue_capacity` 同型，顺序错位是**静默**的语义错。
   - **依赖方向**：L10 → L5 向下依赖合法；L5 侧映射面零 L10 类型、零 IO、零环境读取，故映射是纯函数，可被契约测试直接调用（不需要 DB + EventBus）。

4. **DEC-L5-40（`run_timeout_ms` 默认钉生产基线 900_000，而非 L5 库默认 300_000）。**
   重构前生产在 `composition.rs` 硬编码运行 deadline 900s、终态等待上限 930s（900s + 30s 收尾宽限）。L10 `WorkflowConfig.run_timeout_ms` 默认取 **900_000**，契约测试亦按**生产基线**断言（而非与 `WorkflowPortConfig::default()` 对拍）。`WorkflowPlane::wait_timeout()` 改为由配置派生（`run_timeout_ms` + 收尾宽限），默认仍为 930s，与重构前逐字一致。
   - 代码证据：`crates/chimera-cli/src/config_types.rs:464`（`WorkflowConfig`）、`:470`（`run_timeout_ms`）；`crates/repo-wiki/src/workflow/mod.rs:95`（L5 库默认 300s）；`crates/chimera-cli/src/composition.rs:791`（`wait_timeout()` 由配置派生）、`:756`（收尾宽限常量）。
   - **WHY**：若默认取库值 300s，CI 评估（`chimera evolve` 跑 `cargo test`）的运行级 deadline 会从 900s **静默**缩到 300s —— 这是一次无告警的行为回归，而契约钉住的必须是**生产基线**。

5. **DEC-L5-41（统一全部生产打开点）：旧入口签名零改动保留，生产调用点全部改走配置化入口。**
   `db_open.rs` 新增 `open_wiki_store_with_config` / `open_wiki_store_with_bus_and_config`；旧入口 `open_wiki_store` / `open_wiki_store_with_bus` **签名零改动**（既有测试与外部装配面不破），但生产调用点已清零。五个生产打开点全部统一：`commands/wiki.rs` 三处（检索 / 技能索引 / 锚点）、`commands/grep.rs` 一处、`composition.rs` 的 `WorkflowPlane::get`（新增 `WorkflowPlaneEnv` 聚合 bus + 两段配置，使 `WorkflowPlane::new` 保持两参、**不使已是 fnlen 棘轮 GROWTH 项的 `build_with_sharding` 继续变长**）。
   - 代码证据：`crates/chimera-cli/src/db_open.rs:45` / `:59`（旧入口，零改动）、`:85` / `:102`（新配置化入口）；`crates/chimera-cli/src/commands/wiki.rs:158` / `:301` / `:494`；`crates/chimera-cli/src/commands/grep.rs:35`；`crates/chimera-cli/src/composition.rs:725`（`WorkflowPlaneEnv`）、`:737`（`from_config`）、`:807`（带 bus + 配置打开）、`:813`（端口配置映射）、`:1401`（唯一生产构造点）。
   - **WHY 必须全量统一**：若 `wiki` 走配置而 `grep` 走默认，同一个 DB 会被两套 `vector_dim` / `read_pool_size` 打开 ⇒ 维度不一致直接触发 `EmbeddingDimensionMismatch`，读池与写队列也会分裂。

## 备选方案

- **`#[serde(alias = "embedding_dim")]` 接旧键到 `vector_dim`（原计划，SubTask 1.3 实施期被否决）**：否决。该 alias 会让历史上**从未生效**的死键**复活**——本机 `omega.yaml` 的 `embedding_dim: 256` 会使生产改以 256 维开库，与既有 512 维 SQLite 数据冲突（`BLOB length mismatch`，**数据级不兼容**）。「向后兼容」的表象下是**存量用户的数据面不可用**，且失效点在开库期，定位成本高。改为口径 B 后存量用户**零行为变化**。
- **两键并存时静默取其一（新键优先 / 旧键优先）**：否决。静默选维会让 HNSW 索引维度与条目嵌入维度错配，表现为运行期 `EmbeddingDimensionMismatch`（远晚于配置加载），也可能让用户以为改的是新键、实际生效的是旧键。
- **旧键存在时直接报错（不做规则 2 的「忽略 + 告警」）**：否决。旧键在存量 `omega.yaml` 中普遍存在（`config init` 模板长期写出它），直接报错会把一次「配置面扩张」变成**升级即失败**；而忽略旧键与重构前行为逐字等价（该键零消费者，生产恒以 512 开库）。
- **`vector_dim` 不加上界（沿用无界维度）**：否决。维度笔误是 HNSW 内存放大的主通道，且失效点远晚于配置加载（建图期 OOM / 进程被系统杀掉）；`read_pool_size` / `write_queue_capacity` 已有 fail-closed 先例（ADR-357 DEC-L5-19），维度与 HNSW 参数没有理由例外。
- **给 `hnsw.max_elements` 一并加界**：否决。该字段语义是「预分配容量提示，非硬性限制」（`HnswConfig` 字段文档自陈），加界会改变超范围行为，超出本波次授权面。
- **上界常量设为 `pub`（对外契约）**：否决。三项 HNSW 上界只服务 `validate()`，不是配置面可调项；暴露为公共常量会诱使外部把它当契约引用。
- **映射逻辑散落在各命令里（不设具名出口）**：否决。配置面收敛的价值只在「映射只有一处、且被所有生产打开点共用」时成立；散落实现必然出现「`wiki` 走配置、`grep` 走默认」的两套维度/读池。
- **把映射出口放在 L5（由 L5 反向读 L10 配置段）**：否决。违反依赖铁律（L5 不得向上依赖 L10）；`WikiConfigParts` 的存在正是为了让 L5 侧保持零 L10 类型。
- **旧打开入口直接改签名（不新增配置化入口）**：否决。既有测试与外部装配面会被破坏；新增入口 + 旧入口零改动可让回滚面最小（只 revert 调用点）。
- **`run_timeout_ms` 默认取 L5 库默认 300_000**：否决。会把 CI 评估的运行级 deadline 从 900s 静默缩到 300s；契约钉住的必须是生产基线而非库默认。
- **只统一 `wiki` 与组合根，保留 `grep` 走默认入口**：否决。同一 DB 会被两套 `vector_dim` / `read_pool_size` 打开（见 DEC-L5-41 的 WHY）。
- **配置面继续不覆盖 L5 存储参数（维持现状）**：否决。这就是「配置面谎报」本身——用户改 `omega.yaml` 无效，属 ADR-347 文档如实纪律要消除的形态。

## 迁移与回滚

- **配置面（加性）**：`RepoWikiConfig` 由 4 字段扩到 11 字段，全部带默认值且与 L5 `WikiConfig::default()` **同值** ⇒ **未显式配置用户的运行时行为逐字不变**；旧 YAML（仅 4 个旧字段）反序列化成功且映射后与重构前默认逐字段相等（契约测试组 1 锁定）。`examples/config.sample.yaml` 由 `scripts/check_config_sample_parity.py --write` **派生**（禁止手抄）。
- **废弃键（行为不变 + 告警）**：`repo_wiki.embedding_dim` **已废弃且不再生效**。仅写它 ⇒ 忽略并按默认 512 开库 + `tracing::warn!` 一次（与重构前逐字等价）；与 `vector_dim` 并存且不等 ⇒ 映射入口显式 `ConfigError`。**须在 `CHANGELOG.md` 与发布说明中明示，并给出迁移路径（改用 `repo_wiki.vector_dim`）**。
- **行为收紧（L5 边界）**：越界的 `vector_dim` / `hnsw.*` 旧配置此前**不校验**、现在**开始显式失败**。升级前须体检 `repo_wiki.vector_dim` 与 `repo_wiki.hnsw.*`（合法区间见 DEC-L5-38）。回滚方式：revert `validate()` 的增补分支即回到无界形态（不涉及数据损坏；越界配置在修复后本就打不开库，无半写状态）。
- **打开点（装配面）**：旧入口签名零改动保留 ⇒ 既有调用点零改动；回滚方式：revert 五个打开点的调用改动即回到默认入口形态（维度/读池回到默认值，无功能损坏）。
- **无 schema 变更、无数据迁移、无新依赖、无新 crate、无新 NexusEvent 变体、无性能阈值变更。**

### 回滚触发条件（2026-12-11 追加）

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定，禁止「视情况」这类空泛表述）：

1. `cargo test -p chimera-cli --test l5_config_mapping_contract --no-fail-fast` 退出码 ≠ 0（映射出口与旧 YAML 的逐字段相等性破）。
2. `py scripts/check_config_sample_parity.py`（G-69）退出码由 0 变 1，或 `--selftest`（G-68）退出码由 0 变 1（派生样例与模板漂移）。
3. `py scripts/check_composition_root.py`（G-29）退出码由 0 变 1（五个生产打开点不再共用同一映射出口）。
4. `cargo run -q -p chimera-cli -- config show` 对**合法**旧 YAML（仅 4 个旧字段）退出码 ≠ 0，或输出中 `vector_dim` ≠ 512 / `run_timeout_ms` ≠ 900000。
5. `cargo test -p repo-wiki --no-fail-fast` 出现**新增** failed（与本波次基线逐 target 对比，新增数 > 0）。

## 后果

- **正向**：L5 存储面 8 项与端口资源界 10 项**真正可配且生效**，消除「配置面谎报」；维度与 HNSW 参数在装配期 fail-closed，把「配置笔误 ⇒ 建图期 OOM」拦在校验面；旧键不再有复活风险，**存量用户零行为变化**；五个生产打开点共用同一映射出口，杜绝同一 DB 被两套维度/读池打开。
- **负向**：越界的维度/HNSW 旧配置开始失败（行为收紧，升级前须体检配置）；两键并存且不等时用户必须先删除 `embedding_dim` 才能启动（显式失败优于静默错配，但会打断升级）；`WorkflowConfig` 段成为新的配置面，后续字段变更需同步 `config.rs` 模板与派生样例。
- **口径提示**：本 ADR **不登记**任何易漂计数（crate 数 / 事件数 / 测试总数以权威源现取为准）。`run_timeout_ms` 默认 900_000 是**生产基线**，不是 L5 库默认 300_000，契约测试按生产基线断言——这一点在后续波次复核时不得被「与 `WorkflowPortConfig::default()` 对拍」的直觉覆盖。
- **治理提示**：本 ADR 覆盖 L5 配置面收敛，**不**扩张为全仓配置面治理；`auto_generate` / `auto_update_on_commit` 两个死配置字段本波次**保留原状**（处置属三选一裁决，未在本波次授权面内）。

## 实施回执（2026-12-10 回填）

| 决策 | 实施偏差与证据 |
|---|---|
| DEC-L5-37（口径 B） | 原计划的 `#[serde(alias = "embedding_dim")]` 在实施期被**实测否决**（本机 `omega.yaml` 的 `embedding_dim: 256` ⇒ 256 维开库 vs 既有 512 维数据 `BLOB length mismatch`）。改为不加 alias + 独立死字段 + `resolve_vector_dim` 四规则；`#[serde(from = "RepoWikiConfigWire")]` + 私有 `vector_dim_explicit` 区分「缺省」与「显式写出 512」。契约测试组 3（并存不等 ⇒ `ConfigError`）转绿。 |
| DEC-L5-38（L5 边界） | `MAX_VECTOR_DIM = 4096` + 三个模块私有 HNSW 上界落 `crates/repo-wiki/src/types.rs`；`validate()` 增补 5 项区间，**未**给 `max_elements` 加界；`ef_search = None` 自适应模式保持合法。`cargo test -p repo-wiki --no-fail-fast` ⇒ rc=0（373 passed / 0 failed / 8 ignored）。 |
| DEC-L5-39（映射出口） | 新增 `crates/repo-wiki/src/config/mapping.rs`（`WikiConfigParts` + `from_parts`）与 `crates/chimera-cli/src/config_mapping.rs`（三条具名出口）；`config.rs` 仅加 `pub mod mapping;`；`WorkflowPortConfig` 只加 inherent `validate()`，**未移动结构体**。SubTask 1.1 的契约替身整体删除，改为**直调生产映射函数**（断言逐字保留）—— 替身若保留，契约测的是测试自身而非生产接线，属假绿。 |
| DEC-L5-40（生产基线） | `run_timeout_ms` 默认 900_000；契约组 1 的 workflow 断言改为钉生产基线而非对拍库默认。`WorkflowPlane::wait_timeout()` 改为配置派生，默认 930s 与重构前逐字一致。 |
| DEC-L5-41（打开点统一） | 5 个生产打开点全部改走配置化入口；旧入口保留零改动、生产零调用方。`WorkflowPlaneEnv` 聚合 bus + 两段配置，使 `WorkflowPlane::new` 保持两参，`build_with_sharding` 行数零增长（`audit_fnlen.py --check` 的 NEW/GROWTH 与基线逐字一致，未加剧）。 |

**验证汇总（均已实跑）**：`cargo test -p chimera-cli --test l5_config_mapping_contract --no-fail-fast` ⇒ rc=0，12 passed / 0 failed；`cargo test -p chimera-cli --test wiki_ingest_e2e --test wiki_skills_e2e --test l5_workflow_e2e --test wiki_updated_delivery --test knowledge_ports_test --no-fail-fast` ⇒ rc=0，5 target 全绿；`cargo test -p repo-wiki --no-fail-fast` ⇒ rc=0，373 passed / 0 failed / 8 ignored；`cargo check --workspace` ⇒ rc=0；`cargo clippy -p chimera-cli -p repo-wiki --all-targets --jobs 2 -- -D warnings` ⇒ 0 warning；`cargo fmt -p chimera-cli -p repo-wiki -- --check` ⇒ rc=0；`py scripts/check_config_sample_parity.py`（G-69）+ `--selftest`（G-68）⇒ 0/0；`py scripts/check_composition_root.py`（G-29）⇒ 0；`cargo run -q -p chimera-cli -- config show` ⇒ `vector_dim: 512` / `run_timeout_ms: 900000`。

**既有红登记（非本波次引入，未修）**：`cargo test -p chimera-cli --lib` ⇒ 307 passed / 1 failed（`tool_plane::process::tests::cancellation_kills_process_tree_and_restores_sandbox_owner`，`crates/chimera-cli/src/tool_plane/process.rs:245` 的用例、断言落点 `:302`；Windows `taskkill` 对已退出 PID 返回 128 被误判失败，与本波次改动无交集）；`py scripts/audit_fnlen.py --check` ⇒ rc=1，NEW/GROWTH 与基线逐字一致（未加剧）。

**未验证/待办**：`auto_generate` / `auto_update_on_commit` 两个死配置字段的处置（删除 / 改名接线 / deprecated 三选一）待裁决；`WorkflowConfig` 段尚未被 P5 的 `max_retry_budget` / `cpu_chunk_size` / `idempotency_enabled` 扩展（本波次刻意不预留空占位字段——空占位即死配置）。
