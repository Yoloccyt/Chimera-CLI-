# ADR-398 · L8 边界职责契约与 Round 2 延期项裁决（Q-R2-1/2/3 · T-15）

> Status: **Accepted（2026-12-17）**
> 变更 ID：`deep-refactor-l8-parliament-round3` ｜ 波次：L8 Round 3（R3-T5）
> 上游：`docs/reports/l8-round2-closure-report.md` §7（Q-R2-1~5 / T5 / T6 / T8 / T4）；`.trae/specs/deep-refactor-l8-parliament-layer/tasks.md` §后续批次登记
> 相关 ADR：ADR-046 / ADR-051 / ADR-054 / ADR-063 / ADR-064 / ADR-067 / ADR-178 / ADR-186 / ADR-187 / ADR-210 / ADR-222 / ADR-333 / ADR-385~397 / ADR-399

## 0. 取号证据

- 磁盘现取：`ls docs/architecture/ADR-*.md` 最大主编号 = 397；`ADR-398` / `ADR-399` 无文件占用。
- 索引：`grep "ADR-398" docs/architecture/adr_index.md` 0 命中；`docs/architecture` 全域 0 命中。
- `docs/architecture/adr_index.md` 已追加 Round 3 登记段（`adr_index_sync.py` rc=0）。

## 1. 背景

Round 2 收口（`docs/reports/l8-round2-closure-report.md` §7）留下四项跨层/研究面待裁事项（Q-R2-1、Q-R2-2、Q-R2-3、T-15）及若干文档级残留（`efficiency-monitor/src/auditor.rs:523` 提及已按 R3-T1 删除的 `DecbCostCallback`）。这些事项的改动面在 L4/L5/L9/L10，本轮（Round 3）按用户裁决**仅改 L8 两 crate**，故以 ADR 固化职责边界与后续解锁条件，不伪造接线、不改相邻层生产代码。

## 2. 决策

- **D1 L8 固定义务/非职责与依赖边界**：
  - `parliament`（L8）：多角色对抗性审议（Skeptic/Security/Execution；Layer-0 前置否决 + Layer-1 投票期否决）、加权投票与共识、变体审查/池/三因子裁决/停止策略、AHIRT、ImmuneSystem facade、策略封顶/自适应策略/质量趋势/悖论仪表盘、`FormalViolation` 行为契约入口、研究面（MAPPO/SHARP/冲突仲裁/关键路径/厂商集中度）。
  - `decb-governor`（L8）：连续预算系数、HighTier/LowTier/Degraded 三档滞后切换、溢出降级与边沿事件、消耗统计、`StreamSessionCompleted` 成本订阅（`spawn_cost_subscriber` 为唯一成本记账入口；`DecbCostCallback` 已删，见 ADR-399）。
  - 生产依赖仅 L0/L1：`parliament` → {nexus-core, nexus-contracts, event-bus, nexus-events}；`decb-governor` → {nexus-contracts, event-bus, nexus-events}；**无 L4/L5/L9/L10 生产 Cargo 边**（`scripts/check_dependency_rules.sh` 48/48；`parliament` 内环归属见 `check_outer_inner_ratchet.py` 基线 5=5）。
  - 与 L4/L5 交互只经 L0 trait（如 `CommandValidator`，`seccore::SecCoreCommandValidator` 由组合根/测试注入）与 EventBus；dev-dep 豁免已冻结登记（`scripts/dev_dep_freeze.txt:31` `parliament|quest-engine`）。
  - 不改事件变体集、不改 `CRITICAL_MPSC_VARIANTS`、不加 feature flag、不加 YAML 配置段（Q-06 维持）、不新建 crate（ADR-051/385 续）。

