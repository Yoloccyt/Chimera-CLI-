# ADR-405 · L5 算子路由适用性守卫：card_query 能力纳入 is_applicable 并先注入后选择

> Status: **Accepted（2026-12-20）**
> 变更 ID：`l5-operator-router-cardquery-guard` ｜ 分支：`worktree-l9-quest-round1` ｜ 基线：`613d09cc`（D7 收口后）
> 上游：`docs/reports/d7-governance-gates-closure-2026-12-20.md` §8（既有测试缺陷，发现于 D7 验证）
> 相关 ADR：ADR-042 / ADR-049 / ADR-051 / ADR-400 / ADR-404

## 0. 取号证据

- 分支 `worktree-l9-quest-round1` 磁盘现取 `docs/architecture/ADR-*.md` 最大主编号 = **404**（ADR-404 已于 `613d09cc` 落盘）；`ADR-405` 无文件占用，`docs/` / `scripts/` 全域 grep 0 命中。
- `docs/architecture/adr_index.md` 追加「2026-12-20 · L5 算子路由 card_query 适用性守卫」登记段（`adr_index_sync.py` rc=0）。

## 1. 背景（问题与证据）

D7 验证 `--features r2_unfreeze` 三测时，`evolve_gated_surfaces` 的 2 个 orchestrator 测试出现**交替失败**（两次复跑失败项互换），根因定位：

1. `CrossoverOperator::is_applicable` 恒 `true`；`DebugOperator::is_applicable` 仅检查 `parent_card + error_signature`。两者的 `execute` 都要求 `context.card_query` 为 `Some`，否则返回 `OperatorError::HistoryUnavailable`（`crates/gsoe-evolution/src/four_operators.rs`）。
2. `EvolutionOperatorRouter::prepare_execute` 先用调用方 `context` 调 `select_operator`（此时 `context.card_query` 通常为 `None`），之后才 `injected.card_query = self.card_query.clone()` → **router 注入的查询对适用性判定不可见**。
3. 结果：在无 `card_query` 的 router（`EvolutionFeedbackPlane::assemble` 的共享 router 在 experience_loop 未启动时 / `for_test()`）上，`ThreeFactor` + `ThreeFactorSelector`（softmax 委托）空历史下 `applicable = [Draft, Crossover]` → 约 50% 采样到 Crossover → `HistoryUnavailable`：
   - 生产路径：`chimera evolve`（r2_unfreeze）的 operator 阶段（request.operator 存在时）同样 50% flaky；
   - 测试路径：`evolve_gated_surfaces` 两个 orchestrator 测试 flaky（`orchestrator_wires_all_gated_stages_and_keeps_strict_gate_closed` / `orchestrator_uses_injected_shared_router_without_second_instance`）。

伴生测试债：`evolve_gated_surfaces::evolve_command_executes_real_request` 的 `chimera evolve` 子进程未隔离 `CHIMERA_GSOE_STATE_DB`，命中默认 `~/.chimera/gsoe/state.db` 中 2026-12-01 遗留的 `gated-surface-test` v1 注册 → `spec 版本冲突`。

## 2. 决策

- **D1 适用性 = 可执行**：
  - `CrossoverOperator::is_applicable(ctx) = context.card_query.is_some()`；
  - `DebugOperator::is_applicable(ctx) = context.parent_card.is_some() && context.error_signature.is_some() && context.card_query.is_some()`；
  - `DraftOperator` / `ImproveOperator` 的适用性不变。
