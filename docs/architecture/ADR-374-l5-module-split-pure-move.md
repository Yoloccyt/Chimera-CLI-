# ADR-374：L5 模块拆分——8 个巨型源文件按职责拆为子模块、纯移动零语义变更与公开面零扩大（DEC-L5-106~115）

- **状态**：✅ Accepted（2026-12-13，W-V8 P7 收口）
- **涉及 crate**：`gsoe-evolution`（L5，4 文件 → 21 个子模块文件）+ `repo-wiki`（L5，4 文件 → 20 个子模块文件 / 4 个入口保留）
- **前置**：ADR-363（`ci_gate` 模块拆分先例：入口 `x.rs` + `x/` 目录 + 私有 `mod` + 入口 `pub use`）、ADR-369（`WikiReadPort` / `ports/read.rs` / `store/ports_impl.rs`）、ADR-370（`workflow_chunked.rs`）、ADR-371（`workflow/retry_class.rs`）、ADR-372（`l5_registry` 导出）、ADR-373（`ci_gate/sandbox_exit.rs`）、ADR-351（`with_read_conn_sync` 只读边界）、ADR-361（`GsoeStateError` / `ClassifiedError` 契约面）、ADR-368（`#[cfg(loom)] pub mod loom_api`）
- **裁决来源**：spec `refactor-l5-contract-surface-and-safety-closure` Task 7（P7，SubTask 7.1~7.9）；7.1 逐文件前置核查 `docs/reports/l5-module-split-precheck-2026-12-13.md`（8 份逐文件核查 + 锚点影响总表 + 拆分顺序建议 + 风险清单 + 11 条待裁决问题）
- **无**：crate 数变化（仍 48）/ feature flag / NexusEvent 变体 / 依赖 / 性能阈值（`scripts/perf_thresholds.toml` **零 diff**）/ schema / L0 / `nexus-compute` / 新增 `#[allow]` / 门禁豁免行 / 既有测试弱化 / 语义变更

---

## 1. 背景

### 1.1 八个巨型源文件（7.1 实测行数，8/8 与 spec 记值对拍）

| # | crate | 文件 | spec 记值 | 7.1 实测 |
|---:|---|---|---:|---:|
| 1 | `gsoe-evolution` | `src/spec_registry.rs` | 2282 | 2282 |
| 2 | `gsoe-evolution` | `src/spec_loader.rs` | 1611 | 1611 |
| 3 | `gsoe-evolution` | `src/state/store.rs` | 801 | 801 |
| 4 | `gsoe-evolution` | `src/significance.rs` | 882 | 882 |
| 5 | `repo-wiki` | `src/store.rs` | 1165 | 1165 |
| 6 | `repo-wiki` | `src/store/writer.rs` | 983 | 983 |
| 7 | `repo-wiki` | `src/store/reads.rs` | 714 | **726**（+12，W-V8 P2 未提交改动，非本波次引入） |
| 8 | `repo-wiki` | `src/workflow/handler.rs` | 768 | 768 |

### 1.2 7.1 已锁定的四条硬约束（本 ADR 全部承接）

| 约束 | 机器判据 | 若违反 |
|---|---|---|
| **G-87 anchor** | `scripts/compute_offload_reachability_freeze.txt:62` = `repo-wiki/src/workflow/handler.rs::WikiIndexRebuildTask`；由 `anchor_exists()` → `path.is_file()` + `_defines_symbol()` **机器核验文件路径与符号定义位置** | `ANCHOR_STALE`（G-87 转红） |
| **G-84 `[F]` 文件级 MARKER** | `scripts/check_write_sensitive_instrumentation.py:40` 的 `REQUIRED_INSTRUMENTED` 含 `crates/repo-wiki/src/store.rs`，要求该路径文件内含 `nexus_contracts::sensitive::scan` | `[F]` 破（rc 与条目数变化） |
| **G-109 孤儿源码** | `src_module_reachability_freeze.txt`（台账零数据行）：`crates/*/src` 下任何无 `mod` 可达的 `.rs` 判红 | 新增孤儿（rc≠0） |
| **doc pointer 判定面** | `docs/architecture/CODE_WIKI.md:438` 的 `crates/repo-wiki/src/store.rs:440` 属 `check_doc_pointer_integrity.py` 判定面 | `dead-file` ⇒ NEW 由 3 升 4 |

### 1.3 7.1 已锁定的五条必须保持的公开路径（逐字不变）

- `repo_wiki::workflow::handler::sha256_hex` → `chimera-cli/src/composition.rs:1068` · `chimera-cli/src/workflow_chunked.rs:150` · `repo-wiki/tests/hnsw_rebuild_scale.rs:93` · `repo-wiki/tests/hnsw_rebuild_invariants.rs:55`
- `repo_wiki::store::loom_api`（`#[cfg(loom)]`）→ `repo-wiki/tests/hnsw_publish_loom.rs:63`
- `WikiStore::with_read_conn_sync`（**必须 `pub`**）→ `chimera-cli/src/commands/grep.rs:49` + 6 个 repo-wiki 测试
- `SpecLoader::strict_check_auxiliary`（**必须 `pub(crate)`**，G-08）→ `spec_registry.rs` · `workflow_adapter.rs:228`
- **可见性不得升级**：`with_read_conn`（`pub(crate)`）/ `dense_top_k_ids`（私有）/ `hybrid_query_core`（私有）/ `find_contradiction_candidates`（`pub(crate)`）

### 1.4 结构锁：零文本级断言覆盖

7.1 逐条核对 `read_to_string` / `include_str!`：**全仓没有任何测试对 8 个目标文件做源码文本级断言**（`tests/l5_contract/contract_header.rs:37-40` 的 4 条 `include_str!` 读的是 `lib.rs` / `skills.rs`，不含目标文件）。唯一覆盖 gsoe 侧的是 `tests/e2e/r2_freeze_violation_e2e.rs:154-183` 的**全 crate 递归关键词扫描**（4 关键词 × `src/**/*.rs`，跳过纯注释行）⇒ 新建子模块代码行不得出现 `evolve_with_constrained_rl` / `ConstrainedRLPolicy` / `train_r2_path` / `GsoeAutoDpoRL`。

---

## 2. 决策

### DEC-L5-106（8 文件按职责拆为子模块；**入口形态**分两类）

**A 类（入口改 `mod.rs`，4 个 gsoe 文件）**：

```
significance.rs (882)  → significance/{mod 62, const 25, binomial 130, detector 674}
state/store.rs (801)   → state/store/{mod 89, error 78, sql 19, trait_def 65, sqlite 569}
spec_loader.rs (1611)  → spec_loader/{mod 70, error 77, toml 121, strict 81, loader 1281}
spec_registry.rs (2282)→ spec_registry/{mod 166, error 213, registry 230, state 210, ops 116, snapshot 75, tests 1301}
```

**B 类（入口保留 `x.rs` + `x/` 目录，4 个 repo-wiki 文件）**：

```
store/writer.rs (983)  → writer/{mod 211, core 102, receipt 53, effect 100, ops 569}
store/reads.rs  (726)  → reads/{mod 108, conn 96, list 156, search 346, anchor 63}
workflow/handler.rs (768) → handler.rs 仍为入口(569) + handler/{ingest 53, search 62, rebuild 61, skill_load 57}
store.rs (1165)        → store.rs 仍为入口(718) + store/{open 293, validate 102, embed 50, row 45}
```

B 类**不改名** `mod.rs` 的理由见 §3③（机器可判定：G-87 anchor 与 doc pointer 判定面）。

### DEC-L5-107（**纯移动 + 零语义变更 + 公开面零变化**的三层机器判据）

本 ADR 不以「读起来是纯移动」为据，而以三层可复跑判据为据：

| 层 | 判据 | 实测 |
|---|---|---|
| L1 **行多重集** | 「拆分前单文件」与「拆分后子模块集合」做「去空行 + 去行首尾空白」的行多重集对拍；差异只允许 `mod` / `pub use` / `pub(crate) use` / 新增 `import` / `pub(super)` 前缀 / 路径 `super::` → `super::super::` / rustfmt 签名换行 | gsoe 4 组 only-in-OLD 合计 **19 行**（3 + 5 + 4 + 7）；repo-wiki 4 组合计 **12 行** —— 全部为上述允许类 |
| L2 **函数名多重集** | 8 组 `fn` 块计数与函数名多重集 | **8/8 组函数名多重集全等**（56/25/58/94/21/22/26/49） |
| L3 **函数体 token 序列** | 每个 `fn` 块剥离可见性前缀 + 归一 `super::super::` + 删全部空白 + 删 `)` 前尾随逗号后做多重集对拍 | **TOTAL TOKEN-LEVEL DIFFS = 0**（8/8 组 only-in-OLD = only-in-NEW = 0） |

