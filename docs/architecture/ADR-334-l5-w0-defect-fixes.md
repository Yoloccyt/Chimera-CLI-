# ADR-334: L5 先决缺陷修复裁决(W0-F1~F4)

- 状态: 已接受(2026-11-23,提交 c19b314c / cb553285)
- 上下文: L5 层(repo-wiki + gsoe-evolution)穷尽式重构的 W0 波次
- 决策: 修复 4 项功能级缺陷,先于任何减法/优化落地

## 背景与证据

2026-11 的 L5 层 11 路并行勘察(报告存档于会话 tool-results)发现 4 项 P1 缺陷,
全部属于"文档承诺 vs 代码现实"的裂缝,若先重构会把缺陷固化:

### F1 形式化门否决不回滚(INV-042 未兑现)

`GsoeEvolutionEngine::evolve_with_formal_verification` 原流程:先 `evolve_once()`
(完成 generation+1、current_policy 替换、`GsoePolicyUpdated` 广播),formal gate
否决时仅 `return Err`——其 doc 注释自我声明的 INV-042("否决则回退/旧策略始终
保留")从未兑现,被否决的进化仍污染运行时策略并对外广播。

**裁决**: `evolve_once` 拆为 `propose_evolution`(纯计算,零状态变更)+
`commit_evolution`(状态提交+事件);验证路径改为"先提议→门裁决→熔断器→
通过才提交"。否决路径由结构保证零污染,无回滚义务。新增 E2E 不变量测试
`e2e_r2_unfreeze_rejection_preserves_state_inv042`。

### F2 CargoCiGate async 内同步阻塞子进程

`ci_gate.rs` 在 `async fn execute` 体内用 `std::process::Command::output()` 跑
整个 workspace 的 `cargo test`/`clippy`(分钟级),无超时、`SubprocessTimeout`
变体生产不可达;同文件文档自称使用 tokio::process(反向)。"workspace 未启用
tokio process feature"的辩护注释被根 `Cargo.toml` `tokio features=["full"]` 证伪。

**裁决**: 改 `tokio::process::Command` + 600s 超时(`run_cargo_with_timeout`,
超时值可注入以便测试);语义分层——"执行故障"(不可达/超时)映射
`Err(CiGateError)` 中止执行,"检查未通过"(非零退出)映射 `CiFailure` 聚合。

### F3 HNSW 脏标记 lost-update

`store.rs` 重建收尾无条件 `dirty.store(false)`,与并发写 `store(true)` 竞争
时丢失失效信号(dense 召回静默漏条目);check-then-act 无互斥,双并发查询
双重全量重建。

**裁决**: 布尔脏标记改 epoch 版本计数(`hnsw_epoch`/`hnsw_built_epoch`,
Release 序推进)+ `ensure_hnsw_index` 单飞闸(tokio Mutex + 双重校验)。
重建只推进到构建启动时观测的版本;构建期间的写入使版本继续前移,下次
检索必然重建——失效信号不可能丢失。

### F4 AffinityUnknownField 幽灵事件洪泛

判定要求 doc_id 为 `provider/model` 形态,而 wiki 检索命中的是 UUID entry_id
——每次 `hybrid_query` 的每个命中都发布该事件,两条生产检索路径全量触发;
事件本意是 MCA 路由键留痕(mca-gateway 为同源生产者)。

**裁决**: 摘除 repo-wiki 侧生产者(函数 + 形态判定辅助 + 专属测试);
事件变体保留(mca-gateway 合法生产者),TUI 事件分类测试不受影响。
CRATE-CONTRACT PRODUCERS 由 2 降为 1。

## 备选方案与取舍

- F1 备选"快照+事后回滚":事件已广播无法收回,事件流仍被污染;否决。
- F3 备选"重建持写锁阻塞写路径":违背写线程并发模型;否决。
- F4 备选"修正判定为 wiki 域规则":留痕语义本属 mca-gateway 面,
  repo-wiki 不应越权;否决。

## 后果

- 4 项缺陷修复均有回归测试;gsoe-evolution 426/0、r2_unfreeze E2E 4/4、
  repo-wiki 268/0 + doctest 10/10 全绿。
- F1 的 propose/commit 拆分为 W2-G3(CardQuery 生产实现)预留了
  "先验证后提交"的架构接缝。