- **D2 先注入后选择**：`prepare_execute` 先构造 `injected`（`injected.card_query = self.card_query.clone()`，**覆盖语义不变**：router 注入查询覆盖 context 自带，router 未注入则置 `None`），再 `select_operator(task_type, &injected)` → router 注入的 query 对 `is_applicable` 可见，Crossover/Debug 在注入 query 后重新可选。
- **D3 测试更新 / 新增**（不删除覆盖，只更新语义并补齐回归）：
  - `crates/gsoe-evolution/tests/operator_router_test.rs`：`execute_rejects_history_operators_without_router_query` → `execute_skips_history_operators_without_router_query`（无 router query 时历史类算子不被选中，回退到可执行的 Draft 并成功；不再「选中后必败」）；
  - `crates/gsoe-evolution/src/operators/router.rs`（单测）：`prepare_execute_without_query_never_picks_history_operators`（ThreeFactor + softmax 20 连选恒 Draft 成功）、`prepare_execute_injects_router_query_before_applicability_check`（注入后 Crossover 可选）；
  - `crates/gsoe-evolution/src/four_operators.rs`（单测）：`history_operators_not_applicable_without_card_query`、`draft_and_improve_applicability_unchanged`；
  - `crates/gsoe-evolution/tests/operator_closed_loop_test.rs`：`aggregate_equivalent_to_full_scan` 对拍上下文注入 `NoopCardQuery`（保持适用集 `[Draft, Crossover]` 的对拍不退化）；
  - `crates/chimera-cli/tests/evolve_gated_surfaces.rs`：`evolve_command_executes_real_request` 子进程注入 `.env(gsoe_evolution::STATE_DB_PATH_ENV, tmp/gsoe-state.db)`（CHIMERA_GSOE_STATE_DB 隔离）。
- **D4 边界**：不改 `OperatorError` 语义（直接调 `execute` 无 query 仍返回 `HistoryUnavailable`，`history_dependent_operators_reject_missing_query` 保留）；不改注入覆盖语义（`execute_injects_router_query_and_propagates_failures` 保留）；不改 L0 契约；不新增 `NexusEvent` 变体；不新增/退役 crate；不改 `.github/workflows`。
- **D5 回滚**：代码 + 测试为单个提交，`git revert` 即可（纯内存行为，无数据迁移/格式变更）。

## 3. 验证证据

| 验证项 | 命令 | 结果 |
|---|---|---|
| `gsoe-evolution` 全量 | `cargo test -p gsoe-evolution --jobs 2 --no-fail-fast` | 19 suites / **587 passed / 0 failed / 0 ignored**（含新增 4 条 + 改语义 1 条） |
| `r2_unfreeze` 三测（连跑 3 次） | `cargo test -p chimera-cli --features r2_unfreeze --test evolve_gated_surfaces --test evolve_state_persistence --test l5_workflow_e2e --jobs 2 --no-fail-fast` | 每次 **4 + 2 + 7 passed / 0 failed**（3/3 全绿，不再 flaky） |
| `chimera-cli` 全量（默认 feat） | `cargo test -p chimera-cli --jobs 2 --no-fail-fast` | 61 suites / **673 passed / 0 failed / 0 ignored** |
| 依赖方（gsoe-evolution 消费者） | `cargo test -p chimera-mas -p chimera-tui -p parliament -p decay-engine --jobs 2 --no-fail-fast` | 146 suites / **3659 passed / 0 failed / 7 ignored** |
| 静态 clippy | `cargo clippy -p gsoe-evolution -p chimera-cli --all-targets --jobs 2 -- -D warnings` | rc=0 |
| 静态 fmt | `cargo fmt --check -p gsoe-evolution -p chimera-cli` | rc=0 |

完整记录见 `docs/reports/l5-operator-router-cardquery-guard-2026-12-20.md`（本地保留，按 `.gitignore` `*.md` 策略不入库）。

## 4. 回滚

- 触发条件：`gsoe-evolution` 全量或 `chimera-cli` 全量/`r2_unfreeze` 三测任一失败；`clippy -D warnings` / `fmt` rc≠0；`evolve_gated_surfaces` 复现 flaky。
- 方式：`git revert <本提交 SHA>`（代码 + 测试 + 文档同提交）。纯内存行为，无数据迁移。

## 5. 取舍与后续

- 直接调用 `operator.execute(&ctx)` 且 `ctx.card_query = None` 仍返回 `HistoryUnavailable`（保留 API 的显式失败语义）；修复只作用在 router 的选择层（不再把不可执行算子选出来）。
- 无 `card_query` 的 router 上 `ThreeFactor` 的探索域收缩到 `[Draft]`（无历史查询能力时本就不该走历史类算子）；`experience_loop` 注入 `CmtCardQuery` 后适用域恢复为 `[Draft, Crossover]`（及其它上下文满足的算子）。
- 观察到的既存负载敏感 flaky（与本 ADR 无关，未改动）：`chimera-cli::tool_plane::process::tests::cancellation_kills_process_tree_and_restores_sandbox_owner` 在机器高负载全量并发时曾报 `CleanupState::Unknown`（单测复跑 3/3 通过）；记录在报告 §5，供后续独立诊断。
