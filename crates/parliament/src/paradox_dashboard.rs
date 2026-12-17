//! 悖论风险实时监控仪表盘 — 推理悖论红线实时监控
//!
//! 对应架构层:L8 Parliament
//! 对应分析:三重悖论"推理悖论红线"——当协调成本超过推理增益时,
//! 多 Agent 审议反而引入系统性风险,需实时监控三信号融合预警。
//!
//! # 设计决策(WHY)
//!
//! ## 信号融合使用简单计数而非加权
//! 三信号(ratio/否决异常率/共识健康分)使用独立阈值判断后计数融合:
//! - 单信号超标 → Yellow(预警 + 降档封顶)
//! - 两信号超标 → Red(熔断)
//! - 全正常 → Green(恢复正常)
//! 避免权重调参复杂性(权重需要大量历史数据标定,当前阶段不可行)。
//!
//! ## 通过 StrategyCapGuard 实现封顶降级,不新增独立控制器
//! StrategyCapGuard 已提供滞后带状态机驱动的审议深度封顶,悖论仪表盘
//! 在紧急响应(Yellow/Red)时直接调用 `set_max_strategy` 绕过滞后带
//! 快速响应,比新增独立控制器更轻量(复用已有组件,减少耦合)。
//!
//! ## 风险事件通过 Event Bus 发布
//! 符合 §2.2 跨层通信规范(Normal 级别,非 Critical——告警由订阅者
//! 解释,同 CoordinationRatioReported 设计原则"事件是事实,告警是解释")。
//!
//! # 三信号阈值
//! - ratio > 1.5: 协调成本显著超过推理增益
//! - veto_anomaly_rate > 0.3: 否决异常率过高(接近 1.0 表示 Skeptic 频繁否决正常提案)
//! - health_score < 40: 共识质量严重退化(健康分 0-100)

use std::time::{SystemTime, UNIX_EPOCH};

use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};
use serde::{Deserialize, Serialize};
use tracing::{error, info, warn};

use crate::strategy_cap::StrategyCapGuard;

// ============================================================
// 常量
// ============================================================

/// 恢复正常检测所需的连续正常更新次数
const NORMAL_RECOVERY_COUNT: usize = 5;

/// 预警历史最大保留条数
const DEFAULT_MAX_HISTORY: usize = 100;

/// 协调成本/推理增益比值阈值
pub const RATIO_THRESHOLD: f64 = 1.5;
/// 否决异常率阈值
pub const VETO_ANOMALY_RATE_THRESHOLD: f32 = 0.3;
/// 共识健康分阈值（低于此值视为退化）
pub const HEALTH_SCORE_THRESHOLD: u8 = 40;

/// 告警事件 `rule_id`（集中常量，避免散落硬编码）
pub const PARADOX_ALERT_RULE_ID: &str = "paradox_risk_dashboard";
/// 告警事件 `metric_name`：风险解除
pub const PARADOX_METRIC_CLEARED: &str = "paradox_risk_cleared";
/// 告警事件 `metric_name`：预警
pub const PARADOX_METRIC_WARNING: &str = "paradox_risk_warning";
/// 告警事件 `metric_name`：严重
pub const PARADOX_METRIC_CRITICAL: &str = "paradox_risk_critical";

// ============================================================
// 核心类型
// ============================================================

/// 风险等级 — 悖论风险仪表盘的三态输出
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskLevel {
    /// 安全:所有信号正常
    Green,
    /// 警告:单信号超标
    Yellow,
    /// 危险:两信号及以上超标
    Red,
}

/// 悖论监测信号类别 — 标识具体越阈的信号源
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParadoxSignalKind {
    /// 协调成本/推理增益比值（来自 `CoordinationRatioReported`）
    CoordinationRatio,
    /// 否决异常率（最近 20 次审议的否决占比）
    VetoAnomalyRate,
    /// 共识健康分（来自 `QualityTrendAnalyzer`）
    HealthScore,
}

impl ParadoxSignalKind {
    /// 信号的稳定字符串标识（用于日志与指标标签）
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CoordinationRatio => "coordination_ratio",
            Self::VetoAnomalyRate => "veto_anomaly_rate",
            Self::HealthScore => "health_score",
        }
    }

    /// 信号对应的告警阈值
    pub const fn threshold(self) -> f64 {
        match self {
            Self::CoordinationRatio => RATIO_THRESHOLD,
            Self::VetoAnomalyRate => VETO_ANOMALY_RATE_THRESHOLD as f64,
            Self::HealthScore => HEALTH_SCORE_THRESHOLD as f64,
        }
    }
}

/// 悖论风险三信号输入快照
///
/// `coordination_ratio` 为 `None` 表示尚未收到 `CoordinationRatioReported`，
/// 此时不按越阈处理（严禁用审议墙钟耗时冒充协调比率）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ParadoxSignals {
    /// 协调成本/推理增益比值（`None` = 尚无真实 ratio 报告）
    pub coordination_ratio: Option<f64>,
    /// 否决异常率 [0.0, 1.0]
    pub veto_anomaly_rate: f32,
    /// 共识健康分 [0, 100]
    pub health_score: u8,
}

impl Default for ParadoxSignals {
    fn default() -> Self {
        Self {
            coordination_ratio: None,
            veto_anomaly_rate: 0.0,
            health_score: 100,
        }
    }
}

impl ParadoxSignals {
    /// 钳位到合法定义域：ratio 保留 `+INFINITY`（零推理增益属越阈）、剔除 NaN 与负值；
    /// 否决率 `+INFINITY` 钳至 `1.0`，NaN 与负值（含 `-INFINITY`）归零
    fn sanitized(self) -> Self {
        Self {
            coordination_ratio: self.coordination_ratio.filter(|r| !r.is_nan() && *r >= 0.0),
            veto_anomaly_rate: if self.veto_anomaly_rate.is_nan() {
                0.0
            } else {
                self.veto_anomaly_rate.clamp(0.0, 1.0)
            },
            health_score: self.health_score.min(100),
        }
    }

