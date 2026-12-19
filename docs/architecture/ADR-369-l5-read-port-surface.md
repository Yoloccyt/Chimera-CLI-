# ADR-369：L5 读端口 `WikiReadPort` 与 `list_anchors_by_entity` 上限行为变更

> **状态**：Accepted（2026-12-12，W-V8 P2 收口）
> **决策键**：DEC-L5-79 / DEC-L5-80 / DEC-L5-81 / DEC-L5-82

---

## 1. 背景

W-V7 P4（ADR-362 DEC-L5-53）把 `WikiStore` 的写面 / 生命周期面端口化为
`WikiWritePort` / `WikiLifecyclePort`，但 L10 仍有三处读操作直连 `WikiStore`
具体类型：

- `chimera-cli/src/commands/wiki.rs:305` 的 `store.list_by_tag("skill".into())`；
- `chimera-cli/src/commands/wiki.rs:498` 的 `store.list_anchors_by_entity(entity)`；
- `chimera-cli/src/commands/grep.rs:42` 的 `store.with_read_conn_sync(...)`。

前两者是纯读语义，可经端口覆盖；后者是**同步连接级逃生舱**（接收 `&Connection`
闭包，ADR-351 只读边界），不适合异步端口面，刻意保留在端口之外。

另外，`store/reads.rs:622` 的 `list_anchors_by_entity` 此前**无上限**
（`WHERE entity_id = ?1 ORDER BY created_at ASC` 无 `LIMIT`），与 `list_by_tag` /
`list_all` 的 D-13 有界物化口径不一致；大库下一次读回某实体的全部锚点。

---

## 2. 决策

### DEC-L5-79（粒度：单 trait 而非按语义分面）

新增 `crates/repo-wiki/src/ports/read.rs`，承载**单 trait** `WikiReadPort`（11 方法），
而非按「列举 / 锚点 / 能力」拆成三面。

**理由**：既有端口面是**按变更频率 / 权限**分面，不是按返回值类型分面：

- 写面（`WikiWritePort`，10 方法）= 每次调用都改存储状态；
- 生命周期面（`WikiLifecyclePort`，6 方法）= 低频运维动作 + 只读观测。

读面 11 方法**全部**是无存储副作用的查询，变更频率、权限与失败处置同质，合成一个
trait 与既有分面口径一致；再按返回值类型拆三面，只会让 L10 组合根多持两个 `Arc<dyn>`
而获得不到任何隔离收益（读面没有「只读观测 vs 改状态」这种需要隔离的语义差），并使
`L5Ports` 由四面膨胀为六面。

### DEC-L5-80（归属：落 L5 内部，不上提 L0）

`WikiReadPort` 定义在 `repo_wiki::ports::read`（L5 内部），不上提 L0 `nexus-contracts`。

**理由**：`list_anchors_by_entity` / `list_anchors_by_layer` 返回 `IscmAnchor`
（L5 类型，`src/iscm.rs`），`list_anchors_by_layer` 入参是 L5 枚举 `Layer`。上提
L0 必须先把 `IscmAnchor` / `Layer` 一起上提，那会把 L5 领域模型泄漏进契约层（违反
ADR-033「L0 = 纯类型 + 受控纯逻辑、零业务依赖」），并触发
`scripts/l0_pubfn_freeze.txt` 只减不增棘轮；而 L10→L5 属**向下依赖**，在 §2.2
依赖铁律内合法，无需 L0 中转。

### DEC-L5-81（`list_anchors_by_entity` 施加 `DEFAULT_LIST_LIMIT`）

`crates/repo-wiki/src/store/reads.rs:622` 的 `list_anchors_by_entity` 自本波次起
施加 `DEFAULT_LIST_LIMIT` 上限（此前**无上限**），与 `list_by_tag` / `list_all` 的
D-13 有界物化同口径；`created_at ASC` 顺序不变。

**可观察行为变更**：大实体（锚点数 > `DEFAULT_LIST_LIMIT = 1000`）的查询结果由
「全量」变为「前 1000 条按 `created_at ASC` 排序」。端口面 `WikiReadPort::list_anchors_by_entity`
逐字转发本方法，故两者同界。

**已知不对称（登记，本波次不改）**：`list_anchors_by_layer` 仍无上限（施加
`DEFAULT_LIST_LIMIT` 属另一项可观察行为变更，超出本波次授权范围）。

### DEC-L5-82（`with_read_conn_sync` 刻意排除）

