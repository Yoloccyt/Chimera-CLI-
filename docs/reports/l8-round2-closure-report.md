# L8 Parliament Round 2 收口报告（ADR-394~397）

- **日期**：2026-12-17
- **分支**：`refactor/l8-parliament-round1`
- **Round 2 BASE**：`4931df9c057af8d49ad80ced0ff5a0f63e1ca703`（Round 1 A-23 完成态）
- **T9 代码提交**：`f7a3c0e7`（`refactor(l8): R2-T9 拆分超长函数并清零评审 Minor 项`）
- **T9 文档提交**：本报告与 ADR-394~397、`adr_index.md`、`CODE_WIKI.md` 同批提交（`docs(l8): R2-T9 ADR-394~397 落盘、CODE_WIKI Round 2 同步与收口报告`，SHA 见 `git log -1`）
- **变更 ID**：`deep-refactor-l8-parliament-round2`
- **工具链**：`rustc 1.97.1 (8bab26f4f 2026-07-14)` / `cargo 1.97.1`（`stable-x86_64-pc-windows-gnu`），全部 cargo 命令 `--jobs 2`、`CARGO_INCREMENTAL=0`、`RUST_MIN_STACK=33554432`

---

## 1. 执行摘要与测试基线对照

Round 2 按 `T0 → (T1→T2) → T3 → T4 → T5 → T6 → T7 → T8 → T9` 串行收口，完成 DECB 预算/成本闭环、审议否决/升档/悖论信号闭环、变体安全与研究面 fallible 契约、状态机/并发卫生/零拷贝扇出/去 `async-trait` 五大改造，新增 G-175 五条静态治理不变量，并在 T9 将生产面 **>100 行函数清零**、**T0~T8 评审 Minor 全清零**。

| Crate / 验证面 | Round 1 末（ADR-393） | T0 pre（`4931df9c`） | T9 post（`f7a3c0e7`） | 变化与说明 |
|---|---:|---:|---:|---|
| `parliament` passed / failed / ignored | 739 / 0 / 5 | 745 / 0 / 5 | **807 / 0 / 5** | 较 T0 净增 **+62** 条测试，ignored 不增（lib 635 + 集成 163 + doctest 9） |
| `decb-governor` passed / failed / ignored | 123 / 0 / 3 | 123 / 0 / 3 | **133 / 0 / 3** | 较 T0 净增 **+10** 条测试，ignored 不增（lib 111 + 集成 21 + doctest 1） |
| 根 E2E `week5_event_flow` | — | — | **4 / 0 / 0** | `BudgetExceeded` 边沿触发注释同步，断言未改 |
| 根 E2E `trinity_loop_e2e` + `variant_governance_e2e` | — | — | **5 / 0 / 0**（T7 实测） | `SmokeResults` 增字段后组合根兼容 |
| `chimera-mas` `immune_system_facade_test` | — | — | **7 / 0 / 0**（T6 实测） | `ImmuneSystem::membrane_thickness()` 签名零破坏 |
| 生产函数 >100 行（`blank_rust` + `test_tail_mask`） | 7 个 100~200 行 | 7 个 100~200 行 | **0 个** | 另 `audit_fnlen.py` >200 行红线保持 **0** |
| `parliament` 成熟度计数（`check_impl_maturity_claims.py --emit`） | `NOT-IMPL-CN=3`、`PLACEHOLDER-CN=10` | 同左 | **同左（不变）** | 规则式 Opinion 真实占位披露保留，未为降计数删注释；`impl_maturity_baseline.txt` 无需改动 |

> **前序报告口算订正**：T8 报告散文记 `parliament` 为「815 passed」，按 `acee19e7` 源码测试属性与 T9 实测日志（`tmp/l8-r2-baseline/t9-test.log`）逐 target 求和核对，`acee19e7` 实为 **806 passed**（lib 634 + 集成 163 + doctest 9；`Doc-tests decb_governor` 的 1 条在联合运行时位于 parliament 段内，易造成误加）；T9 新增 `veto::tests::test_default_rules_preserve_exact_category_and_pattern_order`（+1）后为 **807 passed**。本报告一律以实际执行日志求和为准。

---

## 2. 全链路追踪矩阵（F-01~F-12 → 提交 → 测试 → 结果 → ADR → 回滚点）