    /// 指定信号是否越阈
    fn is_breaching(&self, kind: ParadoxSignalKind) -> bool {
        match kind {
            ParadoxSignalKind::CoordinationRatio => {
                self.coordination_ratio.is_some_and(|r| r > RATIO_THRESHOLD)
            }
            ParadoxSignalKind::VetoAnomalyRate => {
                self.veto_anomaly_rate > VETO_ANOMALY_RATE_THRESHOLD
            }
            ParadoxSignalKind::HealthScore => self.health_score < HEALTH_SCORE_THRESHOLD,
        }
    }

    /// 越阈信号的实际读数（未越阈返回 `None`）
    fn triggered_value(&self, kind: ParadoxSignalKind) -> Option<f64> {
        if !self.is_breaching(kind) {
            return None;
        }
        match kind {
            ParadoxSignalKind::CoordinationRatio => self.coordination_ratio,
            ParadoxSignalKind::VetoAnomalyRate => Some(f64::from(self.veto_anomaly_rate)),
            ParadoxSignalKind::HealthScore => Some(f64::from(self.health_score)),
        }
    }

    /// 越阈信号的实际读数与相对阈值的归一化越阈深度（>1.0 为越阈，越大偏离越严重）
    ///
    /// 健康分为反向指标（越低越差），以 `threshold / max(value, 1)` 归一化，
    /// 与正向指标 `value / threshold` 处在同一量纲，可直接比较主触发信号。
    fn normalized_breach(&self, kind: ParadoxSignalKind) -> Option<(f64, f64)> {
        let value = self.triggered_value(kind)?;
        let severity = match kind {
            ParadoxSignalKind::CoordinationRatio | ParadoxSignalKind::VetoAnomalyRate => {
                value / kind.threshold()
            }
            ParadoxSignalKind::HealthScore => kind.threshold() / value.max(1.0),
        };
        Some((value, severity))
    }

    /// 选取归一化越阈最深的主触发信号；并列时按 ratio → veto → health 顺序取先者
    fn primary_breach(&self) -> Option<(ParadoxSignalKind, f64)> {
        const ORDER: [ParadoxSignalKind; 3] = [
            ParadoxSignalKind::CoordinationRatio,
            ParadoxSignalKind::VetoAnomalyRate,
            ParadoxSignalKind::HealthScore,
        ];
        let mut best: Option<(ParadoxSignalKind, f64, f64)> = None;
        for kind in ORDER {
            if let Some((value, severity)) = self.normalized_breach(kind) {
                if best.as_ref().is_none_or(|(_, _, s)| severity > *s) {
                    best = Some((kind, value, severity));
                }
            }
        }
        best.map(|(kind, value, _)| (kind, value))
    }
}

/// 预警严重级别
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlertSeverity {
    /// 风险已解除
    Clear,
    /// 警告
    Warning,
    /// 严重
    Critical,
}

/// 悖论风险预警事件 — 仅经 Event Bus 发布（复用 `EfficiencyAlertTriggered`，非独立 NexusEvent 变体，Q-09）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParadoxRiskAlert {
    /// 预警严重级别
    pub severity: AlertSeverity,
    /// 触发预警的信号列表
    pub trigger_signals: Vec<String>,
    /// 预警时间戳(ms since epoch)
    pub timestamp: u64,
    /// 当前风险等级
    pub risk_level: RiskLevel,
    /// 主触发信号类别（Clear 等无越阈信号时为 `None`）
    #[serde(default)]
    pub signal_kind: Option<ParadoxSignalKind>,
    /// 主触发信号的实际触发值
    #[serde(default)]
    pub triggered_value: f64,
    /// 主触发信号对应的阈值
    #[serde(default)]
    pub threshold: f64,
}

/// 悖论风险总结报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParadoxDashboardReport {
    /// 当前风险等级
    pub current_risk_level: RiskLevel,
    /// 当前 ratio
    pub current_ratio: f64,
    /// 当前否决异常率
    pub current_veto_anomaly_rate: f32,
    /// 当前健康分
    pub current_health_score: u8,
    /// 最近预警事件数
    pub recent_alert_count: usize,
    /// 报告生成时间戳
    pub timestamp: u64,
}

/// 已废弃别名 — 旧名 `ParadoxRiskReport` 指向 [`ParadoxDashboardReport`]（下一 major 移除）
#[deprecated(note = "renamed to ParadoxDashboardReport; old alias removed in next major")]
pub type ParadoxRiskReport = ParadoxDashboardReport;

// ============================================================
// 仪表盘
// ============================================================

