# ADR-347：GATED 面接线/退役窗口与文档三态

- Status: Accepted
- Date: 2026-11-28
- Decision key: DEC-L5-08
- Scope: A13–A14 / 文档、CI 与发布收口

## Background

repo-wiki generator、MAS WikiRetriever/KnowledgeChain、EvolutionOperatorRouter 等能力有实现与测试但无真实生产消费者；CODE_WIKI 仍记录旧 crate 数、内存 KNN、不存在的成功事件与旧 formal 入口。feature CI 缺少 r2_unfreeze 独立检查与 mca/hooks Clippy。

## Decision

1. 文档严格区分 LIVE、GATED、RETIRED；模块存在、生产装配、默认启用是三件不同的事。
2. generator 已由 `chimera wiki --ingest` 生产装配;CLI wiki 查询保持 sparse-only;MAS 检索仍保持 GATED,直至生产构造可达性测试找到真实消费者。
3. EvolutionOperatorRouter 的选择/反馈统计与 CardQuery 查询链已 LIVE；`execute` 由 `r2_unfreeze` 的 `chimera evolve` 独立命令消费,不接入 LLM 生产链。
4. 删除 `FormalVerificationPassed` 成功事件的不实文档主张，不新增零消费者事件。
5. 三因子描述改为“评分纯、选择有状态、RNG 可注入”；通用 HNSW 归 nexus-compute；formal/R2 归 decay-engine。
6. CI 增加 `r2_unfreeze` feature check/test；`mca,hooks` 增加 Clippy；coverage 覆盖 hooks；补齐 feature 矩阵。
7. CODE_WIKI、ADR index、crate contract、SQLITE_SCHEMA、CHANGELOG 与代码同批更新。

## Alternatives

- 永久保留无消费者 GATED：拒绝，技术债持续累积。
- 为凑闭环把模板算子接 LLM：拒绝，制造虚假生产价值。
- 只在文档声称 LIVE：拒绝，违背可证伪与可追溯纪律。

## Migration and rollback

公开 API 旧路径仅保留一个版本窗，不保留反向依赖假兼容。文档/CI 可逐提交 revert；不得回滚已验证的正确性修复。

## Consequences

正向：文档与生产可达性一致，feature 门控代码持续被验证。负向：部分能力明确标为 GATED，短期不提供所谓“完整生产闭环”；这是诚实状态而非功能缺失。

## Verification

crate contract/CODE_WIKI/ADR index 一致；依赖、可达性、文档与 fn-length 门；`KnowledgePorts` 生产构造可达性负向守卫；默认、r2_unfreeze、hooks、mca、mca+hooks 矩阵；全量测试、release ignored、安全审计与性能门；工作树无未归属临时产物。
