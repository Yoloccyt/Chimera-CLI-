# ADR-368：L5 发布协议 loom 交错扩展——`publish_protocol` 受控 loom 出口与双发布者 / 双读序模型（DEC-L5-75 ~ DEC-L5-78）

- 状态：Accepted
- 日期：2026-12-11
- 决策键：DEC-L5-75、DEC-L5-76、DEC-L5-77、DEC-L5-78
- 关联：ADR-359（DEC-L5-22~36；发布原子性 D4/D5/D13 的**既有 loom 模型**与「被建模的必须是生产同一段代码」纪律的来源）、ADR-226（§3 D1 别名纪律 + §4「`#[cfg]` 维度扩大只允许在被测模块开」+ §7「`--cfg loom` 是全局 flag，CI 腿必须限定为单个 test binary」）、ADR-366（DEC-L5-71：结构锁重指向而非复制源码副本的同族纪律）、ADR-367（DEC-L5-72~74，本 ADR 延续其「技术裁决如实登记」写法）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（P8 SubTask 8.1 / checklist **I2**）；进展报告 `docs/reports/l5-followup-progress.md`（「W-V7：loom 发布协议交错扩展（I2）」节）

## 背景

checklist **I2** 要求「proptest 不变量测试通过；loom 通道（`RUSTFLAGS="--cfg loom"`）通过」。W-V7 验收审计（2026-12-11）登记的未达成原因是：

1. **既有 loom 模型只有两条用例**（`crates/repo-wiki/src/store/hnsw.rs` 的 `#[cfg(all(test, loom))] mod loom_publish`）：`publish_never_exposes_advanced_version_with_stale_index`（单发布者 + 读者）与 `epoch_advance_during_publish_discards_stale_build`（单写者 + 单发布者，**只有终态断言、无读者**）。
2. **spec SubTask 8.1 要求的「loom 扩展（发布协议三变量交错）」未落地**：受阻原因是 `publish_protocol` / `PublishCounter` / `PublishSlot` **均模块私有**，集成测试不可达；而「在 `tests/` 重写协议副本」被 ADR-226 D1 明令禁止。

本 ADR 先把「既有模型漏了什么」做成机械结论（不靠印象），再据此扩展。

### 既有模型的四条未覆盖面（逐条可由源码推出）

| # | 未覆盖的交错维度 | 机械依据 | 后果 |
|---|---|---|---|
| **L1** | **并发重建者**（两个发布者）从未出现 ⇒ 协议第 ② 步「版本单调比较」在既有模型里**恒不可达** | 两个用例的 `built` 起始都是 `usize::MAX`，且各只有**唯一**发布者 ⇒ `current != usize::MAX && current > build_epoch` 永假 | 红线「HNSW 重建单飞：epoch CAS 要求**旧图不得覆盖新状态**」未被任何 loom 模型覆盖 |
| **L2** | **写者 + 发布者 + 读者**三方同框从未出现 | 用例 ① 无写者；用例 ② 无读者 | 「epoch 前移 × 读者判鲜」的组合窗口未枚举 |
| **L3** | 读者只按**快路径读序**（`built → epoch → index`）观察；生产**慢路径**（`ensure_hnsw_index_inner` 持单飞锁后的复检）读序是 **`epoch → built → index`** | `hnsw.rs` 的 `is_fresh`（快路径）与 `observed_epoch = …load()` 先于 `hnsw_built_epoch.load()`（锁内复检） | 第二种生产读序下的判鲜正确性未证 |
| **L4** | 读者断言写成 `index == Some(built)` | 该等式只在**单发布者**下成立 | 双发布者下读者「先读 `built`、后读 `index`」可合法看到「索引已换新、版本槽尚未推进」⇒ `==` 是**假红**；可移植的不变量是 `index ≥ built`（INV-A′） |

另：既有模型**没有任何 `built` 单调性断言**（回退只可能由第二个发布者造成，即 L1）。

### 一条在取证中发现的、必须如实登记的结论

