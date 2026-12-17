# ADR-395 · L8 审议否决、策略升档与悖论信号闭环（R2-T3 / R2-T4 / R2-T5）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round2` ｜ 波次：L8 Round 2（Wave A / Wave B · F-01 / F-05 / F-06 / F-07）
> 上游：`task-9-brief.md` §7.2 ADR-395 纲要 ｜ 门禁：G-175 C3（`scripts/check_l8_governance_invariants.py`）
> 相关 ADR：ADR-063、ADR-064、ADR-178、ADR-385（Q-04/Q-09）、ADR-386、ADR-387、ADR-396

## 1. 背景

Round 2 诊断发现 L8 审议主链路存在三类「能编译、能过既有单测，但运行时语义失真」的缺陷：

1. **Layer-1 投票期否决静默**：`VoteCounter::count_votes` 在 Skeptic 投 Reject 时返回 `Consensus::Vetoed`，但 `run_deliberation` 仅把它当普通返回值向上传递——既不发布 Critical `SkepticVeto` / `CapabilityFrozen` 事件，也不写回冻结能力集（返回空 `frozen_capabilities`），与 Layer-0 前置否决的事件链不对称。
2. **策略升档被双重 `min` 锁死**：`select_effective_strategy` 先 `min(policy, cap)`，再与 `escalation_floor` 取 `min`；默认 `Static(Full)` 或 `FastPath` 下，中/高风险提案的升档请求被提前截断，导致高风险提案仍走 FastPath。
3. **浮点边界与非有限输入未设防**：`Opinion::new` / `VoteCounter` 对 NaN/±∞ 权重或投票位置缺乏显式拒绝；加权赞成率 `>= 0.6` 在 f32 累加误差下出现 `0.60000002` / `0.59999994` 抖动；`AdaptiveStrategySelector` 对 NaN 风险分 fail-open 落入 FastPath。
4. **悖论仪表盘拿墙钟秒冒充协调比率**：`apply_quality_and_dashboard` 把 `debate_start.elapsed().as_secs_f64()` 当作 `ratio` 传入 `ParadoxRiskDashboard::update`（µs 级审议恒 ≈0，或长任务秒级耗时直接误判 Red）；`ParadoxRiskAlert` 硬编码上报 `ratio` 与 `RATIO_THRESHOLD`，真实越阈信号被掩盖。

## 2. 决策

- **D1 投票期否决事件闭环与统一冻结集**：`run_deliberation` 的 `Consensus::Vetoed` 分支先 `trace.step(VetoTriggered)` + `inc_veto()`，以 `VetoReason::skeptic_vote_reject()`（`PrivilegeEscalation` → 冻结 `sudo`/`chmod`/`chown`）覆写 `frozen_capabilities`，依次发布 `SkepticVeto` `[Critical]` → 每能力一条 `CapabilityFrozen`；返回值、缓存与事件载荷三者一致。G-175 C3 锁定 `run_deliberation` 否决分支必须调用 `publish_skeptic_veto_event`。
  - *备选*：修改 `ConsensusReached` 进 mpsc（否决，遵守 ADR-385 Q-04：仅 `SkepticVeto` 等既有 Critical 变体走 mpsc，不新增/改级事件变体）。
- **D2 单次 `max` 后 `min` 合成有效策略**：`requested = max(policy.strategy(), escalation_floor(proposal))`，再 `effective = min(requested, strategy_cap)`；`max_strategy` 独立于单步升档 `higher_strategy`，保证默认配置下中风险（>0.3）升至 `Simplified`、高风险（>0.7）升至 `Full`，且绝不突破 `StrategyCapGuard` 的推理悖论封顶。
  - *备选*：高风险突破 `StrategyCapGuard` 强制 `Full`（否决：违反 ADR-063 推理悖论熔断红线）。
