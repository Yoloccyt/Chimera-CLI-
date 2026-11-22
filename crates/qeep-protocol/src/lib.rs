//! CRATE-CONTRACT BEGIN
//! LAYER:    L4
//! ROLE:     量子纠缠执行协议 — 跨执行单元的零孤儿结果汇聚协议
//! BACKEND:  memory
//! PRODUCERS: 0 -
//! CONSUMERS: 1 gqep-executor
//! MATURITY: TRUE
//! CRATE-CONTRACT END
//! 量子纠缠执行协议 — 跨执行单元的零孤儿结果汇聚协议
//!
//! 对应架构层:L4 Security
//! 对应创新点:QEEP(Quantum-Entangled Execution Protocol)
//!
//! ## 核心机制
//!
//! `entangle()` 将 future 纳入零孤儿调用保证:注册 → 确认(状态进入
//! Acknowledged)→ `tokio::time::timeout` 超时控制 → 完成标记 → 终结清理;
//! future 被 drop 且未完成时 `OrphanGuard::drop` 生成 `OrphanReport`。
//! 协议内部记账由非泛型 `CallRecord`(状态机元信息)承载。
//!
//! ## 对应尸检教训
//!
//! Claude Code 5.4% 孤儿调用(void Promise 无 await)的根因是:
//! - 异步操作 spawn 后,JoinHandle 未被 await
//! - future 被 drop 但无运行时检测
//!
//! QEEP 通过 `OrphanGuard` + `Drop` trait 提供孤儿防护,保证强度按入口分两条路径:
//! - `entangle()`:机制性保证 — pending 调用被 drop 时 `OrphanGuard` 报孤儿;
//! - `entangle_spawn()`:依赖调用者 await 返回的 `JoinHandle` — 丢弃 handle 时任务
//!   仍正常完成、`OrphanGuard` 不报告,业务上等同孤儿调用(调用者责任见
//!   protocol.rs `entangle_spawn` 文档,2026-10-25 L12 审计收敛此表述)。
//!
//! # 快速示例
//! WHY 选此示例:展示最常用路径 —— `entangle()` 包裹 future,完成即计数 +1。
//! ```no_run
//! use qeep_protocol::{QeepProtocol, QeepError, DEFAULT_TIMEOUT};
//!
//! # async fn run() -> Result<(), QeepError> {
//! let protocol = QeepProtocol::new(DEFAULT_TIMEOUT);
//! // 纠缠包裹:future 必须输出 Result<T, QeepError>,超时即报错
//! let result: u32 = protocol.entangle(async { Ok(42u32) }).await?;
//! assert_eq!(result, 42);
//! assert_eq!(protocol.completed_count(), 1);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

pub mod detector;
pub mod error;
pub mod protocol;
pub mod types;

pub use detector::OrphanDetector;
pub use error::QeepError;
pub use protocol::QeepProtocol;
pub use types::{CallState, EntangledCallId, OrphanReport};

use std::time::Duration;

/// 默认超时时间:30 秒
///
/// 对应 QEEP 覆盖的 14 个 async 点(12 个 async 操作 + 自身 + Event Bus 广播),
/// 30 秒足够覆盖大多数 L4-L10 层的异步操作(如沙箱执行、模型调用、Wiki 沉淀)。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