协议第 ② 步（`current > build_epoch` ⇒ 丢弃）在**生产单调 epoch 下不可达**：`built` 只由本协议写入，且写入前刚通过 ① `epoch == build_epoch`；epoch 只经 `fetch_add` 单调不减 ⇒ 任何时刻 `built ≤ epoch` ⇒ 当 ① 通过（`epoch == build_epoch`）时必有 `current ≤ build_epoch` ⇒ ② 恒假。**它是防御性分支（belt-and-braces），不是生产可达路径**；因此「让 loom 覆盖 ②」只能靠构造**生产不可达**的初始态，本 ADR **不伪造**这种模型，改以「双发布者 + 旧图不得覆盖新状态」的终态断言覆盖该红线的**生产可达**部分（由 ① 承担）。

## 决策

1. **DEC-L5-75（受控 loom 出口，零公开面变化）**
   - `crates/repo-wiki/src/store/hnsw.rs`：`PublishSlot` / `PublishCounter` / `publish_protocol` 三条目的可见性由模块私有改为 `pub`（**同文件行数零变化**，仅关键字替换 ⇒ `hnsw.rs` 行号不漂，G-27 `store/hnsw.rs:126`×4 等既有读数逐字不变）。
   - `crates/repo-wiki/src/store.rs`（`mod hnsw;` 之后）新增**仅 loom 构建存在**的受控出口：
     ```rust
     #[cfg(loom)]
     #[doc(hidden)]
     pub mod loom_api { pub use super::hnsw::{publish_protocol, PublishCounter, PublishSlot}; }
     ```
   - **公开面零变化（可机械判定）**：`store::hnsw` 在 `store.rs` 中仍是**私有** `mod hnsw;` ⇒ 非 loom 构建下三条目**外部不可达**（rustdoc 不收录、`cargo doc` 无新增条目）；`loom_api` 整体被 `#[cfg(loom)]` 门控 ⇒ 非 loom 构建零痕迹。
   - **WHY 必须 `pub` 而不能 `pub(crate)`**：`pub use` 再导出要求条目自身可见性不低于再导出（否则 `E0365: only public within the crate, and cannot be re-exported`）；`pub` 落在**私有模块**内不构成可达公开面。
   - **生产语义零变化**：`publish_protocol` 函数体、trait 方法、std 原语 impl 一字未动；`publish_hnsw`（生产入口）仍在 `hnsw.rs` 且签名不变。

2. **DEC-L5-76（loom 原语接入方式 + 落点）**
   - 新增集成测试 target `crates/repo-wiki/tests/hnsw_publish_loom.rs`，文件级 `#![cfg(loom)]`（非 loom 构建编译为空 target，与 `mlc-engine/tests/loom_card_system.rs` 同款门控）。
   - **WHY 独立 target 而非并入 `tests/l5_contract/`**：`tests/l5_contract/main.rs` 以 `#![cfg(not(loom))]` 整体 gate 掉（其 37 条用例驱动 tokio runtime，在 loom 档必然 panic）；把 loom 模型挂进去必须拆掉该门控并把整套件拖进 loom 通道。独立 target 同时满足 ADR-226 §7「loom 腿必须限定为单个 test binary」。
   - **WHY 用本地 newtype 接入 loom 原语**：集成测试是独立 crate，孤儿规则禁止给它给 `loom::sync::atomic::AtomicUsize`（外部类型）实现 `repo_wiki` 的 `PublishCounter`（外部 trait）。故定义 `LoomCounter(AtomicUsize)` / `LoomSlot<'a>(RwLockWriteGuard<'a, Option<usize>>)` 两个**本地** newtype 并为其实现生产 trait（`impl 外部 trait for 本地类型` 合法）；被建模的仍是生产同一段 `publish_protocol`（ADR-226 D1）。
   - **WHY 不能把 loom 的 trait impl 放进 `src/`**：① `loom` 是 **dev-dependency**，集成测试所链接的 lib 构建不提供 dev-deps ⇒ `src/` 中非 `cfg(test)` 的 `use loom::…` 编译失败（既有模型正是 `#[cfg(all(test, loom))]`）；② 放 `src/` 还会与既有 `loom_publish` 模块的同名 impl 构成 `E0119` 冲突。

