# L8 Parliament Round 3 收口报告（ADR-398 / ADR-399）

- **日期**：2026-12-17
- **分支**：`refactor/l8-parliament-round1`
- **基线 HEAD**：`1379328d`（Round 2 A-24 完成态）
- **提交链**：`3da9e259`（R3-T1）→ `de1197de`（R3-T3）→ `3fc088a7`（R3-T2/T4）→ `af587102`（R3-T5 ADR-398）→ 8495d2f3（R3-T6/T7）
- **变更 ID**：`deep-refactor-l8-parliament-round3`
- **工具链**：`rustc 1.97.1 (8bab26f4f 2026-07-14)` / `cargo 1.97.1`（`stable-x86_64-pc-windows-gnu`）；全部 cargo 命令 `--jobs 2`、`CARGO_INCREMENTAL=0`、`RUST_MIN_STACK=33554432`

---

## 1. 执行摘要与测试基线对照

Round 3 按「T1 删死 API / T3 熵桶一致化 / T2+T4 双通道去重与类型消歧 / T5 边界 ADR / T6 bench 校准 / T7 收口台账」收口。

| Crate / 验证面 | Round 2 末（`1379328d`） | Round 3 后 | 变化与说明 |
|---|---:|---:|---|
| `parliament` passed / failed / ignored | 807 / 0 / 5 | **814 / 0 / 5** | +7（lib 635→642：T2 +3、T3 +1、T4 +3；集成 163 + doctest 9 不变） |
| `decb-governor` passed / failed / ignored | 133 / 0 / 3 | **132 / 0 / 3** | lib 111→107（删 4 条 callback 单测）；集成 21→24（对拍 1 条改写为 `cost_accounting.rs` 4 条）；doctest 1 |
| 合计 L8 | 940 / 0 / 8 | **946 / 0 / 8** | 0 failed；ignored 不增 |
| `chimera-mas immune_system_facade_test` | 7 / 0 / 0 | **7 / 0 / 0** | 类型改名经 deprecated 别名无破坏 |
| `audit_fnlen.py --check` L8 | 0 命中 | **0 命中** | 仅既有两个 NEW + 一个 GROWTH 在 `chimera-cli`（不归本轮） |
| G-175 真树 / selftest | rc=0 / 35/35 | **rc=0 / 35/35** | C2 标签改为「DECB 成本单路径与禁重引入」；selftest 删 2 加 2 |
| L8 成熟度计数 | NOT-IMPL-CN=3 / PLACEHOLDER-CN=10 | **不变** | `check_impl_maturity_claims.py` L8 与基线一致 |

---

## 2. 全链路追踪矩阵（F-R3-01~07 → 提交 → 测试 → 结果 → ADR → 回滚点）

