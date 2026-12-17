//! MembraneController — 膜厚控制器（ADR-046 决策 7）
//!
//! 对应架构层:L8 Parliament
//! 对应 ADR:ADR-046 决策 7（级联联动机制 — 膜自动增厚接口）
//!
//! # 核心职责
//! - 维护膜厚度 [0, 7]（INV-11 不可变量）
//! - 提供 `set_thickness()` 接口（不可进化面,决策 9）
//! - 提供渗透规则查询（可进化面,决策 9）
//!
//! # 膜厚度档位映射（可进化面,决策 9；R2-T6 防探针失明约束）
//! | thickness | Normal 广播消费循环渗透规则 |
//! |-----------|----------|
//! | 0-1 (Low) | 全部事件允许更新镜像 |
//! | 2-3 (Medium) | 全部事件允许更新镜像 |
//! | 4-5 (High) | 全部事件允许更新镜像 |
//! | 6-7 (Critical) | 仅过滤非关键 Normal 事件（如 `CsnSubstitutionTriggered`、`RoleRegistered`）；全部 Critical mpsc 事件与 `CapabilityFrozen` 仍入镜像 |
//!
//! WHY 不按历史表字面阻断 High/Critical 档的全部 Normal/部分 Critical 事件：
//! `CapabilityFrozen` 在注册表中定级为 Normal，却是 `EvolutionHackProbe` 的安全记账信号；
//! `VetoOverridden` 是 `ReasoningTrapProbe` 的覆盖审计信号。若在厚膜档阻断它们，会让探针
//! 因输入被切断而永久低报风险（正反馈失明）。膜过滤严格遵循 ADR-064 observation-not-control：
//! 只在 Critical 档削减非关键 Normal 镜像噪声，不回控 `StrategyCapGuard`。

use std::sync::atomic::{AtomicU8, Ordering};

use nexus_events::{EventSeverity, NexusEvent};

// ============================================================
// 常量 — 膜厚度档位（可进化面,决策 9）
// ============================================================

/// 膜厚度最大值（INV-11：membrane_thickness ∈ [0, 7]）
pub const MAX_MEMBRANE_THICKNESS: u8 = 7;

/// 膜厚度档位阈值（可进化面）
const THICKNESS_LOW_MAX: u8 = 1; // 0-1 = Low
const THICKNESS_MEDIUM_MAX: u8 = 3; // 2-3 = Medium
const THICKNESS_HIGH_MAX: u8 = 5; // 4-5 = High
                                  // 6-7 = Critical

// ============================================================
// MembraneThickness — 档位枚举
// ============================================================

/// 膜厚度档位（§6.3 四档反向调节）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MembraneTier {
    /// 低（0-1）：全部事件允许更新镜像
    Low,
    /// 中（2-3）：全部事件允许更新镜像
    Medium,
    /// 高（4-5）：全部事件允许更新镜像
    High,
    /// 关键（6-7）：仅过滤非关键 Normal 广播事件，Critical 与 `CapabilityFrozen` 放行
    Critical,
}

impl MembraneTier {
    /// 根据膜厚度推断档位
    pub fn from_thickness(thickness: u8) -> Self {
        match thickness {
            0..=THICKNESS_LOW_MAX => Self::Low,
            2..=THICKNESS_MEDIUM_MAX => Self::Medium,
            4..=THICKNESS_HIGH_MAX => Self::High,
            _ => Self::Critical,
        }
    }

    /// 返回字符串标识
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    /// 判断 Normal 广播消费循环是否允许该事件更新镜像。
    ///
    /// 仅 `Critical`（6~7）档过滤非关键 Normal 事件；`Low`/`Medium`/`High`
    /// 保持全量入镜像。Critical 事件与 `CapabilityFrozen`（安全记账）全档位放行。
    pub fn allows_normal_event(&self, event: &NexusEvent) -> bool {
        if *self != Self::Critical {
            return true;
        }
        event.severity() == EventSeverity::Critical
            || matches!(event, NexusEvent::CapabilityFrozen { .. })
    }
}

// ============================================================
// MembraneController — 膜厚控制器
// ============================================================

/// 膜厚控制器（ADR-046 决策 7）
///
/// # 设计
/// - `AtomicU8` 无锁读取（对齐 stability.rs `CircuitBreaker` 模式）
/// - `set_thickness()` 接口为不可进化面（决策 9）
/// - 档位映射表为可进化面（决策 9）
///
/// # 不变量（INV-11）
/// `membrane_thickness ∈ [0, 7]`
#[derive(Debug)]
pub struct MembraneController {
    thickness: AtomicU8,
}

impl Default for MembraneController {
    fn default() -> Self {
        Self::new()
    }
}

impl MembraneController {
    /// 创建膜厚控制器,初始厚度为 0（Low）
    pub fn new() -> Self {
        Self {
            thickness: AtomicU8::new(0),
        }
    }