L3 是本 ADR 的最强证据：**任何一个函数体都没有发生哪怕一个 token 的变化**；L1/L2 中出现的 31 行 / 6 个函数块差异在 L3 口径下全部归零 ⇒ 差异**仅为 rustfmt 签名换行与 `use` 语句的合并/拆分**。

### DEC-L5-108（三处 `pub(super)` 提升的**必要性与可见性上限**）

| # | 项 | 落点 | 原可见性 | 现可见性 | 上限判据 |
|---|---|---|---|---|---|
| ① | `binomial_coefficient` / `binomial_pmf` / `binomial_sf` | `significance/binomial.rs:20/48/101` | 私有（同文件） | `pub(super)` | 仅 `significance` 模块内可见；`detector.rs` 与 `binomial.rs` 的**测试必须留在 `detector.rs`**（`#[cfg(test)]` 块引用 `super::binomial::*`）⇒ 不提升则 `binomial.rs` 的 3 个函数在 `detector.rs` 不可达 |
| ② | `UPSERT_STATE_GUARDED_SQL` | `state/store/sql.rs:11` | 私有（同文件） | `pub(super)` | CAS 载体常量；`sqlite.rs` 与 `sql.rs` 分文件后必须跨文件可达；仅 `state::store` 内可见 |
| ③ | `validate_embedding` | `repo-wiki/src/store/validate.rs:76` | 私有（同文件） | `pub(super)` + **入口私有 `use` 再导出** | `store/writes.rs:101,150` 以 `crate::store::validate_embedding(...)` **全路径**调用（7.1 核查漏列；公开面零变化已由 L1 对拍证实） |

**三处均不构成公开面变化**：`pub(super)` 在 Rust 可见性语义下**不产生任何 crate 外可达路径**，公开面枚举脚本（§6③）口径即「仅当模块链自 crate 根起全部 `pub` 且项自身为裸 `pub` 才计入」，三处均不计入 ⇒ 816=816 / 576=576。

### DEC-L5-109（`const.rs` 以 `#[path = "const.rs"] mod consts;` 声明，规避 G-109 孤儿红）

`significance/mod.rs:57-58` 写 `#[path = "const.rs"] mod consts;` 而非 `mod r#const;`。**WHY**：`mod r#const;` 的子模块文件解析目标是 `significance/const.rs`（裸标识符去 `r#` 后为 `const`），但 `check_src_module_reachability.py`（G-109）以**声明名**匹配文件路径，会把 `significance/const.rs` 判为「无 `mod` 可达的孤儿源码」⇒ rc≠0。`#[path]` 属性把「声明名 `consts`」与「物理文件 `const.rs`」显式绑定，两侧同时成立：**Rust 侧可达、G-109 侧不判孤儿**。三个常量 `NULL_HYPOTHESIS_P` / `SIGNIFICANCE_THRESHOLD` / `VETO_STREAK_THRESHOLD` 经 `pub use consts::{…}`（`mod.rs:61`）再导出，公开路径 `gsoe_evolution::significance::*` 逐字不变。

### DEC-L5-110（`verify_contradiction_targets` **定义在 `writer/mod.rs`**，不用 `pub(crate) use` 再导出）

`writer/mod.rs:182` 直接定义 `pub(crate) fn verify_contradiction_targets`，而非「定义在 `ops.rs` + 入口 `pub(crate) use` 再导出」。**WHY**：`pub(crate) use` 再导出在 **lib 构建**下会触发 `unused_imports`（`ops.rs` 内该函数在非 `writer` 子模块路径上无消费者时，再导出成为未使用导入）⇒ `cargo clippy --all-targets -- -D warnings` 必红，而本波次**禁止加 `#[allow]`**、**禁止删多余 `use` 以外的任何手段**。把定义放在入口是唯一同时满足「clippy 零 warning」与「可见性不变（仍 `pub(crate)`）」的形态。

### DEC-L5-111（G-84 `REQUIRED_INSTRUMENTED` 一行**台账路径纠错**，不是新增豁免）

`scripts/check_write_sensitive_instrumentation.py:40` 的 `REQUIRED_INSTRUMENTED` 第一项由 `"crates/repo-wiki/src/store.rs"` 改为 `"crates/repo-wiki/src/store/validate.rs"`（`validate_entry_for_write` 落点，`store/validate.rs:50`）。

**WHY 这不是新增豁免（四条判据）**：

1. **该行是「必须被插桩的文件清单」，不是「豁免清单」** —— 移动它等于**移动要求**，不是放宽要求；`ENTRY_EXEMPT` 的 **3 条豁免行一字未动**；
2. **要求强度未变**：改后 `[F] 文件级 required` 仍由该项提供，`validate_entry_for_write` 内的 `nexus_contracts::sensitive::scan` 调用**逐字保留**（同文件同函数），插桩**未消失**；
3. **门禁读数逐字相同**：改前改后复跑均为 `[F] 文件级 required=10` / `[E] 入口级 pub写入口=10 自带scan=7 带证据豁免=3 未覆盖=0 失效豁免=3`；
4. **3 条 STALE 属既有红，本波次未修**（属 Task 8 范围）。

若不做这一行纠错，`store.rs` 拆分后 `[F]` 要求会指向一个不再持有 `scan` 调用的文件 ⇒ **门禁静默失去对该写入口的插桩要求**（这才是真正的放宽）。**本改动是保住要求，不是放弃要求。**

### DEC-L5-112（`CODE_WIKI.md:456` 两处锚点随迁；`docs/architecture/CODE_WIKI.md` 其余零改动）

`state/store.rs:80` → `state/store/error.rs:6`（`GsoeStateError` 4 变体定义）、`state/store.rs:136` → `state/store/error.rs:62`（`impl ClassifiedError for GsoeStateError`）。**WHY 必须改**：`check_doc_pointer_integrity.py` 会把指向已删除文件的锚点判为 `dead-file` ⇒ NEW 由基线 3 条升为 5 条。改后复跑 NEW = **3**（基线 3 条 `CODE_WIKI.md → workflow/mod.rs:{64,130,444}` 全部为**既有红**，本波次未修）。

### DEC-L5-113（repo-wiki 侧**不创建 `tests.rs` 子模块**，`#[cfg(test)] mod tests` 原位保留）

`repo-wiki/src/store.rs:294-296` 与 `repo-wiki/src/workflow/handler.rs:207-209` 的 `#[cfg(test)] mod tests { … }` **原位保留**，未迁 `store/tests.rs` / `handler/tests.rs`。**WHY**（三条）：

1. 两个测试块与入口文件的**私有项**深度耦合（`store.rs` 的 `count_conversion_tests`（`:271`）与 `tests`（`:296`）直接读 `open::{count_to_u32, ensure_json1_available}`，后者正是 DEC-L5-108③ 之外新增的 `#[cfg(test)] use`）；
2. 迁出后必须把入口私有项提升为 `pub(super)` 才能被 `tests.rs` 引用 ⇒ **新增可见性提升**，与「公开面零变化、可见性只允许必要提升」的目标相悖；
3. **gsoe 侧 `spec_registry/tests.rs` 已创建**（1301 行，`mod.rs:74-76` 的 `#[cfg(test)] mod tests;`）—— 该侧测试块是**独立 `#[cfg(test)]` 段**（`:977` 起 1085 行），与入口私有项零耦合 ⇒ 迁出成本为零、收益明确。**两侧取舍不同是耦合度差异的结果，不是标准不一致。**

### DEC-L5-114（`engine.rs` 与其余 4 个 23~29 KB 文件**本波次不拆**，登记为后续波次）

| 文件 | 大小 | 行数 | 处置 |
|---|---:|---:|---|
| `gsoe-evolution/src/engine.rs` | 41,569 B | 1049 | **不拆**（§3①） |
| `gsoe-evolution/src/aegis/critic.rs` | 29,018 B | 715 | **不拆**（§3②） |
| `gsoe-evolution/src/operators/router.rs` | 27,427 B | 716 | **不拆**（§3②） |
| `gsoe-evolution/src/three_factor_selector.rs` | 26,304 B | 651 | **不拆**（§3②） |
| `gsoe-evolution/src/four_operators.rs` | 23,142 B | 659 | **不拆**（§3②） |

五者 `git status` 全部 **clean**（零 diff），与 spec Task 7「**`engine.rs` 不拆**」及「4 个文件本波次不拆，登记为后续波次」逐字一致。

### DEC-L5-115（**fnlen 最长函数未下降**——如实登记，不声称「显著下降」）

