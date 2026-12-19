# ADR-394 · L8 DECB 预算降级与成本记账闭环（R2-T1 / R2-T2）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round2` ｜ 波次：L8 Round 2（Wave A / F-02 / F-03）
> 上游：`task-9-brief.md` §7.2 ADR-394 纲要 ｜ 门禁：G-175 C1 / C2（`scripts/check_l8_governance_invariants.py`）
> 相关 ADR：ADR-063、ADR-182、ADR-385、ADR-387（D4）、ADR-395

## 1. 背景

Round 1（ADR-387 D4）为 DECB 补齐了 `spawn_cost_subscriber` 写侧记账，但 Round 2 基线审计发现四处状态机与记账缺陷：

1. **防抖动冷却误伤不可逆超支降级**：`switch_tier` 在 `tier_switch_lag_ms` 冷却期内无条件 early-return；当利用率已越过 `overflow_critical_ratio`（如 ≥95%）需紧急切入 `Degraded` 时，若刚发生过升/降档，冷却会把紧急降级一并吞掉，导致超支任务继续按旧高档位放行。
2. **持续超支刷 `BudgetExceeded` Critical 风暴**：同步 `record_consumption` 与后台 `spawn_overflow_monitor` 在每次检测到溢出时都重复发布 Critical 事件，淹没 mpsc 旁路；且后台监控 `BudgetAdjusted.coefficient` 硬编码 `0.0`，恢复升档缺失 `ResourceRecovered` 配对事件。
3. **成本换算双轨且一处放大万倍**：`DecbCostCallback::record_cost` 手搓 `BudgetConsumption { total_cost: cost_micro as f64, context_load_count: ttft_ms as u64, .. }`，既把微元（micro-cent）直接当美分（放大 10,000 倍），又把首 Token 延迟 `ttft_ms` 冒充上下文加载次数；而 `cost_subscriber` 走 `÷ MICRO_PER_CENT(10_000)`，两条路径对同一笔成本记账结果相差 10⁴ 倍。
4. **长函数与配置环绕隐患**：`DecbConfig::validate`（142 行）与 `record_consumption`（112 行）超过 100 行；`tier_switch_lag_ms as i64` 在配置 > `i64::MAX` 时环绕为负值使冷却失效。

## 2. 决策

- **D1 仅对临界降级豁免切档冷却**：新增私有纯函数 `is_critical_escalation(current, target, utilization, critical_ratio)`——仅当 `target == Degraded && current != Degraded && utilization >= critical_ratio` 时豁免冷却；恢复升档（`LowTier → HighTier`、`Degraded → HighTier`）与普通切档仍受 `tier_switch_lag_ms` 防抖约束。
  - *备选*：A. 完全取消切档冷却（否决：High/Low 边界抖动）；B. 对所有 `→ Degraded` 豁免冷却（否决：非临界的手动/低优降级也应防抖）；C. 采纳「仅临界降级豁免」。
- **D2 同步与后台监控单源化 + `BudgetExceeded` 边沿锁存**：抽出 `commit_tier_transition`（锁内完成同档短路、冷却判定与档位/时间戳提交）与 `publish_tier_transition`（统一发布携带真实 `current_coefficient` 的 `BudgetAdjusted`，恢复升档配对发布 `ResourceRecovered`）；新增共享 `OverflowLatch { degrade_crossed, degraded_rejected, overflow_degraded }`：首次跨越 `overflow_degrade_ratio` 与 `Degraded` 首次拒绝各发一次 `BudgetExceeded`，回落至阈值以下或 `reset_budget` 时重新武装；后台仅在 `overflow_degraded == true` 时于冷却后自动恢复 `HighTier`，不覆盖手动降档。
- **D3 成本换算唯一入口 `BudgetConsumption::from_session_micro`**：`types.rs` 新增 `from_session_micro(cost_micro: u64)`，复用 `cost_subscriber::MICRO_PER_CENT = 10_000.0` 计算 `total_cost`，`token/tool/context_load_count` 恒为 `0`；`cost_callback.rs` 与 `cost_subscriber.rs` 统一调用该构造器，`ttft_ms` 剥离出记账字段（callback 保留 `_ttft_ms: u32` 位置参数以兼容签名）。
  - *备选*：保留 callback 旧行为仅加注释（否决：错误单位是定时炸弹）；删除零生产构造的 `DecbCostCallback`（暂缓，登记 Q-R2-4 至下一架构减法批次，避免同批扩大破坏面）。