| 诊断 ID | 代码证据（T9 后行号） | 变更项（任务） | 提交 SHA | 关键测试用例 | 验收结果 | ADR | 原子回滚点 |
|---|---|---|---|---|---|---|---|
| **F-02** | `decb-governor/src/governor.rs` `is_critical_escalation` / `commit_tier_transition` / `OverflowLatch` | T1：临界降级豁免切档冷却；同步/后台监控单源化；`BudgetExceeded` 边沿锁存；`validate` / `record_consumption` 拆分 | `23d7a885`、`1128df24` | `critical_escalation_bypasses_tier_cooldown`、`non_critical_switch_still_respects_cooldown`、`budget_exceeded_is_edge_triggered_across_sustained_overflow`、`overflow_monitor_publishes_real_coefficient_and_budget_exceeded` | 通过；decb 130 passed（T1 末）→ 133 passed（T9）；G-175 C1 PASS | ADR-394 | `git revert 1128df24 23d7a885` |
| **F-03** | `decb-governor/src/types.rs` `BudgetConsumption::from_session_micro`；`cost_callback.rs`；`cost_subscriber.rs` | T2：统一微元→美分（`÷ MICRO_PER_CENT=10_000`）唯一入口；剥离 `ttft_ms` 误计 `context_load_count` | `1115bba4` | `tests/cost_accounting_parity.rs::callback_matches_subscriber_for_same_micro_cost`、`from_session_micro` 边界单测、真实毒锁恢复测试 | 通过；单位偏差率 **0%**；G-175 C2 PASS | ADR-394 | `git revert 1115bba4` |
| **F-01 / F-05** | `parliament/src/debate/pipeline.rs:104` `run_deliberation`；`veto.rs:161` `VetoReason::skeptic_vote_reject`；`strategy_cap.rs` `max_strategy` | T3：投票期 `Consensus::Vetoed` 补齐 `SkepticVeto`→`CapabilityFrozen*` 与统一冻结集；`min(max(policy, floor), cap)` 单次合成 | `54160150`、`cf1e40c8` | `pipeline_equivalence.rs::voting_phase_veto_emits_skeptic_veto_and_capability_frozen`、`high_risk_escalates_*`、`medium_risk_never_takes_fastpath` | 通过；投票期否决事件漏发率 **0%**；G-175 C3 PASS | ADR-395 | `git revert cf1e40c8 54160150` |
| **F-07** | `parliament/src/types.rs` `Opinion` 校验；`voting.rs` `RATE_EPSILON`；`config.rs`；`adaptive_strategy.rs` | T4：权重/投票位置/风险分非有限 fail-closed；60% 阈值 f32 容差 | `7c9b9e46` | `validate_rejects_nan_weights`、`exact_sixty_percent_*`、非有限风险分拒绝测试 | 通过；`ParliamentError::InvalidInput` 契约统一 | ADR-395 | `git revert 7c9b9e46` |
| **F-06** | `parliament/src/paradox_dashboard.rs` `ParadoxSignals` / `update_signals`；`debate/mod.rs` `veto_window`（20 槽） / `paradox_report()` | T5：接 `last_ratio()` 真实协调比率 + 20 槽否决滑窗 + 健康分；`ParadoxRiskAlert` 真实触发字段 + `#[serde(default)]` | `b4d53e6d`、`040f11be` | `wall_clock_latency_does_not_trigger_*`、`alert_reports_actual_*`、`tests/quality_paradox_e2e.rs`（5 条全链路） | 通过；旧快照 serde 兼容 | ADR-395 | `git revert 040f11be b4d53e6d` |
| **F-04 / F-09** | `parliament/src/adjudicator.rs:138`；`variant_pool.rs` `VariantAdmissionTicket`；`mappo.rs`；`sharp.rs` | T7：三类 Security 一票否决；入池凭证与同 ID 容量/非有限守卫；MAPPO/SHARP fallible（研究面 BREAKING） | `13f43a6a`（+ T9 rustdoc `f7a3c0e7`） | `security_concerns_trigger_veto_*`、`adjudicator_test.rs`、`l8_refactor_test.rs`、`mappo_sharp_e2e_test.rs`（n=1/8、重复、空集、NaN/∞） | 通过；根 E2E 5/5；R2 冻结未引入训练 | ADR-396 | `git revert 13f43a6a` |
| **F-08** | `parliament/src/immune_system.rs` `StabilityMirror`；`immune_system/membrane.rs` `adjust_for_risk` / `allows_normal_event` | T6：删除重复 `AtomicU8`，单原子 `fetch_update` CAS；单调 `Instant` 原点 + `fetch_max`；Critical 膜过滤非关键 Normal | `9b4f395b`（+ T9 测试去跳过 `f7a3c0e7`） | `concurrent_thicken_thin_is_linearizable`、`adjust_membrane_keeps_single_source_of_truth`、`out_of_order_event_does_not_rewind_budget_window`、`critical_membrane_filters_nonessential_normal_events`、两个 monotonic-expiry 测试 | 通过；`chimera-mas` facade 7/7；`immune_probe` 712.85 ns < 10 µs；G-175 C5 PASS | ADR-397 | `git revert 9b4f395b` |
| **F-10 / F-11** | `parliament/src/reasoning.rs` `DeliberationTrace`；`types.rs` `DeliberationCache`；`debate/mod.rs` 借用扇出；`conflict_arbitration.rs` 手写 boxed future | T8：`DeliberationTrace` 接入生产（新增 `FastPathResolved`、`Voting→Vetoed`）；`VecDeque` 同提案替换；零拷贝借用扇出；去 `async-trait` | `acee19e7` | `deliberation_trace_covers_fastpath_simplified_full_and_veto`、`deliberation_trace_rejects_out_of_order_step_without_mutating_state`、`cache_replaces_same_proposal_without_evicting_others`、`collect_opinions_borrows_quest_without_clone` | 通过；`cargo tree -p parliament -e normal,build -i async-trait` 零命中；`deliberate_full_50tasks` -38.8%（T8 A/B）；G-175 C4 PASS | ADR-397 | `git revert acee19e7` |
| **F-12** | `scripts/check_l8_governance_invariants.py`；`debate/{mod,pipeline,ops}.rs`；`veto.rs:317` `default_rules` | T0/T9：G-175 C1~C5 门禁 + C2/C3 加固；5 个超长函数拆分（>100 行归零）；T0~T8 评审 Minor 清零 | `ff787e7e`、`f7a3c0e7`（+ T9 docs 提交） | `--selftest` **35/35**（含非 UTF-8 rc=2、仅剩 helper 定义 rc=1）；`test_default_rules_preserve_exact_category_and_pattern_order`；8 变体 `reasoning_proptest` | 通过；G-175 真树 rc=0；生产面 >100 行函数 **0**；clippy/fmt/manifest/deps/ratchet 全 rc=0 | ADR-394~397 | `git revert <T9-docs> f7a3c0e7 ff787e7e` |