| 口径 | 拆分前 | 拆分后 | 结论 |
|---|---:|---:|---|
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | `Total: 0 functions > 200 lines` | `Total: 0 functions > 200 lines` | **达标（未变）** |
| 两 crate 合并最长函数 | **148** `repo-wiki/src/workflow/driver.rs:168-315 fn execute` | **148** 同一位置同一函数 | **未下降** |
| `gsoe-evolution` 侧最长 | 126 `spec_registry/registry.rs:98-223 fn register_with_source`（原 `spec_registry.rs` 内） | **126** 同函数（`registry.rs`） | **未变长** |

**WHY 未下降且不改**：最长函数 `driver.rs::execute` **不在本波次 8 个拆分目标内**（`workflow/driver.rs` 不在 Task 7 的 8 文件清单），拆分 8 个目标文件在数学上不可能降低它的长度；而 `register_with_source`（126 行）**已是拆分子模块的产物**，未因拆分变长。spec checklist H11 的「最长函数显著下降」在本波次**不成立**，本 ADR **不声称达成**（见 §4 负面与 §8 决策键）。

---

## 3. 备选方案对比

### ① `engine.rs` 为何不拆

**否**。`tests/e2e/r2_freeze_violation_e2e.rs` 对它有**两类机器锁**：

1. **6 条字符串级断言**（`:71` / `:75` / `:79` 与 `:491` / `:495` / `:499`，实读 7.1 校正：任务书记「7 条」，第 7 条是 `:171-174` 的**目录存在断言**，不是字符串断言）—— 读 `read_crate_source("gsoe-evolution", "engine.rs")` 后 `contains` 逐条比对 ⇒ **该文件路径与其中被断言的文本行必须逐字存在**；
2. **`:154-183` 全 crate 递归关键词扫描**（4 关键词 × `src/**/*.rs`，跳过纯注释行）—— 拆分会引入新的非注释代码行与新的文件路径，任何新增行只要含 `evolve_with_constrained_rl` / `ConstrainedRLPolicy` / `train_r2_path` / `GsoeAutoDpoRL` 即转红。

且 `engine.rs` 是 AEGIS 四阶段引擎的主装配面（Ω₃-Evolve 的落地载体），拆分收益（1049 行 → 子模块）与**回归面**（22 条 e2e + 全 crate 关键词扫描）不成比例。**处置：不拆，登记为后续波次。**

### ② 其余 4 个 23~29 KB 文件为何不拆

**否**。`aegis/critic.rs`（29,018 B / 715 行）、`operators/router.rs`（27,427 B / 716 行）、`three_factor_selector.rs`（26,304 B / 651 行）、`four_operators.rs`（23,142 B / 659 行）**均低于 800 行**，且：

1. spec Task 7 明确「**本波次不拆**，登记为后续波次」；
2. 四者分别承载 Ω₃-Evolve（AEGIS critic / 算子路由 / 三因子选择）与四算子实现，**跨文件耦合点在算法语义层**（选择器 ↔ 算子 ↔ critic 的评分契约），拆分收益低于「把一个算法切成两半」的语义风险；
3. 本波次的价值主张是「**纯移动、零语义变更**」（DEC-L5-107 的三层判据），把算法文件纳入会引入**无法用 token 对拍证明等价**的改动（评分路径的调用顺序、特征向量生命周期）。

**处置：四者 `git status` 全 clean，登记为后续波次。**

### ③ `handler` / `store` 入口为何不改名 `mod.rs`

**否**。两条**机器可判定**的硬锁（不是风格偏好）：

| 入口 | 锁 | 机器判据 | 改名后果 |
|---|---|---|---|
| `workflow/handler.rs` | **G-87 anchor** | `scripts/compute_offload_reachability_freeze.txt:62` = `repo-wiki/src/workflow/handler.rs::WikiIndexRebuildTask`；`check_compute_offload_reachability.py` 的 `anchor_exists()` → `path.is_file()` + `_defines_symbol()` **按文件路径核验** | `ANCHOR_STALE` ⇒ G-87 由 rc=0 转红 |
| `store.rs` | **doc pointer 判定面** | `docs/architecture/CODE_WIKI.md:438` 的 `crates/repo-wiki/src/store.rs:440` 属 `check_doc_pointer_integrity.py` 判定面 | `dead-file` ⇒ NEW 由基线 3 升为 4 |

两者均保持 Rust 2018 「`x.rs` + `x/` 目录」的**合法形态**（该形态与 `x/mod.rs` 在模块解析上完全等价，`rustc` 两者都接受），因此**改名不带来任何语义收益，只带来两条门禁红**。同理 `store/writer/` 与 `store/reads/` 的入口是**新建**的 `mod.rs`（无历史锁）—— 两侧形态不同是**锁的有无**决定的，不是标准不一致。

### ④ `validate_embedding` 为何必须 `pub(super)`

**必须**。`store/validate.rs:76` 定义 `pub(super) fn validate_embedding`，`store.rs:87-90` 以**私有** `use validate::{observe_corrupt_read, validate_embedding, validate_embedding_values, validate_entry_for_write, wiki_scan_policy};` 再导出，`store/writes.rs:101` 与 `:150` 以 `crate::store::validate_embedding(entry, self.config.vector_dim)?` **全路径**调用。

**WHY 不能保持私有**：`validate_embedding` 原是 `store.rs` 内的私有自由函数，`store/writes.rs`（`store` 的兄弟子模块）经 `crate::store::validate_embedding` 全路径访问它 —— 这在「定义与调用同在 `store.rs`」时成立，但定义迁到 `store/validate.rs` 后，兄弟子模块 `writes` 访问 `validate` 的私有项**不可达**。提升到 `pub(super)` 使其在 `store` 模块内可见（`writes` 是 `store` 的子模块 ⇒ `pub(super)` 恰好覆盖），而**不进入公开面**。

**7.1 核查漏列说明**：7.1 的「耦合点清单」未列出 `store/writes.rs:101,150` 对 `validate_embedding` 的调用；该调用点是**拆分过程中实读 `store/writes.rs` 才发现**的。公开面零变化已由 §6③ 的 576=576 diff 空独立证实。

**WHY 入口用私有 `use` 而不是 `pub(crate) use`**：私有 `use` 使 `crate::store::validate_embedding` 路径**在 crate 内**可达（`use` 声明本身即建立该路径），同时**不产生任何 `pub` 导出**；若写 `pub(crate) use` 则需额外确认无 `unused_imports`（clippy `-D warnings` 下的风险），私有 `use` 是零风险形态。

### ⑤ `binomial_*` 为何必须 `pub(super)`

**必须**。7.1 事实校正 C-6 已证：`check_veto_evidence`（原 `significance.rs:252-265`）**不调用任何 `binomial_*`**（只比较 2 个常量），**唯一生产入口是 `p_value`(L366) → `binomial_sf`**；而 4 个 `binomial_*`（`:103-184`）在原文件中还承载 `#[cfg(test)]` 的统计断言。

拆分后 `binomial_coefficient` / `binomial_pmf` / `binomial_sf` 落 `significance/binomial.rs`，`p_value` 与全部统计断言落 `significance/detector.rs` ⇒ 跨文件引用必须可见 ⇒ `pub(super)`（恰好覆盖 `significance` 模块内）。

**WHY 测试必须留在 `detector.rs`**：`binomial.rs` 的 3 个函数被 `detector.rs` 的 `#[cfg(test)] mod tests` 断言引用（`use super::binomial::{binomial_coefficient, binomial_pmf};`、`use super::binomial::binomial_sf;`）。若把测试块一并迁到 `binomial.rs`，则 `detector.rs` 侧的 `p_value` 路径断言会失去对 `binomial_*` 的引用 ⇒ 出现「测试在 A 文件、被测代码在 B 文件」的错配，且会使 `binomial.rs` 需要 `pub(super)` 之外的反向引用。**当前形态是耦合度最低的形态。**

### ⑥ G-84 台账路径纠错为何不是新增豁免

见 DEC-L5-111 的四条判据。**核心区分**：该行属于 `REQUIRED_INSTRUMENTED`（**要求清单**），不属于 `ENTRY_EXEMPT`（**豁免清单**）。移动要求的位置 ≠ 放宽要求。**反向验证**：若把 `validate_entry_for_write` 的 `nexus_contracts::sensitive::scan` 调用删掉，改后的门禁会**立刻转红**（`[F]` 文件级要求落空）⇒ 要求强度可被机器验证；**这正是「不是豁免」的机器证明**。

`ENTRY_EXEMPT` 的 **3 条豁免行一字未动**（复跑读数 `带证据豁免=3` 与拆分前逐字相同）；3 条 `STALE`（`store.rs :: delete` / `create_anchor` / `resolve_anchor`）是**既有红**，属 Task 8，本波次**未修**。

### ⑦ 未创建 `tests.rs` 子模块的取舍（repo-wiki 侧）

