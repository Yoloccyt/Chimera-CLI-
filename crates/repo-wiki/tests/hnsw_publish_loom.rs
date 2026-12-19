//! loom 扩展模型检验 —— 发布协议（epoch / built / index）三变量交错的**扩展维度**。
//!
//! # 为什么需要本文件（既有模型漏了什么）
//! 既有模型在 `src/store/hnsw.rs` 的 `#[cfg(all(test, loom))] mod loom_publish`
//! （两条用例，本文件**一行未改**）只枚举了：
//! ① **单发布者 + 读者**（读者按「built → epoch → index」读序观察）；② **单写者
//! 推进 epoch + 单发布者**（只有终态断言、无读者）。
//! 由此可机械推出四条未覆盖面，本文件逐条补齐：
//!
//! | # | 既有模型漏掉的交错维度 | 后果 |
//! |---|---|---|
//! | L1 | **并发重建者**（两个发布者）从未出现 ⇒ 协议第 ② 步「版本单调比较」在既有模型里**恒不可达**（两个用例的 `built` 起始都是 `usize::MAX` 且只有唯一发布者 ⇒ `current > build_epoch` 永假） | 红线「旧图不得覆盖新状态」未被任何模型覆盖 |
//! | L2 | **写者 + 发布者 + 读者**三方同框从未出现（① 无写者、② 无读者） | 「epoch 前移 × 读者判鲜」的组合窗口未枚举 |
//! | L3 | 读者只按**快路径读序**（`built → epoch → index`）观察；生产慢路径（`ensure_hnsw_index_inner` 持锁复检）读序是 **`epoch → built → index`**，从未建模 | 第二种生产读序下的判鲜正确性未证 |
//! | L4 | 读者断言写成 `index == Some(built)`，这只在**单发布者**下成立；双发布者下读者先读 `built`、后读 `index` 完全可能合法地看到「索引已换新、版本槽尚未推进」 | 真正可移植的不变量是 `index ≥ built`（INV-A′），`==` 在多发布者下是**假红** |
//!
//! 另补一条既有模型没有的**单调性**断言：`built` 只增不减（读者两次读不回落）。
//!
//! # 被建模的是生产同一段代码（ADR-226 D1）
//! 本文件调用 `repo_wiki::store::loom_api::publish_protocol` —— 即生产
//! `store/hnsw.rs` 里那一个泛型函数，经 `#[cfg(loom)]` 门控的受控出口再导出，
//! **不是**协议副本。loom 原语经**本地 newtype**（`LoomCounter` / `LoomSlot`）
//! 接入：孤儿规则禁止本 crate 给 loom 的类型实现 repo-wiki 的 trait，故包一层
//! 本地类型（`impl 外部 trait for 本地类型` 合法），协议本体零改动。
//!
//! # 覆盖边界与未覆盖项（**不得当作全空间穷尽**）
//! - 交错预算：三条正向用例经 [`model_with_budget`] 显式设 `max_branches`
//!   （loom 默认 1000）与 `preemption_bound`（见各用例 doc）；负向自证用例用
//!   `loom::model` 默认预算（2 线程小模型）。本文件**不声称**穷尽生产交错空间：
//!   被建模的只有「纯同步发布协议临界区 + 原子三变量 + 一把 RwLock」。
//! - **取消哨兵不建模**：`cancel_flag` 由 `rebuild_hnsw_index` 的 `spawn_blocking`
//!   闭包在**进入发布协议之前**检查，`publish_protocol` 无取消入参；建模它要么
//!   改生产签名（生产语义变更）、要么在测试侧重写闸门（协议副本）。取消面由
//!   `tests/hnsw_rebuild_invariants.rs` 用例 3 与 `tests/hnsw_publish_atomicity.rs`
//!   在真实 tokio + SQLite 上覆盖。
//! - **重建失败回滚不建模**：协议内 `slot.swap` 与 `built.store` 均**不可失败**，
//!   故不存在「built 已置位、换索引失败」的中间态，也就没有回滚路径可建模；
//!   「不发布半成品图」由协议内的**顺序**（先换索引、后推进版本）保证，本文件以
//!   INV-B（`built` 前进 ⇒ 索引非空）断言该顺序。
//! - **写锁中毒不建模**：loom 的 `RwLock` 不会中毒；生产 `publish_hnsw` 在**进入
//!   协议之前**就把中毒转成 `Err(WikiError::VectorIndexError)`，不触碰任何状态。
//! - **`rebuild_hnsw_index` 的快照 / `spawn_blocking` / 计算桥路由不建模**（异步面，
//!   ADR-226 §2② 的工具-属性错配）；本文件只建模纯同步的发布协议临界区。
//! - **epoch 步进只建模一次前移**（1 → 2）；生产是任意次 `fetch_add`，模型未枚举
//!   三次以上连续写风暴。
//!
//! # 负向自证（两条，均为**测试侧故意违规序列**，不是生产协议）
//! - `version_advanced_before_index_swap_is_detected_by_the_reader_invariant`：
//!   复现历史 D4 缺陷形态（先推进版本槽、再换索引）⇒ 读者侧断言必须响。
//! - `unguarded_publishers_let_an_older_graph_win`：两个发布者**跳过闸门**无条件
//!   换索引 ⇒ 「旧图不得覆盖新状态」的终态断言必须响。
//!   两者证明本文件的断言有鉴别力（若生产协议回退到这些形态，模型会红）。

