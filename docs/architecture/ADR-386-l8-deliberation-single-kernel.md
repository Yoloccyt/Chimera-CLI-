# ADR-386 · L8 审议单内核与规范序（A-14 / A-15 / A-17）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-04 C3/C5 + S-12）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §3.2 / §5 / §7.1（E-01~E-10）
> 相关 ADR：ADR-385、ADR-387

## 1. 背景

原 `debate/mod.rs` 四条路径（`deliberate_fastpath/simplified/full/override`）各自实现"DebateStarted → 收集意见 → VoteCast → 计票 → DPO → ConsensusReached → finalize"；override 路径缺趋势/仪表盘收尾（D-05）；`FuturesUnordered` 完成序直接进入计票/哈希 → `decision_hash` 非确定（D-12）；缓存查询早于 Skeptic 且键无内容摘要（D-04）。

## 2. 决策

- **D1 审议单内核**：新增 `crates/parliament/src/debate/pipeline.rs`：`DeliberationPath{FastPath,Simplified,Full,Override}` + `DeliberationPlan` + `DeliberationProduct` + `Parliament::run_deliberation`；四路径共用同一内核，`finalize_deliberation` 统一收尾。事件顺序/标签逐字保持（`fast-path` / `simplified` / `full` / `full-override`）。
- **D2 槽位定序扇出**：新增 `debate/fanout.rs::collect_n`（有界 n 路、可选 deadline、超时 drop 未完成 future、`into_ordered` 按下标保序）；`collect_opinions_filtered` 按 `Role::all()` 槽位定序。
- **D3 缓存摘要 + Skeptic 前置 + override 绕过**：`DeliberationCache` 条目携带 `digest: Option<[u8;32]>`（新增 `get_with_digest`/`insert_with_digest`，旧 `get/insert` 兼容）；Skeptic 恶意意图检测移到缓存查询之前；override 路径不读不写缓存。
- **D4 override 统一 finalize**：override 成功路径走 `finalize_deliberation(..., cache=None, update_dashboard=true)`，与 full 路径仅差阈值（0.667）、标签（`full-override`）、无 cross-vendor 与不缓存。

## 3. 验证

- 提交：`bd168fb7`（A-14~A-17）+ `2b5f53b4`（tests/pipeline_equivalence.rs：E-01 精确三段序列 / E-02 3×VoteCast 规范序 / E-10 否决短路 SkepticVeto→CapabilityFrozen*→DebateCompleted）。
- `cargo test -p parliament` 739 passed / 0 failed / 5 ignored；`clippy -D warnings`/`fmt --check` rc=0。

## 4. 回滚

- `git revert bd168fb7 2b5f53b4`（单内核/扇出为新增文件，旧路径可从 revert 恢复）；无持久化数据。
