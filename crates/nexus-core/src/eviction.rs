//! 淘汰策略单一真值源 — L1 核心基础面（ADR-328 D6）
//!
//! 对应架构层：**L1 Core**（L0-B 核心基础面，ADR-222）
//!
//! # WHY 落 L1 而不是 L3 内部
//!
//! `scc-cache`（L3）历史上并存**三套**淘汰判定：
//!
//! | 位置 | 实际策略 | 复杂度 | 问题 |
//! |---|---|---|---|
//! | `scc-cache/src/lru.rs::select_victim` | 逻辑时钟 LRU + `Arc` 引用保护 | O(n) 全表扫描 | 与 `cmt-tiering` 热层同款逻辑重复 |
//! | `scc-cache/src/semantic_cache.rs::insert` | **LFU**（按 `hit_count` 最小驱逐） | O(n) | 注释自称「LRU 近似」——**名实不符** |
//! | `scc-cache/src/prefetch.rs::LruPatternMap` | O(1) 双向链表 | O(1) | 是**访问模式索引**的有界 LRU，不是缓存条目淘汰 |
//!
//! 三处各自演化 ⇒ 同一语义两套实现、一套名实不符。本模块把「**谁该走**」的判定
//! 收敛为**唯一实现**，调用方只负责提供候选表与「被钉住」的判定。
//!
//! # 不变量（由本模块单测 + proptest 锁定）
//!
//! 1. `victim` 非空 ⇒ 该候选**不在** pinned 集合内；
//! 2. 候选非空但全部被 pin ⇒ `victim` 为 `None`（**软超限**，不是硬失败）；
//! 3. 候选表为空 ⇒ `victim` 为 `None`；
//! 4. **确定性**：同一候选表 + 同一 pinned 判定 ⇒ 同一决策（并列时按次级键定序，
//!    不依赖迭代序）；
//! 5. `scanned` 等于被考察的候选数（诊断口径）。
//!
//! # 零分配
//!
//! 候选表的键由**调用方**提供（泛型 `K`），本模块**不复制键**。WHY：L3 的精确缓存
//! 在高频插入路径上每次插入都要选一次受害者，若策略把键统一成 `String`，每个候选
//! 一次分配 = 256 次分配/次插入，纯浪费。泛型化是本模块与「策略收归单一真值源」
//! 这一决策**同等重要**的另一半。
//!
//! # 与 ADR-328 计划的接口差异（已登记）
//!
//! 计划 §3.2(1) 的字面签名是 `fn select(&self, candidates: &[(String, u64, u64)],
//! pinned: &dyn Fn(&str) -> bool)`（trait + `String` 键）。本实现改为
//! **泛型自由函数 + 泛型键**，原因如上（零分配）；**决策本身（单一真值源、三态语义、
//! 不变量锁定）逐字保留**。

use std::fmt::Debug;

/// 淘汰原因 —— 让调用方能区分「满了被淘汰」与「引用保护跳过」
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvictionReason {
    /// 容量满 + 逻辑时钟最小（最久未访问）者被淘汰
    LruOldest,
    /// 容量满 + 命中计数最低（热度最低）者被淘汰
    LowestHeat,
    /// 候选全部被钉住（外部仍持强引用）⇒ 本轮不淘汰，容量软超限
    PinnedByReference,
    /// 候选表为空 ⇒ 无事可做
    ///
    /// WHY 单列（计划 §3.2(1) 的三变体未覆盖空候选）：把「没有候选」读成
    /// 「全被钉住」会让诊断日志误导排障方向。
    NoCandidate,
}

/// 淘汰判定结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictionDecision<K> {
    /// 被选中的受害者键（`None` = 本轮不淘汰）
    pub victim: Option<K>,
    /// 决策原因
    pub reason: EvictionReason,
    /// 本轮考察的候选数（诊断用）
    pub scanned: usize,
}

/// 候选表项：`(键, 龄, 热度)`
///
/// - **龄** = 逻辑时钟值，越小越久未访问（墙钟精度不可靠，见 `scc-cache` 旧实现注）
/// - **热度** = 命中计数，越小越冷
pub type EvictionCandidate<K> = (K, u64, u64);