见 DEC-L5-113。三条判据：① 入口私有项深度耦合（`count_to_u32` / `ensure_json1_available` 需 `#[cfg(test)] use`）；② 迁出须新增可见性提升，与「零变化」目标相悖；③ gsoe 侧 `spec_registry/tests.rs` 已迁出（1301 行，入口 `:74-76` `#[cfg(test)] mod tests;`）—— 两侧取舍不同源于**耦合度差异**，不是标准不一致。

### ⑧ 「本波次是否拆 `repo-wiki/src/store.rs`」（7.1 的 Q-1）为何改判为「拆」

7.1 曾**建议本波次不拆** `store.rs`（理由：G-84 `[F]` 文件级 MARKER 钉死在 `store.rs` + 9 个 `pub(crate)` + 4 个私有项被 5 个兄弟模块与 4 个 crate 级模块引用 + `loom_api` + 3 条 `pub use` 再导出，耦合面最广）。**改判为拆**，因为：

1. G-84 的 `[F]` 锁**可由 DEC-L5-111 的台账路径纠错**合法解除（且该纠错保住了要求强度，不是豁免）；
2. 4 个私有项的可见性需求**全部落在 `pub(super)` / `pub(crate)`**（`count_to_u32` / `invalid_temporal_entry` / `validate_embedding*` / `row_to_anchor`），**公开面零变化**（576=576 diff 空已证）；
3. `loom_api`（`store.rs:93-102` 的 `#[cfg(loom)] pub mod loom_api`）**留在入口**，loom 5 passed 复跑证实仍可达；
4. spec Task 7 把 `store.rs` 明确列入 8 个目标（7.6），「不拆」会造成 8 文件清单与交付物不一致。

---

## 4. 后果

### 正面

- 8 个巨型文件消除：最大文件由 `spec_registry.rs` 2282 行降为 `spec_registry/tests.rs` 1301 行（**测试块**，非生产代码）；生产侧最大为 `spec_loader/loader.rs` 1281 行、`spec_registry/registry.rs` 230 行。
- **纯移动三层机器证明**（DEC-L5-107）：行多重集 / 函数名多重集 8/8 全等 / **函数体 token 序列 0 差异**。
- **公开面零扩大**：repo-wiki **576 = 576**、gsoe **816 = 816**，逐字 `diff` **空**（字节数亦逐字相同：19,347 B / 31,430 B）。
- 全部门禁读数与拆分前逐字相同：G-87 `12 entries`、G-84 `10/7/3 未覆盖=0 失效豁免=3`、G-109 无新增孤儿、`crate_contract` 5 GAP、doc pointer NEW = 3、G-27/G-35 各 6 条、`check_dependency_rules` 48/48。
- 测试面零回归：repo-wiki **50 个 `test result:` 行 / 524 passed / 0 failed / 8 ignored**；gsoe **566**（默认）/ **572**（`r2_unfreeze`）；`r2_freeze_violation_e2e` **22**；`hnsw_publish_loom` **5**；`state_persistence_e2e` **11**。

### 负面

- **fnlen 最长函数未下降**（DEC-L5-115）：148 → 148（`repo-wiki/src/workflow/driver.rs:168-315 fn execute`）。spec checklist H11「最长函数显著下降」**不成立**，本 ADR 不声称达成。
- **8 组中 6 个函数块出现 rustfmt 签名换行**（L1 层 31 行差异、L3 层 0 差异）：形式上是 diff 噪音，但意味着「`git diff` 逐字为空」不成立 —— 本 ADR 改以 **token 序列**为等价判据。
- **3 处 `pub(super)` 提升**（DEC-L5-108）虽不构成公开面变化，但**模块内可见面扩大**；`store.rs` 新增 1 条 `#[cfg(test)] use open::{count_to_u32, ensure_json1_available};`（仅测试编译面）。
- **两处入口形态与任务书命名不符**（§3③）：`workflow/handler.rs` 与 `store.rs` 未改名 `handler/mod.rs` / `store/mod.rs`；`repo-wiki` 侧未创建 `store/tests.rs` / `handler/tests.rs`。
- **G-84 台账路径纠错**动了 `scripts/**` 1 行（唯一 `scripts/**` 改动；`ENTRY_EXEMPT` 3 条一字未动）。

### 中性

- 无 crate 数 / feature flag / NexusEvent 变体 / 依赖 / 性能阈值 / schema / L0 / `nexus-compute` 变更。
- 既有红**未修**：G-84 rc=1（3 STALE）、`crate_contract.py --check` rc=1（5 GAP）、`check_doc_pointer_integrity.py` rc=1（3 NEW）、G-27 rc=1（6）、G-35 rc=1（6）—— 条目数**零增加**。
- 磁盘新增 39 个 `.rs` 子模块文件（未跟踪）；`git diff --stat` 仅覆盖被跟踪文件（20 files / 431 insertions / 8079 deletions）。

---

## 5. 风险

| # | 风险 | 缓解 |
|---|---|---|
| R1 | 拆分被误认为「语义变更」（diff 非空） | DEC-L5-107 三层判据；L3 **函数体 token 序列 0 差异**是最终判据 |
| R2 | 公开面悄悄扩大 | §6③ 公开面枚举脚本对拍 576=576 / 816=816 + `diff` 空 + 字节数逐字相同 |
| R3 | G-87 `ANCHOR_STALE`（`handler.rs` 改名） | DEC-L5-106 B 类：入口保留 `x.rs`；复跑 G-87 rc=0 / 12 entries |
| R4 | doc pointer NEW 由 3 升 4/5 | 入口 `store.rs` 保留 + DEC-L5-112 锚点随迁；复跑 NEW = 3 |
| R5 | G-109 新增孤儿源码（`const.rs`） | DEC-L5-109 `#[path = "const.rs"] mod consts;`；复跑 rc=0 / `live=0 listed=0` |
| R6 | G-84 要求强度被悄悄放宽 | DEC-L5-111 四条判据 + 反向验证（删 `scan` 调用 ⇒ 门禁立刻转红）；`ENTRY_EXEMPT` 3 条一字未动 |
| R7 | clippy `-D warnings` 因 `pub(crate) use` 再导出出 `unused_imports` | DEC-L5-110 定义放入口；clippy rc=0 / 0 warning / **零新增 `#[allow]`** |
| R8 | `store/writes.rs` 全路径调用 `validate_embedding` 失效 | DEC-L5-108③ `pub(super)` + 入口私有 `use`；`cargo test -p repo-wiki` 524 passed 复跑 |
| R9 | `strict_check_auxiliary`（`pub(crate)`，G-08）迁移后不可达 | 落 `spec_loader/strict.rs:23` 仍 `pub(crate)`；调用点 `workflow_adapter.rs:228` / `spec_registry/registry.rs:104` 复跑通过 |
| R10 | `loom_api` / `with_read_conn_sync` / `sha256_hex` 公开路径漂移 | 公开面对拍 diff 空 + loom 5 passed + 下游 `cargo check -p chimera-cli -p quest-engine -p osa-coordinator --all-targets` rc=0 |
| R11 | R2 关键词扫描（`r2_freeze_violation_e2e.rs:154-183`）因新增代码行转红 | 新建子模块代码行零 R2 关键词；复跑 22 passed |
| R12 | 未来波次误把 `engine.rs` / 4 个 23~29 KB 文件当「已拆完」 | DEC-L5-114 显式登记为后续波次；五者 `git status` 全 clean |

---

## 6. 验证

### 6.1 18 条统一验证（2026-12-13 本轮实跑，日志落 `tmp/wv8_p7_79_*`）