/// 悖论风险仪表盘 — 推理悖论红线实时监控
///
/// 维护三信号状态(ratio/否决异常率/共识健康分),
/// 单信号超标 → Yellow 预警 + 降档封顶,
/// 两信号超标 → Red 熔断。
///
/// # 并发安全
/// 外部调用方通过 `Mutex<ParadoxRiskDashboard>` 保护,
/// 锁在 `update`/`risk_level`/`generate_report` 方法返回时释放,
/// 不跨 `.await` 点(§4.4 反模式 #1)。
/// 毒锁降级使用 `unwrap_or_else(|e| e.into_inner())`。
///
/// # 与 StrategyCapGuard 的关系
/// 仪表盘是**上层指挥官**,StrategyCapGuard 是**执行者**:
/// 仪表盘监测三信号融合,在紧急响应时直接调用 `set_max_strategy`
/// 绕过滞后带快速降档/熔断;StrategyCapGuard 的滞后带状态机
/// 继续处理常规 ratio 反馈,两者互补不冲突。
pub struct ParadoxRiskDashboard {
    /// 当前协调成本/推理增益比值（无真实报告时为 0.0）
    ratio: f64,
    /// 否决异常率 [0.0, 1.0]
    veto_anomaly_rate: f32,
    /// 共识健康分 [0, 100],来自 ConsensusQualityMetrics
    health_score: u8,
    /// 最近一次更新的三信号快照（保留 `coordination_ratio: Option` 语义供告警判定）
    last_signals: ParadoxSignals,
    /// 当前风险等级
    risk_level: RiskLevel,
    /// 连续正常计数(用于恢复正常状态检测)
    consecutive_normal: usize,
    /// 事件总线引用(用于发布预警事件)
    event_bus: Option<EventBus>,
    /// 策略封顶守卫引用(用于降档/熔断)
    strategy_cap: Option<std::sync::Arc<StrategyCapGuard>>,
    /// 最近风险事件历史(用于生成报告)
    alert_history: Vec<ParadoxRiskAlert>,
    /// 最大历史记录条数
    max_history: usize,
}

impl ParadoxRiskDashboard {
    /// 创建新的悖论风险仪表盘
    ///
    /// # 参数
    /// - `event_bus`:可选的事件总线,用于发布预警事件
    /// - `strategy_cap`:可选的策略封顶守卫,用于紧急降档/熔断
    ///
    /// WHY 均为 Option:仪表盘可独立运行在测试或无 EventBus 环境,
    /// 降档/熔断行为通过 `strategy_cap` 可选注入,不强制依赖。
    pub fn new(
        event_bus: Option<EventBus>,
        strategy_cap: Option<std::sync::Arc<StrategyCapGuard>>,
    ) -> Self {
        Self {
            ratio: 0.0,
            veto_anomaly_rate: 0.0,
            health_score: 50,
            last_signals: ParadoxSignals {
                coordination_ratio: None,
                veto_anomaly_rate: 0.0,
                health_score: 50,
            },
            risk_level: RiskLevel::Green,
            consecutive_normal: 0,
            event_bus,
            strategy_cap,
            alert_history: Vec::new(),
            max_history: DEFAULT_MAX_HISTORY,
        }
    }

    /// 兼容入口：以显式 ratio 更新三信号状态（委托 [`Self::update_signals`]）
    ///
    /// # 参数
    /// - `ratio`:协调成本/推理增益比值
    /// - `veto_anomaly_rate`:否决异常率 [0.0, 1.0]
    /// - `health_score`:共识健康分 [0, 100]
    pub fn update(&mut self, ratio: f64, veto_anomaly_rate: f32, health_score: u8) {
        self.update_signals(ParadoxSignals {
            coordination_ratio: Some(ratio),
            veto_anomaly_rate,
            health_score,
        });
    }

    /// 更新三信号状态，重新计算风险等级，触发预警行为并返回当前风险等级
    ///
    /// `signals.coordination_ratio` 为 `None` 时按无 ratio 报告处理（不越阈），
    /// 避免将墙钟延迟等无关量误判为协调成本超标。
    ///
    /// # 恢复正常检测
    /// 连续 `NORMAL_RECOVERY_COUNT`(5)次更新所有信号正常 → 恢复 Green。
    /// WHY 5 次:单次更新可能是瞬时抖动,连续 5 次(约 5 个审议周期)
    /// 才认定系统已稳定恢复,避免频繁闪烁。
    pub fn update_signals(&mut self, signals: ParadoxSignals) -> RiskLevel {
        let signals = signals.sanitized();
        self.ratio = signals.coordination_ratio.unwrap_or(0.0);
        self.veto_anomaly_rate = signals.veto_anomaly_rate;
        self.health_score = signals.health_score;
        self.last_signals = signals;

        let previous_risk_level = self.risk_level;
        let new_risk_level = Self::risk_level_for_signals(&signals);

        // 恢复正常检测:连续 N 次全正常才恢复 Green
        if new_risk_level == RiskLevel::Green {
            self.consecutive_normal += 1;
            if self.consecutive_normal >= NORMAL_RECOVERY_COUNT {
                self.risk_level = RiskLevel::Green;
            }
        } else {
            // 任一新信号超标,立即重置连续计数并更新风险等级
            self.consecutive_normal = 0;
            self.risk_level = new_risk_level;
        }

        // 风险等级变化时触发预警行为
        if self.risk_level != previous_risk_level {
            self.trigger_alert(previous_risk_level);
        }
        self.risk_level
    }

    /// 获取当前风险等级
    pub fn risk_level(&self) -> RiskLevel {
        self.risk_level
    }

    /// 静态计算风险等级——单信号超标→Yellow,两信号及以上超标→Red,全正常→Green
    ///
    /// # 阈值定义(与模块级文档一致)
    /// - ratio > 1.5: 协调成本显著超过推理增益
    /// - veto_anomaly_rate > 0.3: 否决异常率过高
    /// - health_score < 40: 共识质量严重退化
    ///
    /// WHY 静态方法:无需仪表盘实例即可计算风险等级,
    /// 便于测试与外部调用方(Dashboard 展示)独立使用。
    pub fn compute_risk_level(ratio: f64, veto_anomaly_rate: f32, health_score: u8) -> RiskLevel {
        Self::risk_level_for_signals(&ParadoxSignals {
            coordination_ratio: Some(ratio),
            veto_anomaly_rate,
            health_score,
        })
    }

