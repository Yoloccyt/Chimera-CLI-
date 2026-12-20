//! CRATE-CONTRACT BEGIN
//! LAYER:    L9
//! ROLE:     mas-sched — 多代理调度器控制面（P3-T2，v4.0 WI-29）
//! BACKEND:  memory
//! PRODUCERS: 0 -
//! CONSUMERS: 1 chimera-cli
//! MATURITY: TRUE
//! CRATE-CONTRACT END
//! mas-sched — 多代理调度器控制面（P3-T2，v4.0 WI-29）
//!
//! 对应架构层: **L9 Quest**（ADR-145 裁决：从 chimera-mas 拆出，D-P3 层归属定案）
//! 对应任务: **P3-T2**（手册 W16，WI-29 strangler：1 拆 2 控制面/执行面分离）
//!
//! # 职责
//! **控制面纯调度,不碰工具执行**（v4.0 WI-29 契约）:
//! - [`PeerScheduler`] trait:claim / renew_lease / handoff / should_run 四原语
//! - [`SimplePeerScheduler`] —— 内存实现（租约表 + 配额 + 优先级）
//! - [`ShadowScheduler`] —— 影子模式包装（只决策不执行,决策日志可回放,ADR-145）
//!
//! # 与 chimera-mas 的分工（v4.0 WI-25）
//! - **Claim 管长任务租约**（本 crate:TodoClaim/Lease/Quota/Handoff）;
//! - **Auction 管短任务派发**（nexus-subagent WI-25,Phase 3 T9）。
//!
//! # 影子模式（W16 门禁）
//! `ShadowScheduler` 记录每条决策输入与输出,[`ShadowLog::replay`] 逐条重放;
//! **良构决策序列**下结果与原始逐位一致（Ω₂ 确定性,门禁 100% 可回放）,
//! 非良构决策被计入 `ReplayReport::mismatched` 而非静默丢弃;
//! 旧日志缺少完整输入计入 `ReplayReport::unreplayable` 并置 `replayable=false`。
//!
//! # 红线
//! `#![forbid(unsafe_code)]` 由 crate 顶层保证;依赖仅 L0/L1（内部 3 个 ≤6 门禁）;
//! 无自旋（租约判定用 Instant 时间戳,非忙等）;禁 feature 标志（影子经构造参数开启）。

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

/// v2.3 §(b.4)(2)：Broker 频率护栏 — 认领制「防轮询风暴」硬上限
pub mod broker_guardrail;
/// v2.3 §(b.4)(2) D#1：认领制 feature-gated 试点（默认 off）——
/// 纯控制面消费者目标池 + broker 护栏 + 转正/回滚双判据预演。
#[cfg(feature = "claim_pilot")]
pub mod claim_pilot;
pub mod error;
pub mod plan;
pub mod scheduler;
pub mod shadow;
pub mod types;

pub use broker_guardrail::ClaimRateGovernor;
pub use error::SchedError;
pub use scheduler::{PeerScheduler, SchedulerStats, SimplePeerScheduler, DEFAULT_PEER_CAPACITY};
pub use shadow::{ShadowDecision, ShadowLog, ShadowScheduler};
pub use types::{
    ClaimOutcome, DenyReason, Lease, Priority, Quota, RenewOutcome, ShouldRunVerdict, TaskId,
    TodoClaim, HANDOFF,
};

/// 预导入模块 — 提供最常用类型
pub mod prelude {
    pub use crate::{
        ClaimOutcome, DenyReason, Lease, PeerScheduler, Priority, Quota, RenewOutcome,
        ShouldRunVerdict, SimplePeerScheduler, TodoClaim,
    };
}
