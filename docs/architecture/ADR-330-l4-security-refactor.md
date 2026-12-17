# ADR-330: L4 安全层重构——三死面删除 / Sandbox 接线命令派发 / formal_gate 实装 / MATURITY 清偿

- **编号**：ADR-330
- **日期**：2026-11-21
- **状态**：Accepted（已收口,当日单会话实施）
- **决策者**：L4 重构授权（用户四项裁决 AskUserQuestion 落档：seccore 死面=全删三面 / Sandbox=接线命令派发 ⚖ / formal_gate=实装接线 ⚭ / MATURITY=两债清偿）
- **取号**：全域 grep `ADR-330` 实施前 = 0 命中（本批自产引用除外）；现最大主编号 ADR-329
- **关联**：ADR-328/329（前序 L3 收口）/ ADR-225 T-16（Sandbox 接线需新 ADR——本 ADR 即兑现）/ ADR-047（FormalVerifier 路线图,属性映射勘误）/ ADR-042（R2 冻结声明）/ ADR-035（wasmtime PoC,修订节随批）
- **执行报告**：`docs/reports/l4-security-refactor-execution-2026-11-21.md`

---

## Context

ADR-329 收口后用户裁决本轮转 **L4 安全层**。侦察实证四病灶：
1. seccore 双死面：sandbox_wasm.rs（532 行）+ paddock_sandbox.rs（~280 行）——SandboxBackend 三变体全仓零真实消费者,ADR-035 承诺的「SandboxBackend 分发逻辑」从未兑现（sandbox.rs 零 backend 引用）。
2. **seccore::Sandbox 执行体生产调用数=0**（audit.rs:16-19 书面自认）：四环 sandbox 环实为 `SeccoreSandboxGate` 纯判决函数（runtime.rs:100/210），与 Sandbox 零关系；Sandbox 现存真实用途 = 拦截率报告器（experience_loop.rs:263-271）+ doctor 探针。
3. formal_gate「接线完毕但断电」：聚合器完备（5/7 验证器实装）但 EvolutionOrchestrator::step 是 placeholder 且零调用者；:16 注释陈旧（auto-dpo 不存在）；ADR-047 属性编号漂移（decay formal.rs:4 声称的 Property #6 与 ADR-047:329 GQEP 超时矛盾）。
4. seccore 是全仓唯一 MATURITY≠TRUE 的 crate（DEFERRED|PLACEHOLDER-CN，3 条注释级债务）。

## Decision

### D1 — seccore 三死面删除（W-A，`2a818808`，−2,060 行）

**全删三面**（用户裁决）：sandbox_wasm.rs 全文件 + paddock_sandbox.rs 全文件 + AsaSandboxCoordinator（asa.rs :576-642 链尾，零外部消费者）+ WasmSandboxError 错误变体 + wasmtime(optional) + async-trait 两依赖摘除 + wasm-sandbox feature 删 + tests/paddock_sandbox_test.rs（9 用例）整删。

**护栏**：os_backend.rs:170 同名 `SandboxProvider` trait（OS 快照三分面）与 paddock struct 无关，不动。**ADR-035 修订节随批**：PoC 退役记录——承诺的「SandboxBackend 分发逻辑」从未兑现（部分未履行）；wasmtime 47.0.2 版本史实（16 RUSTSEC 修复）归档 git 历史不再占用清单。

### D2 — Sandbox 接线命令派发（W-B，`c63c5d86`+`f4eb7159`，⚖ ADR-225 T-16 兑现）

**全仓唯一生产进程 spawn 终点** = `chimera-cli/src/tool_plane/process.rs:101`（两链经 UnifiedExecutorAdapter 汇聚）。接线设计：

- ProcessToolProvider 增 `sandbox: tokio::sync::Mutex<Option<Sandbox>>` 字段。
- invoke 内 ProcessFence 前置判决保持既有报错形态（快速失败零变化）。
- spawn 块替换为 `Sandbox::audit_and_execute(Command{program,args,env:empty})`——全链=静态判决六类拦截 + Merkle 审计链 + 零信任 env 白名单 + risk 分档升级 + 隔离 spawn。
- 输出 JSON 加性 duration_ms/audit_hash 字段（原三字段超集）。

