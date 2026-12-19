# ADR-338: DualExperienceBank 唯一归属裁决(ADR-L5-5)

- 状态: 已接受(2026-11-23,提交 cb553285 实施 repo-wiki 侧)
- 上下文: 同名双实现跨 L2/L5,且两侧均无生产构造点
- 决策: 唯一实现归属 L2 mlc-engine;repo-wiki 版退役;L5 未来经 CardQuery 消费

## 事实

- repo-wiki 版(`experience_bank.rs:59`):案例级检索复用 WikiStore +
  标签频次规则蒸馏(DistilledInsight → distilled_insights 表);
  全域零生产 `DualExperienceBank::new` 构造点。
- mlc-engine 版(`dual_experience_bank.rs:154`):TaskQuery/RetrievedExperiences
  形态,形近 v3.4.0 文档 §7.2 的数据结构设计;其文件头自陈"本类型今日没有
  任何生产构造点"。
- 设计文档自身矛盾:§7.2 居 L2 章节,组件表(doc:397)列 L5。

## 裁决理由

1. **职责边界**: 双层经验库是记忆域资产(案例级经验 = 记忆条目,全局蒸馏 =
   记忆沉淀),归 Ω₂-Compress/Ω₁₁-Synthesize 的学习扩展面;L5 Knowledge 的
   职责是知识检索与进化治理,不是经验存储。
2. **消费方向**: §10.1 算子(Draft/Debug)检索全局经验库的消费点在 L5
   gsoe-evolution——但经 `CardQuery` trait 依赖倒置消费(ADR-335 决策 2),
   不需要 L5 持有实现。L5→L2 为向下依赖,合规(§2.2,先例 repo-wiki→nmc-encoder)。
3. **形态贴合**: mlc-engine 版形近 §7.2 设计;repo-wiki 版是标签蒸馏特例。

## 实施与遗留

- repo-wiki 版已物理删除(ADR-336);`distilled_insights` 表保留零写入,
  历史库数据仍可由外部工具读取(schema 零破坏)。
- mlc-engine 版保留(GATED,接线窗口 v3.1.0):待 L2 记忆面接线或随
  ADR-193 式减法退役。
- gsoe-evolution 当前不依赖 mlc-engine;若 CardQuery 接线需要经验检索,
  新增 `gsoe-evolution → mlc-engine` 向下边,须同步登记
  `scripts/dep_edge_freeze.txt`。

## 后果

同名双实现消除;L2/L5 归属矛盾以 ADR 钉死,后续不得再产第二实现。
