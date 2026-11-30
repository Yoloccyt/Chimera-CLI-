# ADR-341：repo-wiki Current-only 与严格数据契约

- Status: Accepted
- Date: 2026-11-28
- Decision key: DEC-L5-02
- Scope: A1–A5 / repo-wiki

## Background

Historical 与 Transition 条目可经 FTS、LIKE 和 HNSW 默认召回，形成幽灵记忆。普通行解码会把损坏 BLOB、JSON、时间戳和向量静默降级为默认值。FTS schema 与稀疏查询缺少严格边界。

## Decision

1. `WikiEntry`、ID、Limit、EmbeddingSpec 与知识端口归 L0；repo-wiki 原路径 re-export 一个版本窗。
2. 默认 `search` 只召回 Current，不提供 `include_historical`。Historical 仅允许精确读取、关系图与审计访问。
3. 应用层与 SQLite trigger 双层拒绝 archived→Current；entries、relations、FTS 保持同一写事务。
4. HNSW 重建只读 Current；普通读取使用严格 row DTO 与 `TryFrom`，损坏数据返回 `CorruptEntry`。
5. HNSW 公共写入、查询与 batch 入口校验维度和有限浮点；batch 单锁原子提交；compact 以 generation CAS 安装。
6. FTS 校验列、tokenizer、trigger、版本与内容摘要；稀疏查询在 SQL 层 LIMIT，只返回 ranked ID；tokenizer 不支持时保留受控 fallback。
7. 新 API 为 `upsert_current(entry, IdempotencyKey)`、`archive`、`search`、`get_many`；旧 `hybrid_query` 仅作 deprecated wrapper。
8. 幂等 UPSERT 以 IMMEDIATE 事务同时提交条目与 `wiki_write_receipts` 回执；同键同请求标记 `replayed`，同键不同内容返回 `IdempotencyConflict`，空键返回 `InvalidInput`。

## Alternatives

- 查询后过滤 archived：拒绝，Top-K 已失真且浪费索引容量。
- 保留 Historical 搜索开关：拒绝，双索引与默认误召回风险高于收益。
- 坏行跳过或默认值补齐：拒绝，破坏检索可信度且不可审计。

## Migration and rollback

`schema_meta.entries_schema_version`（当前 v5；v5 追加 Current `(created_at, entry_id)` 分页 partial index）、幂等回执表、temporal trigger 与 partial index 为加性迁移，每步一个事务。`temporal_meta=NULL` 继续视为 Current，历史数据不重写。迁移前备份主文件、WAL、SHM。回滚不得破坏已升级 schema 的写兼容。

## Consequences

正向：消除幽灵记忆，损坏数据显式失败，FTS/HNSW 的资源边界可判定。负向：用户默认搜索结果会按既有契约减少 archived 条目；旧 API 在下一版本窗删除。

## Verification

Historical/Transition 在 sparse、LIKE、dense、hybrid 四链路均不召回；精确 get 可读；外部 SQL 反向更新被 trigger 拒绝；坏 BLOB/JSON/时间戳/NaN/Inf 矩阵；FTS schema 篡改、空查询、宽 LIKE、大结果 LIMIT 与旧库重开测试。
