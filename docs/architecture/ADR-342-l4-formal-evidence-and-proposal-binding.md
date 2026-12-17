# ADR-342：正式验证归 L4、证据绑定 proposal、breaker 先观察

- Status: Accepted
- Date: 2026-11-28
- Decision key: DEC-L5-03
- Scope: A6–A7 / formal 与 R2 governance

## Background

正式验证器与 Unfreeze 治理寄居 L5，导致 L9 为复用验证器反向依赖 L5。正式结果可由调用方任意提供，存在验证 A、提交 B 的路径。NaN、未知节点与遍历截断曾被误判 Satisfied；breaker 主路径不可达。

## Decision

1. CriticMonotonicity、LineageChecker、InvariantClosureChecker 迁入 `decay-engine/src/formal/`；UnfreezeScope/Governor 迁入 `src/r2_governance/`；图与治理纯 DTO 归 L0。
2. L5 旧 formal/unfreeze 路径仅 re-export L4 一个版本窗，不保留第二实现。
3. `FormalEvidence` 绑定 ProposalId、CandidateDigest、base generation 与 signal counts；`validate_strict` 是七属性完整性的唯一裁决。
4. 引擎公开 `propose → collect → commit`：propose 只保存唯一 pending token，commit 复核 token、策略摘要、世代、信号与证据绑定。
5. breaker 先观察本批结果，再执行 gate；Violated 同时否决并永久跳闸。
6. 删除可传任意 `NamedPropertyResult` 的旧 formal evolution 入口。Shadow 必须显式构造。
7. 所有浮点入口拒绝 NaN/Inf；空输入 Skipped；未知节点/prerequisite Violated；遍历超过 4096 不得 Satisfied；DFS 使用显式栈。
8. 生产 orchestrator 注入候选感知 collector；没有真实观测的属性保持 Skipped，Strict 门 fail-closed。`r2_unfreeze` 保持默认关闭，不因代码合并自动解冻。

## Alternatives

- 继续把验证器寄居 L5：拒绝，职责错位并强化反向依赖。
- 保留任意结果兼容签名：拒绝，无法证明验证对象与提交对象一致。
- 用空证据合成 Satisfied：拒绝，伪造安全证据。

## Migration and rollback

workspace 调用方改直接依赖 L4；L5 re-export 保持短期源码兼容。回滚按 A6/A7 逆序 revert；R2 feature 保持 off，默认构建与冻结红线不变。

## Consequences

正向：验证、治理、进化职责分离，候选与证据不可错配，违规路径可审计。负向：真实观测管道不完整时严格提交会被拒绝，这是有意的安全行为；接入观测源必须另行证明，不得降低样本门槛。

## Verification

candidate A 证据提交 B 被拒；digest/generation/signal 不匹配被拒；NaN/Inf、未知 prerequisite、4097 节点、深链/深环测试；Violated 同时否决并跳闸；否决后 generation/policy/signals 与提交事件零变化；feature 矩阵与旧路径兼容测试。
