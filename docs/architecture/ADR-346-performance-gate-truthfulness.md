# ADR-346：性能门单一口径与 strict ghost

- Status: Accepted
- Date: 2026-11-28
- Decision key: DEC-L5-07
- Scope: A13 / 性能台账、脚本与 workflow

## Background

formal gate 阈值关键词使用不存在的 `/256`，HNSW 1K bench 已删除，`wiki_knn_slo` 外部脚本读 median 而文档称 p95，部分 SLO 使用 advisory 通道。幽灵键与统计口径错配使“绿”不可证伪。

## Decision

1. formal gate 关键词改为实际 Criterion ID `/7`。
2. 恢复 HNSW 1K 实体 bench，或正式退役 RL-04；本批选择恢复。
3. `wiki_knn_slo` 明确为 median SLO，p95/p99 仅诊断；外部门按登记的 statistic 读取，禁止把 median 当 p95。
4. `bench_check` 阈值断言启用 `--strict`，关键词歧义与零匹配幽灵键均失败。
5. repo-wiki/gsoe 纯 src 改动纳入 bench workflow 触发路径。
6. 新阈值首轮只采集，标注 `[待校准]`；已有阈值不得静默放宽。关键 SLO 从 advisory 转阻塞前需稳定采样与治理授权。
7. Wiki 记录 sparse/dense/RRF/get_many 延迟、索引重建原因与损坏行；Tool 记录执行 p95、resource wait、cleanup state 与一致 arbiter 快照；Post audit 区分 enqueued/completed/dropped 并支持 shutdown/drain。
8. Windows 定时器粒度约 15.6ms，MTPE 模拟推理 fixture 校准为 20ms；CSA N=5 阈值由 `<20ms` 调整为 `<30ms`，保留 10ms 调度余量。首次 release ignored 原始样本为 20.884ms，旧阈值测量的是时钟粒度而非预测开销。

## Alternatives

- 继续 advisory 与 median/p95 混称：拒绝，无法识别假绿。
- 直接删除幽灵阈值：拒绝，必须先证明对应能力已退役或恢复真实 bench。
- 无基线锁死新阈值：拒绝，会把环境噪声变成长期误报。

## Migration and rollback

阈值表与关键词保持单一真值源，CI 与脚本同批更新。性能门可逐项回退，正确性与可观测性代码保留。阈值调整必须附原始样本、回归原因与 ADR。

## Consequences

正向：零匹配与口径漂移直接失败，median/p95 不再混用。负向：首次严格门可能暴露历史幽灵键；必须逐项修复或正式退役，不得重新打开 advisory 掩盖。

## Verification

幽灵键负控、关键词歧义负控、median/p95 解析测试、HNSW 1K fixture、metrics 低开销基准、hook 队列满与 shutdown/drain 测试；性能原始样本独立归档。

本轮实测：formal gate 446.69ns（阈值 2µs）、三因子 64 候选 13.64µs（50µs）、hybrid 10K 10.20ms（20ms）、PlanRunner c8 14.89ms（80ms）、HNSW 1K 51.25µs（10ms）、HNSW 10K/100K p95 164.6/697.8µs（50ms）；CLI 六个启动命令 median 61.71~93.90ms（100ms）。
