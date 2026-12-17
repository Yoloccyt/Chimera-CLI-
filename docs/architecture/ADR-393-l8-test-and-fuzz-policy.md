# ADR-393 · L8 批测试补齐、模糊策略与量化验收口径（A-20 / A-21 / Q-14）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-12 + W2 bench + S-52）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §7（E-01~E-14 / TT-xx）/ §8
> 相关 ADR：ADR-386、ADR-387

## 1. 背景

spec §7.1 的 E-01~E-14 等价性/护栏矩阵：WT 已有 `tests/l8_refactor_test.rs` 覆盖 E-03/04/06/07/08/09/12 部分；缺 E-01（FastPath 精确事件序列）、E-02（Simplified 规范序）、E-10（否决短路序列）、E-11（`try_publish_*` Ok 路径）、E-14（Send+Sync/Drop abort）。A-21 的 bench 因磁盘 16 GB 被搁置。

## 2. 决策

- **D1 补测（S-12，提交 `2b5f53b4`）**：
  - 新增 `crates/parliament/tests/pipeline_equivalence.rs`：`fastpath_event_sequence_exact`（E-01：DebateStarted{0}→ConsensusReached{dpo None}→DebateCompleted{fast-path, Reached, 无投票率}）、`simplified_vote_cast_canonical_order`（E-02：3×VoteCast 角色序 architect→skeptic→optimizer）、`veto_short_circuit_event_sequence`（E-10：SkepticVeto→CapabilityFrozen×k→DebateCompleted{Vetoed}，无 DebateStarted/VoteCast/ConsensusReached）。
  - `voting.rs` 单测 `try_publish_all_ok_on_fresh_bus`（E-11：6 个 `try_publish_*` fresh bus 全 Ok）。
  - `immune_system.rs` 单测 `immune_system_is_send_sync` / `immune_system_drop_aborts_tasks`（E-14：Send+Sync 断言；`tasks.len()==2`；Drop 后 AbortHandle 全 `is_finished`）。
  - `cargo test -p parliament --lib` 596→**599**；全量 parliament **739 passed / 0 failed / 5 ignored**（ignored 不增）。
- **D2 模糊与属性（Q-14 默认）**：不新增 fuzz target（保持 `fuzz/Cargo.toml` 8 项与 `fuzz.yml` matrix 不变）；`event_serialize` 语料扩展**本轮未做**（登记后续）；既有 proptest（strategy_cap/reasoning/decb proptest 等）保持。
- **D3 bench 与 8 指标（A-21）**：清 `target/debug` 释放 ~92 GB 后解除磁盘闸门（`108 GB` 可用）；`cargo bench -p parliament --bench debate` rc=0、`cargo bench -p decb-governor --bench budget_compute` rc=0（13:49:42→13:55:26）；23 条读数落盘 `tmp/l8-baseline-2026-12-17/bench/bench-summary.txt`（如 `deliberate_fastpath` 中位 3.94 µs、`deliberate_simplified` 7.10 µs、`deliberate_low_risk` 8.43 µs、`compute_budget/simple` 12.6 ns、`determine_tier` 222 ps）。**阈值仍全部标「待校准」**：仅单轮、无同机 A/B 对照，不写死 `perf_thresholds.toml`。
- **D4 8 项指标口径**：构建时间/启动延迟/审议延迟/吞吐/CPU/RSS/调度开销/失败率 中，有读数者＝bench 延迟与吞吐（debate/budget）、失败率（测试 0 failed、静态门无新增红）；其余标注「待校准 + 解锁条件」并写入 closure-report（不做无同轮实测的阈值承诺）。

## 3. 验证

- 新增测试：`cargo test -p parliament --test pipeline_equivalence` 3 passed；immune/voting 单测 3 passed（filter 验证）；`cargo fmt -p parliament -- --check` rc=0（fmt 归一化后复跑）；`cargo clippy -p parliament --all-targets -- -D warnings` rc=0。
- bench 日志：`tmp/l8-baseline-2026-12-17/bench/{debate.log,budget_compute.log,_summary.txt,bench-summary.txt}`。

## 4. 回滚

- 测试改动：`git revert 2b5f53b4`（不动生产）；bench 无生产改动；`perf_thresholds.toml` 未改。