---

## 3. Criterion Bench 对照（`l8-r2-pre` vs `l8-r2-post`）

- **命令**：
  - `cargo bench -p parliament --bench debate --jobs 2 -- --save-baseline l8-r2-pre`（T0，`4931df9c`）/ `--save-baseline l8-r2-post`（T9，`f7a3c0e7`）
  - `cargo bench -p decb-governor --bench budget_compute --jobs 2 -- --save-baseline l8-r2-pre` / `--save-baseline l8-r2-post`
- **退出码**：两轮两条命令均 **rc=0**（23/23 项全部完成）。
- **参数**：criterion 默认档（warm-up 500 ms，100 samples，测量 ~5 s/项）。
- **日志**：`tmp/l8-r2-baseline/{debate-pre.log,budget-compute-pre.log,debate-post.log,budget-compute-post.log,bench-summary.json,bench-summary-post.json}`。

### 3.1 `parliament --bench debate`（18 项，中位数）

| Benchmark | `l8-r2-pre` 中位数 | `l8-r2-post` 中位数 | 变化率 | 归因与判定 |
|---|---:|---:|---:|---|
| `deliberate_low_risk` | 7.720 µs | 8.862 µs | +14.78% | 5 角色 + DPO 路径；单轮非交错对照超 +5%，标 **`[待校准]`**（见 §3.3） |
| `deliberate_high_risk` | 3.613 µs | 5.225 µs | +44.61% | 5 角色 Skeptic Reject（无 DPO）；异步公共路径整体偏移同上 **`[待校准]`** |
| `deliberate_complex` | 5.779 µs | 6.521 µs | +12.83% | 7 任务 Deep 模式 5 角色；同上 **`[待校准]`** |
| `deliberate_concurrent_10` | 21.147 µs | 28.577 µs | +35.14% | 10 任务 `tokio::spawn` 并发；仍 **< 100 µs** CI 阻塞门；`**[待校准]**` |
| `deliberate_fastpath` | 3.581 µs | 5.051 µs | +41.05% | 0 角色直接决议；与 `cache_hit` 差值恒定（pre 1.81 µs / post 1.78 µs），`**[待校准]**` |
| `deliberate_simplified` | 6.499 µs | 7.691 µs | +18.34% | 3 关键角色；`**[待校准]**` |
| `deliberate_veto_path` | 3.579 µs | 3.282 µs | **-8.30%** | Layer-0 前置否决短路（<10 ms 设计目标余量充足） |
| `deliberate_full_with_subscriber` | 10.179 µs | 12.205 µs | +19.90% | 5 角色 + EventBus 订阅者；< 100 µs；`**[待校准]**` |
| `deliberate_simplified_with_subscriber` | 8.422 µs | 11.053 µs | +31.24% | 3 角色 + EventBus 订阅者；< 100 µs；`**[待校准]**` |
| `publish_votecast_serial_5` | 1.875 µs | 1.791 µs | -4.45% | 5 条 VoteCast 串行发布，略降 |
| `deliberate_full_50tasks` | 9.094 µs | 6.752 µs | **-25.76%** | T8 零拷贝借用扇出消除 50 任务 × 5 角色 `Quest`/`Proposal` 深拷贝（较 T7 的 11.128 µs 降 **-38.8%**，p<0.05） |
| `deliberate_cache_hit` | 1.771 µs | 3.274 µs | +84.84% | 绝对增量 +1.50 µs，与 `fastpath` 增量（+1.47 µs）几乎一致；T7→T8→T9 为 3.184→3.220→3.274 µs（+1.4%~1.7%，噪声带内），`**[待校准]**` |
| `adaptive_strategy_select` | 207.56 ps | 205.33 ps | -1.07% | 纯 CPU 选择器，持平 |
| `quality_trend_analyzer` | 21.179 ns | 18.055 ns | **-14.75%** | 纯 CPU 20 条窗口 + 异常检测，改善 |
| `paradox_dashboard_update` | 3.030 ns | 11.751 ns | +287.76% | T5 由单比率比较改为 `ParadoxSignals` 三信号快照 + 归一化主信号选择，绝对增量 **+8.72 ns/次审议** |
| `paradox_dashboard_risk_level` | 203.17 ps | 5.174 ns | +2446.78% | T5 `risk_level_for_signals` 构造三信号结构并逐一判定，绝对增量 **+4.97 ns/次**，相对审议 µs 级可忽略 |
| `wid1_cross_vendor_overhead/deliberate_off` | 7.763 µs | 8.778 µs | +13.08% | 跨厂商关闭对照组，与 `low_risk` 同步偏移 **`[待校准]`** |
| `wid1_cross_vendor_overhead/deliberate_with_cross_vendor` | 9.415 µs | 10.268 µs | +9.06% | on/off 差值 pre 1.65 µs → post 1.49 µs（跨厂商开销未增） |

