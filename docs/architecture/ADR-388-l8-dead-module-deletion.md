# ADR-388 · L8 三死模块删除（BREAKING，A-18）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-04 C1）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §2.5 D-17 / §5.2（BREAKING）/ §0.3 Q-03
> 相关 ADR：ADR-385、ADR-224（L1 批次 parliament 零装配模块）

## 1. 背景

`parliament/src/{delegation.rs, event_pipeline.rs, scheduler.rs}`（0.6~1a3f3fea 引入，D-18 于 2026-10-18 接入后）在生产链路零消费者：`delegation` 委托开销 EWMA、`event_pipeline` 内部 mpsc 流水线、`scheduler` 工作窃取调度器（注释声称与 `collect_opinions_filtered` 协同，实际零引用 —— C-14）；其唯一依赖 `crossbeam-deque` 也仅喂此三模块。

## 2. 决策

- **D1 整删 + 依赖移除**：删除三文件（-791 行）与 `crates/parliament/src/lib.rs` 三个 `pub mod`；`crates/parliament/Cargo.toml` 移除 `crossbeam-deque`。仓内 `rg 'EventPipeline|WorkStealingScheduler|DelegationOverheadPredictor|DelegationBudget'` 零残留。
- **D2 迁移路径**：无仓内消费者 ⇒ 无需迁移；历史实现可由 `git show d50b04ad:crates/parliament/src/<file>` 追溯；下一版 CHANGELOG `[Unreleased]` 的 BREAKING 项记录（本批未改版本号，未获发布授权）。
- **D3 破坏面确认**：三模块均为零调用公开符号（A-03 API 快照 `tmp/l8-baseline-2026-12-17/api/parliament.txt` 对比基线）；无外部消费者可证（仓内取证；仓外不可证 → 已知限制）。

## 3. 验证

- 提交：`36d516a9`。
- `cargo check -p parliament -p decb-governor -p chimera-cli --all-targets` rc=0；`cargo test -p parliament` 739 passed；`check_dependency_rules.sh` rc=0；`check_crate_reachability.py` rc=0；`check_declared_dep_usage.py` rc=0。

## 4. 回滚

- `git revert 36d516a9`；或 `git show d50b04ad:crates/parliament/src/<file>` 恢复三文件 + 还原 `lib.rs` 三行 `pub mod` + 还原 `Cargo.toml` 的 `crossbeam-deque` 行。
