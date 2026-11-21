//! SCC 推测上下文缓存属性测试 — 验证 LRU 驱逐与命中率不变量
//!
//! 对应 SubTask 29.6:为 scc-cache 补充 proptest
//!
//! # 验证的不变量
//! 1. LRU 驱逐后容量恒定:插入 N > capacity 个条目,len <= capacity
//! 2. 命中率 ∈ [0.0, 1.0]:stats().hit_rate 始终在单位区间
//! 3. access_count 非递减
//!
//! ADR-329 W-B（2026-11-21）:原不变量 3/4/6/7（predict_next/record_access
//! 学习器面）随预取学习面整面退场。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use event_bus::EventBus;
use proptest::prelude::*;
use scc_cache::{ContextEntry, ContextId, SccCache, SccConfig};

/// 生成 [1, 20] 范围的容量策略
///
/// WHY 下限 1:容量 0 会导致所有插入被驱逐,无法测试 LRU 行为
fn prop_capacity() -> impl Strategy<Value = usize> {
    1usize..=20
}

/// 生成 [1, 50] 范围的插入数量策略
fn prop_insert_count() -> impl Strategy<Value = usize> {
    1usize..=50
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// 不变量 1:LRU 驱逐后容量恒定
    ///
    /// 插入 N > capacity 个条目(无 Arc 持有),len <= capacity
    /// WHY 容量恒定:LRU 驱逐保证缓存不无限增长,避免内存爆炸
    /// (对应架构红线:1M Token 暴力加载)
    #[test]
    fn test_lru_eviction_capacity_constant(
        capacity in prop_capacity(),
        insert_count in prop_insert_count(),
    ) {
        let cache = SccCache::new(
            SccConfig::default().with_capacity(capacity),
            EventBus::new(),
        );

        // 插入 insert_count 个条目(不持有 Arc,允许驱逐)
        for i in 0..insert_count {
            cache.insert(ContextEntry::new(
                format!("ctx-{i}"),
                format!("content-{i}"),
            ));
        }

        // 核心不变量:len <= capacity(无 Arc 保护时)
        prop_assert!(
            cache.len() <= capacity,
            "缓存条目数 {} 超过容量 {} (insert_count={})",
            cache.len(),
            capacity,
            insert_count
        );

        // 驱逐数应为 max(0, insert_count - capacity)
        let expected_evictions = insert_count.saturating_sub(capacity);
        prop_assert_eq!(
            cache.evictions() as usize,
            expected_evictions,
            "驱逐数应为 insert_count - capacity"
        );
    }

    /// 不变量 2:命中率 ∈ [0.0, 1.0]
    ///
    /// 任意访问序列(命中 + 未命中),stats().hit_rate 始终在 [0, 1]
    /// WHY 命中率区间:命中率用于性能监控,超出 [0, 1] 会导致监控误判
    #[test]
    fn test_hit_rate_always_in_unit_interval(
        n_hits in 0u32..=50,
        n_misses in 0u32..=50,
    ) {
        let cache = SccCache::new(SccConfig::default(), EventBus::new());

        // 插入 n_hits 个条目
        for i in 0..n_hits {
            cache.insert(ContextEntry::new(
                format!("hit-{i}"),
                format!("content-{i}"),
            ));
        }

        // 访问已存在的条目(命中)
        for i in 0..n_hits {
            let _ = cache.get_or_prefetch(&ContextId::new(format!("hit-{i}")));
        }

        // 访问不存在的条目(未命中)
        for i in 0..n_misses {
            let _ = cache.get_or_prefetch(&ContextId::new(format!("miss-{i}")));
        }

        let stats = cache.stats();
        prop_assert!(
            stats.hit_rate.is_finite(),
            "命中率必须为有限值,实际: {}",
            stats.hit_rate
        );
        prop_assert!(
            (0.0..=1.0).contains(&stats.hit_rate),
            "命中率 {} 超出 [0, 1] (hits={}, misses={})",
            stats.hit_rate, n_hits, n_misses
        );
    }

    /// 不变量 3:access_count 非递减
    ///
    /// WHY 非递减:access_count 是累计计数器,只增不减,
    /// 递减会导致命中率计算错误
    #[test]
    fn test_access_count_non_decreasing(
        n_accesses in 1u32..=30,
    ) {
        let cache = SccCache::new(SccConfig::default(), EventBus::new());
        cache.insert(ContextEntry::new("ctx-1", "content"));

        let mut prev_count = cache.access_count();
        for i in 0..n_accesses {
            let _ = cache.get_or_prefetch(&ContextId::new(if i % 2 == 0 { "ctx-1" } else { "ctx-miss" }));
            let curr_count = cache.access_count();
            prop_assert!(
                curr_count >= prev_count,
                "access_count 递减: {} -> {} (i={})",
                prev_count, curr_count, i
            );
            prev_count = curr_count;
        }
    }
}