### 3.2 `decb-governor --bench budget_compute`（5 项，中位数）

| Benchmark | `l8-r2-pre` 中位数 | `l8-r2-post` 中位数 | 变化率 | 判定 |
|---|---:|---:|---:|---|
| `compute_budget/simple` | 11.475 ns | 11.361 ns | -0.99% | 持平（远优于 <1 ms 设计目标） |
| `compute_budget/complex` | 11.427 ns | 11.310 ns | -1.02% | 持平 |
| `compute_budget/urgent` | 53.126 ns | 52.205 ns | -1.73% | 持平 |
| `determine_tier` | 202.44 ps | 202.32 ps | -0.06% | 持平 |
| `record_consumption` | 10.588 ns | 10.957 ns | +3.49% | ≤+5% 容差内（拆分后编排调用） |

### 3.3 性能诚实声明（遵循 ADR-393 D3/D4）

1. **CI 阻塞门全部通过且余量充足**：`debate` 最高中位数 `deliberate_concurrent_10` **28.58 µs < 100 µs**；T6 实测 `chimera-mas immune_probe` **712.85 ns < 10 µs**。
2. **不把单轮跨时段对照冒充同机 A/B 结论**：`l8-r2-pre` 采集于 15:22，`l8-r2-post` 采集于 22:20，未做交错 3 轮 A/B。所有 `rt.block_on` 多线程异步审议项（含未改热路径的 `fastpath` 与 `cache_hit`）呈现近乎恒定的 **+1.1~2.0 µs** 整体平移（`fastpath - cache_hit` 差值两轮均为 ~1.8 µs），而纯 CPU 项（`quality_trend_analyzer` -14.8%、`adaptive_strategy_select` -1.1%、`budget_compute` 5 项 -1.7%~+3.5%）持平或更快；代码审查确认 Reached 热路径未新增事件发布或堆分配，`DeliberationTrace` 为整数 match（ns 级）。因此该平移可能包含宿主 CPU 变频/调度背景噪声，**`low_risk ≤ +5%` 单轮判据未达成，一律标 `[待校准]`**，不写死 `perf_thresholds.toml`。
3. **解锁条件**：在安静机器上交错执行 3 轮 `l8-r2-pre` / `l8-r2-post` 取中位数（或 `git worktree` 隔离同机 A/B），若确认 `low_risk` / `fastpath` 回退 >5% 且可归因于代码，再按 §7.3 触发条件回滚对应提交；`paradox_dashboard_*` 的 +5~9 ns 为 T5 三信号真实判据的已知常数成本。

