//! Quest Engine 控制事件订阅器 — 消费 TUI 发布的控制请求
//!
//! 对应架构层:L9 Quest
//!
//! # 核心职责
//! - 订阅 EventBus 上的 `QuestPauseRequested` 与 `QuestResumeRequested`
//! - 调用 `QuestEngine::pause_quest` / `resume_quest` 更新暂停状态
//! - 发布 `QuestPaused` / `QuestResumed` 状态变更事件,供 TUI 感知结果
//!
//! # 设计决策(WHY)
//! - 独立模块:将控制事件消费与引擎核心解耦,便于单独测试与替换。
//! - 单事件处理函数 `handle_control_event`:测试可直接投喂事件,无需启动后台任务。
//! - `spawn_control_subscriber` 内部 `tokio::spawn`:调用方负责在运行时启动,
//!   测试可选择同步 `handle_control_event` 路径,避免任务生命周期管理。

use event_bus::{EventBus, EventReceiver};
use nexus_events::NexusEvent;
use std::sync::Arc;
use tracing::{error, info};

use crate::engine::QuestEngine;
use crate::error::QuestError;

/// 处理单个控制事件
///
/// 仅处理与 Quest 生命周期相关的请求事件,其他事件被忽略(返回 Ok)。
/// 测试可调用此函数直接验证控制逻辑,无需启动订阅任务。
pub async fn handle_control_event(
    engine: &QuestEngine,
    event: NexusEvent,
) -> Result<(), QuestError> {
    match event {
        NexusEvent::QuestPauseRequested {
            quest_id,
            requested_by,
            ..
        } => {
            info!(quest_id = %quest_id, "收到 Quest 暂停请求");
            engine.pause_quest(&quest_id, &requested_by).await
        }
        NexusEvent::QuestResumeRequested {
            quest_id,
            requested_by,
            ..
        } => {
            info!(quest_id = %quest_id, "收到 Quest 恢复请求");
            engine.resume_quest(&quest_id, &requested_by).await
        }
        NexusEvent::QuestCancelRequested {
            quest_id,
            requested_by,
            ..
        } => {
            info!(quest_id = %quest_id, "收到 Quest 取消请求");
            engine.cancel_quest(&quest_id, &requested_by).await
        }
        NexusEvent::QuestPriorityChanged {
            quest_id,
            new_priority,
            requested_by,
            ..
        } => {
            info!(
                quest_id = %quest_id,
                new_priority,
                "收到 Quest 优先级调整请求"
            );
            engine
                .adjust_priority(&quest_id, new_priority, &requested_by)
                .await
        }
        // §16.4 消费接线(Phase 10 Wave 4):停止策略裁决事件驱动 Quest 停止。
        // L8 Parliament(经 chimera-cli 事件桥)发布 StopRulingIssued,此处消费
        // 并取消 Quest——修复审计发现的 StopRuling 仅本地枚举死代码问题。
        // preserve_best=true 时历史最佳由搜索树/检查点承载(Ω₉-Preserve),
        // cancel 即终局(不销毁检查点)。
        NexusEvent::StopRulingIssued {
            quest_id,
            reason,
            preserve_best,
            ..
        } => {
            info!(
                quest_id = %quest_id,
                reason = %reason,
                preserve_best,
                "收到停止策略裁决,取消 Quest"
            );
            engine.cancel_quest(&quest_id, "stop_ruling").await
        }
        _ => Ok(()),
    }
}

/// 启动后台控制事件订阅任务
///
/// 在运行中的 tokio 运行时上调用。订阅者在后台循环接收事件并委托给
/// `handle_control_event`;遇到错误时记录日志并继续,不会终止任务。
pub fn spawn_control_subscriber(
    engine: Arc<QuestEngine>,
    bus: EventBus,
) -> tokio::task::JoinHandle<()> {
    // WHY 先 subscribe 再 spawn:遵循 event-bus "subscribe-before-spawn" 规则,
    // 避免启动瞬间的事件丢失(§4.4 反模式 #3)。
    let mut rx = bus.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if let Err(e) = handle_control_event(&engine, event).await {
                        error!(error = %e, "处理控制事件失败");
                    }
                }
                Err(event_bus::EventBusError::SlowConsumerDropped { lag, .. }) => {
                    engine.note_subscriber_lag();
                    tracing::warn!(lag, "控制订阅者 Lag，跳过丢失事件并继续");
                }
                Err(e) => {
                    error!(error = %e, "控制订阅者接收错误,退出");
                    break;
                }
            }
        }
    })
}

