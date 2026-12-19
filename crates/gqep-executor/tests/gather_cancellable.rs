//! D-3（降级）—— `gather_cancellable`：调用方取消走全局 deadline 同一路放弃路径
//!
//! 语义契约（gather_cancellable doc 的断言形式）：
//! - 未入流项（backlog 尾部）计入 `not_started`（从未 poll，无孤儿归因）；
//! - 在飞项 drop 触发 QEEP `OrphanGuard` 孤儿归因（与全局超时同路径）；
//! - `errors` 追加 `GlobalTimedOut { deadline_ms: 0 }`（0 = 调用方取消，无
//!   deadline 参与）；
//! - **不发布 `GatherTimedOut` 事件**（其 deadline_ms 语义为 deadline 阈值，
//!   发明文会把取消误归因为超时）；`GatherCompleted` 仍发布（gather 自身完成）。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::time::Duration;

use event_bus::{EventBus, NexusEvent};
use gqep_executor::{GatherResult, GqepConfig, GqepError, GqepExecutor, GqepFuture};
use tokio_util::sync::CancellationToken;

/// 禁用全局 deadline（gather_deadline_ms=0）的配置：取消是唯一放弃源，语义纯净。
fn no_deadline_config() -> GqepConfig {
    GqepConfig {
        max_concurrency: 1,
        default_timeout_ms: 10_000,
        gather_deadline_ms: 0,
        batch_atomic_enabled: true,
        arbiter_total: None,
    }
}

fn sleeper(value: &str, ms: u64) -> GqepFuture<String> {
    let value = value.to_string();
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(ms)).await;
        Ok(value)
    })
}

/// 取消在「第 1 项完成后」触发 ⇒ succeeded==1、not_started==1、abandoned==1。
///
/// WHY 用 3 项 bound=1 而不是字面的 2 项：补波与第 1 项完成处理**同步**发生在
/// collect 循环内——2 项场景下第 1 项完成的同一轮循环里第 2 项立即入流，外部
/// 不存在「已完成但未补波」的确定窗口（取消要么早到 succeeded=0，要么晚到
/// abandoned=1/not_started=0）。3 项 bound=1 给出了确定第三态：第 2 项入流
/// 在飞、第 3 项留在 backlog ⇒ 两个断言同时可判。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_after_first_completion_accounts_not_started() {
    let executor = GqepExecutor::new(no_deadline_config(), EventBus::new());
    let cancel = CancellationToken::new();

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let first: GqepFuture<String> = Box::pin(async move {
        let _ = tx.send(());
        Ok("first".to_string())
    });

    let canceller = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            rx.await.unwrap();
            // 给 gather 任务留出处理第 1 项完成 + 补波第 2 项的调度窗口
            tokio::time::sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        }
    });

    let result: GatherResult = executor
        .gather_cancellable(
            vec![first, sleeper("second", 5_000), sleeper("third", 5_000)],
            cancel,
        )
        .await;
    canceller.await.unwrap();

    assert_eq!(result.total, 3);
    assert_eq!(
        result.succeeded, 1,
        "第 1 项必须已成功（取消发生在它完成之后）"
    );
    assert_eq!(
        result.failed, 0,
        "取消不产生单操作失败（在飞项走 abandoned 而非 failed）"
    );
    assert_eq!(
        result.abandoned, 1,
        "第 2 项已入流被取消 ⇒ abandoned（随流 drop，OrphanGuard 归因）"
    );
    assert_eq!(
        result.not_started, 1,
        "第 3 项从未入流 ⇒ not_started（无孤儿归因的唯一显式出口）"
    );
    assert!(
        matches!(
            result.errors.as_slice(),
            [GqepError::GlobalTimedOut { deadline_ms: 0, .. }]
        ),
        "取消必须恰好追加一个 deadline_ms=0 的 GlobalTimedOut（无 deadline 参与）: {:?}",
        result.errors
    );
}

/// 取消在任意完成前触发 ⇒ 在飞项全部 abandoned，无 not_started。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_before_any_completion_abandons_inflight() {
    let config = GqepConfig {
        max_concurrency: 2,
        ..no_deadline_config()
    };
    let executor = GqepExecutor::new(config, EventBus::new());
    let cancel = CancellationToken::new();

    let canceller = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            cancel.cancel();
        }
    });

    let result: GatherResult = executor
        .gather_cancellable(vec![sleeper("a", 5_000), sleeper("b", 5_000)], cancel)
        .await;
    canceller.await.unwrap();

    assert_eq!(result.succeeded, 0);
    assert_eq!(result.not_started, 0, "bound=2 两项均已入流");
    assert_eq!(result.abandoned, 2, "两项在飞被取消 ⇒ 全部 abandoned");
    assert!(
        matches!(
            result.errors.as_slice(),
            [GqepError::GlobalTimedOut { deadline_ms: 0, .. }]
        ),
        "取消路径必须追加 GlobalTimedOut: {:?}",
        result.errors
    );
}

/// 取消分支不得发布 `GatherTimedOut` 事件（deadline_ms 无取消语义，发明文会误导
/// 监控归因）；`GatherCompleted` 仍必须发布（gather 自身已完成）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_publishes_no_gather_timed_out_event() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();
    let executor = GqepExecutor::new(no_deadline_config(), bus);
    let cancel = CancellationToken::new();

    let canceller = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            cancel.cancel();
        }
    });

    let result: GatherResult = executor
        .gather_cancellable(vec![sleeper("a", 5_000)], cancel)
        .await;
    canceller.await.unwrap();
    assert_eq!(result.abandoned, 1, "前提：取消确实触发了放弃路径");

    // 沿仓内既有消费范式：逐个 recv，最多探 6 次防止无限等待
    let mut saw_completed = false;
    let mut saw_timed_out = false;
    for _ in 0..6 {
        match tokio::time::timeout(Duration::from_millis(150), rx.recv()).await {
            Ok(Ok(NexusEvent::GatherTimedOut { .. })) => {
                saw_timed_out = true;
                break;
            }
            Ok(Ok(NexusEvent::GatherCompleted { .. })) => {
                saw_completed = true;
                // 继续排空：GatherCompleted 之后不得再出现 GatherTimedOut
            }
            Ok(Ok(_)) => continue,
            Ok(Err(_)) | Err(_) => break,
        }
    }
    assert!(
        saw_completed,
        "GatherCompleted 仍应发布（gather 自身已完成）"
    );
    assert!(
        !saw_timed_out,
        "取消分支不得发明文不匹配的 GatherTimedOut（deadline_ms 语义为 deadline 阈值）"
    );
}