| 诊断 ID | 代码证据（R3 后） | 变更项（任务） | 提交 SHA | 关键测试 | 验收结果 | ADR | 原子回滚点 |
|---|---|---|---|---|---|---|---|
| **F-R3-01** | `crates/decb-governor/src/cost_callback.rs` 已删；`lib.rs` 去导出；`tests/cost_accounting.rs`；G-175 C2（`scripts/check_l8_governance_invariants.py`） | R3-T1：删 `DecbCostCallback`/`cost_callback.rs`（BREAKING）；`from_session_micro` 单路径；`serde_json` 移 dev-deps；G-175 C2 单路径+禁重引入 | `3da9e259` | `tests/cost_accounting.rs` 4 条；G-175 selftest 35/35 | 通过；decb **132/0/3**；G-175 C2 PASS | ADR-399 D1/D5（部分废止 ADR-394 D3 过渡表述） | `git revert 3da9e259` |
| **F-R3-02** | `parliament/src/immune_system.rs` `EVENT_DEDUP_CAPACITY=4096` / `EventIdDedup` / `record_event_once`；`ImmuneSystem::new` 双任务共享 | R3-T2：Critical 双通道按 `EventMetadata.event_id` 去重（仅消费任务；`update_from_event` 语义不变） | `3fc088a7` | `event_id_dedup_marks_once_and_evicts_oldest`、`double_channel_critical_event_counted_once`、`critical_membrane_events_bypass_filter_after_dedup` | 通过；同一 Critical 事件双通道只计 1 次；已有 mirror 测试全绿 | ADR-399 D2 | `git revert 3fc088a7` |
| **F-R3-03** | `parliament/src/voting.rs` `compute_quality` 非弃权按 `position > 0.5` 分侧；rustdoc `ConsensusQualityMetrics.divergence` / `Opinion.position` | R3-T3：非规范 position 入熵桶（canonical 结果不变；NaN→w0 fail-closed） | `de1197de` | `non_canonical_position_buckets_into_divergence`；既有 `non_canonical_position_consistent_between_tally_and_quality` / proptest | 通过；voting 子集与全量 lib 642 绿 | ADR-399 D3 | `git revert de1197de` |
| **F-R3-04** | `immune_system/types.rs` `ImmuneProbeType` / `ParadoxSeverity` + deprecated alias；`paradox_dashboard.rs` `ParadoxDashboardReport` + alias；`debate/mod.rs`、`lib.rs` 注释同步 | R3-T4：三组同名类型消歧（新名 + deprecated 别名；根导出/变体集不变） | `3fc088a7` | 3 条 `deprecated_alias_*` 解析测试；`chimera-mas` facade 7/7；clippy `-D warnings` 0 | 通过；crate 内零 deprecated 警告 | ADR-399 D4 + ADR-398 D9 | `git revert 3fc088a7`（与 T2 同提交） |
| **F-R3-05** | `ADR-398-l8-boundary-responsibility-and-open-questions.md`；`adr_index.md` Round 3 登记段 | R3-T5：L8 边界契约 + Q-R2-1/2/3 + T-15 研究面 + 事件契约 + auditor 注释残留裁决（跨层本轮不改） | `af587102` | `adr_index_sync.py` rc=0；`check_doc_consistency.ps1` rc=0 | 通过 | ADR-398 | `git revert af587102` |
| **F-R3-06** | `tmp/l8-r3-baseline-2026-12-17/{bench-pre.log,bench-post.log,bench-compare.txt}`；`perf_thresholds.toml` 未改 | R3-T6：单轮 pre/post 校准（`l8-r3-pre` → `l8-r3-post`）；不升格 `budget_compute`/`variant_route`（Q-R3-1） | 8495d2f3 | 4 组 bench rc=0；`check_perf_redlines --static-only` rc=0 | 见 §3；超 ±5% 项标 `[待校准]`；`debate` CI 门 27.704 µs < 100 µs | ADR-399 D6 | 文档 revert（无生产改动） |
| **F-R3-07** | `ADR-399-*.md`；`CODE_WIKI.md` §3.8 Round 3 小节；`gate_manifest.toml` G-175 note/spec_ref；`checklist.md` 状态指针；`CHANGELOG.md`（本地） | R3-T7：ADR-399 + 收口报告 + 台账/索引/code wiki 同步 | 8495d2f3 | `adr_index_sync.py` / `check_manifest_schema.py` / `check_doc_consistency.ps1` rc=0 | 通过 | ADR-399 D5/D7 | 文档 revert |

---

## 3. Criterion Bench 对照（单轮 pre/post，非交错 A/B）

- **命令**：`cargo bench -p parliament --bench debate|variant_route|immune_system_probe --jobs 2 -- --save-baseline l8-r3-pre|l8-r3-post`；`cargo bench -p decb-governor --bench budget_compute --jobs 2 -- --save-baseline l8-r3-pre|l8-r3-post`
- **时间**：pre 2026-12-17 22:58:01–23:02:39；post 2026-12-17 23:15:47–23:20:57；全部 rc=0；日志 `tmp/l8-r3-baseline-2026-12-17/{bench-pre.log,bench-post.log,bench-compare.txt}`。
- **口径声明**：单轮跨时段对照，**不冒充同机交错 A/B**；|Δ|>5% 一律标 `[待校准]`（未改动 `perf_thresholds.toml` / `bench_inventory_freeze.txt` / `.github/workflows/bench_check.yml`）。

