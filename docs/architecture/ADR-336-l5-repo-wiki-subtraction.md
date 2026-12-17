# ADR-336: repo-wiki 架构减法(W1,ADR-L5-3)

- 状态: 已接受(2026-11-23,提交 cb553285)
- 上下文: repo-wiki 13,441 行中约半数 pub 面零生产消费(全域 grep 实证)
- 决策: 按"退役优先于保留"原则逐项裁决;有设计基线+测试资产者给 GATED
  保留 + 接线窗口 v3.1.0;无基线者物理删除

## 退役清单(物理删除,净 -3,592 行)

| 面 | 规模 | 依据 |
|---|---|---|
| VectorIndex + MemoryKnnStore + vector/parallel.rs | ~1,627 行 | 生产零流量(store.rs 已切 HnswStore);唯一外部引用是测试/bench;精确 KNN proptest 无法映射 ANN 语义 |
| rules_layer | 301 行 | 无设计基线、无接线点、LPA 对接从未发生 |
| procedural_blueprint | 152 行 | 自陈"本期不实现在线更新";nexus-contracts blueprint.rs 消费层注释同步 |
| experience_bank(repo-wiki 版 DualExperienceBank) | 269 行 + 2 测试文件 + store 蒸馏写路径 | 与 mlc-engine 同名双实现且双侧零生产构造点;归属裁决见 ADR-338;distilled_insights 表保留零写入(schema 零破坏承诺) |
| behavior_localization(BGPD 通道) | 200 行 | 见 ADR-339 |
| knn_parallel / e2e_parallel bench | 2 文件 | 随 VectorIndex 死 |
| tests/proptest.rs(精确 KNN 属性) | 125 行 | 无法映射 ANN;HNSW 语义由 hnsw_p95_test + hnsw_store 内嵌测试覆盖 |

## 后续接线(2026-11-29)

- `generator`、`contradiction`/`relation` 写路径与 `iscm` 已由
  `chimera wiki --ingest/--anchors` 生产消费。
- `skills` 三链路已由 `chimera wiki --skills` 生产消费。
- 本节以下 GATED 描述保留为 2026-11-23 历史快照,现状以 crate contract 为准。

## GATED 保留(接线窗口 v3.1.0)

- **skills/**(graph/lifecycle/loader 三合一,W1-R4):§10.5 MSCE 生命周期 +
  §11.1 PenguinHarness 渐进加载设计基线;测试链完整(三链路组合测试)。
  候选消费方: mas-sched 技能反馈环、L6 plan_skill_load。
- **iscm 锚点面 / contradiction 写路径 / relation / generator**:pub 可见性
  本波次不动——tests/iscm.rs(518 行)与 ghost_conflict_shadow_set.rs
  (637 行,P3-W11 幽灵记忆防线)直接消费;pub(crate) 化的测试面连锁风险
  大于收益,推迟到接线窗口与退役二选一批次。

## 调用方适配(全部经 cargo check 全目标 + clippy 验证)

quest-engine e2e(3 处)、chimera-mas bench wiki_knn、repo-wiki tests/store.rs
(场景 2/7/端到端)、vector_bench(保留 hnsw 四组)统一改经 `HnswStore`
(VectorStore trait)。

## 后果

- CRATE-CONTRACT 头登记 LIVE/GATED/RETIRED 三分;"零 Stub ≠ 已装配"语义
  以显式登记替代默认假设。
- hybrid_query 生产路径不变;SQLite schema 零变更(旧库完全兼容)。
- R5(可见性收敛)与 R7(config builder/死 API 删除)修订为后续波次,
  理由见提交说明与 ADR-335 窗口条款。
