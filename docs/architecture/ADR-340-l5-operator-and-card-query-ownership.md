# ADR-340：EvolutionOperatorRouter 归 L5 与 CardQuery 所有权

- Status: Accepted
- Date: 2026-11-28
- Decision key: DEC-L5-01
- Scope: A9 / `2.30.0-omega` 迁移窗

## Background

`faae-router`（L6）曾生产依赖 `gsoe-evolution`（L5），并把进化算子路由与专家路由混在同一 crate。`OperatorRouter::execute` 没有真实生产消费者，四算子输出仍是模板字符串。`CardQuery` 的生产适配位于 L10，直接查询 L3 `ExperienceCardStorage`。

## Decision

1. `operator_router.rs`、`card_feedback.rs`、父本与变体事件订阅迁入 `gsoe-evolution/src/operators/`，公开名改为 `EvolutionOperatorRouter`。
2. `faae-router` 删除对 `gsoe-evolution` 的生产依赖，只保留专家路由；chimera-cli 对 faae 的零引用幽灵边同批删除，faae 专家路由在真实消费者出现前登记为 GATED。
3. `CardQuery` 抽象留在 L5；L10 `CmtCardQuery` 继续适配 L3 物理存储，不新建第二经验 bank。
4. `ThreeFactorSelector` 的评分为纯函数，选择与访问计数为有状态步骤，RNG 经 `RandomSource` 注入，计数使用饱和加法。
5. `spawn_experience_loop` 拆为存储打开、总线 sidecar、进化路由、卡片流水线与句柄组装阶段，遵守单函数不超过 200 行。
6. router 的选择与卡片反馈统计已 LIVE；`execute` 由 `r2_unfreeze` 的 `chimera evolve` 独立命令消费,不接入 LLM 生产链,也不得宣称模板算子已具备生产代码生成质量。

## Alternatives

- 保留 L6→L5 冻结边：拒绝，扩大反向依赖例外。
- 将 CardQuery 上提 L0：拒绝，当前消费者与实现编排均在 L5/L10，属于过早抽象。
- 为兼容保留 `faae-router::OperatorRouter`：拒绝，假兼容会重新引入禁止的依赖边。

## Migration and rollback

workspace 调用方改导入 `gsoe_evolution::EvolutionOperatorRouter`。L10 仅装配查询与反馈能力，不新增执行调用。回滚按 A9 整体 revert；不得恢复 L6→L5 生产边。

## Consequences

正向：L6 职责收敛，L5 统一拥有进化算子，函数长度与 RNG 可测试性改善。2026-11-29 复核确认 `CmtCardQuery` 已在 L10 组合根注入，查询链 LIVE；`execute` 已由 `r2_unfreeze` 独立命令消费。负向：旧 router 导入路径是破坏式变更；模板算子仍不得接入 LLM 生产链。

## Verification

依赖图无 `faae-router→gsoe-evolution`；router 迁移对拍测试；三因子固定 RNG 与饱和计数测试；`spawn_experience_loop` 阶段函数与 fn-length 门；L10 GATED 声明检查。
