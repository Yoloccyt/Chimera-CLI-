# ADR-399 · L8 Round 3 减法、Critical 双通道去重、熵桶一致化与公开类型消歧（R3-T1~T4 / T6 / T7）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round3` ｜ 波次：L8 Round 3（R3-T1~T4 / R3-T6 / R3-T7）
> 上游：L8 Round 3 实施计划（已批准，2026-12-17）｜ `docs/reports/l8-round2-closure-report.md` §7（Q-R2-4 / T6 parked / T4 parked）
> 相关 ADR：ADR-046（决策 9）、ADR-385（D2 C-01/C-02）、ADR-394（D3 callback 过渡表述）、ADR-397、ADR-398

## 0. 取号证据

- 磁盘现取：`ls docs/architecture/ADR-*.md` 最大主编号 = 398（ADR-398 同日落盘）；`ADR-399` 无文件占用。
- 索引：`grep "ADR-399" docs/architecture/adr_index.md` 本提交前 0 命中；`docs/architecture` 全域 0 命中。
- 相关提交：`3da9e259`（R3-T1）、`de1197de`（R3-T3）、`3fc088a7`（R3-T2/T4）、`af587102`（R3-T5 ADR-398）；本 ADR 与收口报告随 T7 文档提交落盘。

## 1. 背景

Round 2 收口后 L8 仍留有四项可在两 crate 内闭环的缺陷/债务：

1. `DecbCostCallback`（`crates/decb-governor/src/cost_callback.rs:28-66`）零生产构造，仅自身单测与对拍测试使用；保留会维持双路径成本记账错觉（Q-R2-4，ADR-394 D3 曾暂缓删除）。`serde_json` 在 `decb-governor/src` 仅 `#[cfg(test)]` 使用。
2. `ImmuneSystem::new` 同时订阅 Critical mpsc 与 Normal broadcast（`immune_system.rs:437-475`），两者均调 `StabilityMirror::update_from_event`；`SkepticVeto`/`VetoOverridden`/`BudgetExceeded`/`AgentTaskFailed` 等 Critical 事件经双通道到达时计数/滑窗双计（Round 2 T6 parked）。
3. `VoteCounter::compute_quality` 只把 `is_reject()`/`is_approve()`（容差 1e-6）计入熵桶，而 `compute_weighted_approval` 按 `position` 数值加权；`0.25`/`0.75` 等非规范 position 计入赞成率却不进熵桶（Round 2 T4 parked）。
4. 三组公开同名类型（C-01/C-02）：`ParadoxRiskReport`×2（`immune_system/types.rs:172` vs `paradox_dashboard.rs:244`）、`ProbeType`×2（`immune_system/types.rs:31` vs `ahirt.rs:44`）、`Severity`×2（`immune_system/types.rs:77` vs `veto.rs:86`）；ADR-385 D2 当时不改名，登记后续大版本迁移。本轮按用户裁决以「新名 + `#[deprecated]` 类型别名」过渡实施。

## 2. 决策

- **D1 删除 `DecbCostCallback`（BREAKING，Q-R2-4）**：
  - 删除 `crates/decb-governor/src/cost_callback.rs`（含 4 单测）与 `lib.rs` 的 `pub mod cost_callback` / `pub use DecbCostCallback`；`BudgetConsumption::from_session_micro`（÷ `MICRO_PER_CENT=10_000`）为唯一换算入口，`spawn_cost_subscriber` 为唯一生产成本记账路径。
  - `crates/decb-governor/tests/cost_accounting_parity.rs` 改写为 `tests/cost_accounting.rs`（4 条：`from_session_micro_units_and_ttft_excluded` + `subscriber_records_micro_cost_as_cents` / `subscriber_accumulates_multiple_sessions` / `subscriber_ignores_zero_cost_and_ttft_is_not_context_load`）。
  - `serde_json` 从 `[dependencies]` 移至 `[dev-dependencies]`（仅测试使用，直接 normal 依赖去掉该键）。
  - G-175 C2 重写为「单路径 + 禁重引入」：`from_session_micro` 必须除以 `MICRO_PER_CENT` 且仅 `cost_subscriber.rs` 调用；`cost_callback.rs` **缺失为预期态（不判 2）**，存在或生产码（剥离注释/字符串/`#[cfg(test)]`）残留 `DecbCostCallback`/`cost_callback` 即 rc=1；保留 `context_load_count: ttft_ms` 禁令；selftest 35/35（删 2 条旧 callback 用例 + 加 2 条负控）。
  - `decb-governor` 测试：133 → **132 passed / 0 failed / 3 ignored**（lib 111→107，集成 21→24，doctest 1）。
  - **部分废止 ADR-394 D3 中「保留 callback 过渡」表述**：该保留项已按 Q-R2-4 在本轮物理删除；ADR-394 原文不改。