| Benchmark | `l8-r3-pre` 中位 | `l8-r3-post` 中位 | 变化率 | 判定 |
|---|---:|---:|---:|---|
| `deliberate_low_risk` | 9.177 µs | 9.391 µs | +2.34% | ≤+5%（单轮） |
| `deliberate_high_risk` | 5.123 µs | 5.229 µs | +2.08% | 噪声带内 |
| `deliberate_complex` | 6.989 µs | 6.875 µs | -1.63% | 持平 |
| `deliberate_concurrent_10` | 28.168 µs | 27.704 µs | -1.65% | **< 100 µs CI 门** |
| `deliberate_fastpath` | 5.147 µs | 5.173 µs | +0.51% | 持平 |
| `deliberate_simplified` | 7.826 µs | 8.092 µs | +3.39% | 噪声带内 |
| `deliberate_veto_path` | 3.337 µs | 3.799 µs | +13.85% | **`[待校准]`**（绝对 +0.46 µs） |
| `deliberate_full_with_subscriber` | 12.483 µs | 12.154 µs | -2.64% | 持平 |
| `deliberate_simplified_with_subscriber` | 11.330 µs | 10.648 µs | -6.02% | **`[待校准]`**（绝对 -0.68 µs） |
| `deliberate_full_50tasks` | 6.961 µs | 6.779 µs | -2.62% | 持平 |
| `deliberate_cache_hit` | 3.265 µs | 3.271 µs | +0.18% | 持平 |
| `publish_votecast_serial_5` | 3.297 µs | 3.204 µs | -2.83% | 持平 |
| `wid1_cross_vendor_overhead/deliberate_off` | 9.009 µs | 9.218 µs | +2.33% | 持平 |
| `wid1_cross_vendor_overhead/deliberate_with_cross_vendor` | 10.634 µs | 10.689 µs | +0.51% | 持平 |
| `adaptive_strategy_select` | 0.206 ns | 0.204 ns | -0.83% | 纯 CPU 持平 |
| `quality_trend_analyzer` | 18.063 ns | 18.023 ns | -0.22% | 持平 |
| `paradox_dashboard_update` | 11.837 ns | 11.754 ns | -0.70% | 持平 |
| `paradox_dashboard_risk_level` | 5.133 ns | 5.638 ns | +9.85% | **`[待校准]`**（绝对 +0.5 ns） |
| `compute_budget/simple` | 11.369 ns | 11.306 ns | -0.56% | 持平 |
| `compute_budget/complex` | 11.374 ns | 11.277 ns | -0.85% | 持平 |
| `compute_budget/urgent` | 52.291 ns | 54.983 ns | +5.15% | **`[待校准]`**（绝对 +2.69 ns） |
| `determine_tier` | 0.202 ns | 0.203 ns | +0.63% | 持平 |
| `record_consumption` | 11.010 ns | 11.308 ns | +2.71% | 持平 |
| `memory_paradox_probe_latency` | 140.589 ns | 145.135 ns | +3.23% | 噪声带内 |
| `reasoning_trap_probe_latency` | 233.727 ns | 229.255 ns | -1.91% | 持平 |
| `evolution_hack_probe_latency` | 143.540 ns | 143.550 ns | +0.01% | 持平 |
| `full_immune_system_assessment` | 855.832 ns | 840.366 ns | -1.81% | **< 10 µs 门** |
| `variant_pool/route_exact_64` | 3.695 µs | 3.641 µs | -1.46% | 持平 |
| `variant_pool/route_miss_64` | 88.471 ns | 88.360 ns | -0.13% | 持平 |
| `variant_pool/route_fallback_65` | 120.775 ns | 117.861 ns | -2.41% | 持平 |

---

## 4. 8 项核心性能指标验收表