- **D4 配置校验与记账函数拆分**：`DecbConfig::validate` 拆为 `validate_thresholds` / `validate_costs` / `validate_factors` / `validate_overflow`（新增 `tier_switch_lag_ms <= i64::MAX as u64` 防环绕）；`record_consumption` 收敛为 `compute_cost → accumulate_cost → report_periodic_stats → enforce_overflow` 编排，保持「先记账与周期统计、后溢出降档」的 happens-before 顺序不变。
- **D5 静态门禁 C1 / C2 固化**：G-175 C1 用词法锚点强制 `switch_tier` 冷却 early-return 必须受 `is_critical_escalation` 守卫；C2 强制 `from_session_micro` 除以 `MICRO_PER_CENT`、两条路径共用构造器，并全 `decb-governor/src/**` 禁止 `context_load_count: ttft_ms`。

## 3. 验证

- **提交**：`23d7a885`（T1 DECB 临界降级豁免冷却与监控单源化）+ `1128df24`（T1 评审修复：监控仅恢复溢出降级、统一档位提交入口）+ `1115bba4`（T2 统一 `from_session_micro` 并剥离 TTFT 误计）；长函数收尾拆分见 `f7a3c0e7`（T9）。
- **新增测试**（均先 RED 后 GREEN）：
  - `governor.rs`：`critical_escalation_bypasses_tier_cooldown`、`non_critical_switch_still_respects_cooldown`、`overflow_monitor_publishes_real_coefficient_and_budget_exceeded`、`budget_exceeded_is_edge_triggered_across_sustained_overflow` 等；
  - `config.rs`：`test_validate_switch_lag_exceeding_i64_max_rejected`；
  - `types.rs`：`5_000 → 0.5` / `10_000 → 1.0` / `1_000_000 → 100.0` / `0 → zero()`；
  - `cost_callback.rs`：真实毒锁恢复测试与微元期望修正；
  - `tests/cost_accounting_parity.rs`：`callback_matches_subscriber_for_same_micro_cost`（同一 `5_000` 微元、`ttft_ms=200` 经 callback 与真实 EventBus subscriber 记账，`total_consumption == 0.5` 且完整 `BudgetStats` 快照相等）。
- **回归与门禁**：`decb-governor` **133 passed / 0 failed / 3 ignored**（基线 123 passed / 3 ignored，净增 10 条，ignored 不增）；根 E2E `week5_event_flow` **4/4 passed**（`BudgetExceeded` 边沿触发注释同步，断言未改）；`cargo clippy -p decb-governor --all-targets -- -D warnings` / `cargo fmt --check` rc=0；G-175 C1 / C2 PASS（T9 加固 C2 非 UTF-8 读取失败显式退 2）。
- **性能**：`cargo bench -p decb-governor --bench budget_compute --jobs 2 -- --save-baseline l8-r2-post` rc=0；`l8-r2-pre` → `l8-r2-post` 逐项中位数对照见 `docs/reports/l8-round2-closure-report.md` §3（除既有 CI 阻塞阈值外，其余指标按 ADR-393 D3/D4 标注 `[待校准]`，不写死 `perf_thresholds.toml`）。

## 4. 回滚

- 原子回滚：`git revert 1115bba4 1128df24 23d7a885`（T9 若需一并回退长函数拆分则先 `git revert <T9-code-sha>`）。
- 无数据库 schema 变更、无配置新字段、无 `NexusEvent` 变体增删；`DecbGovernor` 全部公开方法签名保持不变，下游 `efficiency-monitor` / `chimera-cli` 无需迁移。
- 注意：回滚 T2 会重新引入 callback 10,000 倍单位偏差，仅在确认外部仍依赖错误的微元直记行为时才可单独回退 T2。
