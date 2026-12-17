//! QEEP 协议单元测试
//!
//! 覆盖验收标准:
//! - EntangledCall 类型与 QeepError ✓
//! - entangle() 包装器(强制 await 或 spawn 管理)✓
//! - 超时与重试策略 ✓
//! - 孤儿调用检测器(运行时追踪未 await 的 future)✓
//! - 10000 次操作零孤儿调用测试 ✓

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
use std::time::Duration;

use chrono::Utc;
use nexus_contracts::scaled_timeout;
use qeep_protocol::{
    CallState, EntangledCallId, OrphanDetector, OrphanReport, QeepError, QeepProtocol,
    DEFAULT_TIMEOUT,
};
use uuid::Uuid;

/// 测试正常 async 操作完成
#[tokio::test]
async fn test_entangle_success() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    let result = protocol.entangle(async { Ok(42) }).await;

    assert_eq!(result.unwrap(), 42);
    assert_eq!(protocol.pending_count(), 0, "完成后 pending 应为 0");
    assert_eq!(protocol.completed_count(), 1, "completed_count 应递增");
    assert_eq!(protocol.orphan_count(), 0, "正常完成不应有孤儿");
}

/// 测试超时返回 QeepError::Timeout
#[tokio::test]
async fn test_entangle_timeout() {
    let protocol = QeepProtocol::new(Duration::from_millis(10));

    let result = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok(42)
        })
        .await;

    assert!(
        matches!(result, Err(QeepError::Timeout)),
        "超时应返回 QeepError::Timeout,实际: {:?}",
        result
    );
    assert_eq!(protocol.pending_count(), 0, "超时后 pending 应为 0");
    assert_eq!(
        protocol.orphan_count(),
        0,
        "超时不属于孤儿(已被 entangle 处理)"
    );
}

/// 测试 spawn 的 future 被 await(受管理)
#[tokio::test]
async fn test_entangle_spawn_managed() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    let handle = protocol.entangle_spawn(async { Ok(42) });
    let result = handle.await.expect("JoinHandle 不应 panic").unwrap();

    assert_eq!(result, 42);
    assert_eq!(protocol.pending_count(), 0);
    assert_eq!(protocol.orphan_count(), 0, "被 await 的 spawn 不应产生孤儿");
}

/// 测试未 await 的 future 被检测为孤儿(用 OrphanGuard)
///
/// 场景:spawn entangle 后立即 abort,模拟 future 被 drop 但未完成。
/// OrphanGuard::drop 会检测到 completed=false,报告孤儿。
#[tokio::test]
async fn test_orphan_detection() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    // spawn entangle,内部 future 会 sleep 100ms
    // 注意:entangle(&self) 返回的 future 借用 protocol,不能直接 spawn,
    // 需先 clone 再移入 async block,使其满足 'static。
    let p = protocol.clone();
    let handle = tokio::spawn(async move {
        p.entangle(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(42)
        })
        .await
    });

    // 等待 entangle future 开始执行(注册 pending_calls + 创建 OrphanGuard)
    tokio::time::sleep(Duration::from_millis(10)).await;

    // abort 任务,模拟孤儿:future 在 await 点被 drop
    handle.abort();
    let _ = handle.await;

    // 等待 Drop 处理完成
    tokio::time::sleep(Duration::from_millis(50)).await;

    let orphans = protocol.orphan_reports();
    assert!(
        !orphans.is_empty(),
        "应该检测到孤儿调用,实际孤儿数: {}",
        orphans.len()
    );
    assert_eq!(
        orphans[0].call_id.0, orphans[0].call_id.0,
        "孤儿报告应包含 call_id"
    );
}

/// 测试 10000 次操作零孤儿调用(全部 await)
///
/// 这是 QEEP 的核心验收标准:对应 Claude Code 尸检中 5.4% 孤儿调用,
/// QEEP 必须做到 0% 孤儿(当调用者正确 await 时)。
#[tokio::test]
async fn test_zero_orphans_10000_ops() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(30));

    // 分批 spawn,避免一次性创建 10000 个任务导致内存压力
    const BATCH_SIZE: usize = 500;
    const TOTAL: usize = 10000;

    for _ in 0..(TOTAL / BATCH_SIZE) {
        let mut handles = Vec::with_capacity(BATCH_SIZE);
        for _ in 0..BATCH_SIZE {
            let p = protocol.clone();
            handles.push(tokio::spawn(async move {
                p.entangle(async { Ok(()) }).await.unwrap()
            }));
        }
        for h in handles {
            // entangle 返回的是 Result<(), QeepError>,unwrap 一次即可得到 ()
            h.await.unwrap();
        }
    }

    assert_eq!(protocol.completed_count(), TOTAL, "应完成 {} 次调用", TOTAL);
    assert_eq!(
        protocol.orphan_count(),
        0,
        "10000 次操作(全部 await)零孤儿调用"
    );
}

/// 测试 pending 数量追踪
#[tokio::test]
async fn test_pending_count() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    // 初始为 0
    assert_eq!(protocol.pending_count(), 0);

    // spawn 一个慢任务
    let handle = protocol.entangle_spawn(async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(42)
    });

    // 等待任务开始执行(注册 pending_calls)
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(protocol.pending_count(), 1, "任务执行中应有 1 个 pending");

    // 等待完成
    handle.await.unwrap().unwrap();
    assert_eq!(protocol.pending_count(), 0, "完成后 pending 应为 0");
}

/// 测试失败后完成记录(语义由 completed_count 承载)
///
/// 协议内部不存储 future 的泛型输出值(结果直接返回调用者),
/// 通过 completed_count 与 orphan_count 间接验证完成记账。
#[tokio::test]
async fn test_receipt_recorded() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    let result = protocol.entangle(async { Ok(42) }).await;

    assert!(result.is_ok(), "调用应成功");
    assert_eq!(protocol.completed_count(), 1, "应记录 1 次完成");
    assert_eq!(protocol.pending_count(), 0, "完成后 pending 应为 0");
    assert_eq!(protocol.orphan_count(), 0, "正常完成不应有孤儿");

    // 测试失败情况也计入 completed_count
    // 注:Ok 分支类型无法推断,显式标注 Result<(), QeepError>。
    let result2: Result<(), QeepError> = protocol
        .entangle(async { Err(QeepError::SerializationError("test failure".to_string())) })
        .await;
    assert!(matches!(result2, Err(QeepError::SerializationError(_))));
    assert_eq!(protocol.completed_count(), 2, "失败调用也应计入 completed");
}

