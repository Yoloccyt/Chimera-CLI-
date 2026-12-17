# ADR-335: L5 半实现面接线裁决(W2)

- 状态: 已接受(2026-11-23,提交 e9533365;2026-11-29 复核:CardQuery 已生产接线,significance 随 r2_unfreeze 编排器接入)
- 上下文: 勘察发现的"已实现未装配/文档承诺未兑现"面清单
- 决策: 逐项裁决——文档修正先行,接线随 r2_unfreeze/接线窗口落地

## 裁决清单

### 1. GSOE 引擎事件订阅(lib.rs 文档宣言)

**事实**: lib.rs 宣称"订阅 ConsensusReached/RedTeamAudit 驱动进化";
`handle_consensus_reached`/`handle_red_team_audit` 全库仅测试调用;
`pending_*_count` 永不被生产递增。

**裁决**: 文档修正为如实声明——信号经 `handle_*` 手动注入;生产接线位于
`r2_unfreeze` feature 门后(chimera-cli composition.rs EvolutionOrchestrator,
默认构建关闭,见 ADR-330),事件订阅接线随该 feature 解冻落地。
方法保留(tests/integration.rs 信号消费测试依赖)。

### 2. CardQuery 生产接线(§10.1 语义缺口,2026-11-29 复核)

**当前事实**: `CardQuery` 已由 L10 `CmtCardQuery` 适配 L3 `ExperienceCardStorage`,
并在 `chimera-cli::experience_loop::build_evolution_router()` 注入
`EvolutionOperatorRouter`。原“faae-router 恒 None”判断已过期。

**裁决**: CardQuery 查询链标记 LIVE;router 的选择/卡片反馈统计亦为 LIVE。
router `execute` 仍无真实生产调用,继续单独标记 GATED,不得把查询链接线
误报为模板算子已进入 LLM 生产链。

### 3. 否决证据门未接线(ADR-045 决策 8)

**事实**: `SignificanceDetector`(streak≥3 ∧ p<0.05 才否决)生产零调用,
ci_gate 内零命中;`VetoEvidenceInsufficient` 无生产构造点。

**裁决**: 已接入 `r2_unfreeze` 的 `EvolutionOrchestrator` CI 失败 streak 路径,
由 `chimera evolve` 请求中的 `ci_results` 驱动;n>32 已使用对数空间 PMF。
默认构建不实例化 detector,行为不变。

### 4. 引擎信号计数溢出边界

`pending_consensus_count`/`pending_red_team_count` 改饱和加法
(saturating_add)——与文档修正同窗口,防极端事件洪峰下 debug overflow panic。

## 后果

- "可达 ≠ 已装配"的第三态在 gsoe-evolution CRATE-CONTRACT 头以
  LIVE/GATED/RETIRED 三分显式登记,消除账面-事实张力。
- 接线窗口(v3.1.0)逾期仍未接线 ⇒ 按 ADR-193 式减法退役,不留第三态。
