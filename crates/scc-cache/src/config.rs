//! SCC 配置 — 推测上下文缓存的容量参数
//!
//! 对应架构层:L3 Storage
//!
//! # 设计决策(WHY)
//! - **capacity 默认 256**:沿用原 CMT 热层容量档位（cmt-tiering 的 HotTier 已随
//!   ADR-328 W2-1 退场，此处仅保留容量取值本身），平衡命中率与内存占用。
//!   每条目约 1KB(content `Arc<str>`),256 条目约 256KB,可容纳当前活跃上下文集合
//!
//! # 退役字段（ADR-329 W-B,2026-11-21）
//! `prefetch_threshold` / `prefetch_enabled` 随预取学习面整删而退役——二者唯一
//! 消费者是已删除的 `AccessPatternLearner` 预取路径,配置面随之收敛为纯容量参数。

use serde::{Deserialize, Serialize};

/// SCC 引擎配置 — 容量参数
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SccConfig {
    /// 缓存容量上限(默认 256)
    ///
    /// WHY:256 条目平衡命中率与内存占用。超出时按 LRU 策略驱逐最久未访问条目,
    /// 但 Arc::strong_count > 1 的条目(被 Producer/Verifier 引用)不会被驱逐
    pub capacity: usize,
}

impl SccConfig {
    /// 创建默认配置
    pub fn new() -> Self {
        Self::default()
    }

    /// 设置缓存容量
    pub fn with_capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity;
        self
    }
}

impl Default for SccConfig {
    fn default() -> Self {
        Self { capacity: 256 }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = SccConfig::default();
        assert_eq!(config.capacity, 256);
    }

    #[test]
    fn test_builder_chain() {
        let config = SccConfig::new().with_capacity(128);
        assert_eq!(config.capacity, 128);
    }

    #[test]
    fn test_config_serialization_roundtrip() {
        let config = SccConfig::default();
        let json = serde_json::to_string(&config).unwrap();
        let decoded: SccConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(config, decoded);
    }
}