| # | 命令 | rc | 真实计数 |
|---:|---|---:|---|
| 1 | `cargo test -p repo-wiki --no-fail-fast --jobs 2` | 0 | **50 个 `test result:` 行 / 524 passed / 0 failed / 8 ignored** |
| 2a | `cargo test -p gsoe-evolution --no-fail-fast --jobs 2` | 0 | **17 行 / 566 passed / 0 failed / 0 ignored** |
| 2b | `cargo test -p gsoe-evolution --features r2_unfreeze --no-fail-fast --jobs 2` | 0 | **17 行 / 572 passed / 0 failed / 0 ignored** |
| 3 | `cargo test -p chimera-e2e-tests --test r2_freeze_violation_e2e --no-fail-fast` | 0 | **22 passed / 0 failed** |
| 4 | `$env:RUSTFLAGS='--cfg loom'; cargo test -p repo-wiki --test hnsw_publish_loom --no-fail-fast`（跑完 `$env:RUSTFLAGS=''`） | 0 | **5 passed / 0 failed** |
| 5 | `cargo clippy -p repo-wiki -p gsoe-evolution --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning / 0 error**（日志 `warning` 命中数 = **0**） |
| 6 | `cargo fmt -p repo-wiki -p gsoe-evolution -- --check` | 0 | 干净（**日志 0 字节**） |
| 7 | `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines`；派生 `tmp/wv8_fnlen_max.py` ⇒ **MAX = 148**（`repo-wiki/src/workflow/driver.rs:168-315 fn execute`），gsoe 侧最长 **126**（`spec_registry/registry.rs:98-223`） |
| 8 | 公开面枚举对拍（`tmp/wv8_p7_gsoe_pubsurface.py` / `tmp/wv8_p7_rw_pubsurface.py`） | 0 | repo-wiki **576 = 576**、gsoe **816 = 816**，**`diff` 空**（字节 19,347 / 31,430 逐字相同） |
| 9 | `py scripts/check_lint_ratchet.py` | 0 | `crates scanned: 48; opted in: 48; ledger: 48`，**0 offender** |
| 10 | `py scripts/check_compute_offload_reachability.py`（G-87） | 0 | **12 entries**，无 `ENTRY_GONE` / `NEW_ENTRY` / `ANCHOR_STALE` |
| 11 | `py scripts/check_write_sensitive_instrumentation.py`（G-84） | 1 | `[F] required=10` / `[E] pub写入口=10 自带scan=7 带证据豁免=3 未覆盖=0 失效豁免=3` —— **条目数零变化**（rc=1 仍为既有 3 条 STALE） |
| 12 | `py scripts/crate_contract.py --check` | 1 | **5 GAP 零增加**（`chimera-cli` BACKEND / `faae-router` CONSUMERS / `nexus-compute` CONSUMERS / `nexus-contracts` CONSUMERS / `nexus-contracts` MATURITY） |
| 13 | `py scripts/check_doc_pointer_integrity.py` | 1 | **NEW = 3**（基线 3 条 `CODE_WIKI.md → workflow/mod.rs:{64,130,444}`，均为既有红）、`0 stale` |
| 14 | `py scripts/check_src_module_reachability.py`（G-109） | 0 | `[OK] no new orphan source files: live=0 listed=0` |
| 15 | `bash scripts/check_dependency_rules.sh` | 0 | `disk crates scanned: 48, layer map entries: 48 (expect 48/48)` |
| 16 | `py scripts/check_await_across_guard.py`（G-27）/ `bash scripts/check_lock_await.sh`（G-35） | 1 / 1 | 各 **6 条零增加**（`chimera-cli/composition.rs:553` ×1 / `repo-wiki/store/hnsw.rs:126` ×4 / `seccore/sandbox.rs:116` ×1） |
| 17 | `cargo check -p chimera-cli -p quest-engine -p osa-coordinator --all-targets` | 0 | 跨 crate 公开路径仍可解析 |
| 18 | `git diff --stat -- crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | **20 files changed, 431 insertions(+), 8079 deletions(-)**（见 §6.4 纯移动汇总） |

补充（7.9 追加，非 18 条之内）：

| 命令 | rc | 读数 |
|---|---:|---|
| `cargo test -p gsoe-evolution --test state_persistence_e2e --no-fail-fast` | 0 | **11 passed / 0 failed**（H10 revision CAS + outbox 语义未变） |
| `py tmp/wv8_p7_rw_movecheck.py`（repo-wiki 行多重集） | 0 | `TOTAL MISSING LINES = 12`（全部为 `use`/`mod`/rustfmt 签名换行） |
| `py tmp/wv8_p7_movecheck.py`（gsoe 行多重集，4 组） | 0 | only-in-OLD 合计 **19** 行（3 + 5 + 4 + 7），全部可解释 |
| `py tmp/wv8_p7_79_fnbody.py`（函数名 + 函数体多重集） | 0 | **8/8 组函数名多重集全等**；L2 差异 **6** 个函数块 |
| `py tmp/wv8_p7_79_fnbody2.py`（函数体 **token** 序列） | 0 | **TOTAL TOKEN-LEVEL DIFFS = 0**（8/8 组 only-in-OLD = only-in-NEW = 0） |

### 6.2 公开面零扩大证明（逐项）

| crate | 拆分前条目数 | 拆分后条目数 | 文件字节数（前/后） | `diff` |
|---|---:|---:|---|---|
| `repo-wiki` | **576** | **576** | 19,347 / 19,347 | **空** |
| `gsoe-evolution` | **816** | **816** | 31,430 / 31,430 | **空** |

**口径**（`tmp/wv8_p7_gsoe_pubsurface.py`，repo-wiki 侧由 `tmp/wv8_p7_rw_pubsurface.py` 复用同一实现）：① 模块树由 `mod NAME;` / `pub mod NAME;` / 内联 `mod NAME { }` 解析，子模块文件解析顺序 `<dir>/NAME.rs` → `<dir>/NAME/mod.rs`；② **仅当「模块链自 crate 根起全部 `pub`」且「项自身为裸 `pub`」才计入**，`pub(crate)` / `pub(super)` / `pub(in ...)` 一律不计入；③ `pub use` 按**叶名**计入「所在模块路径::叶名」；④ impl 内 `pub fn` 以 `IMPL <Type>::<kw>:<name>` 计入、trait 声明方法以 `TRAIT <Name>::<kw>:<name>`、struct `pub` 字段以 `FIELD <Name>::<field>`；⑤ 注释/字符串用 `scripts/audit_fnlen.py` 的 `sanitize()` 屏蔽。

**「只允许 `pub(super)`/`pub(crate)` 变化与新增 `pub use`」逐项说明**：

| 类别 | 数量 | 明细 |
|---|---:|---|
| **`pub(super)` 提升（3 组）** | 3 组 | ① `significance/binomial.rs:20/48/101`（`binomial_coefficient` / `binomial_pmf` / `binomial_sf`）② `state/store/sql.rs:11`（`UPSERT_STATE_GUARDED_SQL`）③ `repo-wiki/src/store/validate.rs:76`（`validate_embedding`） |
| **`pub(super)`（repo-wiki 新子模块内，**原为同文件私有**）** | 20 | `writer/core.rs:18,76` · `writer/effect.rs:20` · `writer/ops.rs:21,102,140,273,333,378,422,486,505,559` · `writer/receipt.rs:8,36,48` · `store/open.rs:230,251` · `store/validate.rs:9,42,50,81` · `store/row.rs:10` |
| **`pub(crate)`（原为同文件私有，跨兄弟子模块必需）** | 9 | `writer/mod.rs:56,71,182` · `reads/mod.rs:63` · `reads/search.rs:330` · `store/open.rs:154,247,262,281` · `store/validate.rs:19,66` · `store/embed.rs:6,15,27` |
| **新增 `pub use`（入口再导出，路径逐字不变）** | 9 | `significance/mod.rs:61,62` · `state/store/mod.rs:43,44,45` · `spec_loader/mod.rs:66,67` · `spec_registry/mod.rs:78` · `workflow/handler.rs:43,44` |
| **新增 `pub(crate) use`（入口再导出）** | 4 | `store.rs:81,85,91`（`embed::*` / `open::{CURRENT_ONLY_PREDICATE, TEMPORAL_TRIGGER_SQL}` / `validate::{validate_idempotency_key, validate_search_input}`） |
| **新增私有 `use`（入口，零导出）** | 3 | `store.rs:82,86,87-90`（`open::invalid_temporal_entry` / `row::row_to_anchor` / `validate::{…}`） |
| **新增 `#[cfg(test)] use`** | 1 | `store.rs:83-84`（`open::{count_to_u32, ensure_json1_available}`，**仅测试编译面**） |
| **新增私有 `mod` 声明** | 32 | 8 组入口/ mod.rs（全部**私有** `mod`，**零新增 `pub mod`**） |
| **新增 `#[path]`** | 1 | `significance/mod.rs:57`（`#[path = "const.rs"] mod consts;`，DEC-L5-109） |

**结论**：**零新增 `pub mod`**、**零新增裸 `pub` 项**、**零新增公开模块路径** ⇒ 公开面 576 / 816 逐字不变。

### 6.3 fnlen 前后值

| 口径 | 拆分前 | 拆分后 |
|---|---|---|
| `audit_fnlen.py`（>200 行） | `Total: 0` | `Total: 0` |
| 两 crate 合并最长函数 | **148** `repo-wiki/src/workflow/driver.rs:168-315 fn execute` | **148**（同一文件同一行段，**逐字未变**） |
| `gsoe-evolution` 侧最长 | 126 `spec_registry.rs` 内 `register_with_source` | **126** `spec_registry/registry.rs:98-223`（**未变长**） |

