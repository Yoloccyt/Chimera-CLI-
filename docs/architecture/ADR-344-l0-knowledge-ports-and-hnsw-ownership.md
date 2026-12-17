# ADR-344：L0 知识端口与通用 HNSW 所有权

- Status: Accepted
- Date: 2026-11-28
- Decision key: DEC-L5-05
- Scope: A1/A2/A6/A10 / 跨层依赖收敛

## Background

`chimera-mas`（L9）直接依赖 repo-wiki/gsoe（L5）以及 NMC/OSA 具体实现；上下文召回还复用 repo-wiki 的 HNSW。通用向量索引与知识条目生命周期混在一起，造成两条反向依赖族。

## Decision

1. 知识 ID、Query、Limit、EmbeddingSpec、KnowledgeSearchPort、TextEmbeddingPort 归 L0；repo-wiki 实现端口，MAS 只依赖端口。
2. 通用 `HnswStore` 实现迁入现有 L0-B `nexus-compute`，repo-wiki 与 MAS 均向下依赖；repo-wiki 只拥有索引生命周期与 Current-only 重建。
3. MAS 的 WikiRetriever 通过 L0 端口完成编码、检索与回取；风险类型独立于 L6 RiskLevel。
4. MAS formal 与 Unfreeze 消费改走 L4；shadow/readiness 不依赖 L5。
5. L10 提供 `KnowledgePorts` 装配器；真实生产消费者出现前，WikiRetriever/KnowledgeChain 保持 GATED。
6. 不新建 crate，不扩大 dep freeze 例外。

## Alternatives

- 扩大 L6/L9→L5 freeze：拒绝，把临时例外变成长期架构。
- 为 MAS 复制一套 Wiki/HNSW：拒绝，重复实现与数据契约分裂。
- 新建知识 crate：拒绝，违反 ADR-049 与当前规模约束。

## Migration and rollback

`repo_wiki::{WikiEntry,HnswStore}` 保留一个版本窗 re-export；MAS 测试中的 L5 dev-dependency 仅用于对拍，不算生产边。回滚按 A1/A2/A6/A10 逆序执行，端口为加性契约；不得重新宣称反向依赖合规。

## Consequences

正向：生产依赖图移除 `chimera-mas→repo-wiki/gsoe-evolution`，HNSW 可被知识层与 MAS 复用。负向：MAS 需要组合根注入嵌入实现；GATED 端口没有真实消费者时不得标 LIVE。

## Verification

L0 serde 与 Limit/Embedding 不变量；HNSW 新旧 Top-K 对拍、有限浮点、batch、compact 并发测试；MAS mock port 契约；生产依赖图与可达性检查；L10 装配测试明确报告 GATED。