- **D2 Critical 双通道去重（Round 2 T6 parked）**：
  - `immune_system.rs` 新增私有 `const EVENT_DEDUP_CAPACITY: usize = 4096;`（对齐 event-bus `CRITICAL_CHANNEL_CAPACITY = 4096`，避免积压时旧 `event_id` 被提前淘汰二次计数）、`EventIdDedup { capacity, seen: HashSet<Uuid>, ring: VecDeque<Uuid> }`（`mark_if_new` 单锁内查+插+满淘汰最旧，O(1)）与 `record_event_once(mirror, dedup, event, now_ms)`。
  - `ImmuneSystem::new` 的两条消费任务共享 `Arc<std::sync::Mutex<EventIdDedup>>`；Critical 事件全厚度放行、Normal 事件经膜档过滤后，统一按 `event.metadata().event_id`（`Uuid`）去重再写入镜像；毒锁 `unwrap_or_else(|e| e.into_inner())` 自愈，不跨 `.await`。
  - **不修改** `StabilityMirror::update_from_event` 公开语义（直接调用/合成时间戳单测不受影响）；`CapabilityFrozen` 不在 mpsc 清单只走 broadcast，不受去重影响。
  - 前提（已核实）：`bus/subscribe.rs::send_critical_mpsc(&event)` 与 `bus/publish.rs` 的 broadcast 为同一事件克隆，`EventMetadata.event_id` 相同；若未来发布路径重建 `event_id`，替代键（variant+quest_id+单调 ts）须另行 ADR。
  - 新增测试（3 条）：`event_id_dedup_marks_once_and_evicts_oldest`、`double_channel_critical_event_counted_once`、`critical_membrane_events_bypass_filter_after_dedup`。
- **D3 非规范 `Opinion.position` 熵桶一致化（Round 2 T4 parked）**：
  - `voting.rs::compute_quality`：`is_abstain()` 优先累加 `abstain_weight`；**非弃权**意见按 `position > 0.5` 入 `w1`，否则入 `w0`。canonical `{0, 0.5, 1}` 结果逐位不变；`0.25`/`0.75` 与加权赞成率同口径入桶；字面量 `NaN` 落 `else` → `w0`（fail-closed）。
  - 同步 `ConsensusQualityMetrics.divergence` 与 `Opinion.position` rustdoc；新增 `non_canonical_position_buckets_into_divergence`；`compute_weighted_approval`/`is_approve`/`is_reject`/`is_abstain`/`RATE_EPSILON` 不改。
- **D4 公开类型消歧（C-01/C-02，替代 ADR-385 D2 的“不改名”临时裁决）**：
  - `immune_system::types::ProbeType` → `ImmuneProbeType`；`Severity` → `ParadoxSeverity`；`paradox_dashboard::ParadoxRiskReport` → `ParadoxDashboardReport`。
  - 旧名仅在定义模块内保留 `#[deprecated(note = "renamed to <新名>; old alias removed in next major")] pub type <旧名> = <新名>;`，保留源码兼容至下一 major（移除条件：下一 major 发布前公告）。
  - **不变**：根导出 `parliament::ProbeType`（ahirt 版）、`parliament::Severity`（veto 版）、`parliament::ParadoxRiskReport`（免疫版）；枚举变体集与 `#[non_exhaustive]`（ADR-046 决策 9 语义不变）；`chimera-mas` 源码不改（只重导出免疫版 `ParadoxRiskReport/ParadoxProbe/ParadoxReport`）。
  - 内部所有使用迁移新名以避免 `-D warnings` 下 deprecated 警告；新增 3 条 `#[allow(deprecated)]` 别名解析测试（`deprecated_alias_{probe_type_resolves_to_immune_probe_type,severity_resolves_to_paradox_severity,dashboard_report_resolves_to_new_type}`）。