3. **DEC-L5-77（扩展的交错维度与断言）** —— 三条正向用例 + 两条负向自证：
   - `epoch_writer_publisher_and_reader_never_expose_a_half_published_index`（补 **L2 + L4**）：写者 `fetch_add` 推进 epoch + 发布者 + 读者三方同框；读者按快路径读序断言「判鲜 ⇒ 索引已就位」、INV-B、INV-A′；终态断言「`built` 与索引槽一致、被丢弃的发布不留半成品」。
   - `stale_snapshot_never_overwrites_a_newer_published_index`（补 **L1 + L4**）：旧快照（`build_epoch = 1`）与新快照（`build_epoch = 2`）两个发布者 + 写者 + 读者；断言 `built` **单调不减**（读者两次读）、INV-B / INV-A′，以及红线「新快照一旦发布，旧快照必须被丢弃、终态停在版本 2」。
   - `epoch_first_read_order_never_judges_fresh_on_a_stale_index`（补 **L3**）：读者按生产**慢路径**读序 `epoch → built → index` 观察。
   - **负向自证 ①** `version_advanced_before_index_swap_is_detected_by_the_reader_invariant`（`#[should_panic(expected = "INV-B 违反")]`）：测试侧故意违规序列复现历史 **D4** 形态（先推进版本槽、再换索引，两步之间不持锁）⇒ 证明读者断言有鉴别力。
   - **负向自证 ②** `unguarded_publishers_let_an_older_graph_win`（`#[should_panic(expected = "旧图覆盖新状态")]`）：两个**跳过闸门**的违规发布者 ⇒ 证明「旧图不得覆盖新状态」的终态断言有鉴别力。
   - **负向自证一律不调用生产协议**（只用裸 loom 原语构造违规序列），并在测试文件头显式声明「它们不是生产模型」，避免与 ADR-226 D1 的「不得用副本建模生产」混淆。

4. **DEC-L5-78（交错预算与覆盖边界，如实登记）**
   - 正向用例统一经 `model_with_budget(max_branches = 1_000, preemption_bound = Some(3))` 运行；负向自证用例用 `loom::model` 默认预算（2 线程小模型）。
   - **不声称穷尽**：`preemption_bound = 3` 只枚举抢占次数 ≤ 3 的交错；本 ADR 明确登记「被建模的只有纯同步发布协议临界区 + 原子三变量 + 一把 RwLock」。
   - **未覆盖项（逐条登记）**：① 取消哨兵（`cancel_flag` 在 `rebuild_hnsw_index` 的 `spawn_blocking` 闭包内、**进入协议之前**检查，`publish_protocol` 无取消入参 ⇒ 建模需改生产签名或重写闸门）；② 重建失败回滚（协议内 `slot.swap` / `built.store` **均不可失败** ⇒ 不存在「built 已置位、换索引失败」的中间态，无回滚路径可建模；「不发布半成品图」由顺序保证，由 INV-B 断言）；③ 写锁中毒（loom `RwLock` 不中毒；生产 `publish_hnsw` 在进入协议**之前**即转 `Err` 且不触碰状态）；④ `rebuild_hnsw_index` 的快照 / `spawn_blocking` / 计算桥路由（异步面，ADR-226 §2② 的工具-属性错配）；⑤ epoch 连续多次前移（模型只枚举一次 1 → 2）。
   - **既有模型零改动**：`mod loom_publish` 的两条用例与 `loom::model` 默认预算**一行未改**（既有 2 passed 保持，交错预算未减少）。

## 备选方案对比