    /// 按三信号越阈计数计算风险等级（与 [`Self::compute_risk_level`] 共用同一判据）
    fn risk_level_for_signals(signals: &ParadoxSignals) -> RiskLevel {
        let signal_count = [
            ParadoxSignalKind::CoordinationRatio,
            ParadoxSignalKind::VetoAnomalyRate,
            ParadoxSignalKind::HealthScore,
        ]
        .into_iter()
        .filter(|&kind| signals.is_breaching(kind))
        .count();

        match signal_count {
            0 => RiskLevel::Green,
            1 => RiskLevel::Yellow,
            _ => RiskLevel::Red,
        }
    }

    /// 生成悖论风险总结报告
    ///
    /// 包含当前风险等级、三信号值、最近预警数及时间戳,
    /// 供外部(Dashboard 展示/监控)快照消费。
    pub fn generate_report(&self) -> ParadoxDashboardReport {
        ParadoxDashboardReport {
            current_risk_level: self.risk_level,
            current_ratio: self.ratio,
            current_veto_anomaly_rate: self.veto_anomaly_rate,
            current_health_score: self.health_score,
            recent_alert_count: self.alert_history.len(),
            timestamp: current_timestamp_ms(),
        }
    }

    // ============================================================
    // 内部方法
    // ============================================================

    /// 触发预警行为——根据当前风险等级与前一等级执行响应
    ///
    /// # 预警逻辑
    /// - Green → Yellow: warn + 降档 Simplified + 发布 Warning 事件
    /// - Green/Yellow → Red: error + 熔断 FastPath + 发布 Critical 事件
    /// - Red/Yellow → Green: info + 恢复 Full + 发布 Clear 事件
    fn trigger_alert(&mut self, previous_risk_level: RiskLevel) {
        let now = current_timestamp_ms();
        let trigger_signals = self.collect_trigger_signals();

        match self.risk_level {
            RiskLevel::Yellow => {
                // 预警降档
                warn!(
                    previous_risk_level = ?previous_risk_level,
                    ratio = self.ratio,
                    veto_anomaly_rate = self.veto_anomaly_rate,
                    health_score = self.health_score,
                    trigger_signals = ?trigger_signals,
                    "推理悖论风险:协调成本/推理增益比值异常,降档封顶(Simplified)"
                );

                if let Some(ref cap) = self.strategy_cap {
                    use nexus_contracts::ActivationStrategy;
                    // 两级 cap：只收紧不抬升（Red→Yellow 时保持 FastPath）
                    cap.tighten_dashboard(ActivationStrategy::Simplified);
                }

                self.publish_alert(AlertSeverity::Warning, &trigger_signals, now);
            }
            RiskLevel::Red => {
                // 紧急熔断
                error!(
                    previous_risk_level = ?previous_risk_level,
                    ratio = self.ratio,
                    veto_anomaly_rate = self.veto_anomaly_rate,
                    health_score = self.health_score,
                    trigger_signals = ?trigger_signals,
                    "推理悖论风险:多信号超标,紧急熔断(FastPath)"
                );

                if let Some(ref cap) = self.strategy_cap {
                    use nexus_contracts::ActivationStrategy;
                    cap.tighten_dashboard(ActivationStrategy::FastPath);
                }

                self.publish_alert(AlertSeverity::Critical, &trigger_signals, now);
            }
            RiskLevel::Green => {
                // 恢复正常
                info!(
                    previous_risk_level = ?previous_risk_level,
                    ratio = self.ratio,
                    veto_anomaly_rate = self.veto_anomaly_rate,
                    health_score = self.health_score,
                    "推理悖论风险已解除,恢复 Full 审议"
                );

                if let Some(ref cap) = self.strategy_cap {
                    // 只清仪表盘自身的收紧，不覆盖 ratio 滞后带/学习器的封顶
                    cap.clear_dashboard_cap();
                }

                self.publish_alert(AlertSeverity::Clear, &trigger_signals, now);
            }
        }
    }

    /// 收集当前触发预警的信号列表
    fn collect_trigger_signals(&self) -> Vec<String> {
        let mut signals = Vec::new();
        if self
            .last_signals
            .is_breaching(ParadoxSignalKind::CoordinationRatio)
        {
            signals.push(format!("ratio={:.2}>{RATIO_THRESHOLD}", self.ratio));
        }
        if self
            .last_signals
            .is_breaching(ParadoxSignalKind::VetoAnomalyRate)
        {
            signals.push(format!(
                "veto_anomaly={:.2}>{VETO_ANOMALY_RATE_THRESHOLD}",
                self.veto_anomaly_rate
            ));
        }
        if self
            .last_signals
            .is_breaching(ParadoxSignalKind::HealthScore)
        {
            signals.push(format!(
                "health_score={}<{HEALTH_SCORE_THRESHOLD}",
                self.health_score
            ));
        }
        signals
    }

