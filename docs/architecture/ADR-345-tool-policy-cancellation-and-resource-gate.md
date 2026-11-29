# ADR-345：统一 ExecPolicy、取消 drain、AccessSet 与 ResourceGate

- Status: Accepted
- Date: 2026-11-28
- Decision key: DEC-L5-06
- Scope: A11–A12 / L7 工具执行面与 L10 装配

## Background

LLM 直达共享 ToolRuntime 时 policy=None，Deny 工具仍可到达 provider。外层取消会丢弃在飞 invoke future；AccessSet 只有单集合，无法表达 read-read 并行；预算、provider、资源与 lane 准入序不完整。

## Decision

1. 所有共享 ToolRuntime 构造必须注入同一份 `Arc<ExecPolicy>`，删除 None bypass。
2. LLM 使用 ToolCallSet 持有 in-flight futures；取消时先取消 child token，再有界 drain，最后生成守恒 BatchReport。
3. provider drain 与 cleanup 共用绝对 deadline；drain 未完成不得并发 cleanup；超时或清理不确定返回 `CleanupUnknown` 语义的 `CleanupState::Unknown`。
4. AccessSet 拆为 reads/writes；read-read 不冲突，read-write/write-write 冲突；Unknown/Exclusive 全局保守；路径按平台词法规范化，无法归一即 Unknown。
5. ToolDescriptor 携带 ToolClass、AccessSet 与 provider RPS/burst；未知工具保守串行。
6. ResourceGate 以短临界区 active map + Notify generation 管理 RAII lease，执行期间不持锁。
7. 固定准入序为 BudgetArbiter → provider permit → rate/resource lease → lane permit；任一阶段取消由 RAII 归还。
8. Gather 接入共享 arbiter；PlanRunner 仅对不自行管理同一 arbiter 的执行器扣费，避免重复。
9. ToolRuntimeConfig 删除 lane/provider 镜像字段，额度唯一来自 SchedulerLimits。

## Alternatives

- 外层补丁绕过 policy：拒绝，旁路仍可被其他调用方复现。
- 单集合 AccessSet：拒绝，read-read 假冲突会无谓串行化。
- 取消即丢弃 future：拒绝，进程、文件锁、远端会话与审计可能泄漏。

## Migration and rollback

ToolPlan JSON 不增加 access 字段，访问集合由 descriptor、工具名与参数派生。旧 lane 配置从唯一 SchedulerLimits 派生。回滚可恢复默认 Unknown/Exclusive 保守串行，但不得恢复 policy bypass 或错误放行。

## Consequences

正向：工具调用具备统一策略、资源感知并行、可观测取消与清理边界。负向：ResourceGate 增加准入开销；Unknown 路径会降低并行度，这是安全默认而非缺陷。

## Verification

Deny 后 provider calls=0；Ask 行为不变；取消 cleanup 完成；远端 cleanup 超时 Unknown；BatchReport 守恒；conflicts 对称/单调/自反 proptest；read-read 并行与读写串行；路径前缀、Unknown、预算不超发、许可归还、RPS/burst 与取消清理测试。
