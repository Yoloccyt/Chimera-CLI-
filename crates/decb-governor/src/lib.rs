//! CRATE-CONTRACT BEGIN
//! LAYER:    L8
//! ROLE:     双档认知预算治理 — 高低双档切换的认知预算治理器
//! BACKEND:  none
//! PRODUCERS: 5 BudgetAdjusted,BudgetExceeded,BudgetMetricsUpdated,BudgetStatsReported,ResourceRecovered
//! CONSUMERS: 2 chimera-cli,efficiency-monitor
//! MATURITY: TRUE
//! CRATE-CONTRACT END
//! 双档认知预算治理 — 高低双档切换的认知预算治理器
//!
//! 对应架构层:L8 Parliament
//! 对应创新点:DECB(Dual-tier Cognitive Budget)
//!
//! # 核心职责
//! - 连续可调预算系数计算([0.0, 1.0],基于复杂度/紧急度/剩余预算)
//! - 高低档自动切换(HighTier / LowTier / Degraded,带滞后机制)
//! - 预算溢出检测与降级(后台监控 + 自动降级链路)
//! - 预算消耗统计(累计消耗、利用率、剩余预算)
//!
//! # 依赖方向(§2.2 依赖铁律)
//! DECB 是 L8 层,不能向上依赖 L9 Quest Engine。Quest 信息通过
//! `QuestBudgetInput` 值对象传入,实现层间解耦。
//!
//! # 事件集成(Week 5 Task 37)
//! 已集成 event-bus,发布以下事件:
//! - 档位切换 → `BudgetAdjusted` 事件
//! - 溢出降级 → `BudgetExceeded` 事件 `[Critical]`
//! - 统计报告 → `BudgetStatsReported` 事件
//! - 结构化预算指标 → `BudgetMetricsUpdated` 事件(WS-4A,与统计报告同周期发布)
//! - 降级后资源恢复 → `ResourceRecovered` 事件(§16.4 孤儿治理,打通 quest-engine ambient_mode)
//!
//! # 快速示例
//! ```
//! use decb_governor::{DecbGovernor, DecbConfig, QuestBudgetInput};
//!
//! let governor = DecbGovernor::new(DecbConfig::default()).unwrap();
//! let quest = QuestBudgetInput::simple("quest-1");
//! let coefficient = governor.compute_budget(&quest);
//! println!("budget coefficient: {}", coefficient);
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

pub mod config;
/// DECB 成本回算 — 将实际成本回写到 decb-governor 的预算核算
pub mod cost_callback;
/// DECB 成本事件订阅器（消费 StreamSessionCompleted）
pub mod cost_subscriber;
pub mod error;
pub mod governor;
pub mod overflow;
pub mod types;

// === 关键类型重导出,简化外部导入 ===
pub use config::DecbConfig;
pub use cost_callback::DecbCostCallback;
pub use cost_subscriber::{spawn_cost_subscriber, MICRO_PER_CENT};
pub use error::{DecbError, DecbErrorKind};
pub use governor::DecbGovernor;
pub use overflow::OverflowDetector;
pub use types::{BudgetCoefficient, BudgetConsumption, BudgetStats, BudgetTier, QuestBudgetInput};

/// 预导入模块 — 提供最常用类型
pub mod prelude {
    pub use crate::config::DecbConfig;
    pub use crate::error::DecbError;
    pub use crate::governor::DecbGovernor;
    pub use crate::overflow::OverflowDetector;
    pub use crate::types::{
        BudgetCoefficient, BudgetConsumption, BudgetStats, BudgetTier, QuestBudgetInput,
    };
}
