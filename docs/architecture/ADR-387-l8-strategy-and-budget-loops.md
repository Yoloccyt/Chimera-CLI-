# ADR-387 · L8 策略与预算回路闭合（A-07 / A-08 / A-09 / A-10 / A-11 / A-12）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round1` ｜ 波次：L8 Round 1（S-04 C1/C2/C3/C5 + S-11）
> 上游：`.trae/specs/deep-refactor-l8-parliament-layer/spec.md` §3.2 / §5 / §7.1（E-08/E-11/E-12/E-13）
> 相关 ADR：ADR-386、ADR-385、ADR-178（StrategyCapGuard）、ADR-186（decb→efficiency-monitor）

## 1. 背景（D-01 / D-02 / D-03 / D-06）

- D-01：`experience_loop` 的局部 `StrategyCapGuard` 与 `Parliament::new` 私有 guard 不共享 → 策略封顶在生产恒 `Full`；`ParliamentLearnerHolder::update_policy` 零生产调用。
- D-02：DECB 写侧零生产调用（`record_consumption`/`DecbCostCallback::record_cost`/`spawn_overflow_monitor`）→ `budget_discipline` 恒中性。
- D-03：`deliberate_with_policy` 每次新建 selector 且硬编码 `ratio=0.0/health=50`、`SystemLoadProbe::probe` 恒 0.5 → 自适应策略退化为恒等映射。
- D-06：仪表盘 Yellow 无条件 `set_max_strategy(Simplified)`、Green 回 `Full`，覆盖他源收紧。

## 2. 决策

- **D1 共享策略封顶守卫（A-09）**：`AppContext` 增 `strategy_cap: Option<Arc<StrategyCapGuard>>` 与 `background_tasks: Vec<JoinHandle<()>>`；`build_strategy_cap_guard` 仅 `enable_strategy_cap=true` 创建并订阅；`commands/parliament.rs` 改 `Parliament::try_new` + `with_strategy_cap` 注入；默认 `None` 零行为变化。
- **D2 构造与信号真实化（A-07 / A-10）**：`Parliament::try_new`（校验 Config）；`with_strategy_cap`（共享 guard 并重建 dashboard 引用）；`with_learner_holder`；`AdaptiveStrategySelector::{select_with_signals, try_probe}`（`None` 信号跳过不猜测）；`deliberate_with_policy` 接入真实 `last_ratio`/健康分/负载。
- **D3 两级 cap 单调（A-08 / A-11）**：`StrategyCapGuard` 合成 `hysteresis_cap` 与 `dashboard_cap`（`current_cap = min`）；`tighten_dashboard`（只收紧）/`clear_dashboard_cap`（只清 dashboard 层）/`last_ratio`；仪表盘 Yellow/Red 只调用 tighten，Green 只 clear；`finalize` 比较 `risk_level` 前后并 `inc_dashboard_level_change`。
- **D4 DECB 成本写侧接线（A-12）**：新增 `crates/decb-governor/src/cost_subscriber.rs::spawn_cost_subscriber`：先 subscribe 再 spawn；消费 `StreamSessionCompleted`，`cost_actual_micro == 0` 跳过；`total_cost = cost_actual_micro / MICRO_PER_CENT (10_000.0)` 记美分（单位核验见 `tmp/l8-baseline-2026-12-17/a01-cost-unit.md`：`nexus-contracts-mca/src/mca/affinity.rs:300-318` 微元=1e-6 货币单位 ⇒ 1 分=10,000 微元）；`experience_loop` 挂载并收容句柄。
- **D5 未接线面不变**：S5 `ParliamentLearnerHolder` 生产注入、`ImmuneSystem` 装配维持现状（T-15 研究面，登记后续）；`enable_strategy_cap` 默认 off 不变。

## 3. 验证

- 提交：`ab551877`（decb A-04/06/12）、`bd168fb7`（parliament A-07/08/10/11 等）、`6960ad8e`（L10 A-09：commands/parliament.rs + composition.rs 的 L8 hunks）。
- `tests/l8_refactor_test.rs`（7 条：try_new 拒绝非法配置、with_strategy_cap 共享、两级 cap 单调、override 收尾、FastPath 计数、缓存摘要+Skeptic 前置、哈希确定）；`cost_subscriber` 单测（换算/零跳过/记账）。
- `cargo test -p decb-governor` 123 passed / 3 ignored。

## 4. 回滚

- 按 commit 逐个 `git revert ab551877 bd168fb7 6960ad8e`；配置面零新增字段（`enable_strategy_cap` 为既有开关，默认 off），无需迁移。
- **未提交边界**：`experience_loop.rs` / `commands/tui.rs` 的 L8 hunks 与 L7 round2 未提交 hunk 同签名交织，保留在工作树（未入 commit；见 `tmp/l8-baseline-2026-12-17/s04-commits.md` §未提交）。
