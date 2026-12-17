//! 策略模块 — GRPO 采样、变异与适应度评估
//!
//! 对应架构层:L5 Knowledge
//!
//! # 子模块
//! - `grpo`:GRPO 组采样与组内相对优势计算
//! - `mutation`:策略参数变异(Gaussian/Uniform/Elite)
//! - `fitness`:基于规则的适应度评估(**生产口径**：(reward+1)/2；与
//!   `fitness_parallel` 的样本级评分 0.6·成功率+0.4·置信度 **无换算关系**，
//!   两者不可跨模块比较，ADR-359 D-3)

pub mod fitness;
pub mod grpo;
/// Milestone C-2: 策略模型调用注入（PolicyModelInvoker）
///
/// **GATED**：注入缝已就绪，但生产不可达（ADR-359 D-2）——引擎三处路径均走 None。
/// 详见 `model` 模块头的三态声明。
pub mod model;
pub mod mutation;
