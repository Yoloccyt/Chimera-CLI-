# ADR-339: chimera grep 代码通道下线(W1-R6,ADR-L5-7)

- 状态: 已接受(2026-11-23,提交 cb553285)
- 上下文: AgentGrep 双通道(知识 + BGPD 代码)中代码通道生产恒零命中
- 决策: 下线代码通道,单通道化;behavior_localization 模块退役

## 事实

- `AgentGrep` 代码通道依赖 `BehaviorLocalizer` + `HarnessHandbook`;
  Handbook 的自动生成(L1 AST/L2 调用图数据填充)**从未实现**
  (模块头自陈"超出本期规模")。
- 两处生产构造点(`chimera-cli/src/commands/grep.rs:41`、doc 示例)均传
  `HarnessHandbook::default()`(空 stages/units)⇒ `localize` 恒返回空
  Vec ⇒ 用户可见的 `chimera grep` 代码通道输出恒为零。
- 属"功能标志式半成品":功能入口在,真实能力永不到达——违背
  §6.1"禁止功能标志,用能力场自然进化替代"精神。

## 裁决

- 删除 `AgentGrep` 的 BehaviorLocalizer 依赖、`CodeHit` 类型、
  `code_hits` 字段、`AgentGrepConfig.max_code_hits`;构造器改
  `AgentGrep::new(config)`。
- `behavior_localization.rs` 整模块退役(200 行;BGPD L1/L2 数据生成若
  将来落地,模块可经 git 历史复活——本提交即留痕点)。
- CLI 输出诚实化:"未找到匹配「pattern」的知识条目";`AgentGrepReport`
  serde 形态变化(删 code_hits)对 CLI JSON 输出是破坏性变更,但
  chimera-cli 是唯一消费方,随本 ADR 同批适配。

## 备选方案

- **实现最小 Handbook 构建**(AST/grep 索引):超出 L5 重构波次范围,
  且 BGPD 数据面需要独立设计评审;登记为未来接线候选。
- **保留通道+文档标注**:保留即维护死代码 + 误导性 CLI 输出;否决。

## 后果

`chimera grep` 恢复单通道诚实语义;若 BGPD Handbook 落地,双通道复活
须引用本 ADR 并重新走接线窗口流程(ADR-335 窗口条款)。