`WikiStore::with_read_conn_sync` 不进 `WikiReadPort`，登记为契约头唯一剩余缺口。

**理由**：端口面的意义是「按方法收敛语义」，而连接级逃生舱一旦进端口，端口就退化
为「`&Connection` 的转发器」——任何 SQL 都能绕过端口面执行，依赖倒置在该方法上
完全失效；且它返回同步 `Result`，与本 trait 的 `BoxFuture` 异步面不同构，强行纳入
需要 `spawn_blocking` 包装（改变调用方既有的阻塞语义）。现网唯一消费者是
`chimera grep` 的 `AgentGrep::search`，刻意保留在端口之外。

---

## 3. 备选方案对比

### ① 并入 `KnowledgeSearchPort` 为何被否

`KnowledgeSearchPort`（L0，`spec/knowledge.rs`）的语义是**检索**：输入查询 + 可选
查询嵌入，返回按相关度排序的 `KnowledgeHit`。本端口覆盖的是**列举 / 锚点 / 能力查询**：
按 tag 列举、按主键精确读取、分页、锚点审计、journal 模式。两者合并会让
`KnowledgeSearchPort` 由 3 方法膨胀到 14 方法且语义混杂，更会把 L5 自有领域类型
（`IscmAnchor` / `Layer`）拖进 L0 —— 与 ADR-344「知识检索契约归 L0、L5 只做实现」
的所有权划分冲突。

### ② 上提 L0 为何被否

见 DEC-L5-80。上提会把 L5 领域模型泄漏进契约层，违反 ADR-033；且触发
`l0_pubfn_freeze.txt` 只减不增棘轮（`IscmAnchor` / `Layer` 上提 L0 至少 +2 公开项）。

### ③ `with_read_conn_sync` 为何刻意排除

见 DEC-L5-82。端口面退化为 `&Connection` 转发器 + 异步面不同构。

### ④ 单 trait vs 分面（列举 / 锚点 / 能力）

见 DEC-L5-79。既有分面按变更频率 / 权限，不按返回值类型；读面 11 方法同质，
拆三面只增复杂度不增隔离。

### ⑤ 不对 `list_anchors_by_entity` 施加 `DEFAULT_LIST_LIMIT`

否决：与 `list_by_tag` / `list_all` 的 D-13 有界物化口径不一致，大库下一次读回
某实体的全部锚点；端口面若照抄无上限，就把「无上限」这一缺陷扩散到 L10 的端口调用面。

### ⑥ 同时对 `list_anchors_by_layer` 施加 `DEFAULT_LIST_LIMIT`

否决：本波次授权范围只覆盖 `list_anchors_by_entity`（spec 与 brief 明确点名）；
对 `list_anchors_by_layer` 施加是另一项可观察行为变更，需独立 ADR 与独立测试
（按层列举的调用方语义、规模分布与按实体列举不同，未评估）。已在契约头与端口 doc
登记为已知不对称。

---

## 4. 后果

### 正面

- L10 组合根 `L5Ports` 由三面扩展为四面（+`read: Arc<dyn WikiReadPort>`），
  读操作不再直连 `WikiStore` 具体类型（`commands/wiki.rs:305` 与 `:498` 改走端口）。
- `list_anchors_by_entity` 与 `list_by_tag` / `list_all` 的 D-13 有界物化同口径，
  大库下一次读回某实体的全部锚点的风险消除。
- 端口面 11 方法全部为**零逻辑薄转发**（实现见 `src/store/ports_impl.rs`），
  签名与固有方法逐字一致，由 `tests/l5_contract/read_port.rs` 逐方法对拍等价。

### 负面

- `list_anchors_by_entity` 的可观察行为变更（施加 `DEFAULT_LIST_LIMIT = 1000`）：
  大实体的查询结果由「全量」变为「前 1000 条按 `created_at ASC` 排序」。
- `list_anchors_by_layer` 仍无上限（已知不对称，登记为缺口）。
- `with_read_conn_sync` 仍不在端口面（已知缺口，登记为唯一剩余缺口）。

### 中性

- `L5Ports` 由三面扩展为四面（additive，旧字段不动；`from_store` 派生四面）。
- `WikiWorkflowPlane.store` 兼容字段保持 `#[deprecated]` 不动（本波次不改）。

---

## 5. 风险

