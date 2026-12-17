//! RHI-CG 通道 B 显著性检测 — 单尾二项检验实现(P5.2.2)
//!
//! 对应架构层: L5 Knowledge(gsoe-evolution)
//! 对应 ADR: ADR-044 决策 6(显著性检测算法选型)+ ADR-045 决策 8(否决证据检查独立化)
//! 对应任务: P5.2.2(SignificanceDetector 显著性检测算法)
//!
//! # 核心职责
//!
//! 通道 B 的"连续 3 次统计显著回归才否决"判定需要两层逻辑:
//!
//! 1. **单尾二项检验**(本模块):给定 N 次运行中观察到 K 次回归,
//!    计算 P(X >= K | n=N, p=0.5) 单尾 p-value。p < 0.05 表示回归
//!    在统计上显著(非随机抖动)。
//!
//! 2. **否决证据检查**(`check_veto_evidence`):独立函数,组合
//!    `regression_streak >= 3` + `significance < 0.05` 两个条件,
//!    满足则允许通道 B 否决,否则返回 `VetoEvidenceInsufficient`。
//!
//! # 设计决策(WHY)
//!
//! ## 1. 手写二项检验而非引入 statrs 依赖
//!
//! workspace Cargo.toml 未引入 `statrs` 依赖(核实见 ADR-044 决策 6
//! 描述偏差)。为遵循"依赖最小化"原则(§4.1 通用约定),本模块手写
//! `binomial_sf`(survival function)实现。N <= 32 时数值稳定
//! (与 `binomial_coefficient` 的 u64 溢出断言边界一致,R3-E06-4 订正:
//! 旧注释误写 N <= 10 与断言矛盾);典型 N = 3-5
//! (VETO_STREAK_THRESHOLD = 3),无需对数空间。
//!
//! ## 2. 单尾而非双尾
//!
//! 设计 §7.4 明确"连续 3 次显著回归"是单方向(回归方向)的统计显著性,
//! 单尾检验比双尾检验更符合语义。
//! ⚠️ R3-E06-4 订正(追溯 ADR-043 决策 3 的 R1 算术错误):
//! P(X >= 10 | n=14, p=0.5) = 1471/16384 ≈ 0.0898(8.98%),**非** 旧注释
//! 所写的 ≈0.059——10/14 实际未达 p<0.05,需 ≥11/14(P ≈ 0.0287)才达。
//! R2 晋级主判定已改用 Wilson 单侧下界(ADR-053-rev3),不受此误影响。
//!
//! ## 3. 否决证据检查独立函数(ADR-045 决策 8)
//!
//! `check_veto_evidence(regression_streak, significance)` 是独立函数,
//! 不占用 INV-9 命名空间。INV-9 是 MAS 子系统委托图无环不变量(L9),
//! 否决证据检查是通道 B 进化回路逻辑(L5),两者架构层归属不同。
//!
//! ## 4. SignificanceDetector 有状态累积器
//!
//! `SignificanceDetector` 持有 `regression_streak` 状态,通过 `record_regression()`
//! 累积回归次数,通过 `reset()` 在 CI 通过时清零。这样调用方无需
//! 自己维护 streak 计数器,降低误用风险。
//!
//! # 学习不在关键路径(ADR-031 决策 4)
//!
//! `SignificanceDetector::is_significant()` 与 `check_veto_evidence()` 是
//! 纯计算函数,无 IO 与网络调用,延迟 < 1µs,不阻塞推理路径。

mod binomial;
#[path = "const.rs"]
mod consts;
mod detector;

pub use consts::{NULL_HYPOTHESIS_P, SIGNIFICANCE_THRESHOLD, VETO_STREAK_THRESHOLD};
pub use detector::{check_veto_evidence, SignificanceDetector};
