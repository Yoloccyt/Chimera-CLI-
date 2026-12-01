//! 变体批准与父本选择事件消费 — 写入共享有界反馈状态（L5 进化统计同步）。
//!
//! 对应任务：Task 7 订阅器接线（D-08 关闭）。
//!
//! # 接线语义
//!
//! 订阅器不再写三个无人阅读的独立容器（旧的 `ApprovedVariantRegistry` /
//! `ParentSelectionHistory` / 独立 `ThreeFactorSelector`），而是与 router
//! 选择路径共享同一 [`EvolutionFeedbackState`]：
//! - `VariantApproved` 只登记外部认可，不伪造算子执行反馈；
//! - `ParentSelected` 同步 visit 计数（router 的三因子选择器读同一状态，
//!   使父本反馈真实影响后续 parent/operator 选择）并追加父本历史窗口；
//! - 广播滞后 / 流终止 / 锁中毒 / 容器淘汰全部计入四计数健康指标。
//!
//! 订阅始终先于 spawn（红线 §4.4-3）。

use std::sync::{Arc, Mutex};

use event_bus::EventBus;

use crate::operators::feedback::{lock_feedback_state, EvolutionFeedbackState};
// 旧导入路径兼容：类型定义已迁入 feedback.rs（Task 7 状态收敛）。
pub use crate::operators::feedback::{ApprovedVariant, ParentSelectionRecord};

/// 启动变体/父本事件订阅任务。
///
/// `state` 为组合根创建的共享反馈状态：本任务写入与 router 选择读取
/// 同源，事件反馈由此真实影响后续算子/父本选择（selector 读该状态）。
pub fn spawn_variant_event_subscriber(
    bus: &EventBus,
    state: Arc<Mutex<EvolutionFeedbackState>>,
) -> tokio::task::JoinHandle<()> {
    let mut receiver = bus.subscribe();

    tokio::spawn(async move {
        loop {
            let event = match receiver.recv().await {
                Ok(event) => event,
                Err(error)
                    if matches!(error, event_bus::EventBusError::SlowConsumerDropped { .. }) =>
                {
                    lock_feedback_state(&state).note_lagged();
                    tracing::debug!(error = %error, "变体事件订阅广播滞后,继续");
                    continue;
                }
                Err(_) => {
                    // 事件流终止:终止后的事件无人消费,计一次 dropped。
                    lock_feedback_state(&state).note_dropped();
                    break;
                }
            };
            match event {
                nexus_events::NexusEvent::VariantApproved {
                    variant_id, score, ..
                } => {
                    lock_feedback_state(&state)
                        .record_approved(ApprovedVariant::new(variant_id, score));
                }
                nexus_events::NexusEvent::ParentSelected {
                    task_id,
                    parent_node_id,
                    quality,
                    progress,
                    novelty,
                    ..
                } => {
                    lock_feedback_state(&state).record_parent_selection(ParentSelectionRecord {
                        task_id,
                        parent_node_id,
                        quality,
                        progress,
                        novelty,
                    });
                }
                _ => {}
            }
        }
        tracing::warn!("变体事件订阅器退出:事件流关闭");
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_events::{EventMetadata, NexusEvent};

    #[tokio::test]
    async fn subscriber_consumes_variant_and_parent_events() {
        let bus = EventBus::new();
        let state = Arc::new(Mutex::new(EvolutionFeedbackState::new()));
        let handle = spawn_variant_event_subscriber(&bus, Arc::clone(&state));

        bus.publish(NexusEvent::VariantApproved {
            metadata: EventMetadata::new("parliament"),
            variant_id: "spec-x@2.0".to_string(),
            score: 0.85,
        })
        .await
        .expect("发布成功");
        bus.publish(NexusEvent::ParentSelected {
            metadata: EventMetadata::new("gsoe-evolution"),
            task_id: "task-1".to_string(),
            parent_node_id: "node-9".to_string(),
            quality: 0.9,
            progress: 0.6,
            novelty: 0.3,
        })
        .await
        .expect("发布成功");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let state = state.lock().unwrap();
        assert!(state.is_approved("spec-x@2.0"));
        assert_eq!(state.approved_snapshot()[0].score, 0.85);
        assert_eq!(state.visit_count("node-9"), 1);
        assert_eq!(state.total_visits(), 1);
        assert_eq!(state.parent_history_len(), 1);
        assert_eq!(state.parent_history_snapshot()[0].parent_node_id, "node-9");
        handle.abort();
    }

    #[tokio::test]
    async fn subscriber_counts_stream_termination_as_dropped() {
        let bus = EventBus::new();
        let state = Arc::new(Mutex::new(EvolutionFeedbackState::new()));
        let handle = spawn_variant_event_subscriber(&bus, Arc::clone(&state));

        // 事件流终止(dropped)路径:LagError 分支由 feedback 单测覆盖,此处验证
        // 订阅器退出时 dropped 计数真实接线。
        drop(bus);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        let state = state.lock().unwrap();
        assert_eq!(
            state.metrics().dropped_events,
            1,
            "事件流关闭后退出应计一次 dropped"
        );
        handle.abort();
    }
}