/// 通用选择核心 —— 在未被钉住的候选中按 `metric` 取最小者
///
/// `metric` 返回**可比较的二元组**：第一分量是主判据，第二分量是**并列时的定序键**。
/// 二元组仍并列时，按**候选表位置**定序（见下）⇒ 决策对同一候选表**完全确定**。
fn select_by<K, F, M>(
    candidates: &[EvictionCandidate<K>],
    pinned: &F,
    metric: M,
    reason: EvictionReason,
) -> EvictionDecision<K>
where
    K: Clone,
    F: Fn(&K) -> bool,
    M: Fn(&EvictionCandidate<K>) -> (u64, u64),
{
    let mut best: Option<((u64, u64), usize, K)> = None;
    let mut scanned = 0usize;
    for (index, candidate) in candidates.iter().enumerate() {
        scanned += 1;
        if pinned(&candidate.0) {
            continue;
        }
        let m = metric(candidate);
        match &best {
            None => best = Some((m, index, candidate.0.clone())),
            // 三级定序：主判据 → 次级判据 → 候选表位置。
            // WHY 需要位置兜底：调用方（L3 的 DashMap 扫描）给出的候选顺序本身不确定，
            // 若主/次判据并列而没有位置兜底，同一逻辑时钟值的多个候选会被随机选中
            // ⇒ 淘汰行为不可复现。
            Some((current, current_index, _)) if (m, index) < (*current, *current_index) => {
                best = Some((m, index, candidate.0.clone()));
            }
            _ => {}
        }
    }
    match best {
        Some((_, _, key)) => EvictionDecision {
            victim: Some(key),
            reason,
            scanned,
        },
        None => EvictionDecision {
            victim: None,
            reason: if candidates.is_empty() {
                EvictionReason::NoCandidate
            } else {
                EvictionReason::PinnedByReference
            },
            scanned,
        },
    }
}

/// 按**龄最小**（逻辑时钟 LRU）选择受害者
///
/// 主判据 = 龄（逻辑时钟值）升序；并列时按热度升序定序（冷者优先），保证确定性。
///
/// # 参数
/// - `candidates`：候选表 `(键, 龄, 热度)`
/// - `pinned`：判定某键是否**不可驱逐**（如外部仍持强引用）
///
/// # 返回
/// [`EvictionDecision`]；`victim` 为 `None` 表示本轮不淘汰（候选为空或全部被 pin）。
pub fn select_lru_oldest<K, F>(
    candidates: &[EvictionCandidate<K>],
    pinned: &F,
) -> EvictionDecision<K>
where
    K: Clone,
    F: Fn(&K) -> bool,
{
    select_by(
        candidates,
        pinned,
        |c| (c.1, c.2),
        EvictionReason::LruOldest,
    )
}