**结构化编程（await_guard 红线合规）**：take/put-back 模式——tokio Mutex<Option<Sandbox>>：take() 取出（独占所有权）→ drop guard → 无 guard 状态下 await → put-back 归还。guard 不跨 await ⇒ await_guard 双门零 GAP。**max_concurrency 2→1**（Merkle 审计链哈希块序要求严格串行）。取消语义变化：入口 pre-check + 内部 30s 超时兜底（去 select/cancel——串行化后无并发取消场景）。

**行为变化登记（ADR-330 D2）**：判决语义 ProcessFence 白名单拒绝 → Sandbox risk 分档拒绝（同源 CommandPolicy::default_secure；新增 risk_score ≥71 分档升级通道——部分原放行命令可能被拒）；env 零信任收紧。

### D3 — formal_gate 实装（W-C，`d8838d70`，⚖ 运行时零变化）

step() placeholder → 实装：EmptyFormalProvider collect_results → NamedPropertyResult::new 转换 → engine.evolve_with_formal_verification（fail-closed 门禁 + ShadowModeCircuitBreaker 熔断 + Critical 事件发布）。**语义诚实化**：placeholder 返回 Ok 掩盖了「门禁会拒绝」的事实 ⇒ 实装后 step() 正确返回 Err（fail-closed = designed 语义）。**运行时零变化**：r2_unfreeze feature off / CI off ≠ 解冻——GATED 代码完成 ≠ 运行时解冻。formal_gate.rs:16 注释勘误（验证器分布 5/7 清单）+ ADR-047 属性映射勘误（ADR-330 收口提交登记）。

### D4 — 覆盖率 floor：双路皆断，阻断登记（W-D，无 commit）

本机 llvm-cov 插桩构建失败（proc-macro2/quote build script `--instrument-coverage` exit 1——E0463 家族实证仍成立）；gh 无 auth 阻断 CI 回填。**不造数**：floor 三行不加，defaults.floor=45 兜底，遗留保持登记。

### D5 — MATURITY 两债清偿（W-D，`8f53f4c2`）

- asa.rs:156 措辞诚实改写（Week 5 占位 → P3-3 已增强 PPO/ScoreFusion 事实化 NEGATION 词表描述）
- asa.rs:529 compute_correctness_score 的 DEFERRED(T8-3) 债清偿：T8-3 裁决收案（PVL 语法定义文件不存在 ⇒ PVL 接线裁决不做，括号匹配刻意保留非待办）
- baseline seccore.DEFERRED=1 行删（只减）；escalation.rs:40 保留 PLACEHOLDER-CN（L4→L8 方向约束）
- seccore lib.rs 契约头：DEFERRED|PLACEHOLDER-CN → PLACEHOLDER-CN；chimera-cli lib.rs 契约头：NOT-IMPL-CN|PLACEHOLDER-EN → NOT-IMPL-CN（PLACEHOLDER-EN baseline 行删，只减）

### D6 — qeep 边界豁免行为锁 ×3（W-E，`1b4a666d`）

三豁免是设计决策而非遗漏——谁改回去必红：①超时不报孤儿（entangle 负责，队列不管）②spawn-detach 不报孤儿（调用方放弃跟踪，协议不越权）③orphan_reports() 只读不 drain（诊断面 vs 消费面分离，M11 防线钉住）。

## 红线突破授权登记

「禁删 NexusEvent 变体」硬红线经用户显式授权（ADR-329 4 变体 + ADR-330 0 变体——本轮 L4 无变体删除）。「R2/RL 解冻」红线边界：ADR-330 W-C 完成 GATED 代码但 feature off / CI off / 运行时零变化 ≠ 解冻——解冻仍需独立决策。「ADR-225 T-16」裁决（Sandbox 接线需新 ADR）由本 ADR-330 兑现。

## 台账变更（只减为主）

- **减**：seccore MATURITY 债 -1 行（DEFERRED）；impl_maturity_baseline seccore.DEFERRED=1 删 + chimera-cli.PLACEHOLDER-EN 删；error.rs WasmSandboxError 变体 -1；wasmtime/async-trait 依赖 -2。
- **迁移**：PrefetchStrategy seams/prefetch → rl_types（ADR-329 W-B 前序）。
- **不变**：L4 事件变体全活（ShadowBreakerTripped/SandboxViolation/AsaIntervention 等不涉及删除）；events 变体数 151。