#![cfg(loom)]
#![forbid(unsafe_code)]
// test/bench 惯用法；E-5 的 unwrap/expect 目标面是生产代码（同仓其他 tests 同口径）。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use loom::sync::atomic::{AtomicUsize, Ordering};
use loom::sync::{Arc, RwLock};
use loom::thread;

use repo_wiki::store::loom_api::{publish_protocol, PublishCounter, PublishSlot};

/// 「从未构建」哨兵 —— 与生产 `hnsw_built_epoch` 的 `usize::MAX` 同款。
const NEVER_BUILT: usize = usize::MAX;

/// 模型侧版本计数器 —— loom 原语的**本地** newtype。
///
/// WHY newtype：孤儿规则禁止集成测试 crate 给 `loom::sync::atomic::AtomicUsize`
/// （外部类型）实现 `repo_wiki` 的 `PublishCounter`（外部 trait）；本地类型合法，
/// 且被建模的仍是生产同一段 `publish_protocol`（ADR-226 D1）。
struct LoomCounter(AtomicUsize);

impl PublishCounter for LoomCounter {
    fn load_acquire(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    fn store_release(&self, value: usize) {
        self.0.store(value, Ordering::Release);
    }
}

/// 模型侧索引槽 —— 槽内承载物 = 索引版本号（生产是 `Arc<HnswStore>`）。
struct LoomSlot<'a>(loom::sync::RwLockWriteGuard<'a, Option<usize>>);

impl PublishSlot for LoomSlot<'_> {
    type Item = usize;

    fn swap(&mut self, new: Self::Item) -> Option<Self::Item> {
        (*self.0).replace(new)
    }
}

/// 读者侧不变量判定 —— 返回 `Some(违规描述)` 即模型必须报错。
///
/// - **INV-B**：`built` 已前进 ⇒ 索引槽必已就位（`built != MAX ⇒ index.is_some()`）。
/// - **INV-A′**：索引版本**不旧于**已发布版本（`index ≥ built`）。既有模型断言的是
///   `index == built`，那只在单发布者下成立；多发布者下读者「先读 `built`、后读
///   `index`」可以合法地看到「索引已换新、版本槽尚未推进」，故可移植的不变量是
///   `≥`（更强的 `==` 会制造假红，而不是更强的保证）。
fn reader_violation(observed_built: usize, observed_index: Option<usize>) -> Option<String> {
    if observed_built == NEVER_BUILT {
        // 从未发布过 ⇒ 索引槽可以为空；此时生产判鲜条件必然不成立。
        return None;
    }
    match observed_index {
        None => Some(format!(
            "INV-B 违反：built({observed_built}) 已前进但索引槽为空 ⇒ 读者判鲜后会拿到陈旧图"
        )),
        Some(version) if version < observed_built => Some(format!(
            "INV-A′ 违反：索引版本 {version} 旧于已发布版本 {observed_built} ⇒ 旧图覆盖新状态"
        )),
        _ => None,
    }
}