    /// 通过 Event Bus 或 tracing 发布预警事件
    ///
    /// `triggered_value`/`threshold` 取归一化越阈最深的主触发信号；
    /// 无越阈信号（如恢复 Green 的 Clear 事件）回退为当前 ratio 读数。
    ///
    /// WHY 优先用 Event Bus:符合 §2.2 跨层通信规范,
    /// 订阅者(TUI/监控)可实时消费。无 EventBus 时仅 tracing 记录。
    fn publish_alert(
        &mut self,
        severity: AlertSeverity,
        trigger_signals: &[String],
        timestamp: u64,
    ) {
        let (signal_kind, triggered_value, threshold) = match self.last_signals.primary_breach() {
            Some((kind, value)) => (Some(kind), value, kind.threshold()),
            None => (None, self.ratio, RATIO_THRESHOLD),
        };
        let alert = ParadoxRiskAlert {
            severity,
            trigger_signals: trigger_signals.to_vec(),
            timestamp,
            risk_level: self.risk_level,
            signal_kind,
            triggered_value,
            threshold,
        };

        // 记录到历史(上限裁剪)
        self.alert_history.push(alert.clone());
        if self.alert_history.len() > self.max_history {
            self.alert_history.remove(0);
        }

        // 通过 Event Bus 发布(使用 EfficiencyAlertTriggered 作为通用告警事件)
        if let Some(ref bus) = self.event_bus {
            let metric_name = match severity {
                AlertSeverity::Clear => PARADOX_METRIC_CLEARED,
                AlertSeverity::Warning => PARADOX_METRIC_WARNING,
                AlertSeverity::Critical => PARADOX_METRIC_CRITICAL,
            };
            if let Err(e) = bus.publish_blocking(NexusEvent::EfficiencyAlertTriggered {
                metadata: EventMetadata::new("parliament:ParadoxRiskDashboard"),
                rule_id: PARADOX_ALERT_RULE_ID.to_string(),
                metric_name: metric_name.to_string(),
                triggered_value,
                threshold,
            }) {
                warn!(error = %e, "发布悖论风险告警事件失败");
            }
        }
    }
}

// ============================================================
// 辅助函数
// ============================================================

