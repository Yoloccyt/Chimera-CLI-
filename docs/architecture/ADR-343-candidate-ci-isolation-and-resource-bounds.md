# ADR-343：候选 CI 隔离与子进程资源边界

- Status: Accepted
- Date: 2026-11-28
- Decision key: DEC-L5-04
- Scope: A8 / SpecRegistry 与 CargoCiGate

## Background

候选物化曾写入真实工作树；子进程 stdout/stderr 无上限，Unix 只终止父进程，深图 DFS 有栈溢出风险。SpecRegistry 只检查版本存在，可能提升旧版本、旁支或无 CI 证据的候选。

## Decision

1. SpecRegistry 直接注册入口执行与 SpecLoader 相同的规范序列化字节预算与严格 auxiliary 校验。
2. candidate 必须严格新于 active、位于 active 后代链，并绑定真实 CI 证据；promote 再次复核 active 基线、谱系、spec/产物摘要与工作树指纹。
3. 候选 TOML 物化到独立临时目录，不污染真实工作树；workspace fingerprint 与 spec digest 分离绑定。
4. stdout/stderr 分别有界读取，超限终止进程树并返回 `OutputLimitExceeded`。
5. Unix 使用独立进程组、kill group 并 wait；Windows 保留 `taskkill /T /F` 与 wait。
6. INV-9 与 lineage 遍历改显式栈迭代，深链和深环不得耗尽调用栈。

## Alternatives

- 继续写真实工作树：拒绝，污染用户状态且无法证明 CI 输入。
- 无界读取后截断：拒绝，峰值 OOM 已发生后才处置。
- 事后补 CI 证据：拒绝，证据与候选可能错配。

## Migration and rollback

无持久化 schema 变更。候选证据生命周期由隔离 TempDir 与 workspace guard 保活。回滚按 A8 整体 revert，不扩大候选豁免，也不恢复工作树写入。

## Consequences

正向：候选来源、内容与 CI 裁决可审计，子进程峰值内存和进程树回收有界。负向：工作树指纹扫描增加 set/promote 成本；大工作树需要缓存优化时不得削弱漂移检测。

## Verification

1MiB±1 注册边界；旧版本、旁支、active 自身、无 CI promote 被拒；物化前后工作树 entries 不变；stdout/stderr 超限终止；Unix 孙进程回收；10 万节点深链/深环；promote 前工作树漂移保留 active 不变。