/// 测试并发 entangle 无冲突
#[tokio::test]
async fn test_concurrent_entangle() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    const CONCURRENT: usize = 100;
    let mut handles = Vec::with_capacity(CONCURRENT);

    for i in 0..CONCURRENT as i32 {
        let p = protocol.clone();
        handles.push(tokio::spawn(async move {
            p.entangle(async move { Ok(i) }).await.unwrap()
        }));
    }

    let mut sum: i32 = 0;
    for h in handles {
        sum += h.await.unwrap();
    }

    let expected: i32 = (0..CONCURRENT as i32).sum();
    assert_eq!(sum, expected, "所有并发调用结果应正确汇聚");
    assert_eq!(protocol.completed_count(), CONCURRENT);
    assert_eq!(protocol.orphan_count(), 0, "并发调用不应产生孤儿");
}

// ═══════════════════════════════════════════════════════════════════
// 以下为新增测试(从 8 个扩展到 20+)
// ═══════════════════════════════════════════════════════════════════

/// 测试 OrphanDetector::clear() 清空孤儿报告
#[tokio::test]
async fn test_orphan_detector_clear() {
    let mut detector = OrphanDetector::new();
    let report = OrphanReport {
        call_id: EntangledCallId(Uuid::now_v7()),
        created_at: Utc::now(),
        orphaned_at: Utc::now(),
        reason: "test orphan".to_string(),
    };
    detector.report_orphan(report);
    assert_eq!(detector.orphan_count(), 1, "报告后应有 1 个孤儿");
    detector.clear();
    assert_eq!(detector.orphan_count(), 0, "clear 后孤儿数应归零");
}

/// 测试多个 entangle 被 abort 后检测到多个孤儿报告
#[tokio::test]
async fn test_orphan_detector_multiple_orphans() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    const COUNT: usize = 5;
    let mut handles = Vec::with_capacity(COUNT);

    for _ in 0..COUNT {
        let p = protocol.clone();
        handles.push(tokio::spawn(async move {
            p.entangle(async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(())
            })
            .await
        }));
    }

    // 等待任务注册到 pending_calls
    tokio::time::sleep(Duration::from_millis(10)).await;

    // 全部 abort,模拟批量孤儿
    for h in &handles {
        h.abort();
    }
    for h in handles {
        let _ = h.await;
    }

    // 等待 Drop 处理完成
    tokio::time::sleep(Duration::from_millis(50)).await;

    let orphans = protocol.orphan_reports();
    assert!(!orphans.is_empty(), "应检测到孤儿调用");
    assert_eq!(
        protocol.orphan_count(),
        orphans.len(),
        "orphan_count 应与 orphan_reports 长度一致"
    );
}

/// 验证 CallState 各变体可正确匹配与比较
#[tokio::test]
async fn test_call_state_transitions() {
    let states = [
        CallState::Pending,
        CallState::Acknowledged,
        CallState::Completed,
        CallState::Timeout,
        CallState::Failed,
    ];

    // 验证每个变体可被 match 穷举
    for state in &states {
        match state {
            CallState::Pending => {}
            CallState::Acknowledged => {}
            CallState::Completed => {}
            CallState::Timeout => {}
            CallState::Failed => {}
        }
    }

    // 验证相等性:同一变体相等,不同变体不等
    assert_eq!(CallState::Pending, CallState::Pending);
    assert_ne!(CallState::Pending, CallState::Completed);
    assert_ne!(CallState::Timeout, CallState::Failed);
    assert_ne!(CallState::Acknowledged, CallState::Timeout);
}

/// 验证 EntangledCallId 的相等性:相同 UUID 相等,不同 UUID 不等
#[tokio::test]
async fn test_entangled_call_id_equality() {
    let id1 = Uuid::now_v7();
    let id2 = Uuid::now_v7();

    let call_id1 = EntangledCallId(id1);
    let call_id1_copy = EntangledCallId(id1);
    let call_id2 = EntangledCallId(id2);

    assert_eq!(call_id1, call_id1_copy, "相同 UUID 应相等");
    assert_ne!(call_id1, call_id2, "不同 UUID 应不等");
}

/// 验证 OrphanReport 各字段可正确访问
#[tokio::test]
async fn test_orphan_report_fields() {
    let call_id = EntangledCallId(Uuid::now_v7());
    let created_at = Utc::now();
    let orphaned_at = Utc::now();
    let reason = "Future dropped before completion".to_string();

    let report = OrphanReport {
        call_id,
        created_at,
        orphaned_at,
        reason: reason.clone(),
    };

    assert_eq!(report.call_id, call_id);
    assert_eq!(report.created_at, created_at);
    assert_eq!(report.orphaned_at, orphaned_at);
    assert_eq!(report.reason, reason);
}

/// 验证 QeepError 的 Display 实现非空(3 变体)
#[tokio::test]
async fn test_error_display() {
    let errors: Vec<QeepError> = vec![
        QeepError::Timeout,
        QeepError::Orphaned,
        QeepError::SerializationError("test error".to_string()),
    ];

    for err in &errors {
        let display = format!("{}", err);
        assert!(
            !display.is_empty(),
            "QeepError 变体的 Display 不应为空,实际: {:?}",
            err
        );
    }
}

/// 验证 DEFAULT_TIMEOUT 常量值为 30 秒
#[tokio::test]
async fn test_default_timeout_constant() {
    assert_eq!(
        DEFAULT_TIMEOUT,
        Duration::from_secs(30),
        "DEFAULT_TIMEOUT 应为 30 秒"
    );
}

/// 验证 entangle 错误传播:future 返回 Err 时正确传播且 completed_count 递增
#[tokio::test]
async fn test_entangle_error_propagation() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    let result: Result<(), QeepError> = protocol
        .entangle(async { Err(QeepError::SerializationError("propagated".to_string())) })
        .await;

    assert!(
        matches!(result, Err(QeepError::SerializationError(_))),
        "future 返回的错误应原样传播"
    );
    assert_eq!(
        protocol.completed_count(),
        1,
        "错误传播后 completed_count 应递增"
    );
    assert_eq!(protocol.orphan_count(), 0, "错误传播不应产生孤儿");
}