- **D5 文档与门禁台账**：`scripts/check_l8_governance_invariants.py` C2 文案/逻辑与 `scripts/gate_manifest.toml` G-175 note/spec_ref 同步；`docs/architecture/CODE_WIKI.md` §3.8 更新 `decb-governor` 关键类型/依赖并追加「L8 Parliament Round 3 收口」小节；`adr_index.md` 追加 Round 3 登记段（ADR-398/399）；`.trae/specs/deep-refactor-l8-parliament-layer/checklist.md` 顶部加状态指针（不伪造 `[x]`）；`CHANGELOG.md` 本地 Unreleased 记录 BREAKING（按仓规不入库不暂存）。
- **D6 Bench 校准（单轮 pre/post，诚实标注）**：保存基线 `l8-r3-pre`（2026-12-17 22:58:01–23:02:39）与 `l8-r3-post`（23:15:47–23:20:57），4 组 bench 全 rc=0；`debate` 最高中位 `deliberate_concurrent_10 27.704 µs < 100 µs` CI 门；`deliberate_low_risk +2.34%`（≤5%）、`deliberate_full_50tasks -2.62%`；`deliberate_veto_path +13.85%`（3.337→3.799 µs）、`compute_budget/urgent +5.15%`（52.291→54.983 ns）、`paradox_dashboard_risk_level +9.85%`（5.133→5.638 ns）、`deliberate_simplified_with_subscriber -6.02%` 标 **`[待校准]`**（单轮跨时段对照，非交错 3 轮同机 A/B）。不修改 `perf_thresholds.toml`/`bench_inventory_freeze.txt`/`bench_check.yml`（含 L6/L7 在途 hunk 且三源须同批）；`budget_compute`/`variant_route` 升格登记为 **Q-R3-1**（前置：L6/L7 工作树收口 + 安静机器 3 轮交错 A/B）。
- **D7 提交组织**：按可独立回滚原则拆 `3da9e259`（T1）→ `de1197de`（T3）→ `3fc088a7`（T2+T4，因 `immune_system.rs` 同文件链合并）→ `af587102`（T5）→ 本 T6/T7 文档提交；混合台账（`CODE_WIKI.md`/`adr_index.md`/`gate_manifest.toml`）仅按 hunk 暂存 L8 内容，保留 L6/L7 在途改动。

## 3. 验证

- `cargo test -p parliament -p decb-governor --no-fail-fast --jobs 2`：**946 passed / 0 failed / 8 ignored**（parliament 814 = lib 642 + 集成 163 + doctest 9，ignored 5；decb 132 = lib 107 + 集成 24 + doctest 1，ignored 3）。
- `cargo clippy -p parliament -p decb-governor --all-targets --jobs 2 -- -D warnings` rc=0；`cargo fmt -p parliament -p decb-governor -- --check` rc=0。
- `cargo check -p chimera-mas --all-targets --jobs 2` rc=0；`cargo test -p chimera-mas --test immune_system_facade_test --jobs 2` 7/7。
- `py -3 scripts/check_l8_governance_invariants.py` rc=0（C1~C5 全 PASS，C2 新标签「DECB 成本单路径与禁重引入」）；`--selftest` 35/35。
- `py -3 scripts/adr_index_sync.py` rc=0（0 BROKEN / 0 UNINDEXED）；`py -3 scripts/check_manifest_schema.py` rc=0；`bash scripts/check_dependency_rules.sh` rc=0（48/48）；`py -3 scripts/check_impl_maturity_claims.py` L8 计数不变（`NOT-IMPL-CN=3`、`PLACEHOLDER-CN=10`）；`py -3 scripts/audit_fnlen.py --check` L8 零新增（仅既有两个新增红与一个增长在 `chimera-cli`）；`bash scripts/check_lock_await.sh` L8 零 finding（全仓既有 3 条非 L8 红不改）。
- `cargo tree -p decb-governor --depth 1 -e normal` 直接依赖无 `serde_json`；`cargo tree -p parliament -e normal,build -i async-trait` 零命中。

## 4. 回滚

- 逐提交回滚：`git revert 3da9e259`（T1，含 G-175 C2 与测试恢复）、`git revert de1197de`（T3）、`git revert 3fc088a7`（T2+T4）、`git revert af587102`（T5 ADR-398）、`git revert <T6/T7-docs-sha>`（ADR-399、收口报告与台账 L8 hunk）。
- 数据/配置兼容：无 DB schema、无 YAML、无 `NexusEvent` 变体增删；`DecbCostCallback` 硬删除为唯一 BREAKING（仓内生产零调用，仓外不可证登记为已知限制）；三组类型改名有 deprecated 别名保留，保持源码兼容。
