# ADR-363：L5 `ci_gate` 模块拆分——单文件下沉为入口 + 6 私有子模块（DEC-L5-54 ~ DEC-L5-56）

- 状态：Accepted
- 日期：2026-12-11
- 决策键：DEC-L5-54、DEC-L5-55、DEC-L5-56
- 关联：ADR-044（CiGate trait 接口设计，本 ADR 不改其接口）、ADR-045 决策 1/8（INV-9 L5/L9 双实现镜像，本 ADR 不动实现）、ADR-343（候选 CI 隔离与子进程资源边界）、ADR-359 D-1（CI 候选证据 fail-closed，`CiCoverage` / 构造口闸门）、ADR-347（公开面三态与文档如实纪律）、ADR-042（R2 冻结声明，字符串级断言的来源）、ADR-362（同波次 P4 端口面）、ADR-361（同波次 P3 错误分类契约）、ADR-360（同波次 P1 配置面收敛）；规格 `.trae/specs/refactor-l5-knowledge-and-toolchain-dispatch/`（Task 6 / SubTask 6.2~6.4）；进展报告 `docs/reports/l5-followup-progress.md`（W-V7：P6 模块拆分）

## 背景

L5 波次（ADR-340~362）收口后，`gsoe-evolution` 的 `ci_gate` 仍是**单文件巨型模块**：

- `crates/gsoe-evolution/src/ci_gate.rs` 在拆分前为 **91,894 B**，一个文件同时承载：CI 结果/错误类型（`CiFailureKind` / `CiFailure` / `CiGateResult` / `CiCoverage` / `CiGateError`）、`CiGate` trait 与生产实现 `CargoCiGate`、测试桩 `MockCiGate`、INV-9 DFS 三色标记实现与 `DelegationEdge`、候选物化与内容绑定（`SpecDigest` / `WorkspaceRevision` / `CandidateBinding` / `CandidateCiEvidence`）、cargo 子进程执行、进程树监督回收，以及 56 个内联单测。
- 同目录其余大文件：`spec_registry.rs` 86,976 B / `spec_loader.rs` 55,954 B / `engine.rs` 41,569 B / `store.rs` 33,030 B / `significance.rs` 30,997 B / `critic.rs` 29,018 B / `router.rs` 27,427 B。
- 拆分前已确认 `scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` = `Total: 0 functions > 200 lines`（L5 无超标函数），故本波次的收益是**模块面可读性与职责边界**，不是函数长度。

**本波次的硬约束**有三条，均由外部机器断言或棘轮门施加：

1. **`ci_gate.rs` 必须继续存在且逐字保留两句 R2 冻结声明**。根 package `chimera-e2e-tests` 的 `tests/e2e/r2_freeze_violation_e2e.rs:88-96` 用 `read_crate_source("gsoe-evolution", "ci_gate.rs")` 读**源码文本**并断言 `contains("R2 冻结声明(ADR-042)")` 与 `contains("R2 路径在 FormalVerifier 落地前完全冻结")`。该测试对 `engine.rs` 亦有同类断言（`:70-82` / `:489-501`）。
2. **零语义变更**：`git diff` 只允许「纯移动 + 可见性调整 + `use`/`pub use` 调整」。
3. **公开面零扩大**：拆分前后公开项集合必须一致，只允许 `pub(super)` / `pub(crate)` 变化与新增 `pub use`。

## 决策