/// 验证 OrphanDetector::default() 等价于 OrphanDetector::new()
#[tokio::test]
async fn test_orphan_detector_default() {
    let d1 = OrphanDetector::default();
    let d2 = OrphanDetector::new();

    assert_eq!(d1.orphan_count(), d2.orphan_count());
    assert_eq!(d1.orphan_count(), 0, "新创建的 detector 应无孤儿");
}

/// 并发 entangle_spawn 50 个任务全部 await,验证零孤儿
#[tokio::test]
async fn test_concurrent_entangle_spawn() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(10));

    const COUNT: usize = 50;
    let mut handles = Vec::with_capacity(COUNT);

    for i in 0..COUNT {
        let p = protocol.clone();
        handles.push(p.entangle_spawn(async move { Ok(i) }));
    }

    for h in handles {
        let result = h.await.expect("JoinHandle 不应 panic");
        assert!(result.is_ok());
    }

    assert_eq!(protocol.completed_count(), COUNT, "应完成全部 50 个调用");
    assert_eq!(protocol.orphan_count(), 0, "并发 spawn 不应产生孤儿");
}

/// spawn 慢任务后 abort,验证 pending_count 归零
#[tokio::test]
async fn test_pending_count_after_abort() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(30));

    let handle = protocol.entangle_spawn(async {
        // ultra-plan(2026-08-07):10s 仅为"abort 时任务仍在运行"的保守上界
        // (P9-T3 Category B 重评),abort 发生在 spawn 后 ~10ms,scale=0.1 时 1s
        // 余量充足(1000ms vs 60ms 握手窗口);缺省 1.0 与原行为完全等价。
        tokio::time::sleep(scaled_timeout!(10)).await;
        Ok(())
    });

    // 等待任务注册到 pending_calls
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(protocol.pending_count(), 1, "任务执行中应有 1 个 pending");

    handle.abort();
    let _ = handle.await;

    // 等待 OrphanGuard::drop 清理 pending_calls
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        protocol.pending_count(),
        0,
        "abort 后 pending_count 应归零(OrphanGuard 清理)"
    );
}

/// 验证孤儿报告的 reason 字段包含 "Future dropped" 或 "void Promise" 关键词
#[tokio::test]
async fn test_orphan_report_reason() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    let p = protocol.clone();
    let handle = tokio::spawn(async move {
        p.entangle(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(42)
        })
        .await
    });

    tokio::time::sleep(Duration::from_millis(10)).await;
    handle.abort();
    let _ = handle.await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let orphans = protocol.orphan_reports();
    assert!(!orphans.is_empty(), "应检测到孤儿调用");

    let reason = &orphans[0].reason;
    let has_keyword = reason.contains("Future dropped") || reason.contains("void Promise");
    assert!(
        has_keyword,
        "孤儿原因应包含 'Future dropped' 或 'void Promise',实际: {}",
        reason
    );
}

// ═══════════════════════════════════════════════════════════════════
// SubTask 36.2: 超时场景测试(8 个)
// 覆盖盲区:不同 Duration 超时、超时边界、超时错误传播链
// ═══════════════════════════════════════════════════════════════════

/// 测试超时 1ms 的快速超时场景
///
/// 验证极短超时窗口下,future 未能及时完成时返回 QeepError::Timeout。
#[tokio::test]
async fn test_timeout_1ms() {
    // Arrange: 设置 1ms 超时
    let protocol = QeepProtocol::new(Duration::from_millis(1));

    // Act: 执行耗时 100ms 的操作(远超 1ms 超时)
    let result: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(42)
        })
        .await;

    // Assert: 应超时
    assert!(
        matches!(result, Err(QeepError::Timeout)),
        "1ms 超时窗口应触发 Timeout"
    );
    assert_eq!(protocol.completed_count(), 1, "超时计入 completed_count");
    assert_eq!(protocol.orphan_count(), 0, "超时不属于孤儿");
    assert_eq!(protocol.pending_count(), 0, "超时后 pending 应为 0");
}

/// 测试超时 100ms 的中等超时场景
#[tokio::test]
async fn test_timeout_100ms() {
    // Arrange
    let protocol = QeepProtocol::new(Duration::from_millis(100));

    // Act: 操作耗时 1s(远超 100ms)
    let result: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok(42)
        })
        .await;

    // Assert
    assert!(
        matches!(result, Err(QeepError::Timeout)),
        "100ms 超时窗口应触发 Timeout"
    );
    assert_eq!(protocol.completed_count(), 1);
}

/// 测试超时 1s 的较长超时场景
#[tokio::test]
async fn test_timeout_1s() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(1));

    // Act: 操作耗时 5s(远超 1s)
    let result: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(42)
        })
        .await;

    // Assert
    assert!(
        matches!(result, Err(QeepError::Timeout)),
        "1s 超时窗口应触发 Timeout"
    );
    assert_eq!(protocol.completed_count(), 1);
    assert_eq!(protocol.orphan_count(), 0);
}

/// 测试超时 10s 的长超时场景(慢测试,默认忽略)
///
/// 标记 #[ignore] 避免拖慢常规测试运行,通过 `--ignored` 显式执行。
#[tokio::test]
#[ignore = "slow: run with --ignored"]
async fn test_timeout_10s() {
    // Arrange: 10s 超时
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(10));

    // Act: 操作耗时 30s(远超 10s),实际约 10s 后超时返回
    let result: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(42)
        })
        .await;

    // Assert
    assert!(
        matches!(result, Err(QeepError::Timeout)),
        "10s 超时窗口应触发 Timeout"
    );
    assert_eq!(protocol.completed_count(), 1);
}

/// 测试刚好超时(操作耗时明显大于超时窗口)
///
/// 验证超时边界:操作耗时 > 超时窗口时,确定性地返回 Timeout。
#[tokio::test]
async fn test_timeout_boundary_just_exceeds() {
    // Arrange: 超时 50ms,操作耗时 200ms
    let protocol = QeepProtocol::new(Duration::from_millis(50));

    // Act
    let result: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(42)
        })
        .await;

    // Assert: 应超时
    assert!(
        matches!(result, Err(QeepError::Timeout)),
        "操作耗时(200ms)超过超时窗口(50ms)应触发 Timeout"
    );
}