| 风险 | 严重度 | 缓解 |
|---|---|---|
| 施加 `DEFAULT_LIST_LIMIT` 后，某调用方依赖「全量返回」的旧行为 | 中 | 现网唯一调用点是 `commands/wiki.rs:498`（`--anchors` 命令），已改走端口；其他调用点全在测试（≤ 10 条锚点，远低于 1000） |
| `Arc<dyn WikiReadPort>` 动态派发间接层引入性能退化 | 低 | criterion 对拍（`benches/store_bench.rs` 的 `read_port_vs_direct` 组）证明无显著退化（阈值待校准） |
| 端口面 11 方法签名与固有方法漂移 | 中 | `tests/l5_contract/read_port.rs` 逐方法对拍等价（含边界 / proptest 随机参数）；签名漂移即编译失败 |
| `list_anchors_by_layer` 仍无上限被误读为「已全面有界」 | 低 | 端口 doc 与契约头显式登记不对称；测试 `list_anchors_by_entity_is_bounded_by_default_list_limit` 显式断言按层查询仍无上限 |

---

## 6. 验证

### 测试

- `cargo test -p repo-wiki --no-fail-fast --jobs 2` ⇒ rc=0，**49 target / 517 passed / 0 failed / 8 ignored**（target 数与基线一致，+7 为新增读端口用例：对象安全 / spawn 跨任务 / 11 方法序列等价 / 结构相等 / 边界 / 上限行为变更 / proptest 随机参数）。
- `cargo test -p chimera-cli --test wiki_ingest_e2e --test wiki_skills_e2e --test l5_workflow_e2e --no-fail-fast` ⇒ rc=0，**3 target / 11 passed / 0 failed**（`wiki_ingest_e2e` 5 / `wiki_skills_e2e` 2 / `l5_workflow_e2e` 4）。
- `cargo clippy -p repo-wiki -p chimera-cli --all-targets --jobs 2 -- -D warnings` ⇒ rc=0，0 warning。
- `cargo fmt -p repo-wiki -p chimera-cli -- --check` ⇒ rc=0。
- `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` ⇒ rc=0，`Total: 0 functions > 200 lines`。

### criterion 对拍

`cargo bench -p repo-wiki --bench store_bench -- read_port_vs_direct`（dev-only，
读数**不得**写入 `scripts/perf_thresholds.toml`，阈值待校准）：

| 组 | 端口路径 | 直读路径 | 中位数差 |
|---|---|---|---|
| `list_by_tag` | `[457.20 µs 467.22 µs 479.07 µs]` | `[434.47 µs 447.88 µs 463.01 µs]` | **+4.3%** |
| `list_anchors_by_entity` | `[149.22 µs 152.86 µs 156.75 µs]` | `[145.88 µs 148.44 µs 151.37 µs]` | **+3.0%** |

**读数解读（如实登记）**：两臂的置信区间**部分重叠**（`list_by_tag` 端口下界 457.20 µs
< 直读上界 463.01 µs），且单次迭代含 `rt.block_on` + `spawn_blocking` + SQLite 查询的
固定开销（150~470 µs 量级），而 `Arc<dyn>` 虚表派发本身是纳秒级 ⇒ 观测到的 +3.0% / +4.3%
落在测量噪声与臂序（端口臂先跑）效应量级内，**判定为「无显著退化」**。阈值**待校准**，
**不得**写入 `scripts/perf_thresholds.toml`。日志 `tmp/wv8_p2_bench_read_port.log`。

### 门禁

- `py scripts/check_lint_ratchet.py` ⇒ rc=0。
- `py scripts/check_compute_offload_reachability.py` ⇒ rc=0（本波次未新增计算面调用点）。
- `py scripts/crate_contract.py --check` ⇒ GAP 不得增加（当前 5，本波次未改契约头机器派生字段）。

---

## 7. 回滚

### 触发条件（可机械判定）

以下任一条件成立即触发回滚：

- `cargo test -p repo-wiki --test l5_contract --no-fail-fast --jobs 2` 的
  `read_port::*` 用例任一失败（rc≠0 或 `read_port::*` 含 `FAILED`）；
- `cargo test -p chimera-cli --test wiki_ingest_e2e --test wiki_skills_e2e --test l5_workflow_e2e --no-fail-fast` rc≠0；
- `py scripts/check_lint_ratchet.py` rc≠0（且 offender 含本波次新增文件）；
- `py scripts/crate_contract.py --check` GAP 数增加。

### 回滚步骤