1. **DEC-L5-54（保留 `src/ci_gate.rs` 作模块入口，六分法下沉）：`crates/gsoe-evolution/src/ci_gate.rs` 保留为模块入口，内容仅限原模块 doc + 6 条私有 `mod` 声明 + 4 条 `pub use` re-export。**
   - 入口现为 **2,935 B**（91,894 B → 2,935 B），`src/ci_gate/{cargo,gate,inv9,materialize,mock,supervise}.rs` 六个子模块分别为 5,384 / 26,701 / 12,972 / 24,022 / 8,951 / 14,222 B。
   - **WHY 必须保留 `src/ci_gate.rs` 而非改成 `src/ci_gate/mod.rs`**：Rust 2018+ 允许 `src/ci_gate.rs` 与 `src/ci_gate/*.rs` 并存，模块入口仍是 `src/ci_gate.rs`；而 `r2_freeze_violation_e2e.rs` 读的是**固定路径** `crates/gsoe-evolution/src/ci_gate.rs`，改成 `mod.rs` 会让该测试 `read_to_string` 失败并 `panic`（`无法读取 gsoe-evolution/src/ci_gate.rs`）。这不是风格偏好，是**外部字符串级断言决定的路径契约**。
   - **原模块 doc 逐字保留**在入口文件中（含 `## 4. R2 冻结声明(ADR-042)` 与 `R2 路径在 FormalVerifier 落地前完全冻结` 两句），故 e2e 断言继续为绿。
   - **WHY 子模块一律私有 `mod`**：`pub mod` 会新增 `gsoe_evolution::ci_gate::{gate,mock,…}` 六条公开模块路径，属公开面扩大，违反本波次硬约束；私有 `mod` + `pub use` 使 `gsoe_evolution::ci_gate::*` 的**每一个既有公开路径与签名逐字不变**。
   - re-export 面（入口 4 条 `pub use`）：`gate::{CargoCiGate, CiCoverage, CiFailure, CiFailureKind, CiGate, CiGateError, CiGateResult}` / `inv9::{check_inv9_delegation_acyclic, DelegationEdge}` / `materialize::{CandidateBinding, CandidateCiEvidence, SpecDigest, WorkspaceRevision}` / `mock::MockCiGate`。`crates/gsoe-evolution/src/lib.rs` 的 re-export **一行未动**（`:215` 与 prelude `:292`）。

   **符号归属表**（每个符号就近归入最贴近的子模块；**未新增第七个文件**）：

   | 子模块 | 收纳的符号 | 归属理由 |
   |---|---|---|
   | `gate.rs` | `CiFailureKind` / `CiFailure` / `CiGateResult` / `CiCoverage` / `CiGateError` / `CiGate` trait / `CargoCiGate`（含 `Default` 与 `impl CiGate`） | 「门的类型面 + trait + 生产实现」是本模块的对外契约主体 |
   | `inv9.rs` | `DelegationEdge` / `NodeColor` / `check_inv9_delegation_acyclic` / `dfs_visit_cycle` / `candidate_delegation_edges` | INV-9 DFS 三色标记法自成一体，且是 L5/L9 双实现镜像的对账面 |
   | `materialize.rs` | `SpecDigest` / `WorkspaceRevision` / `CandidateBinding` / `CandidateCiEvidence` / `ensure_candidate_covered` / `canonical_spec` / `materialize_artifact` / `hex_digest` / `workspace_files` / `path_from_git_output` / `collect_workspace_files` | 候选物化与内容绑定是同一职责簇（ADR-343 隔离语义 + ADR-359 D-1 证据闸门） |
   | `cargo.rs` | `MAX_STDERR_BYTES` / `bounded_stderr` / `CARGO_SUBPROCESS_TIMEOUT_SECS` / `run_cargo_subprocess` / `run_cargo_with_timeout` / `run_cargo_with_timeout_in` | cargo 子进程调用与有界诊断，独立于门的结果聚合 |
   | `supervise.rs` | `SupervisedChild`（含 `Drop`）/ `MAX_CHILD_OUTPUT_BYTES` / `read_child_output` / `cleanup_child` | 进程树监督与回收（Windows `taskkill /T`、POSIX 进程组）自成一层 |
   | `mock.rs` | `MockCiGate`（含 `impl CiGate`） | 测试桩与生产实现分离 |

   - **夹具归属**：`#[cfg(test)]` 的三个共用夹具（`bind_materialized` / `make_test_spec` / `make_candidate_with_edges`）**并入 `materialize.rs` 内的 `pub(crate) mod test_support`**，**不新建第七个文件** —— 它们构造的是「候选 spec + 已物化绑定」，与 `materialize` 职责最近。
   - **可见性纪律**：原本 `pub` 的项保持 `pub`；原本私有的项跨文件后用 `pub(super)` / `pub(crate)`（`bounded_stderr` / `run_cargo_subprocess` / `CandidateBinding::validate` / `CiGateResult.candidate_binding` 字段 / `CandidateBinding.workspace_revision` 字段），**无一处升级成 `pub`**；只在单文件内使用的私有项保持私有（`NodeColor` / `dfs_visit_cycle` / `MAX_STDERR_BYTES` / `read_child_output` / `cleanup_child` / `canonical_spec` 等）。
   - **公开面零扩大证明**：拆分前 `pub`（crate 公开）声明 **48 条**，拆分后 **48 条**，逐条对拍**项数与名字完全一致、零增减**；新增的只有入口的 4 条 `pub use`。`#[cfg(test)]` 内联测试模块随代码一起搬走，**56 个测试函数名逐字保留、零删除零弱化**。