---

## 4. 8 项核心性能指标验收表

| # | 指标 | 采样点 / 命令 | 实测结果（2026-12-17） | Round 2 验收判定 |
|---|---|---|---|---|
| 1 | 构建时间 / 依赖数 | `cargo check -p parliament -p decb-governor --all-targets --jobs 2`；`cargo tree -p parliament -e normal,build -i async-trait` | check rc=0（增量 ~7.6 s）；生产/构建图移除 `async-trait`（T8 `Cargo.lock` -2 行，无版本漂移） | 依赖净减 ≥1 **达标**；暖 check 3 轮 hyperfine 未测 **`[待校准]`** |
| 2 | 启动延迟 / 二进制体积 | `cargo build --release -p chimera-cli` + `chimera --version` | 未采集（避免与 L6/L7 WIP 组合根全量 release 构建交织） | **`[待校准]`**（解锁条件：L6/L7 工作树收口后同机测 3 轮） |
| 3 | 工具调用 / 审议延迟 | `cargo bench -p parliament --bench debate`；`--bench budget_compute` | `debate` 最大中位 28.58 µs（<100 µs CI 门）；`low_risk` 7.720→8.862 µs（+14.78%）；`compute_budget/simple` 11.36 ns、`determine_tier` 202.32 ps | CI 门 **达标**；`low_risk ≤+5%` **`[待校准]`**（单轮未达，见 §3.3） |
| 4 | 系统吞吐量 | `debate` 吞吐；`decb tests/concurrent.rs` 10,000 次记账（`#[ignore]` release 档） | `deliberate_full_50tasks` 9.094→6.752 µs（-25.8%）；10,000 次记账 release 压测档本轮未单独执行（debug 并发测试 7/7 通过） | 50 任务吞吐 **改善**；10k release <1 s **`[待校准]`** |
| 5 | CPU 利用率 | `collect_n` 5 路扇出 CPU time / wall time；govd 静态门 CPU | 未单独采样进程 CPU time | **`[待校准]`** |
| 6 | 内存占用（RSS / 堆） | `DeliberationCache`（≤10）、`StabilityMirror`（≤256）、`veto_window`（≤20） | 全部硬上界不变；`VecDeque` O(1) 淘汰；消除每审议每角色 `Quest`/`Proposal` 深拷贝与 `Arc` 分配；`OverrideVeto` 栈上聚合 | 结构上界 **达标**；峰值 RSS / 分配次数 **`[待校准]`** |
| 7 | 调度开销 | `collect_n` 槽位定序；`govd report.json` `resource_wait_s` | `variant_route` 满池 64 路由与 govd 多轮 `resource_wait_s` 未采集 | **`[待校准]`** |
| 8 | 失败率 / 事件与记账正确率 | `cargo test -p parliament -p decb-governor --no-fail-fast --jobs 2`；G-175 C1~C5 | parliament **807/0/5**、decb **133/0/3**；ignored 不增；投票期否决事件漏发率 **0%**；成本记账单位偏差率 **0%** | **达标** |

---

## 5. 未提交工作树边界（务必保留，勿误暂存）