/// 按**热度最低**（LFU）选择受害者
///
/// 主判据 = 命中计数升序；并列时按龄升序定序（最久未访问者优先），保证确定性。
///
/// WHY 语义缓存用 LFU 而非 LRU：语义缓存的键是「精确键 + CLV 指纹」，命中与否
/// 由相似度阈值决定，热度比新鲜度更能代表其复用价值（该口径在
/// `scc-cache/src/semantic_cache.rs` 的原注释里被称作「LRU 近似」，与实际的
/// LFU 语义不符——本模块的命名把它讲准了）。
pub fn select_lowest_heat<K, F>(
    candidates: &[EvictionCandidate<K>],
    pinned: &F,
) -> EvictionDecision<K>
where
    K: Clone,
    F: Fn(&K) -> bool,
{
    select_by(
        candidates,
        pinned,
        |c| (c.2, c.1),
        EvictionReason::LowestHeat,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;

    fn no_pins<K>(_k: &K) -> bool {
        false
    }

    /// 候选表为空 ⇒ 无受害者，原因是 NoCandidate
    #[test]
    fn empty_candidates_yields_no_victim() {
        let empty: Vec<EvictionCandidate<&str>> = Vec::new();
        let d = select_lru_oldest(&empty, &no_pins);
        assert!(d.victim.is_none());
        assert_eq!(d.reason, EvictionReason::NoCandidate);
        assert_eq!(d.scanned, 0);
    }

    /// 全部候选被钉住 ⇒ 不淘汰（软超限），**不是**硬失败
    #[test]
    fn all_pinned_yields_no_victim() {
        let candidates: Vec<EvictionCandidate<&str>> = vec![("a", 0, 5), ("b", 1, 3)];
        let d = select_lru_oldest(&candidates, &|_k: &&str| true);
        assert!(d.victim.is_none());
        assert_eq!(d.reason, EvictionReason::PinnedByReference);
        assert_eq!(d.scanned, 2, "扫描数应等于候选数（诊断口径）");
    }

    /// 被钉住的候选即使最老也不会被选中
    #[test]
    fn pinned_candidate_is_never_selected() {
        let candidates: Vec<EvictionCandidate<&str>> = vec![("a", 0, 5), ("b", 1, 3)];
        let d = select_lru_oldest(&candidates, &|k: &&str| *k == "a");
        assert_eq!(d.victim, Some("b"));
        assert_eq!(d.reason, EvictionReason::LruOldest);
    }

    /// LRU 取龄最小者
    #[test]
    fn lru_picks_oldest() {
        let candidates: Vec<EvictionCandidate<&str>> = vec![("a", 5, 1), ("b", 1, 9), ("c", 3, 2)];
        let d = select_lru_oldest(&candidates, &no_pins);
        assert_eq!(d.victim, Some("b"));
    }

    /// LFU 取热度最低者
    #[test]
    fn lfu_picks_coldest() {
        let candidates: Vec<EvictionCandidate<&str>> = vec![("a", 5, 1), ("b", 1, 9), ("c", 3, 2)];
        let d = select_lowest_heat(&candidates, &no_pins);
        assert_eq!(d.victim, Some("a"));
        assert_eq!(d.reason, EvictionReason::LowestHeat);
    }

    /// 并列时按次级键定序 ⇒ 确定性（不依赖迭代序）
    #[test]
    fn tie_break_is_deterministic() {
        let candidates: Vec<EvictionCandidate<&str>> = vec![("a", 1, 5), ("b", 1, 2)];
        let d = select_lru_oldest(&candidates, &no_pins);
        assert_eq!(d.victim, Some("b"), "龄并列时热度低者优先");
        let d2 = select_lowest_heat(&candidates, &no_pins);
        assert_eq!(d2.victim, Some("b"), "热度并列时龄小者优先");
    }

    /// 泛型键不被复制成 String（零分配契约的编译期证据：调用方传 &str 即可）
    #[test]
    fn works_with_borrowed_keys() {
        let candidates: Vec<EvictionCandidate<&str>> = vec![("a", 9, 9)];
        let d = select_lru_oldest(&candidates, &no_pins);
        assert_eq!(d.victim, Some("a"));
    }

    use proptest::prelude::*;

    proptest! {
        /// 不变量 1+2+3：victim 非空 ⇒ 未被 pin；全 pin ⇒ None；空表 ⇒ None
        #[test]
        fn prop_victim_never_pinned_or_absent(
            n in 0usize..16,
            seed in any::<u64>()
        ) {
            // 确定性伪随机构造候选表（仓内 proptest 惯例：参数简单、构造在体内）
            let mut state = seed;
            let mut next = || {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                state >> 33
            };
            let mut candidates: Vec<EvictionCandidate<usize>> = Vec::with_capacity(n);
            let mut pins: Vec<bool> = Vec::with_capacity(n);
            for i in 0..n {
                let age = next() % 100;
                let heat = next() % 100;
                let pin = next() % 2 == 0;
                candidates.push((i, age, heat));
                pins.push(pin);
            }
            let d = select_lru_oldest(&candidates, &|k: &usize| pins[*k]);
            match &d.victim {
                Some(v) => {
                    prop_assert!(!pins[*v], "victim must not be pinned");
                    prop_assert_eq!(d.reason, EvictionReason::LruOldest);
                }
                None => {
                    prop_assert!(
                        n == 0 || pins.iter().filter(|p| **p).count() == n,
                        "no victim implies empty or fully-pinned candidate set"
                    );
                }
            }
            prop_assert_eq!(d.scanned, n);
        }

        /// 不变量 4：确定性 —— 同一候选表两次决策完全相同
        #[test]
        fn prop_decision_is_deterministic(
            n in 0usize..12,
            seed in any::<u64>()
        ) {
            let mut state = seed;
            let mut next = || {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                state >> 33
            };
            let candidates: Vec<EvictionCandidate<usize>> = (0..n)
                .map(|i| {
                    let age = next() % 50;
                    let heat = next() % 50;
                    (i, age, heat)
                })
                .collect();
            let d1 = select_lru_oldest(&candidates, &|_k: &usize| false);
            let d2 = select_lru_oldest(&candidates, &|_k: &usize| false);
            prop_assert_eq!(d1, d2);
        }
    }
}