派生脚本 `tmp/wv8_fnlen_max.py` 复用 `scripts/audit_fnlen.py` 的 `sanitize()` + 花括号配平算法，仅把记录阈值由 200 改为 0（口径声明见脚本头）。拆分后 Top-12：`148 driver.rs::execute` / `126 spec_registry/registry.rs::register_with_source` / `125 workflow/audit.rs::audit_roundtrip_and_version_key_isolation` / `113 store/open.rs::open_with_config` / `112 workflow/port.rs::register_run` / `109 store/writer/mod.rs::run_writer` / `104 workflow/port.rs::drive_run` / `101 metrics/registry.rs::encode` / `101 aegis/critic.rs::select` / `86 search.rs::rrf_fuse` / `86 workflow_adapter.rs::centralized_ci_gate_error_map_matches_legacy` / `83 driver.rs::commit`（scanned 130 files / 1471 functions）。

### 6.4 纯移动汇总（新增未跟踪子模块行数 vs 删除行数）

| 组 | 删除（被跟踪，`git diff --numstat`） | 新增（未跟踪子模块文件） | 净 |
|---|---:|---:|---:|
| gsoe 4 文件 | `significance.rs` 882 + `spec_loader.rs` 1611 + `spec_registry.rs` 2282 + `state/store.rs` 801 = **5576** | `significance` 891 + `state/store` 820 + `spec_loader` 1630 + `spec_registry` 2311 = **5652** | **+76** |
| repo-wiki 4 文件 | `store/writer.rs` 983 + `store/reads.rs` 714 + `store.rs` 468 del + `handler.rs` 211 del = **2376** | `writer` 1035 + `reads` 769 + `handler/` 233 + `store/{open,validate,embed,row}` 490 = **2527** | **+151** |
| **合计** | **7952** | **8179** | **+227** |

**+227 行 = 模块声明（32 条 `mod`）+ `pub use` / `pub(crate) use`（13 条）+ `#[path]`（1）+ `#[cfg(test)] use`（1）+ 私有 `use`（3）+ rustfmt 签名换行展开**。`git diff --stat` 的 431 insertions / 8079 deletions 中，8079 含非 P7 波次改动（`ci_gate*` / `lib.rs` / `ports_impl.rs` / `driver.rs` / `workflow_adapter.rs` / `skills.rs` / `ports/mod.rs`），P7 自身删除为 7952 行。

**`git diff -M --stat` 说明（诚实登记）**：`git diff -M` 的重命名检测**无法生效**，因为 39 个新子模块文件是**未跟踪**状态，而 `git add -N`（intent-to-add）属本波次**禁止的 git 写操作**。故 H5 的「`git diff -M --stat`」一项以 §6.1 的 `git diff --stat` + §6.2/§6.3 的三层对拍替代，**不声称做了重命名检测**。

### 6.5 拆分前后文件树（8 文件 → 41 文件）

```
crates/gsoe-evolution/src/
  significance.rs (882)                ✗ 删除
  significance/mod.rs (62)             ✓ 新增   [mod binomial; #[path="const.rs"] mod consts; mod detector; pub use ×2]
  significance/const.rs (25)           ✓ 新增   [3 常量]
  significance/binomial.rs (130)       ✓ 新增   [3 × pub(super) fn]
  significance/detector.rs (674)       ✓ 新增   [p_value / SignificanceDetector / check_veto_evidence + #[cfg(test)] mod tests]
  state/store.rs (801)                 ✗ 删除
  state/store/mod.rs (89)              ✓ 新增   [mod ×4; pub use ×3]
  state/store/error.rs (78)            ✓ 新增   [GsoeStateError + impl ClassifiedError]
  state/store/sql.rs (19)              ✓ 新增   [pub(super) const UPSERT_STATE_GUARDED_SQL]
  state/store/trait_def.rs (65)        ✓ 新增   [EvolutionStateStore / SaveReceipt / StateBoxFuture]
  state/store/sqlite.rs (569)          ✓ 新增   [SqliteEvolutionStateStore + #[cfg(test)]]
  spec_loader.rs (1611)                ✗ 删除
  spec_loader/mod.rs (70)              ✓ 新增   [mod ×4; pub use ×2]
  spec_loader/error.rs (77)            ✓ 新增   [SpecLoaderError]
  spec_loader/toml.rs (121)            ✓ 新增   [HarnessSpecToml / MAX_SPEC_BYTES]
  spec_loader/strict.rs (81)           ✓ 新增   [pub(crate) fn strict_check_auxiliary]
  spec_loader/loader.rs (1281)         ✓ 新增   [SpecLoader impl + #[cfg(test)]]
  spec_registry.rs (2282)              ✗ 删除
  spec_registry/mod.rs (166)           ✓ 新增   [mod ×6; #[cfg(test)] mod tests; pub use ×1]
  spec_registry/error.rs (213)         ✓ 新增   [SpecRegistryError]
  spec_registry/registry.rs (230)      ✓ 新增   [SpecRegistry + register_with_source]
  spec_registry/state.rs (210)         ✓ 新增   [CandidateState]
  spec_registry/ops.rs (116)           ✓ 新增
  spec_registry/snapshot.rs (75)       ✓ 新增
  spec_registry/tests.rs (1301)        ✓ 新增   [原 :977 起 1085 行测试块]

crates/repo-wiki/src/
  store/writer.rs (983)                ✗ 删除
  store/writer/mod.rs (211)            ✓ 新增   [mod ×4; WriterContext; run_writer; verify_contradiction_targets]
  store/writer/core.rs (102)           ✓ 新增
  store/writer/receipt.rs (53)         ✓ 新增
  store/writer/effect.rs (100)         ✓ 新增
  store/writer/ops.rs (569)            ✓ 新增   [11 × pub(super) writer_*]
  store/reads.rs (726 工作树)          ✗ 删除
  store/reads/mod.rs (108)             ✓ 新增   [mod ×4; validate_list_limit; with_read_conn; with_read_conn_sync]
  store/reads/conn.rs (96)             ✓ 新增
  store/reads/list.rs (156)            ✓ 新增
  store/reads/search.rs (346)          ✓ 新增   [hybrid_query_core / dense_top_k_ids / find_contradiction_candidates]
  store/reads/anchor.rs (63)           ✓ 新增
  workflow/handler.rs (768 → 569)      ● 入口保留 [mod ×4; pub use ×2; #[cfg(test)] mod tests 原位]
  workflow/handler/ingest.rs (53)      ✓ 新增
  workflow/handler/search.rs (62)      ✓ 新增
  workflow/handler/rebuild.rs (61)     ✓ 新增   [super::super::driver::]
  workflow/handler/skill_load.rs (57)  ✓ 新增
  store.rs (1165 → 718)                ● 入口保留 [mod ×11; pub(crate) use ×3; 私有 use ×3; #[cfg(test)] use ×1; loom_api; #[cfg(test)] mod tests 原位]
  store/open.rs (293)                  ✓ 新增
  store/validate.rs (102)              ✓ 新增   [validate_entry_for_write ← nexus_contracts::sensitive::scan]
  store/embed.rs (50)                  ✓ 新增
  store/row.rs (45)                    ✓ 新增
```

### 6.6 纪律自证

| 项 | 读数 |
|---|---|
| 新增 `#[allow]` | **零**（P7 新子模块内 4 处 `#[allow(clippy::unwrap_used, clippy::expect_used)]` 全部为**原文件既有**、由行多重集对拍证明为**移动非新增**；入口文件 diff 中 `+` 行含 `#[allow` 的命中数 = **0**） |
| 既有测试弱化 / 删除 | **零**（repo-wiki 524 / gsoe 566 / e2e 22 / loom 5 / state_persistence 11 全部 passed，`0 failed`） |
| `Cargo.toml` / `Cargo.lock` 本波次改动 | **零**（磁盘上的 `M Cargo.lock` / `M crates/gsoe-evolution/Cargo.toml` 来自 **W-V8 P6**（`seccore` 依赖边），非 P7 引入） |
| `scripts/**` 本波次改动 | **仅** `check_write_sensitive_instrumentation.py:40` 一行（DEC-L5-111）；磁盘上另有 `compute_offload_reachability_freeze.txt`（P2）与 `dep_edge_freeze.txt`（P6）来自前序波次 |
| `scripts/perf_thresholds.toml` | **零 diff**（`git status` clean） |
| `.github/workflows/slo.yml` | **未触碰**（用户原有改动） |
| `tmp/` 归档 | **零删除**；新产物仅 `tmp/wv8_p7_79_*` |
| git 写操作 | **零**（无 `git add` / `commit` / `push` / `stash` / `checkout --`） |
| D 盘可用空间（收尾） | 见 §6.7 |

### 6.7 收尾环境读数