| 文件 | 未提交内容 | 保留原因与处置 |
|---|---|---|
| `scripts/gate_manifest.toml` | G-175 注册块（`id = "G-175"`，`cmd = "{python} scripts/check_l8_governance_invariants.py"`，`expect = 0`）；同文件还含 L7 未提交的 G-173 块与头部 169→172 计数 | 按台账 Ruling：整文件提交会裹挟 L7 未跟踪脚本 `check_l7_sched_single_kernel.py` 对应的 G-173 门禁，故 G-175 脚本本体已入库（`ff787e7e` + `f7a3c0e7`），manifest 注册行随 L7 批次一并入库；`check_manifest_schema.py` 实测 **172 gates rc=0** |
| `CHANGELOG.md`（根目录） | T7 的 `SmokeResults` / MAPPO / SHARP 研究面 BREAKING 迁移说明（含 `..Default::default()` 示例） | 仓 `.gitignore` 政策规定根 `CHANGELOG.md` 不入库，仅本地单一事实源，已落盘 |
| `scripts/impl_maturity_baseline.txt` | L7 未提交 hunk（`mtpe-executor` / `ssra-fusion`） | T9 实测 `parliament.NOT-IMPL-CN=3` / `PLACEHOLDER-CN=10` 与基线一致，**未改动、未暂存**该文件 |
| `docs/architecture/CODE_WIKI.md` / `docs/architecture/adr_index.md` | L6/L7 未提交追加段（§3.6 L6 注记、§3.7 L7 波次同步、ADR-376~384 索引行） | T9 仅追加 §3.8 Round 2 小节、修正 §3.8 既有 3 处单元格、追加 ADR-394~397 四行；提交时仅暂存 L8 hunk 或按既定边界核对，不触碰 L6/L7 内容 |
| L6/L7 在途源码与 ADR-376~384 | `crates/chimera-cli/src/routing_pipeline.rs`、`gqep-executor` 等大量未提交改动 | 与 L8 零交集，全程未暂存、未格式化；T9 实测 `cargo test --test week5_event_flow` 可编译 `chimera-cli` 并 4/4 通过 |

---

## 6. T9 已清零的评审 Minor 与复核补纳项

| 来源 | 问题 | T9 处置（提交 `f7a3c0e7`） |
|---|---|---|
| T0 评审 | `check_l8_governance_invariants.py:221,245` 忽略 `_read_prod` 的 `err`，非 UTF-8 时靠 `TypeError` 冒泡退 2 | `types_code, err` / `cb_code, err` 显式检查并返回/累积 `UNDECIDABLE`（rc=2）；新增 2 条非 UTF-8 字节夹具，先复现 `TypeError`（RED）再转绿 |
| T0 评审 | `:273,360` C3 搜索 `debate/mod.rs` 时把 `publish_skeptic_veto_event` 定义本身误当调用点 | 用 `_extract_fn` 挖空 helper 定义区间后再搜调用；新增「仅剩定义无调用 → rc=1」负例；selftest 32→**35/35** |
| T1 评审 | `tests/e2e/week5_event_flow.rs:120` 注释仍称「每次检测到溢出都发布」 | 更新为 `OverflowLatch` 边沿触发（首次跨越降级阈值与 Degraded 首次拒绝各发一次）；断言未改，4/4 通过 |
| T6 评审 | `memory_paradox.rs` / `evolution_hack.rs` 单调过期测试在主机 uptime <120s 时 `checked_sub` 静默 return | 改为固定 `Instant` 原点前向偏移（`origin+120s` / `origin+300s`）：单调原点镜像直接断言窗口计数 1→0；`probe.detect()` 以非超支事件 `AgentTaskCompleted` 推进评估时钟验证过期，fresh-boot 零跳过 |
| T7 评审 | `adjudicator.rs:110` `security_threshold` rustdoc 漏写 `security_concerns` 与非有限分数否决 | 补全三类 Security 否决条件说明（CRLF 保留） |
| T8 评审 (a) | 缓存命中丢弃本地 `DeliberationTrace` 无说明 | `debate/mod.rs` 步骤 0.2 补注释：Layer-0 已过，幂等短路不发 `DebateStarted`，trace 停留 `VetoCheck` 随栈丢弃，无需 `CacheHit` 边 |
| T8 评审 (b) | 中止性 `Err(DebateTimeout)` 下 trace 非终态退出未写文档 | `reasoning.rs` `DeliberationTrace` rustdoc 与 `pipeline.rs` `run_deliberation` rustdoc 明确停留 `Debating` 随栈丢弃、不补 `Reset`、调用方不得复用或假设 `Idle` |
| T8 评审 (c)(d) | `reasoning_proptest.rs` 硬编码 7 变体漏 `FastPathResolved`；`reasoning.rs:12-39` ASCII 图缺 `ConsensusFailed` / `Vetoed` 标签与合并线 | `any_event()` 改 `prop::sample::select(ReasoningEvent::all().to_vec())`（8 变体全覆盖 1000-case）；重绘状态图并列出 9 条合法转移边 |
| 复核补纳 | 简报称仅剩 3 个 >100 行函数，实测 `deliberate_with_policy`（130 行）与 `deliberate_with_override`（167 行）亦超标 | 一并拆分：`lookup_cached_consensus` / `prepare_cross_vendor_assignment` / `DeliberationPath::from` 使 `deliberate_with_policy` 降至 **97 行**；`OverrideVeto` + `publish_override_accepted` / `finalize_override_veto` 使 `deliberate_with_override` 降至 **92 行**（同时规避 clippy `too_many_arguments`） |
| 复核补纳 | `generate_opinion`（113）、`run_deliberation`（150）、`default_rules`（160） | 分别拆为 5 角色纯函数（保留真实占位披露与全部阈值/置信度）、4 个阶段 helper（保留 `Consensus::Vetoed` match 臂在 `run_deliberation` 内以兼容 C3）、5 个类别规则函数（CRLF 保留 + 新增 25 条顺序锁定测试） |