2. **DEC-L5-55（Q-10 裁决：本波次只拆 `ci_gate`，其余三文件只登记不执行）：`spec_registry.rs`（86,976 B）/ `spec_loader.rs`（55,954 B）/ `engine.rs`（41,569 B）本波次不拆。**
   - **`engine.rs` 不拆的硬理由**：`tests/e2e/r2_freeze_violation_e2e.rs:70-82` 与 `:489-501` 对 `crates/gsoe-evolution/src/engine.rs` 做**字符串级断言**（`R2 冻结声明(ADR-042)` / `FormalVerifier 落地前无条件冻结` / `ADR-042` / `debug_assertions` + `r2_path` / `panic!` / `R2 冻结违反(ADR-042)`）。与 `ci_gate` 同理，拆分会改变这些断言所依赖的固定路径 ⇒ 本波次**不拆**。
   - **`spec_registry.rs` / `spec_loader.rs` 不拆的理由**：Q-10 裁决为「只拆两个」（`workflow/mod.rs` + `ci_gate.rs`），两者属可选项；本波次授权面只覆盖这两个文件。
   - **后续波次的建议拆分边界**（仅登记，未实施）：`spec_registry.rs` 可沿「注册/谱系/持久化适配/单测」四分；`spec_loader.rs` 可沿「TOML 解析/校验/预算/单测」四分；`engine.rs` 若要拆，**必须先**把 `r2_freeze_violation_e2e.rs` 的两条 `engine.rs` 断言改为指向拆分后仍保留的入口文件，且该改动本身需重走本 ADR 同款路径契约论证。

3. **DEC-L5-56（注释行号引用同步，只改注释不动断言）：`crates/chimera-mas/tests/inv9_parity_proptest.rs` 的两处失效行号引用更新为新文件。**
   - `:8` 的 `ci_gate.rs:134` → `ci_gate/inv9.rs:82`（`check_inv9_delegation_acyclic` 现居地）；`:70` 的 `gsoe-evolution/src/ci_gate.rs:131` → `gsoe-evolution/src/ci_gate/inv9.rs:79`（自环边界场景注现居地）。
   - **断言一行未动**，仅注释里的文件路径同步；该测试 4 passed 与基线一致。
   - 其余引用经全仓检索确认**仍然有效**：`crates/gsoe-evolution/src/error.rs:60`、`:63` 与 `crates/chimera-mas/src/error.rs:211`、`crates/chimera-mas/src/invariants.rs:47`、`:56` 引用的是 `ci_gate.rs` 的**模块 doc §2 偏差记录**或**模块路径**（`ci_gate::check_inv9_delegation_acyclic`），入口文件与 re-export 均未变 ⇒ 无需修改。

## 备选方案对比