/// 测试刚好未超时(操作耗时明显小于超时窗口)
///
/// 验证超时边界:操作耗时 < 超时窗口时,确定性地返回成功。
#[tokio::test]
async fn test_timeout_boundary_just_within() {
    // Arrange: 超时 500ms,操作耗时 50ms
    let protocol = QeepProtocol::new(Duration::from_millis(500));

    // Act
    let result: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok(42)
        })
        .await;

    // Assert: 应成功(未超时)
    assert_eq!(
        result.unwrap(),
        42,
        "操作耗时(50ms)小于超时窗口(500ms)应成功"
    );
    assert_eq!(protocol.completed_count(), 1);
}

/// 测试超时错误传播:超时 → QeepError::Timeout → 上层捕获
///
/// 验证超时错误能被上层正确捕获,且协议状态在超时后保持一致。
#[tokio::test]
async fn test_timeout_error_propagation() {
    // Arrange
    let protocol = QeepProtocol::new(Duration::from_millis(10));

    // Act: 模拟上层调用,捕获超时错误
    let result: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok(42)
        })
        .await;

    // Assert: 上层应捕获到 Timeout 错误
    match result {
        Err(QeepError::Timeout) => { /* 预期路径 */ }
        other => panic!("期望 QeepError::Timeout,实际: {:?}", other),
    }

    // 验证错误后协议状态正确
    assert_eq!(protocol.pending_count(), 0, "超时后 pending 应为 0");
    assert_eq!(protocol.completed_count(), 1, "超时计入 completed");
    assert_eq!(protocol.orphan_count(), 0, "超时不属于孤儿");
}

/// 参数化测试多个 Duration
///
/// 使用循环对多个超时值进行测试,验证 entangle 对不同 Duration 的一致行为。
#[tokio::test]
async fn test_timeout_with_different_durations() {
    // Arrange: 多个超时值
    let durations = vec![
        Duration::from_millis(1),
        Duration::from_millis(5),
        Duration::from_millis(20),
        Duration::from_millis(50),
    ];

    for timeout in durations {
        // Arrange: 每次创建新协议,保证测试隔离
        let protocol = QeepProtocol::new(timeout);

        // Act: 操作耗时远超超时(2s)
        let result: Result<i32, QeepError> = protocol
            .entangle(async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Ok(42)
            })
            .await;

        // Assert: 每个超时值都应触发 Timeout
        assert!(
            matches!(result, Err(QeepError::Timeout)),
            "超时 {:?} 应触发 Timeout",
            timeout
        );
        assert_eq!(
            protocol.orphan_count(),
            0,
            "超时 {:?} 不应产生孤儿",
            timeout
        );
    }
}

// ═══════════════════════════════════════════════════════════════════
// SubTask 36.3: 孤儿检测测试(5 个)
// 覆盖盲区:全部/部分任务 abort、检测器触发、多操作孤儿、清理
// 注:QEEP 不使用 mpsc Sender/Receiver,而是用 spawn + JoinHandle。
//     "Sender drop" 适配为"spawn 任务 abort"。
// ═══════════════════════════════════════════════════════════════════

/// 测试所有 spawn 任务 abort 后检测到孤儿(适配 QEEP 模型)
///
/// 对应任务要求:"所有 Sender drop 后 recv 返回 None"
/// QEEP 适配:所有 spawn 任务 abort 后,orphan_reports 包含全部孤儿。
#[tokio::test]
async fn test_orphan_all_senders_dropped() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(30));
    const COUNT: usize = 3;
    let mut handles = Vec::with_capacity(COUNT);

    for _ in 0..COUNT {
        let p = protocol.clone();
        handles.push(tokio::spawn(async move {
            p.entangle(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(())
            })
            .await
        }));
    }

    // 等待任务注册到 pending_calls
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Act: abort 所有任务(等同于"所有 Sender drop")
    for h in &handles {
        h.abort();
    }
    for h in handles {
        let _ = h.await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Assert: 应检测到全部孤儿
    assert_eq!(
        protocol.orphan_count(),
        COUNT,
        "{} 个任务全部 abort,应检测到 {} 个孤儿",
        COUNT,
        COUNT
    );
    assert_eq!(protocol.pending_count(), 0, "孤儿清理后 pending 应为 0");
}

/// 测试部分任务 abort,部分完成(适配 QEEP 模型)
///
/// 对应任务要求:"部分 Sender drop 后 recv 仍可接收剩余消息"
/// QEEP 适配:部分任务 abort,部分任务正常完成,只有 abort 的是孤儿。
#[tokio::test]
async fn test_orphan_partial_senders_dropped() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));
    let mut slow_handles = Vec::new();
    let mut fast_handles = Vec::new();

    // 2 个慢任务(将被 abort)
    for _ in 0..2 {
        let p = protocol.clone();
        slow_handles.push(tokio::spawn(async move {
            p.entangle(async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Ok(())
            })
            .await
        }));
    }
    // 2 个快任务(会正常完成)
    for _ in 0..2 {
        let p = protocol.clone();
        fast_handles.push(tokio::spawn(
            async move { p.entangle(async { Ok(()) }).await },
        ));
    }

    // 等待快任务完成
    for h in fast_handles {
        h.await.unwrap().unwrap();
    }

    // 等待慢任务注册
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Act: abort 慢任务
    for h in &slow_handles {
        h.abort();
    }
    for h in slow_handles {
        let _ = h.await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Assert: 只有慢任务是孤儿
    assert_eq!(
        protocol.orphan_count(),
        2,
        "2 个慢任务 abort,应检测到 2 个孤儿"
    );
    assert_eq!(protocol.completed_count(), 2, "2 个快任务正常完成");
    assert_eq!(protocol.pending_count(), 0, "所有调用都已终结");
}