---

## 7. 延期 / 待确认事项（不阻塞本轮收口）

| 编号 / 来源 | 事项 | 本轮默认裁决与后续解锁条件 |
|---|---|---|
| **Q-R2-1** | L4 `seccore` / `decay-engine` 是否订阅 `SkepticVeto` / `CapabilityFrozen` 真实冻结工具能力 | 本轮仅补齐 L8 事件发射（T3），不改 L4/L7；待 L7 Round 2 工作树收口后由架构组 + L4/L7 owner 立项设计冻结令牌与 `tool_plane` 查询点 |
| **Q-R2-2** | `quest_loop.rs:416-448` 用 `0.0` 基线与空 `SmokeResults` 自对比产出 `VariantApproved`，何时接 L5 真实基线 | 本轮仅统一 L8 `security_concerns` 否决语义（T7），不伪造 L5 数据源；待 `gsoe-evolution` 提供真实 `VariantPerformance` 查询接口 |
| **Q-R2-3** | DECB 是否在 L9 `QuestEngine::create_quest` 准入时自动 `compute_budget → switch_tier` 并启动 `spawn_overflow_monitor` | 本轮仅修 DECB 内部状态机与记账（T1/T2）；待 L9 owner 评估与 `BudgetArbiter`（ADR-333）职责分界 |
| **Q-R2-4** | `DecbCostCallback` 生产零构造且已被 `spawn_cost_subscriber` 取代，后续大版本是否物理删除 | 本轮保留并修复单位（T2），避免同批扩大破坏面；下一架构减法批次参照 ADR-388 流程删除（可再减 ~157 行与双锁包装） |
| **Q-R2-5** | `perf_thresholds.toml` 是否将 `budget_compute` 与 `variant_route` 从 `dev-only` 转为 CI 阻塞门 | 先按 ADR-393 D3/D4 完成安静机器 3 轮同机 A/B 校准，暂不写死阈值 |
| T5 评审 parked | `chimera-tui` 将 `EfficiencyAlertTriggered.triggered_value` 硬编码显示为 `ratio=` 标签 | 属 TUI 展示层标签问题，本轮不改 TUI；待 TUI owner 按 `signal_kind` 显示对应信号名 |
| T6 评审 parked | Critical 事件同时经 mpsc 与 broadcast 到达时，`StabilityMirror` 计数两次 | 既有设计保留（mpsc 满载时 broadcast 兜底），未改为去重 |
| T8 报告 §5 | `cargo tree -p parliament -i async-trait`（含 dev）仍经 `[dev-dependencies] gsoe-evolution` 命中 | 生产/构建图（`-e normal,build`）已零命中；`gsoe-evolution` 去 `async-trait` 归 L5 批次 |
| T4 评审 parked | 连续非规范 `Opinion.position`（如 0.25）计入加权赞成率但不计入熵桶；并发同角色 `register` 事件序按锁后发布序 | 既有语义保留，未在本轮扩张修改 |
| 范围外既有红 | `py -3 scripts/check_impl_maturity_claims.py` 报 `nexus-contracts.NOT-IMPL-CN = 3 (allowed 0)`（`workflow_contract.rs:367,376,387`） | 非 L8 文件、非本轮引入；L8 两 crate 计数与基线完全一致 |

