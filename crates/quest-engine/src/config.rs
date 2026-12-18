//! Quest Engine 配置类型 — 任务分解与检查点策略参数
//!
//! 对应架构层:L9 Quest
//!
//! # 设计决策(WHY)
//! - `max_tasks_per_quest`:防止分解器生成过细任务图导致调度开销激增
//!   (架构红线:单 Quest 任务数 ≤ 16,与 GQEP 批处理窗口对齐)
//! - `checkpoint_interval`:每 N 个 Task 完成触发检查点,平衡持久化开销
//!   与恢复成本;过小则 IO 频繁,过大则崩溃后重做工作多

use serde::{Deserialize, Serialize};

use crate::decompose::DependencyMode;
/// 任务图生成模式（Phase 5 / ADR-231）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DagMode {
    /// 规则分解器旧行为：句子间线性依赖链（默认，向后兼容）。
    #[default]
    Linear,
    /// 句子间无依赖：多根 DAG，允许 QuestExecutor 并行执行。
    MultiRoot,
}

/// Quest Engine 配置 — 控制任务分解上限与检查点频率
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestConfig {
    /// 单个 Quest 允许的最大任务数(默认 16)
    ///
    /// WHY:超过此值的分解会被截断,防止恶意或异常输入导致任务爆炸
    pub max_tasks_per_quest: u32,

    /// 检查点触发间隔:每 N 个 Task 完成保存一次检查点(默认 3)
    ///
    /// WHY:0 表示禁用自动检查点;Week 2 阶段仅配置,实际持久化在后续阶段实现
    pub checkpoint_interval: u32,

    /// 依赖推断模式(WP-E 方案 C 用户裁决,默认 Linear = 历史行为)
    ///
    /// WHY serde default:旧配置文件(无此字段)反序列化时回填 Linear,
    /// 存量配置零兼容性问题;Linear 路径与旧硬编码逐字节等价,
    /// 由 `decompose::tests::linear_matches_legacy` 锁定。
    #[serde(default)]
    pub dependency_mode: DependencyMode,

    /// 自动检查点后台化(WP-C2/ADR-286,默认 true = 后台 spawn 保存)
    ///
    /// WHY 默认 true:`update_task_status` 的内联 `save_checkpoint().await`
    /// 把 ~4ms 磁盘固定开销串进任务状态更新关键路径(实测 save(100 任务)
    /// ≈4.0ms,瓶颈为磁盘 ~3.7ms);后台化后该税移出关键路径。durability
    /// 语义变化(返回 ≠ 已落盘,崩溃窗口扩大至后台保存完成前)由两点兜底:
    /// ① quest 终态转换前的最后一次检查点**恒同步**(关键转换不丢失);
    /// ② interval 语义本就不要求逐步持久化(默认每 3 个任务才存一次)。
    /// 回滚:置 `false` 恢复内联 await(历史行为)。
    /// WHY 无去抖:interval 触发频率低(每 N 个完成 1 次),后台化已消除
    /// 关键路径税,去抖的 per-quest 状态与竞态复杂度不划算(ADR-286 登记)。
    #[serde(default)]
    pub checkpoint_async: bool,
    /// 任务图生成模式（默认 Linear；MultiRoot 需显式 opt-in）。
    #[serde(default)]
    pub dag_mode: DagMode,

    /// 是否按句切分自动分解任务（默认 true；false 时整个意图生成单任务）
    #[serde(default = "default_auto_decompose")]
    pub auto_decompose: bool,
}

fn default_auto_decompose() -> bool {
    true
}

impl Default for QuestConfig {
    fn default() -> Self {
        Self {
            max_tasks_per_quest: 16,
            checkpoint_interval: 3,
            dependency_mode: DependencyMode::default(),
            checkpoint_async: true,
            dag_mode: DagMode::Linear,
            auto_decompose: true,
        }
    }
}

impl QuestConfig {
    /// 创建自定义配置（`dag_mode = Linear`，保持旧签名语义）。
    pub fn new(max_tasks_per_quest: u32, checkpoint_interval: u32) -> Self {
        Self {
            max_tasks_per_quest,
            checkpoint_interval,
            dependency_mode: DependencyMode::default(),
            checkpoint_async: true,
            dag_mode: DagMode::Linear,
            auto_decompose: true,
        }
    }

    /// 校验配置；非法值由 `try_with_*` 显式返回 `InvalidConfig`。
    pub fn validate(&self) -> Result<(), crate::error::QuestError> {
        if self.max_tasks_per_quest == 0 || self.max_tasks_per_quest > 64 {
            return Err(crate::error::QuestError::InvalidConfig(format!(
                "max_tasks_per_quest must be in 1..=64, got {}",
                self.max_tasks_per_quest
            )));
        }
        Ok(())
    }

    /// 归一化旧调用路径：非法上限钳到合法范围，避免旧构造器 panic/爆炸。
    pub fn normalized(mut self) -> Self {
        if self.max_tasks_per_quest == 0 {
            self.max_tasks_per_quest = 1;
        } else if self.max_tasks_per_quest > 64 {
            self.max_tasks_per_quest = 64;
        }
        self
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let cfg = QuestConfig::default();
        assert_eq!(cfg.max_tasks_per_quest, 16);
        assert_eq!(cfg.checkpoint_interval, 3);
    }

    #[test]
    fn test_custom_config() {
        let cfg = QuestConfig::new(8, 1);
        assert_eq!(cfg.max_tasks_per_quest, 8);
        assert_eq!(cfg.checkpoint_interval, 1);
    }

    #[test]
    fn test_config_serde_roundtrip() {
        let cfg = QuestConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let de: QuestConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(de.max_tasks_per_quest, cfg.max_tasks_per_quest);
        assert_eq!(de.checkpoint_interval, cfg.checkpoint_interval);
        assert_eq!(de.dependency_mode, cfg.dependency_mode);
    }

    #[test]
    fn test_config_missing_dependency_mode_defaults_linear() {
        // WP-E 方案 C:旧配置文件无 dependency_mode 字段,必须回填 Linear
        // (存量配置零兼容性问题——默认配置下行为零变化的配置面保证)
        let json = r#"{"max_tasks_per_quest":16,"checkpoint_interval":3}"#;
        let de: QuestConfig = serde_json::from_str(json).unwrap();
        assert_eq!(de.dependency_mode, DependencyMode::Linear);
        assert_eq!(de.max_tasks_per_quest, 16);
        assert_eq!(de.checkpoint_interval, 3);
    }
}