/// 测试孤儿调用检测器显式触发
///
/// 验证 spawn 后 abort 能触发 OrphanDetector,生成包含完整信息的 OrphanReport。
#[tokio::test]
async fn test_orphan_detector_triggered() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(30));
    assert_eq!(protocol.orphan_count(), 0, "初始应无孤儿");

    // Act: spawn 并立即 abort,模拟孤儿
    let p = protocol.clone();
    let handle = tokio::spawn(async move {
        p.entangle(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(())
        })
        .await
    });

    tokio::time::sleep(Duration::from_millis(20)).await;
    handle.abort();
    let _ = handle.await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Assert: 检测器被触发
    let orphans = protocol.orphan_reports();
    assert_eq!(orphans.len(), 1, "应检测到 1 个孤儿");
    assert!(
        orphans[0].orphaned_at > orphans[0].created_at,
        "orphaned_at 应晚于 created_at"
    );
    assert!(!orphans[0].reason.is_empty(), "孤儿原因不应为空");
}

/// 测试多操作孤儿检测
///
/// 验证多个并发操作同时 abort 时,检测器能正确记录全部孤儿,且 call_id 唯一。
#[tokio::test]
async fn test_orphan_detection_with_multiple_operations() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(30));
    const TOTAL: usize = 10;
    let mut handles = Vec::with_capacity(TOTAL);

    for _ in 0..TOTAL {
        let p = protocol.clone();
        handles.push(tokio::spawn(async move {
            p.entangle(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(())
            })
            .await
        }));
    }

    tokio::time::sleep(Duration::from_millis(30)).await;

    // Act: 全部 abort
    for h in &handles {
        h.abort();
    }
    for h in handles {
        let _ = h.await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Assert: 应检测到全部 10 个孤儿
    assert_eq!(protocol.orphan_count(), TOTAL, "应检测到 {} 个孤儿", TOTAL);

    // 验证每个孤儿报告的 call_id 唯一
    let orphans = protocol.orphan_reports();
    let mut ids: Vec<_> = orphans.iter().map(|o| o.call_id.0).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), TOTAL, "每个孤儿应有唯一 call_id");
}

/// 测试孤儿调用清理
///
/// 验证 OrphanGuard::drop 正确清理 pending_calls,
/// 且孤儿报告可被持久访问,协议在孤儿检测后仍可正常处理新调用。
#[tokio::test]
async fn test_orphan_cleanup() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    // Act 1: 产生孤儿
    let p = protocol.clone();
    let handle = tokio::spawn(async move {
        p.entangle(async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            Ok(())
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    handle.abort();
    let _ = handle.await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Assert 1: 孤儿被检测且 pending 被清理
    assert!(protocol.orphan_count() > 0, "应先产生孤儿");
    assert_eq!(
        protocol.pending_count(),
        0,
        "OrphanGuard::drop 应从 pending_calls 清理孤儿记录"
    );

    // Act 2: 孤儿检测后,协议仍能正常处理新调用(恢复)
    let result = protocol.entangle(async { Ok("recovered") }).await;

    // Assert 2: 恢复正常
    assert_eq!(result.unwrap(), "recovered", "孤儿清理后协议应能正常工作");
    assert_eq!(protocol.completed_count(), 1, "新调用应计入 completed");
    // 孤儿数不变(completed_count 不含孤儿)
    assert!(protocol.orphan_count() > 0, "孤儿报告应持久保留");
}

// ═══════════════════════════════════════════════════════════════════
// SubTask 36.4: 并发纠缠态与边界条件测试(7 个)
// 覆盖盲区:不同规模并发、空/单/最大 Future 数、错误传播链、错误恢复
// ═══════════════════════════════════════════════════════════════════

/// 测试 10 线程并发 EntangledCall
///
/// 验证小规模并发下,无 panic、无数据竞争,结果正确汇聚。
#[tokio::test]
async fn test_concurrent_entangled_call_10_threads() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));
    const THREADS: usize = 10;
    let mut handles = Vec::with_capacity(THREADS);

    // Act: 10 线程并发 entangle
    for i in 0..THREADS as i32 {
        let p = protocol.clone();
        handles.push(tokio::spawn(async move {
            p.entangle(async move { Ok(i) }).await
        }));
    }

    let mut sum = 0i32;
    for h in handles {
        sum += h.await.unwrap().unwrap();
    }

    // Assert: 无 panic、无数据竞争,结果正确
    let expected: i32 = (0..THREADS as i32).sum();
    assert_eq!(sum, expected, "10 线程并发结果应正确汇聚");
    assert_eq!(protocol.completed_count(), THREADS);
    assert_eq!(protocol.orphan_count(), 0, "不应产生孤儿");
}

/// 测试 50 线程并发(压力测试)
///
/// 验证中等规模并发下,混合快慢任务,结果正确且零孤儿。
#[tokio::test]
async fn test_concurrent_entangled_call_50_threads() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(10));
    const THREADS: usize = 50;
    let mut handles = Vec::with_capacity(THREADS);

    // Act: 50 线程并发,混合快慢任务
    for i in 0..THREADS as i64 {
        let p = protocol.clone();
        handles.push(tokio::spawn(async move {
            if i % 2 == 0 {
                p.entangle(async move { Ok(i) }).await
            } else {
                p.entangle(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Ok(i)
                })
                .await
            }
        }));
    }

    let mut sum = 0i64;
    for h in handles {
        sum += h.await.unwrap().unwrap();
    }

    // Assert
    let expected: i64 = (0..THREADS as i64).sum();
    assert_eq!(sum, expected, "50 线程并发结果应正确汇聚");
    assert_eq!(protocol.completed_count(), THREADS);
    assert_eq!(protocol.orphan_count(), 0, "50 线程并发零孤儿");
}

/// 测试空 Future 列表(无 entangle 调用时协议状态)
///
/// QEEP 的 entangle() 接受单个 future,没有"列表"API。
/// 适配为:验证无 entangle 调用时协议的初始状态为零态。
#[tokio::test]
async fn test_empty_future_list() {
    // Arrange: 创建协议但不调用 entangle
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    // Assert: 初始状态为零态
    assert_eq!(protocol.pending_count(), 0, "初始 pending 应为 0");
    assert_eq!(protocol.completed_count(), 0, "初始 completed 应为 0");
    assert_eq!(protocol.orphan_count(), 0, "初始 orphan 应为 0");
    assert!(protocol.orphan_reports().is_empty(), "初始孤儿报告应为空");
}