---

## 8. 验证清单与一键回滚路径

### 8.1 T9 终态验证清单（全部实跑）

| 验证项 | 命令 | 结果 |
|---|---|---|
| 函数长度（>200 红线） | `py -3 scripts/audit_fnlen.py crates/parliament/src crates/decb-governor/src` | `Total: 0 functions > 200 lines`（rc=0） |
| 函数长度（>100 生产面） | `check_l0_purity.blank_rust` + `test_tail_mask` 花括号计数 | **0 个 >100 行**（最长 `deliberate_with_policy` 97 行） |
| L8 全量测试 | `cargo test -p parliament -p decb-governor --no-fail-fast --jobs 2` | rc=0；parliament **807/0/5**，decb **133/0/3** |
| 根 E2E | `cargo test --test week5_event_flow --no-fail-fast --jobs 2` | rc=0；**4/0/0** |
| Clippy | `cargo clippy -p parliament -p decb-governor --all-targets --jobs 2 -- -D warnings` | rc=0，0 warnings |
| Format | `cargo fmt -p parliament -p decb-governor -- --check` | rc=0（`veto.rs` 保持纯 CRLF） |
| G-175 真树 | `py -3 scripts/check_l8_governance_invariants.py` | **C1~C5 ALL PASS，rc=0** |
| G-175 自证 | `py -3 scripts/check_l8_governance_invariants.py --selftest` | **35/35 passed，rc=0** |
| Manifest schema | `py -3 scripts/check_manifest_schema.py` | rc=0（172 gates） |
| 依赖铁律 | `bash scripts/check_dependency_rules.sh` | rc=0（48/48 层映射，0 向上依赖） |
| 外→内环棘轮 | `py -3 scripts/check_outer_inner_ratchet.py` | rc=0（5 = 5，只减不增） |
| ADR 索引双向核对 | `py -3 scripts/adr_index_sync.py` | rc=0（0 BROKEN LINK / 0 UNINDEXED） |
| Post-bench | `cargo bench -p parliament --bench debate` / `-p decb-governor --bench budget_compute -- --save-baseline l8-r2-post` | 双 rc=0（`l8-r2-post` 已保存） |

### 8.2 回滚触发条件与一键回退命令

- **触发条件（任一命中即回滚对应原子提交）**：
  1. `cargo test -p parliament -p decb-governor --no-fail-fast --jobs 2` 出现非预期失败，或全仓回归新增失败 >0；
  2. `debate` ≥100 µs 或 `chimera-mas immune_probe` ≥10 µs 越阈，或同机 3 轮交错 A/B 确认延迟回退 >5% 且无法解释；
  3. `check_dependency_rules.sh` / `check_outer_inner_ratchet.py` / `check_l8_governance_invariants.py` 任一 rc≠0；
  4. 生产灰度中 `DebateCompleted` 策略分布异常（如全量退化为 Full 导致延迟陡增）或 `BudgetExceeded` 风暴复发。
- **整轮回退命令**（按逆序 revert，保留工作树他人未提交改动）：
  ```bash
  git revert --no-edit <T9-docs-sha> f7a3c0e7 acee19e7 13f43a6a 9b4f395b \
    040f11be b4d53e6d 7c9b9e46 cf1e40c8 54160150 1115bba4 1128df24 23d7a885 ff787e7e
  cargo test -p parliament -p decb-governor --no-fail-fast --jobs 2
  ```
- **数据与配置兼容**：无数据库 schema 变更、无 YAML 新字段、无 `NexusEvent` 变体增删；`ParadoxRiskAlert` 新字段带 `#[serde(default)]`、`SmokeResults` 派生 `Default`，新旧快照互读兼容；唯一 BREAKING 为研究面 `MAPPO::new` / `ActorNetwork::predict` / `SHARP::set_coalition_value` 改返回 `Result`（仓内生产零调用）。