`Get-PSDrive D` ⇒ Free **75,567,169,536 B**（≈ **70.38 GiB**，> 30 GiB 阈值）。工具链：`cargo 1.97.1 (c980f4866 2026-06-30)` / `Python 3.11.9` / `GNU bash 5.2.32`。

---

## 7. 回滚

### 触发条件（可机械判定）

1. `cargo test -p repo-wiki --no-fail-fast --jobs 2` rc ≠ 0，或 `test result:` 行数 ≠ **50**，或 passed ≠ **524**，或 failed ≠ **0**，或 ignored ≠ **8**；
2. `cargo test -p gsoe-evolution --no-fail-fast --jobs 2` rc ≠ 0 或 passed ≠ **566**；
3. `cargo test -p gsoe-evolution --features r2_unfreeze --no-fail-fast --jobs 2` rc ≠ 0 或 passed ≠ **572**；
4. `cargo test -p chimera-e2e-tests --test r2_freeze_violation_e2e --no-fail-fast` rc ≠ 0 或 passed ≠ **22**；
5. `$env:RUSTFLAGS='--cfg loom'; cargo test -p repo-wiki --test hnsw_publish_loom --no-fail-fast` rc ≠ 0 或 passed ≠ **5**；
6. `cargo test -p gsoe-evolution --test state_persistence_e2e --no-fail-fast` rc ≠ 0 或 passed ≠ **11**；
7. `cargo clippy -p repo-wiki -p gsoe-evolution --all-targets --jobs 2 -- -D warnings` rc ≠ 0；
8. `cargo fmt -p repo-wiki -p gsoe-evolution -- --check` rc ≠ 0；
9. `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` rc ≠ 0 或 `Total` ≠ **0**；
10. 公开面枚举对拍：repo-wiki ≠ **576** 或 gsoe ≠ **816**，或 `diff` **非空**；
11. `py scripts/check_lint_ratchet.py` rc ≠ 0；
12. `py scripts/check_compute_offload_reachability.py` rc ≠ 0，或 entries ≠ **12**，或出现 `ENTRY_GONE` / `NEW_ENTRY` / `ANCHOR_STALE`；
13. `py scripts/check_write_sensitive_instrumentation.py` 读数 ≠ `[F] required=10 / [E] pub写入口=10 自带scan=7 带证据豁免=3 未覆盖=0 失效豁免=3`，或 STALE 条数 > **3**；
14. `py scripts/crate_contract.py --check` GAP 数 > **5**；
15. `py scripts/check_doc_pointer_integrity.py` NEW > **3**；
16. `py scripts/check_src_module_reachability.py` rc ≠ 0；
17. `bash scripts/check_dependency_rules.sh` rc ≠ 0 或 crate 数 ≠ **48**；
18. `py scripts/check_await_across_guard.py`（G-27）条目数 > **6**，或 `bash scripts/check_lock_await.sh`（G-35）条目数 > **6**；
19. `cargo check -p chimera-cli -p quest-engine -p osa-coordinator --all-targets` rc ≠ 0；
20. `py tmp/wv8_p7_79_fnbody2.py` 的 `TOTAL TOKEN-LEVEL DIFFS` ≠ **0**；
21. `scripts/perf_thresholds.toml` 出现非零 diff（本波次禁止写入阈值）。

### 回滚步骤

**7.2~7.8 各自独立可 `git revert`**（每组只动自己的文件集，互不交叉）：

| SubTask | 独立回滚单元 | 回滚后 |
|---|---|---|
| 7.2 | `spec_registry.rs`（恢复）⇄ 删除 `spec_registry/` 目录（7 文件） | `gsoe_evolution::spec_registry::*` 公开面不变 |
| 7.3 | `spec_loader.rs`（恢复）⇄ 删除 `spec_loader/` 目录（5 文件） | `strict_check_auxiliary` 回到单文件 `pub(crate)` |
| 7.4 | `state/store.rs`（恢复）⇄ 删除 `state/store/` 目录（5 文件） | revision CAS + outbox 语义不变 |
| 7.5 | `significance.rs`（恢复）⇄ 删除 `significance/` 目录（4 文件） | 3 常量 + 3 `binomial_*` 回到单文件私有 |
| 7.6 | `store.rs`（恢复 1165 行）⇄ 删除 `store/{open,validate,embed,row}.rs` | `loom_api` / `pub use` 回到原位 |
| 7.7 | `store/writer.rs` + `store/reads.rs`（恢复）⇄ 删除 `store/writer/` + `store/reads/` 目录（10 文件） | `with_read_conn_sync` 回到 `reads.rs` |
| 7.8 | `workflow/handler.rs`（恢复 768 行）⇄ 删除 `workflow/handler/` 目录（4 文件） | `sha256_hex` / `WikiIndexRebuildTask` 回到入口 |

**跨 SubTask 的两处耦合（回滚时须同批）**：

1. **DEC-L5-111 的 G-84 台账行**：若回滚 7.6（`store.rs` 恢复），必须把 `scripts/check_write_sensitive_instrumentation.py:40` 的 `"crates/repo-wiki/src/store/validate.rs"` 改回 `"crates/repo-wiki/src/store.rs"`；否则 `[F]` 要求落空 ⇒ **门禁静默失去插桩要求**（这是回滚顺序上唯一必须成对的改动）。
2. **DEC-L5-112 的 `CODE_WIKI.md:456` 两处锚点**：若回滚 7.4（`state/store.rs` 恢复），必须把 `state/store/error.rs:6` / `:62` 改回 `state/store.rs:80` / `:136`；否则 doc pointer NEW 由 3 升 5。

**回滚后果（有意）**：8 个巨型文件回到拆分前形态（最大 `spec_registry.rs` 2282 行），`audit_fnlen.py` 仍 `Total: 0`（拆分前后一致），公开面仍 576 / 816 不变。

---

## 8. 决策键

| 键 | 内容 |
|---|---|
| DEC-L5-106 | 8 文件按职责拆为子模块；**入口形态两类**：A 类（4 个 gsoe 文件）入口改 `mod.rs`；B 类（4 个 repo-wiki 文件）**入口保留 `x.rs` + `x/` 目录**（`handler.rs` 569 行 / `store.rs` 718 行），因 G-87 anchor 与 doc pointer 判定面按**文件路径**机器核验，改名会转红 |
| DEC-L5-107 | **纯移动 + 零语义变更 + 公开面零变化**的三层机器判据：L1 行多重集（gsoe 19 / repo-wiki 12 行差异，全为 `use`/`mod`/`pub(super)`/rustfmt 换行）、L2 函数名多重集（**8/8 全等**）、L3 **函数体 token 序列 0 差异**（`TOTAL TOKEN-LEVEL DIFFS = 0`）—— L3 为最终等价判据 |
| DEC-L5-108 | 三处 `pub(super)` 提升的必要性：① `binomial_coefficient` / `binomial_pmf` / `binomial_sf`（`significance/binomial.rs:20/48/101`，测试必须留 `detector.rs`）② `UPSERT_STATE_GUARDED_SQL`（`state/store/sql.rs:11`，CAS 载体）③ `validate_embedding`（`store/validate.rs:76` + `store.rs:87-90` **私有 `use`** 再导出，`store/writes.rs:101,150` 全路径调用 —— 7.1 漏列）。三者**均不构成公开面变化** |
| DEC-L5-109 | `significance/mod.rs:57-58` 用 `#[path = "const.rs"] mod consts;` 而非 `mod r#const;` —— 规避 G-109 把 `significance/const.rs` 判为孤儿源码；3 常量经 `pub use consts::{…}`（`:61`）再导出，公开路径逐字不变 |
| DEC-L5-110 | `verify_contradiction_targets` **定义在 `writer/mod.rs:182`**（`pub(crate)`），不用 `pub(crate) use` 再导出 —— 后者在 lib 构建触发 `unused_imports` ⇒ clippy `-D warnings` 必红，而本波次禁止 `#[allow]` |
| DEC-L5-111 | G-84 `REQUIRED_INSTRUMENTED` 第一项由 `crates/repo-wiki/src/store.rs` → `crates/repo-wiki/src/store/validate.rs`（`validate_entry_for_write` 落点）是**台账路径纠错，不是新增豁免**：该行属**要求清单**非豁免清单；`ENTRY_EXEMPT` **3 条一字未动**；要求强度可机器验证（删 `scan` 调用 ⇒ 门禁立刻转红）；复跑读数 `10/7/3 未覆盖=0 失效豁免=3` 与拆分前逐字相同 |
| DEC-L5-112 | `docs/architecture/CODE_WIKI.md:456` 两处锚点随迁：`state/store.rs:80` → `state/store/error.rs:6`、`state/store.rs:136` → `state/store/error.rs:62`（否则 `dead-file` 使 doc pointer NEW 由 3 升 5）；复跑 NEW = **3**（既有红未修） |
| DEC-L5-113 | repo-wiki 侧**不创建 `tests.rs` 子模块**（`store.rs:294-296` / `handler.rs:207-209` 的 `#[cfg(test)] mod tests` 原位保留）：入口私有项深度耦合 + 迁出须新增可见性提升；gsoe 侧 `spec_registry/tests.rs`（1301 行）**已迁出**（`mod.rs:74-76`）—— 两侧取舍差异源于耦合度，非标准不一致 |
| DEC-L5-114 | `engine.rs`（41,569 B / 1049 行）与 4 个 23~29 KB 文件（`aegis/critic.rs` 29,018 B · `operators/router.rs` 27,427 B · `three_factor_selector.rs` 26,304 B · `four_operators.rs` 23,142 B）**本波次不拆**，登记为后续波次；五者 `git status` 全 clean |
| DEC-L5-115 | **fnlen 最长函数未下降，如实登记**：`audit_fnlen.py` 拆分前后均 `Total: 0`；两 crate 合并最长 **148 → 148**（`repo-wiki/src/workflow/driver.rs:168-315 fn execute`，**不在本波次 8 个目标内**）；gsoe 侧最长 **126 → 126**（`spec_registry/registry.rs:98-223`，**未变长**）。spec checklist H11「最长函数显著下降」**不成立**，本 ADR **不声称达成** |