- **把入口改成 `src/ci_gate/mod.rs`**：否决。`tests/e2e/r2_freeze_violation_e2e.rs:88` 读的是固定路径 `crates/gsoe-evolution/src/ci_gate.rs`；`mod.rs` 方案会让 `std::fs::read_to_string` 失败并 `panic`（`无法读取 gsoe-evolution/src/ci_gate.rs`）。该断言是**字符串级**的，改它等于放宽既有测试，违反「不得为让门变绿而放宽断言」。
- **连 `spec_registry` / `spec_loader` / `engine` 一起拆**：否决。`engine.rs` 有 e2e 字符串级断言（见 DEC-L5-55），另两者属 Q-10 可选项而本波次裁决为「只拆两个」；一并拆会同时放大路径契约风险与本波次授权面。
- **子模块用 `pub mod` 声明**：否决。会新增六条公开模块路径 `gsoe_evolution::ci_gate::{gate,mock,cargo,inv9,materialize,supervise}`，属公开面扩大，违反「公开面零扩大」硬约束并可能触发 pubfn 棘轮。
- **为测试夹具新建第七个文件 `ci_gate/test_support.rs`**：否决。brief 明确「不得新增第七个文件」；夹具并入 `materialize.rs` 的 `pub(crate) mod test_support` 即可，职责上与「候选 spec + 已物化绑定」最近。
- **顺手重构（改名 / 合并函数 / 调整注释措辞）**：否决。本波次是纯移动，任何逻辑或命名变更都会让「零语义变更」无法被 `git diff` 机械证明。
- **把 `ci_gate` 整体拆到新 crate**：否决。违反「不新增 crate」，且会把 L5 内部类型提升为跨 crate 公开面。

## 后果

- **正向**：`ci_gate` 从 91,894 B 单文件变为 3,266 B 入口 + 6 个职责单一的子模块；门的结果类型面、INV-9 算法、候选物化、cargo 执行、进程监督、测试桩六者边界清晰；既有 e2e 字符串级断言与全部公开路径零变化。
- **负向**：跨文件后出现 `pub(super)` / `pub(crate)` 的可见性标注（原本同文件内天然可见），读者需理解「子模块私有 + 入口 re-export」的两层结构。
- **口径提示**：本 ADR **不登记**任何易漂计数（crate 数 / 事件数 / 测试总数以权威源现取为准）。公开项 48 条、测试函数 56 个是**本次决策所依据的磁盘实况对拍结果**，后续增删须重新对拍。
- **无 NexusEvent 变体变更、无性能阈值变更、无 crate 数变更、无 schema 变更、无 `Cargo.toml` 变更、无 feature flag 变更、无 L0 `nexus-contracts` 变更、无 `nexus-compute` 变更。**

## 风险

- **路径契约风险（已规避）**：若后续有人把 `src/ci_gate.rs` 改名为 `src/ci_gate/mod.rs`，`r2_freeze_violation_e2e.rs` 会立刻 panic —— 这是**期望行为**（fail-closed），本 ADR 已把理由写进入口文件与 CODE_WIKI L5 章节。
- **公开面漂移风险（已规避）**：私有 `mod` + 入口 `pub use` 使公开路径集合与拆分前逐字相同；任何把子模块改成 `pub mod` 的后续改动都会扩大公开面并被 pubfn 棘轮捕获。
- **可见性误升级风险（已规避）**：本次仅出现 `pub(super)` / `pub(crate)`，无一处 `pub`；`#[cfg(test)]` 夹具为 `pub(crate)`，不进入生产编译面。
- **既有红不加剧**：本波次未修任何前序既有红（`audit_fnlen.py --check` 全仓 rc=1 的 3 处、`chimera-cli --lib` 1 failed、G-78 / G-105 / G-33 既有红），本任务净影响 0。

## 验证

