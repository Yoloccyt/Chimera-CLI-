//! QEEP 调用生命周期与状态机契约测试
//!
//! 覆盖 Phase II correctness bug regression 要求:
//! - 完整生命周期:注册(Pending) → 确认(Acknowledged) → 完成(Completed)
//! - 确认是到达完成的必要可观测点
//! - 终结状态不可再次转移
//! - 超时设置 Timeout 状态
//!
//! 注:W3-A / P-8 契约面收缩后,原 Request/Ack/Receipt 泛型类型已删除,
//! 确认语义由 `CallRecord.acknowledged_at` 时间戳承载,经
//! `QeepProtocol::call_acknowledged_at` 查询。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use nexus_contracts::scaled_timeout;

use qeep_protocol::{CallState, QeepError, QeepProtocol};

/// 测试完整 QEEP 调用生命周期
///
/// 验证一个纠缠调用会依次经历:
/// 1. 注册到 pending_calls(Pending → Acknowledged 阶段可观测)
/// 2. 确认时间戳置位(acknowledged_at)
/// 3. future 完成后结果返回给调用者
/// 4. 记录清理,pending 归零,completed_count 递增
///
/// 注:协议在调用终结后会立即移除内部记录,因此 Completed 状态本身
/// 通过 completed_count/pending_count 间接验证,而非 `call_state`。
#[tokio::test]
async fn test_full_call_lifecycle_register_acknowledge_complete() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let worker_barrier = barrier.clone();

    let handle = tokio::spawn({
        let p = protocol.clone();
        async move {
            p.entangle(async move {
                worker_barrier.wait().await;
                Ok(42)
            })
            .await
        }
    });

    // 等待注册 + 确认置位完成
    tokio::time::sleep(Duration::from_millis(20)).await;

    let ids = protocol.pending_call_ids();
    assert_eq!(ids.len(), 1, "应存在且仅存在一个进行中的调用");
    let id = ids[0];

    // 已注册且已确认
    assert_eq!(
        protocol.call_state(id),
        Some(CallState::Acknowledged),
        "注册后应立刻进入 Acknowledged 状态"
    );
    let acknowledged_at = protocol
        .call_acknowledged_at(id)
        .expect("Acknowledged 状态的调用必须有确认时间戳");
    assert!(
        acknowledged_at <= Utc::now(),
        "确认时间戳不应晚于当前时刻"
    );

    // 放行 future 完成,调用者收到结果
    barrier.wait().await;
    let result = handle.await.expect("JoinHandle 不应 panic");
    assert_eq!(result.unwrap(), 42, "应收到正确的结果值");

    // 完成后记录被清理,状态不可再查询
    assert!(
        protocol.call_state(id).is_none(),
        "Completed 后内部记录应被移除"
    );
    assert!(
        protocol.call_acknowledged_at(id).is_none(),
        "Completed 后确认时间戳不再保留"
    );
    assert_eq!(protocol.pending_count(), 0, "完成后 pending 应为 0");
    assert_eq!(
        protocol.completed_count(),
        1,
        "完成后 completed_count 应递增"
    );
    assert_eq!(protocol.orphan_count(), 0, "正常完成不产生孤儿");
}

/// 测试状态机不变量:确认是完成的必要可观测点
///
/// 验证 entangle 在执行 future 前必定置位确认时间戳,因此不存在
/// Pending → Completed 的绕过路径。
#[tokio::test]
async fn test_acknowledgement_precedes_completion() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    let handle = protocol.entangle_spawn(async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok("done")
    });

    // 轮询直到发现确认时间戳;若始终无确认则未来也不可能到达 Completed。
    let mut ack_observed = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(5)).await;
        if protocol
            .pending_call_ids()
            .iter()
            .any(|id| protocol.call_acknowledged_at(*id).is_some())
        {
            ack_observed = true;
            break;
        }
    }
    assert!(
        ack_observed,
        "调用在到达 Completed 之前必须先置位确认时间戳"
    );

    let result = handle.await.expect("JoinHandle 不应 panic");
    assert_eq!(result.unwrap(), "done");
}

/// 测试终结状态的不可转移性
///
/// Completed/Timeout/Failed 三种终结状态在 entangle 返回后,
/// 内部记录会立即从 pending_calls 移除,因此不存在再次状态转移的可能。
#[tokio::test]
async fn test_call_state_terminal_cannot_transition() {
    // Completed
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));
    let result = protocol.entangle(async { Ok(42) }).await;
    assert_eq!(result.unwrap(), 42);
    assert!(
        protocol.pending_call_ids().is_empty(),
        "Completed 后记录应被移除,无法再次转移"
    );

    // Timeout
    let protocol = QeepProtocol::new(Duration::from_millis(1));
    let result: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok(42)
        })
        .await;
    assert!(matches!(result, Err(QeepError::Timeout)));
    assert!(
        protocol.pending_call_ids().is_empty(),
        "Timeout 后记录应被移除,无法再次转移"
    );

    // Failed
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));
    let result: Result<(), QeepError> = protocol
        .entangle(async { Err(QeepError::SerializationError("failed".to_string())) })
        .await;
    assert!(matches!(result, Err(QeepError::SerializationError(_))));
    assert!(
        protocol.pending_call_ids().is_empty(),
        "Failed 后记录应被移除,无法再次转移"
    );
}

/// 测试超时场景下状态最终进入 Timeout
///
/// 验证 future 超过超时窗口后,entangle 返回 Timeout 错误,
/// 且协议计数器正确清理。
#[tokio::test]
async fn test_entangle_timeout_sets_state_timeout() {
    let protocol = QeepProtocol::new(Duration::from_millis(50));

    let handle = protocol.entangle_spawn(async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        Ok(42)
    });

    // 等待任务注册并 Ack
    tokio::time::sleep(Duration::from_millis(10)).await;
    let ids = protocol.pending_call_ids();
    assert_eq!(ids.len(), 1, "超时前应存在进行中的调用");
    let id = ids[0];
    assert_eq!(
        protocol.call_state(id),
        Some(CallState::Acknowledged),
        "超时前状态应为 Acknowledged"
    );

    // 等待超时发生
    let result = handle.await.expect("JoinHandle 不应 panic");
    assert!(
        matches!(result, Err(QeepError::Timeout)),
        "future 超时应返回 QeepError::Timeout"
    );

    // Timeout 也是终结状态,记录被清理
    assert!(protocol.call_state(id).is_none(), "Timeout 后记录应被移除");
    assert_eq!(protocol.pending_count(), 0, "Timeout 后 pending 应为 0");
    assert_eq!(
        protocol.completed_count(),
        1,
        "Timeout 计入 completed_count"
    );
    assert_eq!(protocol.orphan_count(), 0, "Timeout 不属于孤儿");
}