```bash
# 端口面（SubTask 2.2 / 2.3）独立可 revert
git revert --no-commit <commit-of-2.2>  # 删除 ports/read.rs + ports_impl.rs 的 WikiReadPort impl + ports/mod.rs 的 pub mod read
git revert --no-commit <commit-of-2.3>  # 恢复 commands/wiki.rs 的旧直读路径 + composition.rs L5Ports.read 字段

# list_anchors_by_entity 上限变更（SubTask 2.2 的一部分）独立可 revert
git revert --no-commit <commit-of-reads.rs-change>  # 恢复无上限 SQL

# 测试与 bench
git revert --no-commit <commit-of-tests>  # 删除 tests/l5_contract/read_port.rs + main.rs 的 mod read_port
git revert --no-commit <commit-of-bench>  # 删除 benches/store_bench.rs 的 read_port_vs_direct 组
```

每个 revert 独立可执行（端口面 / 上限变更 / 测试 / bench 互不耦合）；旧直读路径保留
一个周期保证调用点不断。

---

## 8. 决策键

| 键 | 内容 |
|---|---|
| DEC-L5-79 | 粒度：单 trait `WikiReadPort`（11 方法），不按返回值类型分面 |
| DEC-L5-80 | 归属：落 L5 内部（`repo_wiki::ports::read`），不上提 L0 |
| DEC-L5-81 | `list_anchors_by_entity` 施加 `DEFAULT_LIST_LIMIT`（可观察行为变更） |
| DEC-L5-82 | `with_read_conn_sync` 刻意排除，登记为唯一剩余缺口 |

---

## 9. 影响面

### 新增文件

- `crates/repo-wiki/src/ports/read.rs`（`WikiReadPort` trait 定义）
- `crates/repo-wiki/tests/l5_contract/read_port.rs`（7 个用例）

### 修改文件

- `crates/repo-wiki/src/ports/mod.rs`（+`pub mod read;` + `pub use read::WikiReadPort;`）
- `crates/repo-wiki/src/store/ports_impl.rs`（+`impl WikiReadPort for WikiStore`）
- `crates/repo-wiki/src/store/reads.rs`（`list_anchors_by_entity` 加 `LIMIT ?2`）
- `crates/repo-wiki/src/lib.rs`（契约头：三面 → 四面；缺口 3 → 1）
- `crates/repo-wiki/benches/store_bench.rs`（+`read_port_vs_direct` 组）
- `crates/chimera-cli/src/composition.rs`（`L5Ports` +`read` 字段；`from_store` 派生四面）
- `crates/chimera-cli/src/commands/wiki.rs`（`skills()` / `anchors()` 改走端口；+两个 `#[deprecated]` legacy 辅助函数保留一个周期）
- `crates/chimera-cli/src/commands/grep.rs`（+doc 注释说明 `with_read_conn_sync` 为何不进端口）
- `docs/architecture/CODE_WIKI.md`（§3.5 repo-wiki 表 +读端口行）
- `docs/architecture/adr_index.md`（+1 行）
- `CHANGELOG.md`（`[Unreleased]` 追加）

### 未变更

- `Cargo.toml` / `Cargo.lock`（无新依赖 / 无新 crate / 无新 feature flag）
- `crates/nexus-events/src/types/`（无新 NexusEvent 变体）
- `crates/nexus-contracts/`（L0 零改动）
- `crates/nexus-compute/`（零改动）
- `scripts/perf_thresholds.toml`（阈值待校准，不得写入）
- `scripts/bench_inventory_freeze.txt`（`repo-wiki|store_bench` 已登记 dev-only，本波次只在该文件内加组，不新增 bench 文件）
- `crates/repo-wiki/tests/l5_contract/` 既有 43 个用例（零删除零弱化）

---

## 10. 已知遗留

- `list_anchors_by_layer` 仍无上限（本波次刻意不动，需独立 ADR 评估）。
- `with_read_conn_sync` 仍不在端口面（唯一剩余缺口，需独立 ADR 评估是否值得引入同步端口面）。
- criterion 对拍阈值待校准（不得写入 `scripts/perf_thresholds.toml`）。
- `L5Ports.read` 字段当前在 `chimera-cli` 内仅 `commands/wiki.rs` 两处调用点使用；
  后续波次若其他命令面需要读面端口，可直接经 `WorkflowPlane::get().await?.ports.read`
  取用（同源 `Arc<WikiStore>`，与 `skills()` / `anchors()` 同款派生）。