| 命令 | rc | 结果 |
|---|---:|---|
| `cargo test -p gsoe-evolution --no-fail-fast --jobs 2` | 0 | 15 target + Doc-tests / **553 passed / 0 failed / 0 ignored**（与拆分前基线逐字相同） |
| `cargo test -p gsoe-evolution --no-fail-fast --features r2_unfreeze --jobs 2` | 0 | 15 target + Doc-tests / **559 passed / 0 failed / 0 ignored**（与基线逐字相同） |
| `cargo test -p chimera-e2e-tests --test r2_freeze_violation_e2e` | 0 | **22 passed / 0 failed**（与基线逐字相同；证明 `ci_gate.rs` 两句 R2 声明仍逐字在盘） |
| `cargo test -p chimera-mas --test inv9_parity_proptest` | 0 | **4 passed / 0 failed**（注释行号引用更新后仍绿） |
| `cargo test -p repo-wiki --no-fail-fast --jobs 2` | 0 | 46 target + Doc-tests / **465 passed / 0 failed / 8 ignored**（证明未连带破坏 6.1 成果） |
| `cargo check --workspace --jobs 2` | 0 | 通过 |
| `cargo clippy -p gsoe-evolution --all-targets --jobs 2 -- -D warnings` | 0 | **0 warning**（未加任何 `#[allow]`） |
| `cargo fmt -p gsoe-evolution -- --check` / `cargo fmt -p chimera-mas -- --check` | 0 | 通过 |
| `py scripts/audit_fnlen.py crates/repo-wiki/src crates/gsoe-evolution/src` | 0 | `Total: 0 functions > 200 lines` |

**机械对拍证据**：拆分前后 `#[test]` / `#[tokio::test]` 函数名集合**逐字相同**（56 个，零缺失、零新增、零重复）；`pub`（crate 公开）声明集合 **48 条零增减**。

## 回滚

- **代码**：`git revert` 即可 —— 纯移动 + 可见性调整 + `use`/`pub use` 调整，无运行时影响。回滚后 `src/ci_gate/{cargo,gate,inv9,materialize,mock,supervise}.rs` 六个文件消失，`src/ci_gate.rs` 回到 91,894 B 单文件。
- **注释行号引用**：`crates/chimera-mas/tests/inv9_parity_proptest.rs:8` 与 `:70` 须同步回 `ci_gate.rs:134` / `ci_gate.rs:131`（仅注释，不影响断言）。
- **文档**：revert `crates/gsoe-evolution/src/lib.rs` 契约头新增的「模块面形态」条目、`docs/architecture/CODE_WIKI.md` L5 章节新增的「模块面（P6，ADR-363）」行、`docs/architecture/adr_index.md` 的 ADR-363 行、`CHANGELOG.md` 的本项 bullet、`docs/reports/l5-followup-progress.md` 的 W-V7 P6 追加节。
- **无台账需同步回滚**：本波次未改 `scripts/*` 任何基线文件（`l0_pubfn_freeze.txt` / `dep_edge_freeze.txt` / `crate_reachability_freeze.txt` / `doc_count_freeze.txt` 全部零改动）。

### 回滚触发条件（2026-12-11 追加）

以下任一条成立即触发本 ADR 的回滚（每条均可机械判定，禁止「视情况」这类空泛表述）：

1. `cargo test -p gsoe-evolution --no-fail-fast` 出现**新增** failed（与回滚前基线 16 target / 553 passed 对比，新增数 > 0）。
2. `cargo test -p chimera-mas --test inv9_parity_proptest --no-fail-fast` 退出码 ≠ 0（INV-9 奇偶对拍破）。
3. `py scripts/audit_fnlen.py crates/gsoe-evolution/src` 输出由 `Total: 0 functions > 200 lines` 变为 `Total: N`（N > 0）。
4. `cargo clippy -p gsoe-evolution --all-targets --jobs 2 -- -D warnings` 退出码 ≠ 0（拆分后出现 ≥1 条新 warning）。
5. `py scripts/check_lint_ratchet.py`（G-82）退出码由 0 变 1（`gsoe-evolution` 生产码出现 `unwrap`/`expect` 违规）。
6. `crates/gsoe-evolution/src/lib.rs` 的 re-export 符号集与拆分前不等（`cargo check -p chimera-cli --all-targets` 退出码 ≠ 0 且红因落在 `gsoe_evolution::` 导入面）。