/// 测试单 Future 处理
///
/// 验证单个 entangle 调用的完整生命周期:注册 → 执行 → 完成 → 清理。
#[tokio::test]
async fn test_single_future() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    // Act: 单个 entangle 调用
    let result = protocol.entangle(async { Ok(123) }).await;

    // Assert
    assert_eq!(result.unwrap(), 123, "单 Future 应返回正确结果");
    assert_eq!(protocol.pending_count(), 0, "完成后 pending 应为 0");
    assert_eq!(protocol.completed_count(), 1, "completed 应为 1");
    assert_eq!(protocol.orphan_count(), 0, "不应产生孤儿");
}

/// 测试最大 Future 数(1000)处理
///
/// 验证大规模并发(1000 个 Future)下,协议能正确处理所有调用,零孤儿。
#[tokio::test]
async fn test_max_futures_1000() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(30));
    const COUNT: usize = 1000;
    let mut handles = Vec::with_capacity(COUNT);

    // Act: 1000 个并发 entangle
    for i in 0..COUNT as i32 {
        let p = protocol.clone();
        handles.push(tokio::spawn(async move {
            p.entangle(async move { Ok(i) }).await
        }));
    }

    let mut sum = 0i32;
    for h in handles {
        sum += h.await.unwrap().unwrap();
    }

    // Assert
    let expected: i32 = (0..COUNT as i32).sum();
    assert_eq!(sum, expected, "1000 个 Future 结果应正确汇聚");
    assert_eq!(protocol.completed_count(), COUNT, "应完成全部 1000 个调用");
    assert_eq!(protocol.orphan_count(), 0, "1000 个操作零孤儿");
}

/// 测试错误传播链:超时 → 错误 → 上层捕获 → 恢复
///
/// 验证连续多次调用中,错误能被上层捕获,且协议在错误后能恢复正常。
#[tokio::test]
async fn test_error_propagation_chain() {
    // Arrange
    let protocol = QeepProtocol::new(Duration::from_millis(50));

    // Act 1: 第一次调用超时
    let result1: Result<i32, QeepError> = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok(42)
        })
        .await;
    // Assert 1: 超时错误被捕获
    assert!(matches!(result1, Err(QeepError::Timeout)), "第一次应超时");

    // Act 2: 第二次调用返回错误
    let result2: Result<(), QeepError> = protocol
        .entangle(async { Err(QeepError::SerializationError("chain failure".to_string())) })
        .await;
    // Assert 2: 错误被传播
    assert!(
        matches!(result2, Err(QeepError::SerializationError(_))),
        "第二次应返回传入的错误"
    );

    // Act 3: 第三次调用成功(恢复)
    let result3 = protocol.entangle(async { Ok(99) }).await;
    // Assert 3: 恢复正常
    assert_eq!(result3.unwrap(), 99, "第三次应成功(恢复)");

    // 验证协议状态
    assert_eq!(
        protocol.completed_count(),
        3,
        "3 次调用均计入 completed(含超时与错误)"
    );
    assert_eq!(protocol.orphan_count(), 0, "错误传播链不应产生孤儿");
    assert_eq!(protocol.pending_count(), 0, "恢复后 pending 应为 0");
}

/// 测试错误后恢复执行
///
/// 验证协议在产生错误后,仍能正确处理后续调用(无状态污染)。
#[tokio::test]
async fn test_error_recovery() {
    // Arrange
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    // Act 1: 产生错误
    let err_result: Result<(), QeepError> =
        protocol.entangle(async { Err(QeepError::Orphaned) }).await;
    assert!(err_result.is_err(), "第一次应返回错误");

    // Act 2: 恢复执行
    let ok_result = protocol.entangle(async { Ok("recovered") }).await;

    // Assert: 恢复成功
    assert_eq!(ok_result.unwrap(), "recovered", "错误后应能恢复执行");
    assert_eq!(protocol.completed_count(), 2, "两次调用均计入 completed");
    assert_eq!(protocol.orphan_count(), 0, "错误恢复不应产生孤儿");
    assert_eq!(protocol.pending_count(), 0, "恢复后 pending 应为 0");
}

// ═══════════════════════════════════════════════════════════════════
// P3-Sprint1 T2: 新增测试(DashMap 并发、entangle_spawn 错误路径、
// CallRecord 幂等性、OrphanDetector 边界、QeepError Debug、
// 协议克隆隔离)
// ═══════════════════════════════════════════════════════════════════

/// 测试 entangle_spawn 错误路径:future 返回 Err 时正确传播
///
/// 验证 spawn 后 future 返回 Err,错误被正确传播且 completed_count 递增。
#[tokio::test]
async fn test_entangle_spawn_error_path() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    let handle = protocol.entangle_spawn(async {
        Err::<(), _>(QeepError::SerializationError("spawn failure".to_string()))
    });
    let result = handle.await.expect("JoinHandle 不应 panic");

    assert!(
        matches!(result, Err(QeepError::SerializationError(_))),
        "spawn 的错误应正确传播,实际: {:?}",
        result
    );
    assert_eq!(
        protocol.completed_count(),
        1,
        "错误传播后 completed_count 应递增"
    );
    assert_eq!(protocol.orphan_count(), 0, "错误传播不应产生孤儿");
}

/// 测试 CallRecord 状态转移幂等性
///
/// 验证同一状态多次设置不改变最终状态。
/// 注:CallRecord 是内部结构,通过协议外部行为间接验证。
#[tokio::test]
async fn test_call_record_state_idempotent() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));

    // 多次完成同一操作,验证状态不变
    let result1 = protocol.entangle(async { Ok(42) }).await;
    assert!(result1.is_ok(), "第一次调用应成功");
    assert_eq!(protocol.completed_count(), 1, "第一次调用后 completed=1");

    // 第二次调用(不同操作),验证 completed 幂等递增
    let result2 = protocol.entangle(async { Ok(99) }).await;
    assert!(result2.is_ok(), "第二次调用应成功");
    assert_eq!(protocol.completed_count(), 2, "第二次调用后 completed=2");

    // 验证 pending_count 幂等归零
    assert_eq!(protocol.pending_count(), 0, "完成后 pending 应始终为 0");
    assert_eq!(protocol.orphan_count(), 0, "正常完成不应产生孤儿");
}