- **D2 Q-R2-1（L4 `seccore` / `decay-engine` 是否订阅 `SkepticVeto` / `CapabilityFrozen` 做真实能力冻结）**：**本轮不改 L4/L7**。L8 侧事件发射面已就位：Layer-0 前置否决与 Layer-1 投票期否决均经 `publish_skeptic_veto_event` 发 `SkepticVeto`，冻结能力集合随事件链（`voting.rs` `publish_skeptic_veto_event` / `publish_capability_frozen_event`；G-175 C3 守护）。解锁条件：L4/L7 owner 立项设计冻结令牌与 `tool_plane` 查询点；证据锚：`crates/seccore/src/escalation.rs`（`parliament_debate` 仅 DIP 反向接口名）、`crates/seccore/src/command_validator.rs`、`crates/parliament/src/debate/pipeline.rs`。
- **D3 Q-R2-2（`chimera-cli/src/quest_loop.rs:416-448` 以 0.0 基线与空 `SmokeResults` 自比产出 `VariantApproved`）**：**本轮不改 L10/L5**。现状为合成基线自比（`avg_score: 0.0`、`history_scores: vec![0.0]`、`config_hash: 0`），非真实 L5 基线；解锁条件：`gsoe-evolution` / `VariantPool` 提供真实 `VariantPerformance` 基线与 `SmokeResults` 查询接口后由 L10 组合根接线（不得以 L8 侧常量伪造）。证据锚：`crates/chimera-cli/src/quest_loop.rs:382-469`、`crates/parliament/src/adjudicator.rs:139-230`、`crates/parliament/src/variant_pool.rs`。
- **D4 Q-R2-3（DECB 在 L9 `QuestEngine::create_quest` 准入自动 `compute_budget → switch_tier` 并启动 `spawn_overflow_monitor`）**：**本轮不改 L9**。边界裁决：`decb-governor` 负责全局粗粒度预算系数/档位治理与溢出事件；`gqep-executor::tool_plane::BudgetArbiter`（ADR-333）负责调用级在飞预算仲裁；两者不互相替代。解锁条件：L9 owner 评估与 `BudgetArbiter` 职责分界后另行接线（保留 `DecbGovernor::with_event_bus` + `spawn_cost_subscriber` 现有写侧入口）。证据锚：`crates/decb-governor/src/governor.rs:206-265`、`crates/decb-governor/src/cost_subscriber.rs:25-56`、`docs/architecture/ADR-333-budget-arbiter.md`。
- **D5 T-15 研究面裁决**：`mappo`、`sharp`、`critical_path`、`variant_pool`、`variant_review`、`conflict_arbitration`、`concentration_probe`、`ImmuneSystem` facade 在仓内**无生产流量**（仅单测/集成/bench/E2E 夹具或 `chimera-mas` facade 重导出），维持「研究/离线面」状态：保留代码与测试，**不伪造生产接线**；后续仅在出现真实 L5/L9/L10 流量与编排需求时立项。证据锚：`crates/parliament/src/{mappo,sharp,critical_path,variant_pool,variant_review,conflict_arbitration,concentration_probe,immune_system}.rs`；`chimera-mas/src/lib.rs:145-147` 仅重导出 ImmuneSystem 类型。
- **D6 L8 输入/输出事件契约**：
  - 生产发布：`parliament` → `ConsensusReached`/`VoteCast`/`DebateStarted`/`SkepticVeto`/`CapabilityFrozen`/`VetoOverridden`/`DebateCompleted`/`CertifyIssued`/`RedTeamAudit`/`AhirtProbeCompleted`/`CrossVendorNegotiation`/`FormalViolation`/`EfficiencyAlertTriggered`/`RoleRegistered`/`ParliamentStrategyCapChanged`；`decb-governor` → `BudgetAdjusted`/`BudgetExceeded`（Critical）/`BudgetMetricsUpdated`/`BudgetStatsReported`/`ResourceRecovered`。
  - 生产消费：`parliament/immune_system` ← `AgentTaskFailed`/`AgentTaskCompleted`/`CsnSubstitutionTriggered`/`SkepticVeto`/`VetoOverridden`/`CapabilityFrozen`/`BudgetExceeded`/`ParliamentStrategyCapChanged`；`strategy_cap` ← `CoordinationRatioReported`；`formal_violation` ← `FormalViolation`；`decb-governor/cost_subscriber` ← `StreamSessionCompleted`。
  - `ConsensusReached` 维持广播专属（非 Critical mpsc 清单）——Q-04 升旁路需独立 ADR + 事件双清单与 6+ 台账同批同步，继续挂起。
- **D7 文档残留登记**：`crates/efficiency-monitor/src/auditor.rs:523` 的注释提及已删除的 `DecbCostCallback::record_cost`（归属 L9 efficiency-monitor），本轮按范围不改，由 L9 owner 在下次同步时改指 `spawn_cost_subscriber` / `record_consumption`；`docs/architecture/ADR-394` 等历史 ADR 原文不改，由 ADR-399 声明 ADR-394 D3「保留 callback」表述已被 R3-T1 部分废止。
- **D8 v3.4.0 权威规范处置**：`Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范_二十三篇论文融合权威版.md` 顶部横幅已定性历史设计蓝图；本 ADR 不改其原文（§13 原型 crate 名/事件名 `StopRuling` 等偏差继续由 ADR-385 与 CODE_WIKI §3.8 纠偏）。
- **D9 与 ADR-046 决策 9 的关系**：R3-T4 对 `ProbeType`→`ImmuneProbeType`、`Severity`→`ParadoxSeverity` 与仪表盘 `ParadoxRiskReport`→`ParadoxDashboardReport` 的改名仅为类型名消歧，**不改变枚举变体集与 `#[non_exhaustive]` 约束**，不违反 ADR-046 决策 9 的不可进化面；旧名以 `#[deprecated]` 类型别名保留至下一 major（实现与移除条件见 ADR-399）。

## 3. 验证

- `py -3 scripts/adr_index_sync.py` rc=0（0 BROKEN / 0 UNINDEXED）。
- `powershell -NoProfile -File scripts/check_doc_consistency.ps1` rc=0（D3 同步）。
- 本轮无生产代码改动（纯文档 + ADR 索引）；回滚为单文档提交 revert。

## 4. 回滚

- `git revert <R3-T5-sha>`（仅 `docs/architecture/ADR-398-*.md` 与 `adr_index.md` 本行）。