- **D3 有限性校验与 f32 容差**：`ParliamentPolicy`/`Opinion`/`VoteCounter` 对非有限权重、位置与风险分返回 `ParliamentError::InvalidInput` 或 fail-closed 升档；赞成率比较引入 `RATE_EPSILON`（`1e-6`）消除 60% 阈值 f32 舍入误判。
- **D4 真实悖论三信号与 20 槽否决滑窗**：新增 `ParadoxSignals { coordination_ratio: Option<f64>, veto_anomaly_rate: f32, health_score: u8 }` 与 `update_signals`（旧 `update` 委托兼容）；`coordination_ratio` 改接 `strategy_cap.last_ratio()`（未上报时为 `None`，不越阈）；`veto_anomaly_rate = veto_count / 20`（固定 20 槽分母，空槽按非否决计，避免冷启动单次否决即触发全局收紧）；`health_score` 取 `QualityTrendAnalyzer::consensus_health_score()`。`ParadoxRiskAlert` 新增 `signal_kind` / `triggered_value` / `threshold`（均带 `#[serde(default)]` 兼容旧快照），多信号越阈按相对自身阈值的归一化深度选主信号。
  - *下游登记*：`chimera-tui` 将 `triggered_value` 硬编码显示为 `ratio=` 属 TUI 展示侧标签问题，本轮不改 TUI，登记后续同步。
- **D5 超长函数拆分保持事件契约**：T9（`f7a3c0e7`）将 `run_deliberation` 拆为 `publish_debate_started` / `collect_path_opinions` / `count_path_votes` / `finalize_reached_consensus`，`Consensus::Vetoed` match 臂保留在主函数内；`generate_opinion` 拆为 5 个角色纯函数，阈值、置信度（含跨厂商 Skeptic 0.98 vs 0.95）与 rationale 逐字不变。

## 3. 验证

- **提交**：`54160150`（T3 投票期否决事件链 + 策略升档修复）+ `cf1e40c8`（T3 评审修复：非有限风险分 fail-closed、统一投票否决冻结集）+ `7c9b9e46`（T4 权重/位置有限性校验与 `RATE_EPSILON`）+ `b4d53e6d` + `040f11be`（T5 真实悖论信号 + `ParadoxRiskAlert` `#[serde(default)]` 兼容）；拆分收尾 `f7a3c0e7`（T9）。
- **关键测试**：`pipeline_equivalence.rs::voting_phase_veto_emits_skeptic_veto_and_capability_frozen`（5 段事件序列）、`high_risk_escalates_*` / `medium_risk_never_takes_fastpath`、`validate_rejects_nan_weights` / `exact_sixty_percent_*`、`wall_clock_latency_does_not_trigger_*` / `alert_reports_actual_*`、`tests/quality_paradox_e2e.rs`（经 `deliberate_with_policy` 全链路）。
- **回归与门禁**：`parliament` **807 passed / 0 failed / 5 ignored**（T9 实测，见收口报告）；G-175 C3 PASS（T9 加固排除 `publish_skeptic_veto_event` 定义区间误判并补负例自测）；`cargo clippy` / `cargo fmt --check` rc=0。
- **性能**：`cargo bench -p parliament --bench debate --jobs 2 -- --save-baseline l8-r2-post` rc=0，全组中位数远低于 100 µs CI 阻塞门；`l8-r2-pre` → `l8-r2-post` 逐项中位数对照见 `docs/reports/l8-round2-closure-report.md` §3。

## 4. 回滚

- 原子回滚：`git revert 040f11be b4d53e6d 7c9b9e46 cf1e40c8 54160150`（如需连同 T9 结构拆分回退，先 `git revert <T9-code-sha>`）。
- 兼容性：`ParadoxRiskAlert` 新字段带 `#[serde(default)]`，旧二进制可读新快照（忽略未知字段），新二进制可读旧快照（字段取默认值）；无 `NexusEvent` 变体增删、无配置新开关。
- 回滚 T3 将重新引入「投票期否决静默 + 高风险停留 FastPath」，属安全语义回退，须同步评估 L4/L7 是否已依赖 `SkepticVeto` 事件。