- **方案 A（本 ADR 实施）**：私有模块内 `pub` 化 + `#[cfg(loom)]` 受控出口 + 集成测试经本地 newtype 复用生产协议。**采纳**——最小 diff、公开面零变化、生产语义零变化、既有模型零改动。
- **方案 B（brief 首选：把协议抽成独立模块文件 `src/store/hnsw/publish.rs`）**：**未采纳（如实登记技术裁决）**。理由：① 目标（让 `tests/` 在 loom cfg 下可达同一段生产代码）由方案 A 完整达成；② 抽取会把约 120 行生产码移出 `hnsw.rs`，使该文件 `publish_hnsw` 及其后全部行号漂移（本仓把行号漂移当债务：G-27 读数、`tests/hnsw_rebuild_scale.rs` / `hnsw_rebuild_invariants.rs` / `benches/hnsw_rebuild_scale.rs` 的 `:NNN` 注释引用均指向该文件）；③ brief 首选方案里「以 `pub(crate)` 暴露」**在语言上不可行**（`pub use` 再导出 `pub(crate)` 条目 ⇒ `E0365`），仍必须 `pub`，故抽取并不减少公开面变化；④ 新增 src 文件还会牵动 `scripts/check_src_module_reachability.py` 的台账面。
- **方案 C（在 `tests/` 重写协议副本）**：**否决**。ADR-226 D1：被建模的必须是**生产同一段**代码；副本会与生产实现分叉 ⇒ 模型绿而生产红，模型鉴别力归零。
- **方案 D（把内部类型升级成无条件 `pub` 并挂到 `lib.rs` 根）**：**否决**。会扩大公开面并可能触发 pubfn / root-surface 类棘轮；本方案只在 `#[cfg(loom)]` 下经 `#[doc(hidden)]` 再导出，非 loom 构建可达公开面零变化。
- **方案 E（把 loom 原语的 trait impl 放进 `src/`，让集成测试直接用 loom 类型）**：**否决**。① `loom` 是 dev-dependency，集成测试链接的 lib 构建不提供 dev-deps ⇒ 非 `cfg(test)` 的 `use loom::…` 编译失败；② 与既有 `loom_publish` 模块的 impl 构成 `E0119` 冲突。
- **方案 F（把扩展用例并入既有 in-src `loom_publish` 模块）**：**否决**。虽然零可见性改动即可达成扩展，但 ① 集成测试可达性（brief 目标）落空；② `cargo test -p repo-wiki --lib loom_publish` 的「既有 2 passed」验收口径会被新用例抬高，掩盖既有模型是否回归。
- **方案 G（为覆盖协议第 ② 步而构造 `built > epoch` 的生产不可达初始态）**：**否决**。会给「生产不可达状态」背书，污染模型的语义；改以「双发布者 + 旧图不得覆盖新状态」覆盖该红线的生产可达部分（见「背景」的结论）。
- **方案 H（为 loom 通过而放宽/改弱生产不变量）**：**否决**（任务明令禁止）。

## 后果

- **正向**：checklist I2 的 loom 扩展落地；红线「旧图不得覆盖新状态」首次进入 loom 覆盖；读者侧不变量由 `==` 订正为可移植的 `≥`（INV-A′），并新增 `built` 单调性断言；两种生产读序（快路径 / 慢路径）均被枚举；断言的鉴别力由两条负向自证机器可证。
- **负向 / 面变化**：① `hnsw.rs` 三条目由模块私有升为 `pub`（**位于私有模块内 ⇒ 非 loom 构建外部不可达**）；② `store.rs` 新增 `#[cfg(loom)] pub mod loom_api`（非 loom 构建不编译）；③ 新增一个 test target（非 loom 构建下为 **0 用例**的空 target ⇒ 本 crate 的 test target 数 **48 → 49**，passed 数不变）；④ 无 crate 数 / feature flag / NexusEvent 变体 / 依赖 / `Cargo.toml` / `Cargo.lock` / 性能阈值 / schema / L0 / `nexus-compute` 变更。
- **生产语义零变更**：`publish_protocol` / 两个 trait / std impl / `publish_hnsw` 的函数体与签名一字未动。
- **既有红不加剧**：`--cfg loom` 全量通道在改动前后同为 tokio `cfg(loom)` 禁 IO driver 导致的既有失败（本 ADR 只新增一个**通过**的 target）。

## 风险

