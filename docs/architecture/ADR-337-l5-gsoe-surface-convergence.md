# ADR-337: gsoe-evolution 面收敛(W2,ADR-L5-4)

- 状态: 已接受(2026-11-23,提交 e9533365)
- 上下文: SPEC_DAG 全局机器生产零消费;文档承诺与实现多处脱节
- 决策: 全局态物理删除;文档承诺按 ADR-335 逐项裁决;L0 契约对齐机制不动

## SPEC_DAG 全局快照机器删除(W2-G5)

**事实**: `SPEC_DAG`(进程级 LazyLock<RwLock<SpecDagSnapshot>>)的唯一
生产消费者 TUI DagVizPanel 自 PS-2 批次3 起改事件流派生
(chimera-tui/src/panels/dag_viz.rs 自述"不再直调");register/rollback 热路径
上的全局写锁 + 线性去重仅为测试存在。

**删除物**: SPEC_DAG 静态量、spec_dag_snapshot()、reset_spec_dag()、
SpecNode/SpecEdge/SpecDagSnapshot 类型、spec_registry 快照维护块、
tests/spec_dag_test.rs(162 行)。

**保留物**: `SpecRegistry::lineage()`(实例级谱系事实查询)与
SpecRegistered 事件——谱系审计面未断,只是不再经全局可变缓存。

**取舍**: 曾考虑"改实例级快照随 SpecRegistry 返回"——TUI 已不消费,
任何替代形态都是为新消费者预支抽象(YAGNI);选择彻底删除,将来
DagViz 若复活可从 SpecRegistered 事件流重建(PS-2 已验证此路径)。

## 复核后保留不动的两项(W2-G7)

1. **`RlUpdateTarget::AutoDpoPreference`**:ADR-052(更新目标白名单)与
   ADR-053(③-c 推迟至独立 ADR)正式登记,chimera-mas
   shadow/readiness.rs:92 生产引用——是"登记在册的冻结目标"而非悬空指涉。
2. **`immutable_surfaces() -> &'static [ImmutableSurface; 32]` 定长返回**:
   ADR-225 建立的批次对齐机制(L0 harness_spec 契约 + gsoe 两委托 +
   fuzz 计数锁同步演进),每次 NexusEvent 定级变更按批对齐是有意设计,
   单边去定长反而破坏该机制的一致性。

## 后续接线(2026-11-29)

`aegis`/`spec_loader`/`spec_registry`/`significance`/`rtl_shadow`/`epts`/
`self_improvement`/`meta_adapter`/`checkpoint_preserver` 已由 `r2_unfreeze`
的 `chimera evolve` 请求驱动;默认构建行为不变。

## CRATE-CONTRACT 重写

MATURITY 回填 TRUE;增 LIVE/GATED/RETIRED 模块面状态节(GATED:
aegis/spec_loader/spec_registry/significance/rtl_shadow/epts/
self_improvement/meta_adapter/checkpoint_preserver,接线窗口 v3.1.0)。

## 后果

- 进程级全局可变状态 -1;注册/回滚路径不再持全局写锁。
- 文档-代码偏差 20+ 项中的 lib.rs 部分闭环;剩余偏差(v3.4.0 §10 对照表)
  登记于 CODE_WIKI 由后续文档波次统一回执。