/// 生产**快路径**判鲜（`ensure_hnsw_index_inner` 的 `is_fresh`）在模型里的等价断言：
/// 观察到的 `built == epoch` 且非哨兵 ⇒ 索引槽必须已就位。
fn assert_fresh_implies_index_ready(
    observed_built: usize,
    observed_epoch: usize,
    index: Option<usize>,
) {
    if observed_built != NEVER_BUILT && observed_built == observed_epoch {
        assert!(
            index.is_some(),
            "判鲜条件成立（built == epoch == {observed_built}）时索引槽必须已就位"
        );
    }
}

/// 受控预算的模型入口 —— 显式 `max_branches` + 可选 `preemption_bound`。
///
/// **覆盖边界**：`preemption_bound = Some(n)` 时只枚举抢占次数 `≤ n` 的交错，
/// `None` 时不设抢占上界（仍受 `max_branches` 约束）。两者都不是生产全空间。
fn model_with_budget<F>(max_branches: usize, preemptions: Option<usize>, f: F)
where
    F: Fn() + Sync + Send + 'static,
{
    let mut builder = loom::model::Builder::new();
    builder.max_branches = max_branches;
    builder.preemption_bound = preemptions;
    builder.check(f);
}

/// L2 + L4：写者推进 epoch + 发布者 + 读者三方同框。
///
/// 读者按生产**快路径**读序（`built → epoch → index`）观察，断言判鲜 ⇒ 索引就位、
/// INV-B / INV-A′；终态断言「`built` 与索引槽一致，且被丢弃的发布不留半成品」。
#[test]
fn epoch_writer_publisher_and_reader_never_expose_a_half_published_index() {
    model_with_budget(1_000, Some(3), || {
        let epoch = Arc::new(LoomCounter(AtomicUsize::new(1)));
        let built = Arc::new(LoomCounter(AtomicUsize::new(NEVER_BUILT)));
        let index = Arc::new(RwLock::new(None::<usize>));

        // 写者：提交后路径把数据版本前移（生产 `apply_effect` 的 `fetch_add`）。
        let writer = {
            let epoch = Arc::clone(&epoch);
            thread::spawn(move || {
                epoch.0.fetch_add(1, Ordering::Release);
            })
        };

        // 发布者：持写锁走生产协议，发布版本 1 的索引。
        let publisher = {
            let built = Arc::clone(&built);
            let epoch = Arc::clone(&epoch);
            let index = Arc::clone(&index);
            thread::spawn(move || {
                let guard = index.write().expect("索引槽写锁");
                let mut slot = LoomSlot(guard);
                publish_protocol(&mut slot, &*built, &*epoch, 1usize, 1)
            })
        };

        // 读者（快路径读序）。
        let observed_built = built.load_acquire();
        let observed_epoch = epoch.load_acquire();
        let observed_index = *index.read().expect("索引槽读锁");
        assert_fresh_implies_index_ready(observed_built, observed_epoch, observed_index);
        if let Some(message) = reader_violation(observed_built, observed_index) {
            panic!("{message}");
        }

        writer.join().expect("写者线程");
        let published = publisher.join().expect("发布者线程");

        let final_built = built.load_acquire();
        let final_index = *index.read().expect("索引槽读锁");
        match final_built {
            NEVER_BUILT => {
                assert!(!published, "协议返回 true 时 built 不可能仍是哨兵");
                assert_eq!(final_index, None, "被丢弃的发布不得留下半成品索引槽内容");
            }
            1 => {
                assert!(published, "built 前进到 1 时协议必须返回 true");
                assert_eq!(final_index, Some(1), "终态索引版本必须与 built 一致");
            }
            other => panic!("built 只能是哨兵或 1，实测 {other}"),
        }
    });
}

