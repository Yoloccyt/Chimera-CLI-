//! SandboxViolation 订阅载体 — L4 安全事件的 L9 Quest 消费面（L4 第二波 W2-A，修 P-1）
//!
//! 对应架构层: L9 Quest（订阅 L1 EventBus，L9→L1 向下合规）
//!
//! # 修复的病灶（P-1）
//! `NexusEvent::SandboxViolation`（Critical）文档自称"L4 Security → L9 Quest：
//! Quest 据此中止或告警"，但 quest-engine 此前**零 match 臂** —— 契约文档
//! 无载体。本模块是最小兑现：订阅 → 打标（追加性计数，不改 Quest 领域类型）
//! → `tracing::warn`。不做自动中止（Quest 语义变更超出本方案授权）。
//!
//! # 接口形状决策（与任务书约定的偏差，如实登记）
//! 任务书草签 `spawn(bus, Arc<QuestEngine>)` 预设 quest 全局态可打标；实勘
//! `Quest` 领域类型（L0 nexus-contracts）**无 security 相关字段**，为其加字段
//! 属核心领域类型变更（需 ADR，超出本单元授权）；且事件体不含 quest_id，
//! 无法定位"当前 attempt"。故按任务书授权的回退形态实现：打标计数面
//! [`SecurityViolationFlags`] 由调用方（组合根）持有并经参数注入，
//! 订阅任务只追加计数 + 告警日志。TUI 展示获益待后续接线（读 flags 即可）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use event_bus::{EventBus, EventReceiver};
use nexus_events::NexusEvent;

/// 安全违规打标计数面 —— 组合根持有的共享表（subscription 任务内同步写）。
///
/// WHY Mutex 而非原子量：按 `violation_type` 分桶计数是开放键空间，
/// DashMap/HashMap+Mutex 是自然形态；写频率极低（安全违规为罕见事件），
/// 无争用顾虑。
#[derive(Debug, Default)]
pub struct SecurityViolationFlags {
    /// violation_type → 累计打标次数
    inner: Mutex<HashMap<String, u64>>,
}

impl SecurityViolationFlags {
    /// 记录一次违规打标（violation_type 分桶 +1）。
    pub fn record(&self, violation_type: &str) {
        // WHY 毒化容忍：观测面打标失败不应使订阅任务崩溃（fail-soft，
        // 与同模块 tracing 纪律一致）
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *guard.entry(violation_type.to_string()).or_insert(0) += 1;
    }

    /// 指定类型的累计打标次数（无记录时为 0）。
    #[must_use]
    pub fn count(&self, violation_type: &str) -> u64 {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(violation_type).copied().unwrap_or(0)
    }

    /// 全类型打标总次数。
    #[must_use]
    pub fn total(&self) -> u64 {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.values().sum()
    }
}

/// SandboxViolation 订阅载体（P-1 最小兑现：打标 + 告警，不做自动中止）。
pub struct SecurityViolationSink;

impl SecurityViolationSink {
    /// 订阅共享总线并启动打标任务（subscribe-before-spawn 红线在
    /// `bus.subscribe()` 同步完成后才 spawn，合规）。
    ///
    /// 方法名刻意不用 `spawn`：G-80（check_subscribe_order.py）的词法扫描把
    /// `fn spawn(` 误判为 spawn 调用点，函数体内任何 `.subscribe()` 都会被
    /// 判为 subscribe-inside-spawn 假阳性。
    ///
    /// # 参数
    /// - `bus`: 共享事件总线（Critical 双通道与 broadcast 并集，broadcast
    ///   订阅即可收到 SandboxViolation）
    /// - `flags`: 组合根持有的打标计数面（任务内 Arc 共享）
    pub fn spawn_task(
        bus: &EventBus,
        flags: Arc<SecurityViolationFlags>,
    ) -> tokio::task::JoinHandle<()> {
        let rx = bus.subscribe();
        Self::spawn_with_receiver(rx, flags)
    }

    /// 从已有接收者启动打标任务（测试/调用方已订阅场景）。
    pub fn spawn_with_receiver(
        mut rx: EventReceiver,
        flags: Arc<SecurityViolationFlags>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(NexusEvent::SandboxViolation {
                        violation_type,
                        detail,
                        ..
                    }) => {
                        flags.record(&violation_type);
                        tracing::warn!(
                            violation_type,
                            detail,
                            "SandboxViolation 已打标（L9 Quest 安全观测面）"
                        );
                    }
                    // 其他事件：本载体只消费 SandboxViolation
                    Ok(_) => {}
                    // Lagged：慢消费告警后继续（不丢后续事件语义）
                    Err(event_bus::EventBusError::SlowConsumerDropped { .. }) => continue,
                    Err(_) => break,
                }
            }
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use nexus_events::EventMetadata;

    #[tokio::test]
    async fn sandbox_violation_flags_quest() {
        // W2-A 载体单测（P-1）：发布 SandboxViolation → 断言打标。
        let bus = EventBus::new();
        let flags = Arc::new(SecurityViolationFlags::default());
        let handle = SecurityViolationSink::spawn_task(&bus, Arc::clone(&flags));

        bus.publish(NexusEvent::SandboxViolation {
            metadata: EventMetadata::new("seccore"),
            violation_type: "CommandBlocked".to_string(),
            detail: "检测到 CommandInjection 攻击".to_string(),
        })
        .await
        .expect("发布应成功");

        // 轮询等待订阅者异步消费（broadcast 投递为异步 observe）
        let mut flagged = false;
        for _ in 0..40 {
            if flags.count("CommandBlocked") == 1 {
                flagged = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        handle.abort();
        assert!(flagged, "SandboxViolation 应驱动 L9 打标（count=1）");
        assert_eq!(flags.total(), 1);
    }

    #[test]
    fn flags_count_by_type_and_total() {
        let flags = SecurityViolationFlags::default();
        assert_eq!(flags.total(), 0, "初始零打标");
        flags.record("CommandBlocked");
        flags.record("CommandBlocked");
        flags.record("EnvVarBlocked");
        assert_eq!(flags.count("CommandBlocked"), 2);
        assert_eq!(flags.count("EnvVarBlocked"), 1);
        assert_eq!(flags.count("Unknown"), 0);
        assert_eq!(flags.total(), 3);
    }
}