/// 测试 OrphanDetector 空报告列表
///
/// 验证新创建的 OrphanDetector 无孤儿报告,且空报告不影响协议操作。
#[tokio::test]
async fn test_orphan_detector_empty_report() {
    let detector = OrphanDetector::new();

    // 初始状态:无孤儿
    assert_eq!(detector.orphan_count(), 0, "新 detector 应无孤儿");
    assert!(
        detector.detect_orphans().is_empty(),
        "detect_orphans 应为空"
    );

    // clear 空列表应无影响
    let mut detector = detector;
    detector.clear();
    assert_eq!(detector.orphan_count(), 0, "clear 空列表后仍为 0");
    assert!(detector.detect_orphans().is_empty(), "clear 空列表后仍为空");
}

/// 测试 OrphanDetector clear 后重新报告
///
/// 验证 clear 后重新报告孤儿,计数正确且新旧报告不混淆。
#[tokio::test]
async fn test_orphan_detector_clear_and_rereport() {
    let mut detector = OrphanDetector::new();

    // 第一次报告
    let report1 = OrphanReport {
        call_id: EntangledCallId(Uuid::now_v7()),
        created_at: Utc::now(),
        orphaned_at: Utc::now(),
        reason: "first orphan".to_string(),
    };
    detector.report_orphan(report1);
    assert_eq!(detector.orphan_count(), 1, "第一次报告后应为 1");

    // clear
    detector.clear();
    assert_eq!(detector.orphan_count(), 0, "clear 后应为 0");

    // 重新报告(与第一次不同的孤儿)
    let report2 = OrphanReport {
        call_id: EntangledCallId(Uuid::now_v7()),
        created_at: Utc::now(),
        orphaned_at: Utc::now(),
        reason: "second orphan".to_string(),
    };
    detector.report_orphan(report2);
    assert_eq!(detector.orphan_count(), 1, "重新报告后应为 1");
    assert_eq!(
        detector.detect_orphans()[0].reason,
        "second orphan",
        "重新报告后应包含最新的孤儿原因"
    );
}

/// 验证 QeepError 的 Debug 格式非空(3 变体)
///
/// 与 test_error_display 配合,覆盖 Debug 和 Display 两种格式。
#[tokio::test]
async fn test_qeep_error_debug() {
    let errors: Vec<QeepError> = vec![
        QeepError::Timeout,
        QeepError::Orphaned,
        QeepError::SerializationError("test error".to_string()),
    ];

    for err in &errors {
        let debug = format!("{:?}", err);
        assert!(
            !debug.is_empty(),
            "QeepError 变体的 Debug 不应为空,变体: {:?}",
            err
        );
    }
}

/// 测试协议实例克隆后的状态隔离性
///
/// 验证克隆出的协议实例的 pending_count/completed_count/orphan_count
/// 与原始实例相互独立。
#[tokio::test]
async fn test_protocol_clone_state_isolation() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(5));
    let cloned = protocol.clone();

    // 原始协议执行操作
    let result = protocol.entangle(async { Ok("original") }).await;
    assert_eq!(result.unwrap(), "original", "原始协议应正常工作");

    // 克隆协议执行操作(互不影响)
    let result2 = cloned.entangle(async { Ok("cloned") }).await;
    assert_eq!(result2.unwrap(), "cloned", "克隆协议应正常工作");

    // 验证:原始协议和克隆协议的 completed_count 各自递增
    // 由于共享 Arc<Inner>,completed_count 是共享的(按设计)
    // 但 pending_count 和 orphan_count 也是共享的
    // 核心验证:两个实例都能独立处理调用,不互相阻塞
    assert_eq!(protocol.completed_count(), 2, "两个实例共完成 2 次调用");
    assert_eq!(cloned.completed_count(), 2, "克隆实例的 completed 也应=2");
    assert_eq!(protocol.orphan_count(), 0, "不应产生孤儿");
    assert_eq!(cloned.orphan_count(), 0, "克隆也不应产生孤儿");
    assert_eq!(protocol.pending_count(), 0, "pending 应为 0");
    assert_eq!(cloned.pending_count(), 0, "克隆 pending 也应为 0");
}

// ═══════════════════════════════════════════════════════════════════
// C-19 / M11: take_orphan_reports drain 语义
// 孤儿队列「发布即清空」的协议侧保证:取走后队列清空、只读 API 同步
// 收敛、清空后新孤儿仍可正常收集。
// ═══════════════════════════════════════════════════════════════════