- **公开面误判风险（已用两条机器判据收敛）**：① `store::hnsw` 保持私有 ⇒ 非 loom 构建下三条目不可达；② `cargo doc -p repo-wiki --no-deps` 生成的文档中不出现 `publish_protocol` / `PublishSlot` / `PublishCounter` / `loom_api`（见「验证」）。
- **INV-A′ 订正被误读为「放宽」的风险（已登记）**：`index == built` 只在单发布者下成立；多发布者下读者两次独立读可合法观察到 `index` 更新。放宽到 `≥` 是**修正假红**，不是弱化保证——更强的性质（索引不旧于已发布版本）仍被断言，且负向自证 ①/② 证明它在协议回退时会响。
- **模型过拟合风险（已登记）**：负向自证用例使用的是测试侧违规序列而非生产协议；它们只证明**断言**有鉴别力，生产协议的正向正确性由三条正向用例承担（两者分工在测试文件头写明）。
- **loom 档全量通道仍非绿（如实登记）**：`RUSTFLAGS="--cfg loom"` 是全局 flag，tokio 自身的 `cfg(loom)` 分支禁 IO driver（`runtime/driver.rs` 断言 `!enabled`），任何驱动 tokio runtime 的集成测试必然 panic；这与本 ADR 无关（改动前后同）。本 ADR 交付的是「**扩展模型在 loom 档通过**」，不是「全量 loom 通道转绿」。
- **E-5 lint 棘轮风险（已规避）**：新测试文件按仓内 test 惯用法在文件头加 `#![allow(clippy::unwrap_used, clippy::expect_used)]`（`check_lint_ratchet.py` 的 V2 口径对文件级 inner allow 整体豁免）；生产码新增面零 unwrap/expect。
- **loom-cfg clippy 既有红（登记，未修）**：`$env:RUSTFLAGS='--cfg loom'; cargo clippy -p repo-wiki --all-targets -- -D warnings` 在本 ADR 之前即红（9 条，全部在既有 `mod loom_publish`：`mem_replace_option_with_some` + 8 条 `expect_used`）；按「不得修既有红」纪律未处置，本 ADR 新增的 loom 代码经单独 lint 验证为 0 warning（见「验证」）。

## 验证