/// 获取当前 Unix 时间戳(毫秒)
fn current_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    #[allow(deprecated)]
    fn deprecated_alias_dashboard_report_resolves_to_new_type() {
        let report = ParadoxDashboardReport {
            current_risk_level: RiskLevel::Green,
            current_ratio: 0.0,
            current_veto_anomaly_rate: 0.0,
            current_health_score: 100,
            recent_alert_count: 0,
            timestamp: 0,
        };
        let legacy: ParadoxRiskReport = report.clone();
        assert_eq!(legacy.current_risk_level, RiskLevel::Green);
        assert_eq!(
            std::mem::size_of::<ParadoxRiskReport>(),
            std::mem::size_of::<ParadoxDashboardReport>()
        );
    }

    // === 风险等级计算测试 ===

    #[test]
    fn test_compute_risk_level_green_all_normal() {
        // 全正常 → Green
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(0.5, 0.1, 80),
            RiskLevel::Green
        );
    }

    #[test]
    fn test_compute_risk_level_yellow_ratio_exceeded() {
        // 仅 ratio 超标 → Yellow
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(2.0, 0.1, 80),
            RiskLevel::Yellow
        );
    }

    #[test]
    fn test_compute_risk_level_yellow_veto_anomaly_exceeded() {
        // 仅否决异常率超标 → Yellow
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(0.5, 0.5, 80),
            RiskLevel::Yellow
        );
    }

    #[test]
    fn test_compute_risk_level_yellow_health_score_low() {
        // 仅健康分过低 → Yellow
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(0.5, 0.1, 30),
            RiskLevel::Yellow
        );
    }

    #[test]
    fn test_compute_risk_level_red_two_signals() {
        // 两信号超标 → Red
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(2.0, 0.5, 80),
            RiskLevel::Red
        );
    }

    #[test]
    fn test_compute_risk_level_red_three_signals() {
        // 三信号全超标 → Red
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(2.0, 0.5, 30),
            RiskLevel::Red
        );
    }

    // === 信号边界测试 ===

    #[test]
    fn test_compute_risk_level_boundary_ratio_exactly_threshold() {
        // ratio 恰好等于阈值(1.5) → 不超标 → Green
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(1.5, 0.1, 80),
            RiskLevel::Green
        );
    }

    #[test]
    fn test_compute_risk_level_boundary_ratio_just_above_threshold() {
        // ratio 刚超过阈值(1.5 + ε) → Yellow
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(1.5 + f64::EPSILON, 0.1, 80),
            RiskLevel::Yellow
        );
    }

    #[test]
    fn test_compute_risk_level_boundary_veto_anomaly_exactly_threshold() {
        // 否决异常率恰好等于阈值(0.3) → 不超标 → Green
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(0.5, 0.3, 80),
            RiskLevel::Green
        );
    }

    #[test]
    fn test_compute_risk_level_boundary_health_score_exactly_threshold() {
        // 健康分恰好等于阈值(40) → 不超标 → Green
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(0.5, 0.1, 40),
            RiskLevel::Green
        );
    }

    #[test]
    fn test_compute_risk_level_boundary_health_score_just_below_threshold() {
        // 健康分刚低于阈值(39) → Yellow
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(0.5, 0.1, 39),
            RiskLevel::Yellow
        );
    }

    #[test]
    fn test_compute_risk_level_extreme_values() {
        // 极端值:ratio = INFINITY, veto_anomaly = 1.0, health_score = 0
        assert_eq!(
            ParadoxRiskDashboard::compute_risk_level(f64::INFINITY, 1.0, 0),
            RiskLevel::Red
        );
    }

    // === 更新与预警行为测试 ===

    #[test]
    fn test_update_initial_green() {
        // 初始创建为 Green
        let dashboard = ParadoxRiskDashboard::new(None, None);
        assert_eq!(dashboard.risk_level(), RiskLevel::Green);
    }

    #[test]
    fn test_update_yellow_on_ratio_exceeded() {
        // 更新一次:ratio 超标 → 应变为 Yellow
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(2.0, 0.1, 80);
        assert_eq!(dashboard.risk_level(), RiskLevel::Yellow);
    }

    #[test]
    fn test_update_red_on_two_signals() {
        // 两信号超标 → Red
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(2.0, 0.5, 80);
        assert_eq!(dashboard.risk_level(), RiskLevel::Red);
    }

    #[test]
    fn test_update_red_on_three_signals() {
        // 三信号全超标 → Red
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(2.0, 0.5, 30);
        assert_eq!(dashboard.risk_level(), RiskLevel::Red);
    }

    #[test]
    fn test_update_green_to_yellow_to_red_to_green() {
        // 状态转换:Green → Yellow → Red → Green(需连续 5 次正常)
        let mut dashboard = ParadoxRiskDashboard::new(None, None);

        // Green → Yellow(ratio 超标)
        dashboard.update(2.0, 0.1, 80);
        assert_eq!(dashboard.risk_level(), RiskLevel::Yellow);

        // Yellow → Red(两信号超标)
        dashboard.update(2.0, 0.5, 80);
        assert_eq!(dashboard.risk_level(), RiskLevel::Red);

        // 连续 5 次全正常 → Green
        for _ in 0..4 {
            dashboard.update(0.5, 0.1, 80);
            // 前 4 次仍为 Red(连续正常计数未达到 5)
        }
        assert_eq!(
            dashboard.risk_level(),
            RiskLevel::Red,
            "4 次正常不应恢复 Green"
        );

        // 第 5 次 → 恢复 Green
        dashboard.update(0.5, 0.1, 80);
        assert_eq!(dashboard.risk_level(), RiskLevel::Green);
    }

    #[test]
    fn test_update_green_direct_to_red() {
        // 直接从 Green → Red(两信号同时超标)
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(2.0, 0.5, 30);
        assert_eq!(dashboard.risk_level(), RiskLevel::Red);
    }

    #[test]
    fn test_consecutive_normal_reset_on_signal_trigger() {
        // 连续正常计数在信号超标时应重置
        let mut dashboard = ParadoxRiskDashboard::new(None, None);

        // 2 次正常
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80);
        assert_eq!(dashboard.consecutive_normal, 2);

        // 1 次超标 → 重置
        dashboard.update(2.0, 0.1, 80);
        assert_eq!(dashboard.consecutive_normal, 0);
        assert_eq!(dashboard.risk_level(), RiskLevel::Yellow);
    }

    // === 报告生成测试 ===

    #[test]
    fn test_generate_report_green() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(0.5, 0.1, 80);

        let report = dashboard.generate_report();
        assert_eq!(report.current_risk_level, RiskLevel::Green);
        assert!((report.current_ratio - 0.5).abs() < 1e-9);
        assert!((report.current_veto_anomaly_rate - 0.1).abs() < 1e-6);
        assert_eq!(report.current_health_score, 80);
        assert_eq!(report.recent_alert_count, 0);
        assert!(report.timestamp > 0);
    }

    #[test]
    fn test_generate_report_yellow() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(2.0, 0.1, 80);

        let report = dashboard.generate_report();
        assert_eq!(report.current_risk_level, RiskLevel::Yellow);
        assert!((report.current_ratio - 2.0).abs() < 1e-9);
    }

    #[test]
    fn test_generate_report_red() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(2.0, 0.5, 30);

        let report = dashboard.generate_report();
        assert_eq!(report.current_risk_level, RiskLevel::Red);
        assert_eq!(report.recent_alert_count, 1); // 触发一次预警
    }

    #[test]
    fn test_generate_report_alert_history_count() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        // 多次触发预警
        dashboard.update(2.0, 0.1, 80); // Yellow
        dashboard.update(2.0, 0.5, 80); // Red
        dashboard.update(2.0, 0.5, 30); // Red(无变化,不触发)

        let report = dashboard.generate_report();
        // 2 次预警:Green→Yellow, Yellow→Red
        assert_eq!(report.recent_alert_count, 2);
    }

    // === 预警行为测试(带 StrategyCapGuard) ===

    #[test]
    fn test_yellow_alert_triggers_set_max_strategy_simplified() {
        use nexus_contracts::ActivationStrategy;
        let cap = std::sync::Arc::new(StrategyCapGuard::default());
        let mut dashboard = ParadoxRiskDashboard::new(None, Some(std::sync::Arc::clone(&cap)));

        assert_eq!(cap.current_cap(), ActivationStrategy::Full);

        // 触发 Yellow(ratio 超标)
        dashboard.update(2.0, 0.1, 80);

        // 封顶应降为 Simplified
        assert_eq!(
            cap.current_cap(),
            ActivationStrategy::Simplified,
            "Yellow 预警应将封顶降为 Simplified"
        );
    }

    #[test]
    fn test_red_alert_triggers_set_max_strategy_fastpath() {
        use nexus_contracts::ActivationStrategy;
        let cap = std::sync::Arc::new(StrategyCapGuard::default());
        let mut dashboard = ParadoxRiskDashboard::new(None, Some(std::sync::Arc::clone(&cap)));

        // 触发 Red(两信号超标)
        dashboard.update(2.0, 0.5, 80);

        // 封顶应降为 FastPath
        assert_eq!(
            cap.current_cap(),
            ActivationStrategy::FastPath,
            "Red 预警应将封顶降为 FastPath"
        );
    }

    #[test]
    fn test_green_alert_triggers_set_max_strategy_full() {
        use nexus_contracts::ActivationStrategy;
        let cap = std::sync::Arc::new(StrategyCapGuard::default());
        let mut dashboard = ParadoxRiskDashboard::new(None, Some(std::sync::Arc::clone(&cap)));

        // 先触发 Red
        dashboard.update(2.0, 0.5, 80);
        assert_eq!(cap.current_cap(), ActivationStrategy::FastPath);

        // 连续 5 次正常 → 恢复 Green
        for _ in 0..5 {
            dashboard.update(0.5, 0.1, 80);
        }

        // 封顶应恢复为 Full
        assert_eq!(
            cap.current_cap(),
            ActivationStrategy::Full,
            "Green 恢复应将封顶恢复为 Full"
        );
    }

    #[test]
    fn test_dashboard_no_strategy_cap_does_not_panic() {
        // 无 strategy_cap 时不应 panic
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(2.0, 0.1, 80); // Yellow
        dashboard.update(2.0, 0.5, 80); // Red
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80); // Green
        assert_eq!(dashboard.risk_level(), RiskLevel::Green);
    }

    // === 信号值钳位测试 ===

    #[test]
    fn test_veto_anomaly_rate_clamped() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        // 超过 1.0 的值应被钳位到 1.0
        dashboard.update(0.5, 1.5, 80);
        assert!((dashboard.veto_anomaly_rate - 1.0).abs() < 1e-6);
    }

    #[test]
    fn test_health_score_clamped() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        // 超过 100 的值应被钳位到 100
        dashboard.update(0.5, 0.1, 150);
        assert_eq!(dashboard.health_score, 100);
    }

    // === 历史记录上限测试 ===

    #[test]
    fn test_alert_history_max_size() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        // 设置小上限
        dashboard.max_history = 3;

        // 触发多次预警
        dashboard.update(2.0, 0.1, 80); // Yellow → 1 alert
        dashboard.update(2.0, 0.5, 80); // Red → 2 alerts
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80);
        dashboard.update(0.5, 0.1, 80); // Green → 3 alerts

        // 历史应不超过 3 条
        assert_eq!(dashboard.alert_history.len(), 3);
    }

    // === RiskLevel Display 测试 ===

    #[test]
    fn test_risk_level_serde_roundtrip() {
        let levels = [RiskLevel::Green, RiskLevel::Yellow, RiskLevel::Red];
        for level in &levels {
            let json = serde_json::to_string(level).unwrap();
            let restored: RiskLevel = serde_json::from_str(&json).unwrap();
            assert_eq!(*level, restored);
        }
    }

    #[test]
    fn test_alert_severity_serde_roundtrip() {
        let severities = [
            AlertSeverity::Clear,
            AlertSeverity::Warning,
            AlertSeverity::Critical,
        ];
        for severity in &severities {
            let json = serde_json::to_string(severity).unwrap();
            let restored: AlertSeverity = serde_json::from_str(&json).unwrap();
            assert_eq!(*severity, restored);
        }
    }

    // === 真实信号接入与告警字段测试(R2-T5) ===

    #[tokio::test]
    async fn alert_reports_actual_breaching_signal() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let mut dashboard = ParadoxRiskDashboard::new(Some(bus), None);

        let level = dashboard.update_signals(ParadoxSignals {
            coordination_ratio: Some(0.5),
            veto_anomaly_rate: 0.8,
            health_score: 80,
        });
        assert_eq!(level, RiskLevel::Yellow, "仅否决率 0.8 > 0.3 应为 Yellow");

        let alert = dashboard.alert_history.last().expect("应记录一条预警");
        assert_eq!(alert.severity, AlertSeverity::Warning);
        assert_eq!(alert.signal_kind, Some(ParadoxSignalKind::VetoAnomalyRate));
        assert!(
            (alert.triggered_value - f64::from(0.8f32)).abs() < 1e-9,
            "triggered_value 应为实际否决率 0.8，而非 ratio 0.5，实际: {}",
            alert.triggered_value
        );
        assert!(
            (alert.threshold - f64::from(VETO_ANOMALY_RATE_THRESHOLD)).abs() < 1e-9,
            "threshold 应为否决率阈值 0.3，而非 RATIO_THRESHOLD，实际: {}",
            alert.threshold
        );
        assert_eq!(alert.trigger_signals.len(), 1);

        match rx.recv().await.expect("应收到告警事件") {
            NexusEvent::EfficiencyAlertTriggered {
                metric_name,
                triggered_value,
                threshold,
                ..
            } => {
                assert_eq!(metric_name, PARADOX_METRIC_WARNING);
                assert!((triggered_value - f64::from(0.8f32)).abs() < 1e-9);
                assert!((threshold - f64::from(VETO_ANOMALY_RATE_THRESHOLD)).abs() < 1e-9);
            }
            other => panic!("期望 EfficiencyAlertTriggered，实际: {}", other.type_name()),
        }
    }

    #[tokio::test]
    async fn red_alert_reports_highest_normalized_breach_and_all_triggers() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let mut dashboard = ParadoxRiskDashboard::new(Some(bus), None);

        // ratio 1.8/1.5=1.2，veto 0.8/0.3≈2.67，health 10 → 40/10=4.0 归一化越阈最深
        let level = dashboard.update_signals(ParadoxSignals {
            coordination_ratio: Some(1.8),
            veto_anomaly_rate: 0.8,
            health_score: 10,
        });
        assert_eq!(level, RiskLevel::Red);

        let alert = dashboard.alert_history.last().expect("应记录 Red 告警");
        assert_eq!(alert.severity, AlertSeverity::Critical);
        assert_eq!(alert.signal_kind, Some(ParadoxSignalKind::HealthScore));
        assert_eq!(alert.triggered_value, 10.0);
        assert_eq!(alert.threshold, f64::from(HEALTH_SCORE_THRESHOLD));
        assert_eq!(
            alert.trigger_signals.len(),
            3,
            "全部超标信号均应列入 trigger_signals"
        );

        match rx.recv().await.expect("应收到 Critical 告警事件") {
            NexusEvent::EfficiencyAlertTriggered {
                metric_name,
                triggered_value,
                threshold,
                ..
            } => {
                assert_eq!(metric_name, PARADOX_METRIC_CRITICAL);
                assert_eq!(triggered_value, 10.0);
                assert_eq!(threshold, f64::from(HEALTH_SCORE_THRESHOLD));
            }
            other => panic!("期望 EfficiencyAlertTriggered，实际: {}", other.type_name()),
        }

        // 次深越阈场景：veto 归一化 2.67 > ratio 归一化 1.2 → 主信号为 VetoAnomalyRate
        let mut dashboard2 = ParadoxRiskDashboard::new(None, None);
        let level2 = dashboard2.update_signals(ParadoxSignals {
            coordination_ratio: Some(1.8),
            veto_anomaly_rate: 0.8,
            health_score: 80,
        });
        assert_eq!(level2, RiskLevel::Red);
        let alert2 = dashboard2.alert_history.last().unwrap();
        assert_eq!(alert2.signal_kind, Some(ParadoxSignalKind::VetoAnomalyRate));
        assert_eq!(alert2.trigger_signals.len(), 2);
    }

    #[test]
    fn update_signals_without_ratio_report_does_not_fabricate_ratio() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        let level = dashboard.update_signals(ParadoxSignals {
            coordination_ratio: None,
            veto_anomaly_rate: 0.1,
            health_score: 90,
        });
        assert_eq!(level, RiskLevel::Green);
        assert_eq!(dashboard.generate_report().current_ratio, 0.0);

        // 无 ratio 报告时单信号超标只应 Yellow，不得叠加虚假 ratio 判 Red
        let level = dashboard.update_signals(ParadoxSignals {
            coordination_ratio: None,
            veto_anomaly_rate: 0.8,
            health_score: 90,
        });
        assert_eq!(level, RiskLevel::Yellow);
    }

    #[test]
    fn legacy_update_delegates_to_update_signals() {
        let mut dashboard = ParadoxRiskDashboard::new(None, None);
        dashboard.update(2.0, 0.1, 80);
        let report = dashboard.generate_report();
        assert_eq!(report.current_risk_level, RiskLevel::Yellow);
        assert_eq!(report.current_ratio, 2.0);
        assert_eq!(report.current_health_score, 80);
    }

    #[test]
    fn legacy_alert_json_deserializes_with_default_signal_fields() {
        let legacy = serde_json::json!({
            "severity": "Warning",
            "trigger_signals": ["ratio=2.00>1.5"],
            "timestamp": 1_700_000_000_000u64,
            "risk_level": "Yellow"
        });
        let alert: ParadoxRiskAlert =
            serde_json::from_value(legacy).expect("缺少新增字段的旧版告警 JSON 应可反序列化");
        assert_eq!(alert.severity, AlertSeverity::Warning);
        assert_eq!(alert.trigger_signals, vec!["ratio=2.00>1.5".to_string()]);
        assert_eq!(alert.timestamp, 1_700_000_000_000);
        assert_eq!(alert.risk_level, RiskLevel::Yellow);
        assert_eq!(alert.signal_kind, None);
        assert_eq!(alert.triggered_value, 0.0);
        assert_eq!(alert.threshold, 0.0);
    }

    #[test]
    fn update_signals_handles_non_finite_ratio_and_veto_rate() {
        // +INFINITY ratio（零推理增益）保留并越阈 → Yellow，triggered_value = INFINITY
        let mut inf_ratio = ParadoxRiskDashboard::new(None, None);
        let level = inf_ratio.update_signals(ParadoxSignals {
            coordination_ratio: Some(f64::INFINITY),
            veto_anomaly_rate: 0.0,
            health_score: 80,
        });
        assert_eq!(level, RiskLevel::Yellow);
        let alert = inf_ratio
            .alert_history
            .last()
            .expect("应记录 ratio 越阈告警");
        assert_eq!(
            alert.signal_kind,
            Some(ParadoxSignalKind::CoordinationRatio)
        );
        assert_eq!(alert.triggered_value, f64::INFINITY);
        assert_eq!(alert.threshold, RATIO_THRESHOLD);
        assert_eq!(inf_ratio.generate_report().current_ratio, f64::INFINITY);

        // NaN 与 -INFINITY ratio 被过滤为 None → Green，不构造虚假比率
        for bad_ratio in [f64::NAN, f64::NEG_INFINITY] {
            let mut dashboard = ParadoxRiskDashboard::new(None, None);
            let level = dashboard.update_signals(ParadoxSignals {
                coordination_ratio: Some(bad_ratio),
                veto_anomaly_rate: 0.0,
                health_score: 80,
            });
            assert_eq!(level, RiskLevel::Green);
            assert_eq!(dashboard.last_signals.coordination_ratio, None);
            assert_eq!(dashboard.generate_report().current_ratio, 0.0);
        }

        // +INFINITY 否决率钳位到 1.0 → Yellow；NaN 与 -INFINITY 归零 → Green
        let mut inf_veto = ParadoxRiskDashboard::new(None, None);
        let level = inf_veto.update_signals(ParadoxSignals {
            coordination_ratio: Some(0.5),
            veto_anomaly_rate: f32::INFINITY,
            health_score: 80,
        });
        assert_eq!(level, RiskLevel::Yellow);
        let alert = inf_veto.alert_history.last().expect("应记录否决率越阈告警");
        assert_eq!(alert.signal_kind, Some(ParadoxSignalKind::VetoAnomalyRate));
        assert_eq!(alert.triggered_value, 1.0);
        assert_eq!(alert.threshold, f64::from(VETO_ANOMALY_RATE_THRESHOLD));

        for bad_veto in [f32::NAN, f32::NEG_INFINITY, -0.5] {
            let mut dashboard = ParadoxRiskDashboard::new(None, None);
            let level = dashboard.update_signals(ParadoxSignals {
                coordination_ratio: Some(0.5),
                veto_anomaly_rate: bad_veto,
                health_score: 80,
            });
            assert_eq!(level, RiskLevel::Green);
            assert_eq!(dashboard.generate_report().current_veto_anomaly_rate, 0.0);
        }
    }
}