/// 从已有接收者启动后台控制事件订阅任务
///
/// 适用于调用方已提前订阅、希望直接传入接收者的场景(如测试)。
pub fn spawn_control_subscriber_with_receiver(
    engine: Arc<QuestEngine>,
    mut rx: EventReceiver,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if let Err(e) = handle_control_event(&engine, event).await {
                        error!(error = %e, "处理控制事件失败");
                    }
                }
                Err(event_bus::EventBusError::SlowConsumerDropped { lag, .. }) => {
                    engine.note_subscriber_lag();
                    tracing::warn!(lag, "控制订阅者 Lag，跳过丢失事件并继续");
                }
                Err(e) => {
                    error!(error = %e, "控制订阅者接收错误,退出");
                    break;
                }
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_contracts::{MultimodalInput, UserIntent};
    use nexus_events::EventMetadata;
    use std::sync::Arc;

    use crate::QuestEngine;

    fn make_intent(text: &str) -> UserIntent {
        UserIntent {
            intent_id: "i-1".into(),
            raw_text: text.into(),
            multimodal_inputs: vec![MultimodalInput::Text(text.into())],
            risk_level: 10,
        }
    }

    #[tokio::test]
    async fn test_handle_control_event_ignores_unrelated_events() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus.clone());
        let event = NexusEvent::CacheHit {
            metadata: EventMetadata::new("test"),
            cache_key: "k-1".into(),
        };
        // 不 panic 即为通过
        handle_control_event(&engine, event).await.unwrap();
    }

    #[tokio::test]
    async fn test_handle_control_event_pause_publishes_paused() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus.clone());
        let quest = engine.create_quest(make_intent("分析。")).await.unwrap();
        let _ = rx.recv().await.unwrap(); // QuestCreated

        let request = NexusEvent::QuestPauseRequested {
            metadata: EventMetadata::new("chimera-tui"),
            quest_id: quest.quest_id.clone(),
            requested_by: "operator".into(),
        };
        handle_control_event(&engine, request).await.unwrap();

        assert!(engine.is_paused(&quest.quest_id));
        let event = rx.recv().await.unwrap();
        assert!(matches!(event, NexusEvent::QuestPaused { .. }));
    }

    #[tokio::test]
    async fn test_spawn_control_subscriber_processes_event() {
        let bus = EventBus::new();
        let rx = bus.subscribe();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let quest = engine.create_quest(make_intent("分析。")).await.unwrap();

        let handle = spawn_control_subscriber_with_receiver(engine.clone(), rx);

        bus.publish(NexusEvent::QuestPauseRequested {
            metadata: EventMetadata::new("chimera-tui"),
            quest_id: quest.quest_id.clone(),
            requested_by: "operator".into(),
        })
        .await
        .unwrap();

        // 等待后台任务处理
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(engine.is_paused(&quest.quest_id));

        // 终止后台任务:engine 与 bus 仍持有 EventBus 克隆,receiver 不会自然关闭,
        // 因此通过 abort 结束测试任务,避免挂起。
        handle.abort();
    }

    #[tokio::test]
    async fn test_handle_cancel_request() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus.clone());
        let quest = engine.create_quest(make_intent("分析。")).await.unwrap();
        let _ = rx.recv().await.unwrap(); // QuestCreated

        let request = NexusEvent::QuestCancelRequested {
            metadata: EventMetadata::new("chimera-tui"),
            quest_id: quest.quest_id.clone(),
            requested_by: "operator".into(),
        };
        handle_control_event(&engine, request).await.unwrap();

        // Quest 应已从注册表移除
        assert!(
            engine.get_quest(&quest.quest_id).is_none(),
            "取消后 Quest 应从注册表移除"
        );

        // 应发布 QuestCancelled 事件
        // 超时保护:骨架实现不会 publish,测试将超时失败(TDD 红灯阶段)
        let event = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv())
            .await
            .expect("应在超时前收到 QuestCancelled 事件")
            .unwrap();
        match event {
            NexusEvent::QuestCancelled {
                quest_id,
                requested_by,
                ..
            } => {
                assert_eq!(quest_id, quest.quest_id);
                assert_eq!(requested_by, "operator");
            }
            other => panic!("expected QuestCancelled, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_handle_priority_change() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus.clone());
        let quest = engine.create_quest(make_intent("分析。")).await.unwrap();
        let _ = rx.recv().await.unwrap(); // QuestCreated
        assert_eq!(quest.priority, 128, "新 Quest 默认优先级应为 128");

        let request = NexusEvent::QuestPriorityChanged {
            metadata: EventMetadata::new("chimera-tui"),
            quest_id: quest.quest_id.clone(),
            new_priority: 200,
            requested_by: "operator".into(),
        };
        handle_control_event(&engine, request).await.unwrap();

        // Quest 优先级应已更新
        let stored = engine
            .get_quest(&quest.quest_id)
            .expect("adjust_priority 不应移除 Quest");
        assert_eq!(stored.priority, 200, "优先级应更新为 200");

        // 应发布 QuestPriorityAdjusted 事件
        // 超时保护:骨架实现不会 publish,测试将超时失败(TDD 红灯阶段)
        let event = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv())
            .await
            .expect("应在超时前收到 QuestPriorityAdjusted 事件")
            .unwrap();
        match event {
            NexusEvent::QuestPriorityAdjusted {
                quest_id,
                new_priority,
                requested_by,
                ..
            } => {
                assert_eq!(quest_id, quest.quest_id);
                assert_eq!(new_priority, 200);
                assert_eq!(requested_by, "operator");
            }
            other => panic!("expected QuestPriorityAdjusted, got {other:?}"),
        }
    }

    /// §16.4 消费接线:StopRulingIssued → cancel_quest + QuestCancelled 发布
    #[tokio::test]
    async fn test_handle_stop_ruling_cancels_quest() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus.clone());
        let quest = engine.create_quest(make_intent("分析。")).await.unwrap();
        let _ = rx.recv().await.unwrap(); // QuestCreated

        let ruling = NexusEvent::StopRulingIssued {
            metadata: EventMetadata::new("parliament"),
            quest_id: quest.quest_id.clone(),
            reason: "stagnation detected".to_string(),
            preserve_best: true,
        };
        handle_control_event(&engine, ruling).await.unwrap();

        // Quest 应已从注册表移除(停止策略驱动停止)
        assert!(
            engine.get_quest(&quest.quest_id).is_none(),
            "StopRulingIssued 后 Quest 应从注册表移除"
        );

        // 应发布 QuestCancelled 事件(取消路径的既有契约)
        let event = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv())
            .await
            .expect("应在超时前收到 QuestCancelled 事件")
            .unwrap();
        assert!(
            matches!(event, NexusEvent::QuestCancelled { .. }),
            "应为 QuestCancelled"
        );
    }
}