| 命令 | rc | 结果 |
|---|---:|---|
| `$env:RUSTFLAGS='--cfg loom'; cargo test -p repo-wiki --test hnsw_publish_loom --no-fail-fast --jobs 2` | 0 | **5 passed / 0 failed**（3 条正向 + 2 条 `#[should_panic]` 负向自证，4.34 s） |
| `$env:RUSTFLAGS='--cfg loom'; cargo test -p repo-wiki --lib loom_publish --no-fail-fast --jobs 2` | 0 | **2 passed / 0 failed**（既有 loom 模型未回归，132 filtered out） |
| `cargo test -p repo-wiki --no-fail-fast --jobs 2`（非 loom） | 0 | **49 target / 504 passed / 0 failed / 8 ignored**（target 数 48 → **49**：新增的 `hnsw_publish_loom` 在非 loom 档为 0 用例的空 target） |
| `$env:RUSTFLAGS='--cfg loom'; cargo test -p repo-wiki --no-fail-fast --jobs 2`（loom 全量） | 101 | 与改动前基线**失败面逐项相同**（见下「loom 全量通道对照」）：FAILED target **37 → 37**、failed **267 → 267**、passed **202 → 207**（+5 = 本 ADR 的 5 条新用例） |
| `cargo check --workspace --jobs 2` | 0 | 通过 |
| `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning**（未加任何 `#[allow]`） |
| `$env:RUSTFLAGS='--cfg loom'; cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` | **101（既有红，本 ADR 未修）** | **9 条错误全部落在既有 `#[cfg(all(test, loom))] mod loom_publish`**（`store/hnsw.rs:478` `mem_replace_option_with_some` + `:500/:514/:529/:530/:559/:565/:566/:571` `expect_used`）——本 ADR **一行未改**该模块，属改动前即存在的 loom-cfg clippy 红；**新增代码零命中** |
| `$env:RUSTFLAGS='--cfg loom'; cargo clippy -p repo-wiki --test hnsw_publish_loom --jobs 2 -- -D warnings` | 0 | **0 warning**（本 ADR 新增的 loom 代码单独 lint 干净，未成为噪声源） |
| `cargo fmt -p repo-wiki -- --check` | 0 | 通过（实现后先 `cargo fmt -p repo-wiki` 应用，再复检 rc=0） |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines` |
| `py scripts/check_lint_ratchet.py` | 0 | `ledger == opt-ins, every registered crate measures 0 offenders`（48/48） |
| `py scripts/check_compute_offload_reachability.py` | 0 | `RESULT: OK (12 entries, anchors live, dead chains still dead)` |
| `py scripts/check_src_module_reachability.py` | 0 | `no new orphan source files` |
| `py scripts/check_test_surface_liveness.py` | 0 | `RESULT: PASS`（新 target 被 `tests/*.rs` 自动发现，不构成 MUTED / NEVER_COMPILED） |
| `py scripts/check_doc_symbol_claims.py` | 0 | `RESULT: PASS` + `SCHEMA-RESULT: PASS` |
| `py scripts/check_await_across_guard.py`（G-27） | 1 | **6 条 = HEAD 基线**（`composition.rs:551` / `store/hnsw.rs:126`×4 / `seccore/sandbox.rs:116`），**零新增、零加剧** |
| `cargo doc -p repo-wiki --no-deps` + 生成文档检索 | 0 | 非 loom 构建的公开文档中 `publish_protocol` / `PublishCounter` / `PublishSlot` / `loom_api` **命中数 = 0**（公开面零变化自证） |

**loom 全量通道对照（改动前 → 改动后）**：改动前 `rc=101`，`Running` 47、`test result:` 48 行、`FAILED` **37** / `ok` 11，聚合 `passed=202 / failed=267 / ignored=8`；改动后 `rc=101`，`Running` **48**（+1 = 新 target）、`test result:` **49** 行、`FAILED` **37**（**零新增**）/ `ok` **12**（+1 = 新 target 通过），聚合 `passed=207 / failed=267 / ignored=8`。既有 37 个失败全部是 tokio `cfg(loom)` 禁 IO driver 的既有红（与本 ADR 无关，未修）。

**磁盘轨迹**：改动前 `Get-PSDrive D` ⇒ Free 93.55 GiB；跑完 loom 基线后 90.87 GiB；全程未低于 30 GiB 阈值，未执行任何清理。

## 回滚

- **源码**：删除 `crates/repo-wiki/src/store.rs` 的 `#[cfg(loom)] pub mod loom_api` 整块；把 `hnsw.rs` 三条目的 `pub` 改回模块私有（`trait PublishSlot` / `trait PublishCounter` / `fn publish_protocol`）。⇒ 回到 W-V7 收口态「协议模块私有、loom 扩展未落地」。
- **测试**：删除 `crates/repo-wiki/tests/hnsw_publish_loom.rs`（target 数回到 48）。
- **文档**：revert `docs/architecture/adr_index.md` 的 ADR-368 行、`CHANGELOG.md` 的本条目、`.trae/specs/…/checklist.md` 的 I2 证据行与汇总节计数、`docs/reports/l5-followup-progress.md` 的本节。
- **无台账需回滚**：本 ADR 未改任何 `scripts/*` 基线文件（`dep_edge_freeze.txt` / `crate_reachability_freeze.txt` / `doc_count_freeze.txt` / `lint_ratchet_crates.txt` / `await_guard_allowlist.txt` 全部零改动）；**无 schema 变更 ⇒ 无数据迁移回滚成本**。

### 回滚触发条件

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定）：

1. `$env:RUSTFLAGS='--cfg loom'; cargo test -p repo-wiki --test hnsw_publish_loom --no-fail-fast` 退出码 ≠ 0（扩展模型红）。
2. `$env:RUSTFLAGS='--cfg loom'; cargo test -p repo-wiki --lib loom_publish --no-fail-fast` 退出码 ≠ 0 或 passed ≠ 2（既有模型回归）。
3. `cargo test -p repo-wiki --no-fail-fast --jobs 2` 出现**新增**失败或 passed < 504。
4. `cargo clippy -p repo-wiki --all-targets --jobs 2 -- -D warnings` 或其 `--cfg loom` 版本退出码 ≠ 0。
5. `cargo fmt -p repo-wiki -- --check` 退出码 ≠ 0。
6. `py scripts/check_lint_ratchet.py` 退出码 ≠ 0（`repo-wiki` 出现生产面 unwrap/expect）。
7. `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` 输出 `Total:` ≠ 0。
8. `cargo doc -p repo-wiki --no-deps` 生成的文档中出现 `publish_protocol` / `loom_api`（非 loom 构建公开面发生变化）。
9. `py scripts/check_await_across_guard.py` 的 finding 条数 > 6（本 ADR 引入新的持锁跨 await）。