/// L1 + L4：两个并发重建者（旧快照 vs 新快照）+ 写者推进 epoch + 读者。
///
/// 证的是红线「**旧图不得覆盖新状态**」：新快照一旦发布，旧快照的发布者
/// （`build_epoch = 1`）必须被丢弃，终态必须停在版本 2；同时 `built` 单调不减。
#[test]
fn stale_snapshot_never_overwrites_a_newer_published_index() {
    model_with_budget(1_000, Some(3), || {
        let epoch = Arc::new(LoomCounter(AtomicUsize::new(1)));
        let built = Arc::new(LoomCounter(AtomicUsize::new(NEVER_BUILT)));
        let index = Arc::new(RwLock::new(None::<usize>));

        let writer = {
            let epoch = Arc::clone(&epoch);
            thread::spawn(move || {
                epoch.0.fetch_add(1, Ordering::Release);
            })
        };

        // 旧快照重建者：基于 epoch 1 的快照。
        let old_publisher = {
            let built = Arc::clone(&built);
            let epoch = Arc::clone(&epoch);
            let index = Arc::clone(&index);
            thread::spawn(move || {
                let guard = index.write().expect("索引槽写锁");
                let mut slot = LoomSlot(guard);
                publish_protocol(&mut slot, &*built, &*epoch, 1usize, 1)
            })
        };

        // 新快照重建者：基于 epoch 2 的快照。
        let new_publisher = {
            let built = Arc::clone(&built);
            let epoch = Arc::clone(&epoch);
            let index = Arc::clone(&index);
            thread::spawn(move || {
                let guard = index.write().expect("索引槽写锁");
                let mut slot = LoomSlot(guard);
                publish_protocol(&mut slot, &*built, &*epoch, 2usize, 2)
            })
        };

        // 读者：两次读版本槽断言单调不减，再读索引槽断言 INV-B / INV-A′。
        let first_built = built.load_acquire();
        let second_built = built.load_acquire();
        assert!(
            second_built >= first_built,
            "built 必须单调不减：先读到 {first_built}，后读到 {second_built}"
        );
        let observed_epoch = epoch.load_acquire();
        let observed_index = *index.read().expect("索引槽读锁");
        assert_fresh_implies_index_ready(second_built, observed_epoch, observed_index);
        if let Some(message) = reader_violation(second_built, observed_index) {
            panic!("{message}");
        }

        writer.join().expect("写者线程");
        let old_published = old_publisher.join().expect("旧快照发布者线程");
        let new_published = new_publisher.join().expect("新快照发布者线程");

        let final_built = built.load_acquire();
        let final_index = *index.read().expect("索引槽读锁");
        match final_built {
            NEVER_BUILT => {
                assert!(
                    !old_published && !new_published,
                    "built 仍是哨兵时不得有成功发布"
                );
                assert_eq!(final_index, None, "无成功发布时索引槽必须为空");
            }
            version => assert_eq!(
                final_index,
                Some(version),
                "终态索引版本必须与 built 一致（不发布半成品图）"
            ),
        }
        if new_published {
            assert_eq!(
                final_built, 2,
                "旧图覆盖新状态：新快照已发布（built 已是 2）后，旧快照发布者把它回退了"
            );
            assert_eq!(final_index, Some(2), "旧图覆盖新状态：索引槽被旧快照顶替");
        }
        if old_published && new_published {
            assert_eq!(final_built, 2, "两次发布都成功时发布序必须是旧 → 新");
        }
    });
}

/// L3：读者按生产**慢路径读序**（`epoch → built → index`）观察。
///
/// `ensure_hnsw_index_inner` 持单飞锁后的复检读序是「先读 epoch、再读 built、
/// 再读索引槽」，与快路径相反，既有模型从未枚举该读序。
#[test]
fn epoch_first_read_order_never_judges_fresh_on_a_stale_index() {
    model_with_budget(1_000, Some(3), || {
        let epoch = Arc::new(LoomCounter(AtomicUsize::new(1)));
        let built = Arc::new(LoomCounter(AtomicUsize::new(NEVER_BUILT)));
        let index = Arc::new(RwLock::new(None::<usize>));

        let writer = {
            let epoch = Arc::clone(&epoch);
            thread::spawn(move || {
                epoch.0.fetch_add(1, Ordering::Release);
            })
        };

        let publisher = {
            let built = Arc::clone(&built);
            let epoch = Arc::clone(&epoch);
            let index = Arc::clone(&index);
            thread::spawn(move || {
                let guard = index.write().expect("索引槽写锁");
                let mut slot = LoomSlot(guard);
                publish_protocol(&mut slot, &*built, &*epoch, 1usize, 1)
            })
        };

        // 慢路径读序：epoch → built → index。
        let observed_epoch = epoch.load_acquire();
        let observed_built = built.load_acquire();
        let observed_index = *index.read().expect("索引槽读锁");
        assert_fresh_implies_index_ready(observed_built, observed_epoch, observed_index);
        if let Some(message) = reader_violation(observed_built, observed_index) {
            panic!("{message}");
        }

        writer.join().expect("写者线程");
        publisher.join().expect("发布者线程");
    });
}