| # | 指标 | 采样点 / 命令 | 实测（2026-12-17） | 判定 |
|---|---|---|---|---|
| 1 | 构建时间 / 依赖数 | `cargo check -p parliament -p decb-governor --all-targets --jobs 2`；`cargo tree -p decb-governor --depth 1 -e normal` | check rc=0；`decb-governor` 直接 normal 依赖去 `serde_json`（仅 dev）；`parliament` 生产/构建图零 `async-trait` | 依赖净减 **达标**；暖 check 3 轮 hyperfine **`[待校准]`** |
| 2 | 启动延迟 / 二进制体积 | `cargo build --release -p chimera-cli` + `chimera --version` | 本轮未测（避免与 L6/L7 在途组合根交织） | **`[待校准]`**（解锁：L6/L7 收口后） |
| 3 | 工具调用 / 审议延迟 | `cargo bench -p parliament --bench debate`；`--bench budget_compute`；`--bench immune_system_probe` | `debate` 最大中位 27.704 µs < 100 µs；`low_risk +2.34%`；`veto_path +13.85%`；`immune full_assessment 840.366 ns < 10 µs` | CI 门 **达标**；单轮 >±5% 项 **`[待校准]`** |
| 4 | 系统吞吐量 | `deliberate_full_50tasks`；`decb tests/concurrent.rs`（`#[ignore]` release） | `full_50tasks 6.779 µs`（-2.62%）；10,000 次记账 release 档未单独执行 | 吞吐持平；10k release **`[待校准]`** |
| 5 | CPU 利用率 | bench 期间 CPU time / wall time 采样 | 本轮未采样 | **`[待校准]`**（方法：3 轮交错时 `typeperf`/proc 采样） |
| 6 | 内存占用（RSS/堆） | 结构上界 + RSS 采样 | 硬上界不变（cache 10、窗口 256、veto 20、`EventIdDedup` 4096 槽 ≈ 常数 KB）；RSS 无基线 | 结构上界 **达标**；峰值 RSS **`[待校准]`** |
| 7 | 调度开销 | `variant_route` 3 项；govd `resource_wait_s`（本轮不改 govd） | route_exact_64 3.641 µs / miss 88.36 ns / fallback 117.86 ns | 读数值落盘；3 轮交错 A/B **`[待校准]`** |
| 8 | 失败率 / 正确率 | 全量测试 + G-175 + 新测试 | 946 passed / 0 failed / 8 ignored；G-175 35/35；去重/分桶/别名/成本记账断言全绿 | **达标** |

---

## 5. 未提交工作树边界（务必保留，勿误暂存）

| 文件 | 未提交内容 | 处置 |
|---|---|---|
| `docs/architecture/CODE_WIKI.md` | L6/L7 在途 hunk + 本批 `decb-governor` 行（`3da9e259` 时未入库）与 Round 3 小节 | 本批仅按 hunk 暂存 L8 内容（`decb-governor` 行 + Round 3 小节）；L6/L7 hunk 留工作树 |
| `docs/architecture/adr_index.md` | L6 在途 hunk（ADR-376~384） | 已按 hunk 暂存 ADR-398 行（`af587102`）与 ADR-399 行（8495d2f3）；L6 hunk 留工作树 |
| `scripts/gate_manifest.toml` | L7 G-173 块 + G-175 块（原 R2 遗留 NOW 带 R3 C2 note/spec_ref） | 本批按 hunk 暂存 G-175 块（含 R2 遗留与 R3 修订）；G-173/L7 顶 hunk 留工作树 |
| `scripts/impl_maturity_baseline.txt` | L7 在途 hunk（`mtpe-executor` / `ssra-fusion`） | 未触碰（L8 计数不变） |
| `CHANGELOG.md` | 本批 Round 3 条（本地单一事实源） | 按仓规不入库、不暂存 |
| `.trae/specs/deep-refactor-l8-parliament-layer/checklist.md` | 顶部状态指针（Round 1/2/3 收口说明） | `.trae/*` 在 `.gitignore` 内，仅本地落盘不入库 |
| L6/L7 在途源码与 ADR-376~384 | `crates/chimera-cli`、`gqep-executor` 等 | 与 L8 零交集，未暂存、未格式化 |

---

## 6. 验证清单（T9 终态实跑）

