//! Outbox — 待发布事件的持久化队列表载荷(Task 6 / D-07)
//!
//! # 语义(计划 §3.7 裁决 4:至少一次,重复发布由消费方幂等承担)
//!
//! - `save` 单事务内把本次提交产生的事件随快照一起写入 `outbox` 表;
//! - 事件经 `publish_blocking` 发布成功后,`mark_outbox_published` 整批置标;
//! - 崩溃恢复时 `drain_outbox` 返回所有未发布事件,调用方重放后 mark。
//!
//! WHY 至少一次而非恰好一次:Exactly-once 需要 2PC/事务性消息基础设施,
//! 远超首版复杂度预算;事件总线订阅者(parliament / efficiency-monitor /
//! TUI 派生面板)本就须容忍重复(广播语义 + 重启重连),幂等责任在消费方。
//! 因此「发布后 mark 前崩溃」产生重复发布是**设计内行为**,不是缺陷。
//!
//! # 载荷编码
//!
//! `event`(NexusEvent)以 MessagePack(rmp-serde,ADR-004)BLOB 存储;
//! `event_kind` 冗余存 variant 名(如 `GsoePolicyUpdated`)仅作运维排查
//! 可读列,不参与解码。

use nexus_events::NexusEvent;
use serde::{Deserialize, Serialize};

use super::store::GsoeStateError;

/// 一条持久化的待发布事件(`outbox` 表行)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutboxEvent {
    /// outbox 表自增序(单调;mark 以此为上界)。
    pub seq: u64,
    /// 产生该事件的快照修订号(同一 save 事务的事件同 revision)。
    pub revision: u64,
    /// 事件本体(MessagePack 编解码)。
    pub event: NexusEvent,
}

impl OutboxEvent {
    /// 编码事件本体为 MessagePack 字节。
    pub(crate) fn encode_event(event: &NexusEvent) -> Result<Vec<u8>, GsoeStateError> {
        rmp_serde::to_vec_named(event).map_err(|error| GsoeStateError::Unavailable {
            reason: format!("outbox 事件 MessagePack 编码失败: {error}"),
        })
    }

    /// 从 MessagePack 字节解码事件本体。
    pub(crate) fn decode_event(bytes: &[u8]) -> Result<NexusEvent, GsoeStateError> {
        rmp_serde::from_slice(bytes).map_err(|error| GsoeStateError::Unavailable {
            reason: format!("outbox 事件 MessagePack 解码失败: {error}"),
        })
    }

    /// 事件 variant 名(运维可读列)。
    #[must_use]
    pub fn event_kind(&self) -> &'static str {
        self.event.type_name()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_contracts::EventMetadata;

    fn sample_event() -> NexusEvent {
        NexusEvent::GsoePolicyUpdated {
            metadata: EventMetadata::new("gsoe-evolution"),
            generation: 1,
            improvement: 0.25,
            new_mutation_rate: 0.1,
            new_selection_pressure: 1.5,
        }
    }

    #[test]
    fn event_codec_roundtrip() {
        let event = sample_event();
        let bytes = OutboxEvent::encode_event(&event).expect("编码应成功");
        let decoded = OutboxEvent::decode_event(&bytes).expect("解码应成功");
        assert_eq!(event, decoded);
    }

    #[test]
    fn event_kind_reports_variant_name() {
        let outbox = OutboxEvent {
            seq: 1,
            revision: 1,
            event: sample_event(),
        };
        assert_eq!(outbox.event_kind(), "GsoePolicyUpdated");
    }

    #[test]
    fn decode_event_rejects_garbage() {
        assert!(matches!(
            OutboxEvent::decode_event(&[0x01, 0x02]),
            Err(GsoeStateError::Unavailable { .. })
        ));
    }
}
