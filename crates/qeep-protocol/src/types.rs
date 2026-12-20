//! QEEP 核心类型定义
//!
//! 包含量子纠缠执行协议的核心领域类型:
//! - `EntangledCallId`:纠缠调用唯一标识
//! - `CallState`:调用状态机
//! - `OrphanReport`:孤儿调用报告
//!
//! WHY 无 Request/Ack/Receipt/EntangledCall 泛型类型(W3-A / P-8 契约面收缩,
//! 2026-11):历史上曾存在 `Request<T>`/`Ack`/`Receipt<T>`/`EntangledCall<T>`
//! 请求-确认-回执三元组类型,但全仓零生产消费者。协议内部记账早已由
//! 非泛型 `CallRecord`(protocol.rs)承载;Ack 语义收敛为其中的
//! `acknowledged_at` 时间戳字段。对外宣称却不被使用的泛型契约面构成
//! 误导,故整体删除,类型面只保留三个有真实消费者的类型。

use chrono::{DateTime, Utc};
use uuid::Uuid;

/// 纠缠调用 ID,全局唯一。
///
/// 基于 UUIDv7(含时间戳),便于按时间排序与追溯。
/// 对应架构:每个 async 操作经 `entangle()` 包裹后获得此 ID,
/// 用于在 Event Bus 中追踪调用生命周期。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntangledCallId(pub Uuid);

/// 调用状态机
///
/// 描述纠缠调用从创建到终结的生命周期。
/// 状态转移:Pending → Acknowledged → Completed
///                 ↘ Timeout / Failed
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallState {
    /// 已创建但未确认(等待确认)
    Pending,
    /// 已确认,执行中(`CallRecord.acknowledged_at` 已置位)
    Acknowledged,
    /// 已完成(成功)
    Completed,
    /// 超时(超过 timeout 窗口)
    Timeout,
    /// 失败(执行单元返回错误,或被检测为孤儿)
    Failed,
}

/// 孤儿调用报告,记录未 await 完成的 future。
///
/// 当 `OrphanGuard` 被 drop 且 `completed` 标志为 false 时生成此报告。
/// 对应 Claude Code 尸检教训:5.4% 孤儿调用(void Promise 无 await),
/// QEEP 通过运行时检测从机制上杜绝此类问题。
#[derive(Debug, Clone)]
pub struct OrphanReport {
    /// 孤儿调用的 ID
    pub call_id: EntangledCallId,
    /// 调用创建时间
    pub created_at: DateTime<Utc>,
    /// 检测到孤儿的时间
    pub orphaned_at: DateTime<Utc>,
    /// 孤儿原因(人类可读描述)
    pub reason: String,
}