| 验证项 | 命令 | 结果 |
|---|---|---|
| L8 全量测试 | `cargo test -p parliament -p decb-governor --no-fail-fast --jobs 2` | rc=0；**946/0/8**（parliament 814/0/5；decb 132/0/3） |
| Clippy | `cargo clippy -p parliament -p decb-governor --all-targets --jobs 2 -- -D warnings` | rc=0（0 warnings） |
| Format | `cargo fmt -p parliament -p decb-governor -- --check` | rc=0 |
| chimera-mas 编译/契约 | `cargo check -p chimera-mas --all-targets --jobs 2`；`cargo test -p chimera-mas --test immune_system_facade_test --jobs 2` | rc=0；7/7 |
| G-175 真树 | `py -3 scripts/check_l8_governance_invariants.py` | C1~C5 全 PASS，rc=0（C2 新标签） |
| G-175 自证 | `py -3 scripts/check_l8_governance_invariants.py --selftest` | 35/35 |
| Manifest schema | `py -3 scripts/check_manifest_schema.py` | rc=0（172 gates） |
| ADR 索引双向 | `py -3 scripts/adr_index_sync.py` | rc=0（0 BROKEN / 0 UNINDEXED） |
| 文档一致性 | `powershell -NoProfile -File scripts/check_doc_consistency.ps1` | rc=0 |
| 依赖铁律 | `bash scripts/check_dependency_rules.sh` | rc=0（48/48 层映射） |
| 外→内环棘轮 | `py -3 scripts/check_outer_inner_ratchet.py` | rc=0（5=5） |
| 函数长度（L8） | `py -3 scripts/audit_fnlen.py --check` | L8 0 命中（既有 2 NEW + 1 GROWTH 在 `chimera-cli`，不归本轮） |
| 性能红线静态 | `py -3 scripts/check_perf_redlines.py --static-only` | rc=0 |
| 依赖使用/成熟度/可达性 | `check_declared_dep_usage.py` / `check_impl_maturity_claims.py` / `check_crate_reachability.py` / `check_src_module_reachability.py` | 见下（L8 计数不变；既有 `nexus-contracts` 红登记） |
| 锁跨 await | `bash scripts/check_lock_await.sh` | L8 0 finding；全仓既有 3 条非 L8 红（`chimera-cli/composition.rs:553`、`repo-wiki/hnsw.rs:126`、`seccore/sandbox.rs:172`）登记不改 |
| async-trait 生产图 | `cargo tree -p parliament -e normal,build -i async-trait` | 零命中 |
| Bench 复跑 | 4 组 `--save-baseline l8-r3-post` | 全 rc=0；见 §3 |

---

## 7. 延期 / 待确认事项

| 编号 | 事项 | 本轮裁决与解锁条件 |
|---|---|---|
| **Q-R3-1** | `budget_compute` / `variant_route` 升格 registered/CI 门（原 Q-R2-5） | 本轮只做单轮 pre/post 校准；升格挂起。解锁：L6/L7 工作树收口 + 安静机器交错 3 轮 A/B + `perf_thresholds.toml`/`bench_inventory_freeze.txt`/`bench_check.yml` 三源同批 |
| **Q-R3-2** | Q-R2-1（L4 能力冻结执行）/ Q-R2-2（`quest_loop.rs:416-448` 真实基线）/ Q-R2-3（DECB ↔ L9 准入 / ADR-333 `BudgetArbiter` 分界） | 仅 ADR-398 裁决登记，不动 L4/L5/L9/L10；待各 owner 立项 |
| **Q-R3-3** | `efficiency-monitor/src/auditor.rs:523` 注释仍提及已删 `DecbCostCallback`；docs 历史报告中的旧名引用 | 归 L9 owner 注释级同步；历史报告不改 |
| **Q-R3-4** | 仓外用户对 `DecbCostCallback` 的迁移 | 唯一迁移入口 `CHANGELOG.md` + ADR-399；仓内无生产引用可证 |
| **Q-R3-5** | `parliament` dev-dep `gsoe-evolution` 仍带 `async-trait` | 生产/构建图零命中；归 L5 批次 |
| **Q-R3-6** | `check_lock_await.sh` 全仓 3 条非 L8 既有红 | 不阻断本轮，另案治理 |
| **Q-R3-7** | Round 1 spec `checklist.md` 逐项勾选回写 | 本轮只加状态指针，不伪造 `[x]`；证据以两份收口报告为准 |

---

## 8. 回滚触发条件与一键回退命令

- **触发条件**：L8 测试非预期失败；G-175 真树或 selftest rc≠0；clippy `-D warnings` / fmt rc≠0；`check_dependency_rules.sh` / `check_manifest_schema.py` / `adr_index_sync.py` / `audit_fnlen.py --check`（L8 新增）任一 rc≠0；`debate` 中位 >100 µs 或同机 3 轮 A/B 确认可归因回退 >5%；`chimera-mas immune_system_facade_test` 失败；deprecated 警告在 `-D warnings` 下泄露。
- **整轮回滚（逆序，保留 L6/L7 工作树改动）**：
  ```bash
  git revert --no-edit <T6/T7-docs-sha> af587102 3fc088a7 de1197de 3da9e259
  cargo test -p parliament -p decb-governor --no-fail-fast --jobs 2
  ```
- **兼容性**：无 DB schema、无 YAML 新字段、无 `NexusEvent` 变体增删；三组类型改名保留 deprecated 别名；唯一硬删除 `DecbCostCallback`（仓内生产零调用）。