    /// 设置膜厚度（不可进化面,决策 9）
    ///
    /// # 参数
    /// - `thickness`: 目标厚度,会 clamp 到 [0, 7]（INV-11 守护）
    pub fn set_thickness(&self, thickness: u8) {
        let clamped = thickness.min(MAX_MEMBRANE_THICKNESS);
        self.thickness.store(clamped, Ordering::Release);
    }

    /// 返回当前膜厚度
    pub fn thickness(&self) -> u8 {
        self.thickness.load(Ordering::Acquire)
    }

    /// 返回当前膜厚度档位
    pub fn tier(&self) -> MembraneTier {
        MembraneTier::from_thickness(self.thickness())
    }

    /// 增厚膜（+1,clamp 到 7）
    ///
    /// 单条 CAS 读改写（`fetch_update`），并发调节不丢更新。
    pub fn thicken(&self) {
        let _ = self
            .thickness
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let next = current.saturating_add(1).min(MAX_MEMBRANE_THICKNESS);
                (next != current).then_some(next)
            });
    }

    /// 变薄膜（-1,clamp 到 0）
    ///
    /// 单条 CAS 读改写（`fetch_update`），并发调节不丢更新。
    pub fn thin(&self) {
        let _ = self
            .thickness
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let next = current.saturating_sub(1);
                (next != current).then_some(next)
            });
    }

    /// 按级联风险原子调节膜厚，返回本次线性化点的结果厚度。
    ///
    /// - `cascade_risk > 0.7`：增厚 1（上限 7）
    /// - `cascade_risk < 0.3`：变薄 1（下限 0）
    /// - 其余（含 NaN）：保持不变
    pub fn adjust_for_risk(&self, cascade_risk: f32) -> u8 {
        let thicken = if cascade_risk > 0.7 {
            true
        } else if cascade_risk < 0.3 {
            false
        } else {
            return self.thickness();
        };
        let step = |current: u8| {
            if thicken {
                current.saturating_add(1).min(MAX_MEMBRANE_THICKNESS)
            } else {
                current.saturating_sub(1)
            }
        };
        match self
            .thickness
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let next = step(current);
                (next != current).then_some(next)
            }) {
            Ok(previous) => step(previous),
            Err(current) => current,
        }
    }

    /// 按当前膜厚判断 Normal 广播事件是否允许更新镜像（ADR-064 仅观测，不回控）。
    pub fn allows_normal_event(&self, event: &NexusEvent) -> bool {
        self.tier().allows_normal_event(event)
    }
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_membrane_controller_new_defaults_to_zero() {
        let m = MembraneController::new();
        assert_eq!(m.thickness(), 0);
        assert_eq!(m.tier(), MembraneTier::Low);
    }

    #[test]
    fn test_membrane_controller_set_thickness_clamps_to_max() {
        let m = MembraneController::new();
        m.set_thickness(100);
        assert_eq!(m.thickness(), MAX_MEMBRANE_THICKNESS);
        assert_eq!(m.tier(), MembraneTier::Critical);
    }

    #[test]
    fn test_membrane_controller_set_thickness_zero() {
        let m = MembraneController::new();
        m.set_thickness(0);
        assert_eq!(m.thickness(), 0);
        assert_eq!(m.tier(), MembraneTier::Low);
    }

    #[test]
    fn test_membrane_controller_thicken_clamps_to_max() {
        let m = MembraneController::new();
        m.set_thickness(6);
        m.thicken();
        assert_eq!(m.thickness(), 7);
        m.thicken(); // 已是 7,不应溢出
        assert_eq!(m.thickness(), 7);
    }

    #[test]
    fn test_membrane_controller_thin_clamps_to_zero() {
        let m = MembraneController::new();
        m.set_thickness(1);
        m.thin();
        assert_eq!(m.thickness(), 0);
        m.thin(); // 已是 0,不应下溢
        assert_eq!(m.thickness(), 0);
    }

    #[test]
    fn test_membrane_tier_boundaries() {
        assert_eq!(MembraneTier::from_thickness(0), MembraneTier::Low);
        assert_eq!(MembraneTier::from_thickness(1), MembraneTier::Low);
        assert_eq!(MembraneTier::from_thickness(2), MembraneTier::Medium);
        assert_eq!(MembraneTier::from_thickness(3), MembraneTier::Medium);
        assert_eq!(MembraneTier::from_thickness(4), MembraneTier::High);
        assert_eq!(MembraneTier::from_thickness(5), MembraneTier::High);
        assert_eq!(MembraneTier::from_thickness(6), MembraneTier::Critical);
        assert_eq!(MembraneTier::from_thickness(7), MembraneTier::Critical);
    }

    #[test]
    fn test_membrane_tier_as_str() {
        assert_eq!(MembraneTier::Low.as_str(), "low");
        assert_eq!(MembraneTier::Medium.as_str(), "medium");
        assert_eq!(MembraneTier::High.as_str(), "high");
        assert_eq!(MembraneTier::Critical.as_str(), "critical");
    }

    #[test]
    fn concurrent_thicken_thin_is_linearizable() {
        use std::sync::Barrier;

        // 4 线程经 Barrier 齐步各增厚 1 次（未触顶 7，饱和无法掩盖丢失更新），最终必须精确为 4。
        for round in 0..32 {
            let m = MembraneController::new();
            let barrier = Barrier::new(4);
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        barrier.wait();
                        m.thicken();
                    });
                }
            });
            assert_eq!(
                m.thickness(),
                4,
                "round {round}: 4 次并发增厚无饱和，线性一致结果必须为 4"
            );
        }

        // 4 线程经 Barrier 齐步从 7 各变薄 1 次（未触底 0），最终必须精确为 3。
        for round in 0..32 {
            let m = MembraneController::new();
            m.set_thickness(MAX_MEMBRANE_THICKNESS);
            let barrier = Barrier::new(4);
            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        barrier.wait();
                        m.thin();
                    });
                }
            });
            assert_eq!(
                m.thickness(),
                3,
                "round {round}: 4 次并发变薄无触底，线性一致结果必须为 3"
            );
        }

        // 8 线程经 Barrier 齐步各执行 100 轮 thicken(); thin();，最终必须精确回到 0。
        // WHY 从 0 开始且固定先 thicken 后 thin：任意线性化前缀均有 thicken 数 >= thin 数，
        // 下界 0 不会吞掉减量；即便 8 个在途增量同时触顶 7 截断，终值仍恒为 0（若从非零
        // 初值中途触顶/触底，净零结果会依赖线性化顺序而非实现正确性）。
        // 注：Windows 线程调度抖动达微秒级，故用 Barrier 齐步并保留足够迭代形成真实并行。
        for round in 0..8 {
            let m = MembraneController::new();
            let barrier = Barrier::new(8);
            std::thread::scope(|s| {
                for _ in 0..8 {
                    s.spawn(|| {
                        barrier.wait();
                        for _ in 0..100 {
                            m.thicken();
                            m.thin();
                        }
                    });
                }
            });
            assert_eq!(
                m.thickness(),
                0,
                "round {round}: 8 线程各 100 次增厚+变薄（先增后减），最终厚度必须为 0"
            );
        }
    }

    #[test]
    fn test_allows_normal_event_only_filters_nonessential_at_critical_tier() {
        use nexus_events::EventMetadata;

        let m = MembraneController::new();
        let normal_event = NexusEvent::CsnSubstitutionTriggered {
            metadata: EventMetadata::new("csn-substitutor"),
            original_capability_id: "cap-1".into(),
            substitute_id: "cap-sub-1".into(),
            similarity_score: 0.9,
            degradation_level: 2,
        };
        let frozen_event = NexusEvent::CapabilityFrozen {
            metadata: EventMetadata::new("parliament"),
            capability_id: "cap-1".into(),
            reason: "test".into(),
        };
        let veto_event = NexusEvent::SkepticVeto {
            metadata: EventMetadata::new("parliament"),
            quest_id: "q-1".into(),
            veto_reason: "test".into(),
            frozen_capabilities: vec![],
        };

        for thickness in 0..=5 {
            m.set_thickness(thickness);
            assert!(m.allows_normal_event(&normal_event));
            assert!(m.allows_normal_event(&frozen_event));
            assert!(m.allows_normal_event(&veto_event));
        }
        for thickness in 6..=7 {
            m.set_thickness(thickness);
            assert!(!m.allows_normal_event(&normal_event));
            assert!(
                m.allows_normal_event(&frozen_event),
                "CapabilityFrozen 全档放行"
            );
            assert!(m.allows_normal_event(&veto_event), "Critical 事件全档放行");
        }
    }

    #[test]
    fn test_adjust_for_risk_thresholds_and_clamping() {
        let m = MembraneController::new();
        assert_eq!(m.adjust_for_risk(0.71), 1);
        assert_eq!(m.adjust_for_risk(0.7), 1, "0.7 不触发增厚");
        assert_eq!(m.adjust_for_risk(0.3), 1, "0.3 不触发变薄");
        assert_eq!(m.adjust_for_risk(f32::NAN), 1, "NaN 不得改变膜厚");
        assert_eq!(m.adjust_for_risk(0.29), 0);
        assert_eq!(m.adjust_for_risk(0.0), 0, "0 处向下饱和");

        m.set_thickness(6);
        assert_eq!(m.adjust_for_risk(0.95), 7);
        assert_eq!(m.adjust_for_risk(0.95), 7, "7 处向上饱和");
        assert_eq!(m.tier(), MembraneTier::Critical);
    }
}