/// 负向自证 ①：历史 D4 缺陷形态（**先推进版本槽、再换索引**）必须被读者断言抓到。
///
/// 本用例的发布者是**测试侧故意违规序列**（裸 loom 原语，不调用生产协议），
/// 只用于证明 [`reader_violation`] 有鉴别力；生产协议的正向覆盖由上面三条用例承担。
#[test]
#[should_panic(expected = "INV-B 违反")]
fn version_advanced_before_index_swap_is_detected_by_the_reader_invariant() {
    loom::model(|| {
        let built = Arc::new(LoomCounter(AtomicUsize::new(NEVER_BUILT)));
        let index = Arc::new(RwLock::new(None::<usize>));

        let broken = {
            let built = Arc::clone(&built);
            let index = Arc::clone(&index);
            thread::spawn(move || {
                // 违规：先推进版本槽，且两步之间不持锁（读者可插进来）。
                built.0.store(1, Ordering::Release);
                let mut guard = index.write().expect("索引槽写锁");
                *guard = Some(1);
            })
        };

        // 只用 INV-B / INV-A′ 判定：违规序列必然让「版本已前进、索引槽仍空」被观察到。
        let observed_built = built.load_acquire();
        let observed_index = *index.read().expect("索引槽读锁");
        if let Some(message) = reader_violation(observed_built, observed_index) {
            panic!("{message}");
        }

        broken.join().expect("违规发布者线程");
    });
}

/// 负向自证 ②：两个发布者**跳过闸门**无条件换索引 ⇒ 旧图可以覆盖新状态，
/// 「旧图不得覆盖新状态」的终态断言必须响。
///
/// 同样只使用测试侧违规序列（裸 loom 原语），不调用生产协议。
#[test]
#[should_panic(expected = "旧图覆盖新状态")]
fn unguarded_publishers_let_an_older_graph_win() {
    loom::model(|| {
        let built = Arc::new(LoomCounter(AtomicUsize::new(NEVER_BUILT)));
        let index = Arc::new(RwLock::new(None::<usize>));

        // 违规发布者：无 epoch 复检、无版本单调比较，直接换索引并推进版本。
        fn publish_unguarded(
            built: &Arc<LoomCounter>,
            index: &Arc<RwLock<Option<usize>>>,
            version: usize,
        ) -> bool {
            let mut guard = index.write().expect("索引槽写锁");
            *guard = Some(version);
            built.0.store(version, Ordering::Release);
            true
        }

        let old_publisher = {
            let built = Arc::clone(&built);
            let index = Arc::clone(&index);
            thread::spawn(move || publish_unguarded(&built, &index, 1))
        };
        let new_publisher = {
            let built = Arc::clone(&built);
            let index = Arc::clone(&index);
            thread::spawn(move || publish_unguarded(&built, &index, 2))
        };

        let _old_published = old_publisher.join().expect("旧快照发布者线程");
        let new_published = new_publisher.join().expect("新快照发布者线程");

        let final_built = built.load_acquire();
        let final_index = *index.read().expect("索引槽读锁");
        if new_published {
            assert_eq!(
                final_built, 2,
                "旧图覆盖新状态：新快照已发布（built 已是 2）后，旧快照发布者把它回退了"
            );
            assert_eq!(final_index, Some(2), "旧图覆盖新状态：索引槽被旧快照顶替");
        }
    });
}
