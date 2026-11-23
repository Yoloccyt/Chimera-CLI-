//! Skills 能力面(W1-R4 合并)——技能图 + 生命周期 + 渐进加载
//!
//! GATED(ADR-L5-3 接线窗口):三个子模块当前无生产消费方(全域 grep 实证),
//! 保留依据是设计基线(§10.5 MSCE Skill 生命周期 / §11.1 PenguinHarness
//! 渐进加载)+ 完整测试链(`tests/skills_progressive_loader_test.rs` 三链路
//! 组合测试)。接线窗口:v3.1.0 前接入候选消费方(mas-sched 技能反馈环 /
//! L6 plan_skill_load);逾期仍未接线则走 ADR-193 式减法退役。
//!
//! 子模块:
//! - [`graph`]:技能依赖图 + 五因子复用率推荐 + 安全闸门(Ω₆ Reuse,ADR-049)
//! - [`lifecycle`]:MSCE 技能生命周期状态机(Probationary→Active→Archived)
//! - [`loader`]:PenguinHarness 渐进加载(Index First / Body on Demand)
pub mod graph;
pub mod lifecycle;
pub mod loader;