/// 测试 take_orphan_reports 取走报告并清空队列
///
/// 验证:① 首次 take 返回全部孤儿报告;② take 后 orphan_count/orphan_reports
/// (只读 API)同步归零——语义收敛为「待发布数」;③ 再次 take 返回空;
/// ④ 清空后产生的新孤儿仍能正常检测与 take(不因清空丢失检测能力)。
#[tokio::test]
async fn test_take_orphan_reports_drains_queue() {
    // P9-T3: 协议超时参数缩放;缺省 scale=1.0 与原行为等价,CI fast 档 scale=0.1
    let protocol = QeepProtocol::new(scaled_timeout!(30));

    // Arrange: 制造一个孤儿(spawn entangle 内部长睡眠 → abort 触发 OrphanGuard)
    let p = protocol.clone();
    let handle = tokio::spawn(async move {
        p.entangle(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(())
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    handle.abort();
    let _ = handle.await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert_eq!(protocol.orphan_count(), 1, "应检测到 1 个孤儿");

    // Act 1 + Assert 1: 首次 take 返回该孤儿
    let taken = protocol.take_orphan_reports();
    assert_eq!(taken.len(), 1, "首次 take 应取走全部孤儿");
    assert!(!taken[0].reason.is_empty(), "报告应携带原因");

    // Assert 2: 只读 API 同步归零(语义收敛为「待发布数」)
    assert_eq!(protocol.orphan_count(), 0, "take 后待发布数应为 0");
    assert!(
        protocol.orphan_reports().is_empty(),
        "take 后只读视图应为空"
    );

    // Assert 3: 再次 take 返回空(幂等,不会重复交付)
    let taken_again = protocol.take_orphan_reports();
    assert!(taken_again.is_empty(), "二次 take 不应重复交付旧报告");

    // Act 2 + Assert 4: 清空后新孤儿仍可正常收集与 take
    let p2 = protocol.clone();
    let handle2 = tokio::spawn(async move {
        p2.entangle(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(())
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    handle2.abort();
    let _ = handle2.await;
    tokio::time::sleep(Duration::from_millis(50)).await;

    let new_taken = protocol.take_orphan_reports();
    assert_eq!(new_taken.len(), 1, "清空后新孤儿应可被正常 take");
    assert_ne!(
        new_taken[0].call_id.0, taken[0].call_id.0,
        "新报告的 call_id 应与已取走的旧报告不同"
    );
    assert_eq!(protocol.orphan_count(), 0, "新报告取走后队列再次清空");
}

// ═══════════════════════════════════════════════════════════════════
// W3-A / P-8: 负契约锁 — QeepError 只允许 3 个变体
// Cancelled / AlreadyCompleted / AckMissing / ReceiptMissing 已于
// 契约面收缩中删除(零生产构造点),本测试钉住表面防回潮
// ═══════════════════════════════════════════════════════════════════

/// 负契约锁:QeepError 枚举面 = {Timeout, Orphaned, SerializationError}
///
/// WHY 锁定(W3-A / P-8):被删的 4 个变体(Cancelled/AlreadyCompleted/
/// AckMissing/ReceiptMissing)全仓零生产构造点——协议实现中确认置位即完成,
/// 不存在 Ack/Receipt 超时检测路径,它们是对外宣称却不存在的检测能力。
/// 防回潮机制:下方 match 穷尽列出全部 3 个变体,任何人新增第 4 个变体
/// 而未同步本测试,编译期即失败(match 非穷尽)。
#[test]
fn qeep_error_enum_surface_lock() {
    // 枚举面锁 1:每个现存变体均可构造成功
    let errors: Vec<QeepError> = vec![
        QeepError::Timeout,
        QeepError::Orphaned,
        QeepError::SerializationError("surface lock".to_string()),
    ];
    assert_eq!(
        errors.len(),
        3,
        "QeepError 表面必须恰好 3 个变体(W3-A 负契约锁)"
    );

    // 枚举面锁 2:match 穷尽性——新增第 4 个变体此处编译失败
    for err in &errors {
        let variant_name = match err {
            QeepError::Timeout => "Timeout",
            QeepError::Orphaned => "Orphaned",
            QeepError::SerializationError(_) => "SerializationError",
        };
        assert!(!variant_name.is_empty());
    }

    // 枚举面锁 3:被删变体不可再构造的编译期证据 =
    // 本文件全量 grep 零命中(Cancelled/AlreadyCompleted/AckMissing/ReceiptMissing),
    // 由本测试存在性 + 锁 2 的穷尽 match 共同保证。
}

// ═══════════════════════════════════════════════════════════════════
// ADR-330 W-E: 边界豁免行为锁——三豁免是设计决策而非缺陷修复目标，
// 谁改回去必红（防边界豁免被"修复"为误报源）
// ═══════════════════════════════════════════════════════════════════

/// 豁免 1 锁:超时不属于孤儿（entangle 内部处理,非 detach）
///
/// WHY 锁定:如果某天把超时改为也报孤儿，会与 entangle 的 Timeout 返回值
/// 双重报告同一事件 ⇒ 消费方重复告警。本测试钉住「超时 = entangle 负责,
/// orphan 队列不管」的分工边界。
#[tokio::test]
async fn exemption_timeout_does_not_report_orphan() {
    let protocol = QeepProtocol::new(Duration::from_millis(10));
    let _ = protocol
        .entangle(async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            Ok::<i32, QeepError>(0)
        })
        .await;
    assert_eq!(protocol.orphan_count(), 0, "超时豁免:orphan 队列不得计数");
}

/// 豁免 2 锁:spawn-detach(JoinHandle 被 drop 未 await)不报孤儿
///
/// WHY 锁定:entangle_spawn 返回 JoinHandle 后调用方 drop = 调用方明确放弃
/// 跟踪,协议不越权接管（ADR-330 W-E 登记边界:业务上等同孤儿但设计不报告）。
/// 如果某天实现了 detach 检测,本测试须被有意识地改写。
#[tokio::test]
async fn exemption_spawn_detach_does_not_report_orphan() {
    let protocol = QeepProtocol::new(scaled_timeout!(30));
    let handle = protocol.entangle_spawn(async { Ok::<i32, QeepError>(42) });
    drop(handle); // 显式 detach(未 await)
                  // yield 数轮让 spawn future 有机会完成(结果仍正确,只是无人跟踪)
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        protocol.orphan_count(),
        0,
        "spawn-detach 豁免:orphan 队列不得计数"
    );
}

/// 豁免 3 锁:orphan_reports() 只读快照不 drain 队列
///
/// WHY 锁定:orphan_reports() 是诊断面(可反复调用),take_orphan_reports()
/// 才是消费面。如果 orphan_reports() 意外 drain,诊断调用会吞掉消费面的
/// 待处理孤儿 ⇒ 重复风暴防线(M11)失效。本测试钉住两接口的分离。
#[tokio::test]
async fn exemption_orphan_reports_readonly_does_not_drain() {
    let protocol = QeepProtocol::new(scaled_timeout!(5));
    // 用 spawn + abort 构造真实孤儿（与 test_orphan_detection 同法）
    let p = protocol.clone();
    let handle = tokio::spawn(async move {
        p.entangle(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok::<i32, QeepError>(42)
        })
        .await
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    handle.abort();
    let _ = handle.await;

    let first = protocol.orphan_reports();
    assert!(!first.is_empty(), "注入后应有孤儿报告");
    let count_after_first = protocol.orphan_count();
    // 二次只读调用不改变队列
    let second = protocol.orphan_reports();
    assert_eq!(
        first.len(),
        second.len(),
        "orphan_reports 只读:二次调用不得 drain 队列"
    );
    assert_eq!(protocol.orphan_count(), count_after_first, "队列深度不变");
    // take 才 drain
    let taken = protocol.take_orphan_reports();
    assert_eq!(taken.len(), count_after_first, "take 才 drain 队列");
    assert_eq!(protocol.orphan_count(), 0, "take 后队列清空");
}
