//! Skills 能力面(W1-R4 合并)——技能图 + 生命周期 + 渐进加载
//!
//! LIVE(2026-12-12 W-V8 P1 订正;原 GATED 记述已过期):三个子模块**已有生产消费方**
//! —— `chimera-cli/src/commands/wiki.rs:42-43,47` 导入 `SkillGraph` /
//! `SkillLifecycleManager` / `ProgressiveSkillLoader`,`:309-310` 与 `:320`
//! 在 `chimera wiki --skills` 生产路径构造并使用(ADR-336「后续接线」节已登记
//! 「skills 三链路已由 `chimera wiki --skills` 生产消费」)。
//! WHY 由 GATED 改判 LIVE:原「三个子模块当前无生产消费方(全域 grep 实证)」的
//! 结论早于 `chimera wiki --skills` 接线;保留会让后续波次误判该面可自由删改。
//! 原接线窗口(v3.1.0 前接入候选消费方 mas-sched 技能反馈环 / L6 plan_skill_load;
//! 逾期仍未接线则走 ADR-193 式减法退役)已由上述 L10 消费方满足,不再作为退役依据。
//!
//! 子模块:
//! - [`graph`]:技能依赖图 + 五因子复用率推荐 + 安全闸门(Ω₆ Reuse,ADR-049)
//! - [`lifecycle`]:MSCE 技能生命周期状态机(Probationary→Active→Archived)
//! - [`loader`]:PenguinHarness 渐进加载(Index First / Body on Demand)
pub mod graph;
pub mod lifecycle;
pub mod loader;
