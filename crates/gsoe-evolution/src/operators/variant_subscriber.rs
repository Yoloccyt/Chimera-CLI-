//! 变体批准与父本选择事件消费 — L5 进化统计同步。
//!
//! VariantApproved 只登记外部认可，不伪造算子执行反馈；ParentSelected 同步
//! 三因子选择器访问计数并追加可观测历史。订阅始终先于 spawn。

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use event_bus::EventBus;

use crate::three_factor_selector::ThreeFactorSelector;

/// 批准变体记录。
#[derive(Clone, Debug)]
pub struct ApprovedVariant {
    /// 变体标识。
    pub variant_id: String,
    /// 议会审议评分。
    pub score: f32,
    /// 批准时刻（Unix 秒）。
    pub approved_at: u64,
}

/// 批准变体 append-only 注册表。
#[derive(Debug, Default)]
pub struct ApprovedVariantRegistry {
    approved: Vec<ApprovedVariant>,
}

impl ApprovedVariantRegistry {
    /// 登记批准变体。
    pub fn record_approved(&mut self, variant_id: String, score: f32) {
        let approved_at = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        self.approved.push(ApprovedVariant {
            variant_id,
            score,
            approved_at,
        });
    }

    /// 查询变体是否已批准。
    pub fn is_approved(&self, variant_id: &str) -> bool {
        self.approved
            .iter()
            .any(|variant| variant.variant_id == variant_id)
    }

    /// 导出批准记录快照。
    pub fn snapshot(&self) -> Vec<ApprovedVariant> {
        self.approved.clone()
    }

    /// 批准总数。
    pub fn len(&self) -> usize {
        self.approved.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.approved.is_empty()
    }
}

/// 启动变体/父本事件订阅任务。
pub fn spawn_variant_event_subscriber(
    bus: &EventBus,
    registry: Arc<Mutex<ApprovedVariantRegistry>>,
    selector: Option<Arc<Mutex<ThreeFactorSelector>>>,
    history: Arc<Mutex<ParentSelectionHistory>>,
) -> tokio::task::JoinHandle<()> {
    let mut receiver = bus.subscribe();

    tokio::spawn(async move {
        loop {
            let event = match receiver.recv().await {
                Ok(event) => event,
                Err(error)
                    if matches!(error, event_bus::EventBusError::SlowConsumerDropped { .. }) =>
                {
                    tracing::debug!(error = %error, "变体事件订阅广播滞后,继续");
                    continue;
                }
                Err(_) => break,
            };
            match event {
                nexus_events::NexusEvent::VariantApproved {
                    variant_id, score, ..
                } => {
                    if let Ok(mut registry) = registry.lock() {
                        registry.record_approved(variant_id, score);
                    }
                }
                nexus_events::NexusEvent::ParentSelected {
                    task_id,
                    parent_node_id,
                    quality,
                    progress,
                    novelty,
                    ..
                } => {
                    if let Some(selector) = selector.as_ref() {
                        if let Ok(mut selector) = selector.lock() {
                            selector.register_visit(&parent_node_id);
                        }
                    }
                    if let Ok(mut history) = history.lock() {
                        history.record(task_id, parent_node_id, quality, progress, novelty);
                    }
                }
                _ => {}
            }
        }
        tracing::warn!("变体事件订阅器退出:事件流关闭");
    })
}

/// 父本选择历史记录。
#[derive(Clone, Debug)]
pub struct ParentSelectionRecord {
    /// 所属任务 ID。
    pub task_id: String,
    /// 父本节点 ID。
    pub parent_node_id: String,
    /// quality 因子。
    pub quality: f32,
    /// progress 因子。
    pub progress: f32,
    /// novelty 因子。
    pub novelty: f32,
}

/// 父本选择 append-only 历史。
#[derive(Debug, Default)]
pub struct ParentSelectionHistory {
    records: Vec<ParentSelectionRecord>,
}

impl ParentSelectionHistory {
    /// 登记一次父本选择。
    pub fn record(
        &mut self,
        task_id: String,
        parent_node_id: String,
        quality: f32,
        progress: f32,
        novelty: f32,
    ) {
        self.records.push(ParentSelectionRecord {
            task_id,
            parent_node_id,
            quality,
            progress,
            novelty,
        });
    }

    /// 导出历史快照。
    pub fn snapshot(&self) -> Vec<ParentSelectionRecord> {
        self.records.clone()
    }

    /// 历史总数。
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_events::{EventMetadata, NexusEvent};

    #[test]
    fn approved_registry_append_only() {
        let mut registry = ApprovedVariantRegistry::default();
        registry.record_approved("spec-a@1.0".to_string(), 0.8);
        registry.record_approved("spec-b@1.0".to_string(), 0.6);
        assert_eq!(registry.len(), 2);
        assert!(registry.is_approved("spec-a@1.0"));
        assert!(!registry.is_approved("spec-c@1.0"));
        assert_eq!(registry.snapshot()[0].score, 0.8);
    }

    #[test]
    fn parent_history_append_only() {
        let mut history = ParentSelectionHistory::default();
        history.record("t-1".to_string(), "n-1".to_string(), 0.9, 0.5, 0.2);
        history.record("t-2".to_string(), "n-2".to_string(), 0.7, 0.8, 0.4);
        assert_eq!(history.len(), 2);
        assert_eq!(history.snapshot()[1].parent_node_id, "n-2");
        assert_eq!(history.snapshot()[1].novelty, 0.4);
    }

    #[tokio::test]
    async fn subscriber_consumes_variant_and_parent_events() {
        let bus = EventBus::new();
        let registry = Arc::new(Mutex::new(ApprovedVariantRegistry::default()));
        let selector = Arc::new(Mutex::new(ThreeFactorSelector::new(1.414, 0.1, 1.0)));
        let history = Arc::new(Mutex::new(ParentSelectionHistory::default()));
        let handle = spawn_variant_event_subscriber(
            &bus,
            Arc::clone(&registry),
            Some(Arc::clone(&selector)),
            Arc::clone(&history),
        );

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

        assert!(registry.lock().unwrap().is_approved("spec-x@2.0"));
        assert_eq!(selector.lock().unwrap().visit_count("node-9"), 1);
        assert_eq!(selector.lock().unwrap().total_visits(), 1);
        assert_eq!(history.lock().unwrap().len(), 1);
        handle.abort();
    }
}
