//! CRATE-CONTRACT BEGIN
//! LAYER:    L3
//! ROLE:     推测上下文缓存 — 基于访问模式推测性预取的上下文缓存
//! BACKEND:  memory
//! PRODUCERS: 5 CacheAffinityApplied,CacheHit,CacheMiss,CachePrefetched,CacheStatsReported
//! CONSUMERS: 2 chimera-cli,mca-gateway
//! MATURITY: TRUE
//! CRATE-CONTRACT END
//! 推测上下文缓存 — 基于访问模式推测性预取的上下文缓存
//!
//! 对应架构层:L3 Storage
//! 对应创新点:SCC(Speculative Context Cache)
//!
//! # 核心职责
//! - 基于 DashMap 的并发安全上下文缓存(Draft/Verify 共享 `Arc<ContextEntry>`)
//! - 一阶马尔可夫链访问模式学习与推测性预取
//!   (预取返回 `(predicted, warmed)`:候选集 vs 实际预热成功集)
//! - LRU 驱逐策略(Arc 引用保护:strong_count > 1 时不驱逐)
//! - EventBus 集成:发布 CacheHit/CacheMiss/CachePrefetched/CacheStatsReported 事件
//!
//! # 架构红线
//! - 所有跨层通信走 EventBus(§2.2 依赖铁律)
//! - SCC(L3)→ GQEP(L6) 向上依赖禁止,预取逻辑在 SCC 内部完成
//! - 单函数 ≤ 200 行,禁止 unwrap()/expect() 在非测试代码
//! - 所有 async fn 满足 Send + 'static 约束
//!
//! # 快速示例
//! ```no_run
//! use scc_cache::{SccCache, SccConfig, ContextEntry, AccessPatternLearner, ContextId};
//! use event_bus::EventBus;
//! use std::sync::Arc;
//!
//! # async fn run() {
//! let bus = EventBus::new();
//! let cache = SccCache::new(SccConfig::default(), bus.clone());
//! let learner = Arc::new(AccessPatternLearner::new(bus, 0.6));
//!
//! // 插入上下文
//! cache.insert(ContextEntry::new("ctx-1", "content-1"));
//!
//! // Producer 与 Verifier 共享同一 Arc<ContextEntry>
//! let producer_entry = cache.get_or_prefetch(&ContextId::new("ctx-1")).unwrap();
//! let verifier_entry = cache.get_or_prefetch(&ContextId::new("ctx-1")).unwrap();
//! assert!(Arc::ptr_eq(&producer_entry, &verifier_entry));
//!
//! // 学习访问模式并预取
//! learner.record_access(&ContextId::new("ctx-1"), &ContextId::new("ctx-2"));
//! // (predicted, warmed) = (概率达阈值的候选集, 实际预取成功集)
//! let (predicted, warmed) = learner.prefetch(&ContextId::new("ctx-1"), &cache);
//! assert!(predicted.len() >= warmed.len(), "预热成功集必是候选集的子集");
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

// === 模块声明 ===
/// MCA A3 缓存亲和 — 显式 cache_control 断点规划 + 隐式会话粘性(ADR-065)
pub mod affinity;
pub mod cache;
pub mod config;
pub mod lru;
pub mod prefetch;
pub mod semantic_cache;
pub mod types;
pub mod vendor_profiles;

// === 关键类型重导出,简化外部导入 ===
pub use affinity::{
    CacheAffinityIntegration, CacheBreakpoint, CacheHitTracker, CachePrefix, PrefixKind,
    SessionAffinityTracker,
};
pub use cache::SccCache;
pub use config::SccConfig;
pub use prefetch::AccessPatternLearner;
pub use semantic_cache::{
    verify_context_ledger, CachedResponse, SemanticCacheError, SemanticEntry, SemanticResponseCache,
    CLV_DIMENSION,
};
pub use types::{AccessPattern, CacheStats, ContextEntry, ContextId};
pub use vendor_profiles::{
    should_enable_explicit_cache, vendor_profile, BreakpointStrategy, VendorCacheProfile,
};
// ADR-328 W2-3：WAL 面（SqliteWal / WalTrait / InMemoryWal / WalEntry / WalOperation，
// 1,105 行）整体退场——实测零生产消费者（`WalTrait` 跨 crate 引用 = 0；`SqliteWal` 的唯一
// 「引用」是 mca-gateway 的一处文档注释）。随其退场，`SccError` 的 4 个变体
// （CacheMiss / PrefetchFailed / PatternNotFound / WalError）**全部**零生产构造点
// ⇒ 旧错误类型整型退场（`src/error.rs` 一并退场）。
//
// ADR-328 W4-5：新增**活的**错误类型 `SemanticCacheError`（CLV 维度校验，
// 构造点在 `semantic_cache` 模块内，与唯一构造点同处）——它与 W2-3 退场的
// `SccError`（零构造点的死变体）性质不同，故不复用旧类型、也不复活
// `src/error.rs` 路径（其退场记录归 ADR 文档所有）。

/// 预导入模块 — 提供最常用类型
pub mod prelude {
    pub use crate::cache::SccCache;
    pub use crate::config::SccConfig;
    pub use crate::prefetch::AccessPatternLearner;
    pub use crate::types::{AccessPattern, CacheStats, ContextEntry, ContextId};
}