## 附：代码证据锚点漂移注（W-V8 H11，2026-12-13）

> **追加口径**：本小节由 W-V8 波次「`driver.rs` 行号锚点漂移处置」于 2026-12-13 **在文件末尾追加**；本 ADR 的**任何既有段落、表格、决策键与验证记录均未修改、未删除、未重排**。本节只登记正文所引 `crates/repo-wiki/src/workflow/driver.rs` 行号锚点的现势位置与漂移来源，**不改写正文里的锚点文字**（本 ADR 正文里的 `168-315` / `148` 是 P7 时点快照，按时点快照语义保留）。
>
> **取证口径**：现势 = 实读工作树 `crates/repo-wiki/src/workflow/driver.rs`（2026-12-13 现取：1,331 行 / 57,709 B / LF）；「拆分前」= `tmp/wv8_h11_driver_BEFORE.rs`（H11 拆分前工作树快照，1,178 行）。

| 原锚点 | 原指向内容 | 现势行号 | 漂移来源 | 现势证据片段 |
|---|---|---|---|---|
| `repo-wiki/src/workflow/driver.rs:168-315 fn execute`（正文 5 处：§4.1 表 / §4.3 / §6 表 / §6 验证证据 / §8 决策键表 DEC-L5-115） | `execute` 函数行段（148 行） | `:168`-`:236`（**69 行**） | **H11 拆分**（拆分前 `:168`-`:315` 逐字命中） | `168` = `fn execute(`；`236` = `}`（`execute` 收尾）；下一函数 `commit` 起于 `:238` |
| `148 driver.rs::execute`（§6 fnlen Top-12 声明，**非行号锚点**） | 两 crate 合并最长函数 = 148 行 | 现势 **69 行**（`:168`-`:236`） | **H11 拆分**（拆分前 148 行） | `168` = `fn execute(` … `236` = `}` |
| `83 driver.rs::commit`（§6 fnlen Top-12 声明，**非行号锚点**） | `commit` = 83 行 | 现势仍 **83 行**（`:238`-`:320`） | **未漂移**（H11 前后一致，仅行段整体上移） | `238` = `fn commit(`；`320` = `}`（`commit` 收尾） |

**补充说明**：

- 本 ADR 的 `168-315` 与 `148` 是 **P7 时点快照**（当时 `execute` 确为 148 行、`:168`-`:315`），H11 拆分后 `execute` 瘦身为 69 行编排骨架并把单跳体抽取为 `run_retry_loop`（`:1163`）/ `run_attempt`（`:1193`）/ `handle_failed_attempt`（`:1277`）⇒ 锚点与行数**均已失效**，但按「不得改写 ADR 正文」纪律**正文未动**，只在本节登记现势。
- `commit` 的 83 行在 H11 前后**未变**（仅随 `execute` 缩短而整体上移），故 §6 Top-12 的 `83 driver.rs::commit` 仍成立。
- 同名锚点亦镜像于 `docs/architecture/adr_index.md` 的 ADR-374 行；索引文件本次**未改**（处置口径见 `docs/reports/l5-followup-progress.md` 的 `## W-V8：P9 代码证据锚点漂移处置` 节）。
- 本节**不改变**本 ADR 任何决策（DEC-L5-106~115）与其验证记录；锚点现势仅供读者回读代码。

## 附：入口改名漂移注（W-V8 P9 入口改名，2026-12-13）

> **追加口径**：本小节由 W-V8 波次「tasks 7.6 / 7.8 入口改名」于 2026-12-13 **在文件末尾追加**；本 ADR 的**任何既有段落、表格、决策键与验证记录均未修改、未删除、未重排**。本节只登记 §1.2 / §3③ / DEC-L5-106 B 类所记「入口保留 `x.rs`」在改名后的现势，**不改写正文里的路径文字**。

**背景**：本 ADR §3③ 与 DEC-L5-106 B 类判定「`workflow/handler.rs` 与 `store.rs` **不改名** `mod.rs`」，其依据是两条按**文件路径**机器核验的锁（G-87 anchor `scripts/compute_offload_reachability_freeze.txt:62`；doc pointer 判定面 `docs/architecture/CODE_WIKI.md:438`）。该判定的落点是「改名会转红」，**不是**「改名被禁止」—— 两条锁均可在**同步修正路径字符串**后保持判定强度不变。

**现势（2026-12-13 实读）**：

| 入口 | 本 ADR 正文所记（P7 时点） | 现势路径 | 现势尺寸 | 内容等价 |
|---|---|---|---|---|
| `repo-wiki` `store` | `src/store.rs` 保留为入口（718 行） | `crates/repo-wiki/src/store/mod.rs` | **718 行 / 31,558 B** | SHA256 `90D7F0EB8942809326C63B970C2AF2947825B5169484D082A6EB3B7035A08AC8` 改名前后逐字相同 |
| `repo-wiki` `workflow/handler` | `src/workflow/handler.rs` 保留为入口（569 行） | `crates/repo-wiki/src/workflow/handler/mod.rs` | **569 行 / 23,784 B** | SHA256 `8F0AB0097DF8F9B4174868EBA0910931112D99162E8A871E902A3821BD523F25` 改名前后逐字相同 |

**性质 = 纯文件改名，零代码内容改动**：两个入口文件的**文件内容逐字节不变**（仅文件名与位置变化），`store.rs` / `handler.rs` 原文件已不存在。Rust 2018 下「`x.rs` + `x/`」与「`x/mod.rs` + `x/`」在模块解析上完全等价 ⇒ 公开路径 `repo_wiki::store::*` / `repo_wiki::store::loom_api` / `repo_wiki::workflow::handler::sha256_hex` **逐字不变**（公开面枚举对拍 **576 = 576**，`diff` 空）。

**§3③ 的两条机器锁的同步处置（同口径台账/锚点路径纠错，非新增豁免、非放宽判定、非 `--update-baseline`）**：

1. **G-87 anchor**：`scripts/compute_offload_reachability_freeze.txt:62` 的锚点路径字符串 `repo-wiki/src/workflow/handler.rs::WikiIndexRebuildTask` → `repo-wiki/src/workflow/handler/mod.rs::WikiIndexRebuildTask`（**只改路径字符串**，verdict / 其余锚点 / api 列一字未动）。复跑 `py scripts/check_compute_offload_reachability.py` ⇒ **rc=0 / 12 entries / anchors live**（无 `ENTRY_GONE` · `NEW_ENTRY` · `ANCHOR_STALE`）。
2. **doc pointer 判定面**：`docs/architecture/CODE_WIKI.md:438` 的 `crates/repo-wiki/src/store.rs:440` → `crates/repo-wiki/src/store/mod.rs:440`（只改路径，行号不动）。复跑 `py scripts/check_doc_pointer_integrity.py` ⇒ **rc=0 / `0 new | 0 stale`**。

**本 ADR §1.1 表格「`src/store.rs` 1165 行 / `src/workflow/handler.rs` 768 行」与 §3③ 的「不改名」结论为 P7 时点快照**（1165 / 768 为拆分前实测；拆分后入口为 718 / 569 行）。按「不得改写 ADR 正文」纪律**正文未动**，现势只在本节登记。

**本节不改变**本 ADR 任何决策（DEC-L5-106~115）与其验证记录；DEC-L5-106 B 类的「入口形态」结论由本波次改名取代，读者回读代码时以现势路径为准。
