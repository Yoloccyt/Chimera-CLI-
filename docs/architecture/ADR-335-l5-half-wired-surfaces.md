# ADR-335: L5 半实现面接线裁决(W2)

- 状态: 已接受(2026-11-23,提交 e9533365;CardQuery/significance 接线待后续波次)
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

### 2. CardQuery 无生产实现(§10.1 语义缺口)

**事实**: `OperatorContext.card_query` 全库无生产 impl(faae-router
operator_router.rs:560 恒 `None`)⇒ Debug 算子生产恒输出 generic fix,
Crossover 生产恒 `InsufficientCandidates`。

**裁决**: 接线方案已定型(repo-wiki 实现 `CardQuery` trait,L5→L5 同层无新
依赖边;faae-router 注入),实施推迟到后续波次——它依赖 W1 后 repo-wiki
重导出面稳定,且需要 faae-router 测试同步更新。接线窗口 v3.1.0。

### 3. 否决证据门未接线(ADR-045 决策 8)

**事实**: `SignificanceDetector`(streak≥3 ∧ p<0.05 才否决)生产零调用,
ci_gate 内零命中;`VetoEvidenceInsufficient` 无生产构造点。

**裁决**: 保留 GATED,接线(在 ci_gate 执行失败计数处接入 detector)与
CardQuery 同窗口实施;n>32 的 `binomial_coefficient` 显式 panic 在接线时
一并改对数空间。

### 4. 引擎信号计数溢出边界

`pending_consensus_count`/`pending_red_team_count` 改饱和加法
(saturating_add)——与文档修正同窗口,防极端事件洪峰下 debug overflow panic。

## 后果

- "可达 ≠ 已装配"的第三态在 gsoe-evolution CRATE-CONTRACT 头以
  LIVE/GATED/RETIRED 三分显式登记,消除账面-事实张力。
- 接线窗口(v3.1.0)逾期仍未接线 ⇒ 按 ADR-193 式减法退役,不留第三态。
