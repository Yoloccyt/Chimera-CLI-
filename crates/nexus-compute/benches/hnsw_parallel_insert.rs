//! H6 量化对照 —— 逐条 `upsert` vs `insert_batch` vs `hnsw_rs::parallel_insert`
//!
//! 对应架构层：**L0-B 核心基础面**（nexus-compute）
//!
//! # WHY 落点在 nexus-compute 而非 repo-wiki
//! `repo-wiki` **不依赖** `hnsw_rs`（`crates/repo-wiki/Cargo.toml:53` 明写
//! 「HNSW 实现已随 A2 迁至 nexus-compute」）；`nexus-compute` 的 `[dependencies]`
//! 有 `hnsw_rs`（`Cargo.toml:13`）。把裸图臂放在 repo-wiki 需新增 dev-dep，
//! 违反「不新增依赖」⇒ 落点必须是本 crate。
//!
//! # 三臂设计（WHY 不是两臂）
//! `parallel_insert` 直接操作裸 `Hnsw`，**不经过 `HnswStore`** ⇒ 不含
//! `entries` / `id_to_dataid` 映射、墓碑与 `RwLock` 开销 ⇒ 与生产 `upsert`
//! 的对照**不等价**。故加 C 臂作参照，把「省掉映射/墓碑/锁」与
//! 「真正并行建图」两种收益拆开：
//!
//! | 臂 | 调用 | 语义 |
//! |---|---|---|
//! | **A** | `HnswStore::upsert` 逐条 | **生产现状**（`repo-wiki store/hnsw.rs:251` 逐条 `index.upsert(id, embedding, ())`） |
//! | **C** | `HnswStore::insert_batch` | 生产批量路径（`hnsw_store.rs:491-493`，单写锁内逐条 `upsert_locked`） |
//! | **B** | `hnsw_rs::Hnsw::parallel_insert` | 候选方案（裸图，**不含映射/墓碑/锁开销**） |
//!
//! # 裁决口径（硬阈值，禁止「视情况」）
//! `speedup_A_over_B = t_A / t_B` 是 **上界**（B 省掉了映射/墓碑/锁开销，
//! 故真实可得的加速比 ≤ 该值）。
//! - **`speedup_A_over_B < 1.5` ⇒ H6 否决，不立项**；
//! - **`speedup_A_over_B >= 1.5` ⇒ 立项**，且必须先解决
//!   `bridge/mod.rs:27-33` 已登记的「hnsw_rs 全局池例外」线程上限裁决
//!   （纪律④ 的唯一已知破口）。
//!
//! # 必读的三条声明
//! ① **B vs A 的加速比是上界，不是等价对照**：B 臂省掉了 `HnswStore` 的
//!    `entries` / `id_to_dataid` / 墓碑 / `RwLock` 四项开销，这些开销在生产
//!    `upsert` 路径里是**必须付**的；把 B 的耗时当成「换 parallel_insert 后
//!    生产可达耗时」会系统性高估收益。C 臂（同为 `HnswStore`，只换批量入口）
//!    才是与 A 等价的对照。
//! ② **`parallel_insert` 内部 `par_iter()` 走 rayon 全局池，不经 bridge 专用池**
//!    （`hnsw_rs-0.3.4/src/hnsw.rs:1212-1218` 的 `datas.par_iter().for_each(...)`）。
//!    这正是 `bridge/mod.rs:27-33` 已登记的纪律④ 破口——本桥的
//!    `pool.install`/`scope` **无法**把 hnsw_rs 内部的全局池调度排除或归并。
//!    故 B 臂的线程上限**不受** `CHIMERA_COMPUTE_THREADS` 约束，本 bench
//!    的 B 臂数字不得被当作「已合规于计算桥线程预算」的证据。
//! ③ 裁决口径是硬阈值（见上节），不看单次抖动。
//!
//! # 参数（与生产默认对齐）
//! DIR=512 / MAX_NB_CONNECTION=16 / MAX_LAYER=16 / EF_CONSTRUCTION=200 / EF_SEARCH=100；
//! 档位 10K 与 100K（`HnswConfig::default()` 的 `max_elements` = 10_000
//! 只是预分配提示、非硬限，见 `repo-wiki types.rs:136`）。
//!
//! # 为何 100K 档不进 criterion 统计面（根因，非「视情况」）
//! 实测 100K 档 A 臂单次迭代 **40~52 s**，远超 `measurement_time`。
//! criterion 0.5.1 在 `--quick` 下对「单次迭代 > `measurement_time`」的基准走
//! `routine.rs:97-105` 的「extremely long running benchmarks」退化早退分支，
//! 只返回 `elapsed = [t, t + 1e-6]` 这组**退化双样本**；其后的分布/绘图/基线
//! 对比统计在 `stats/univariate/sample.rs:31` 的
//! `Sample::new` 断言（`len > 1 && !NaN`）上 panic：
//! `assertion failed: slice.len() > 1 && slice.iter().all(|x| !x.is_nan())`。
//! 任何「让 criterion 在 100K 档拿到 ≥2 个**有效**样本」的方案都要 ≥2 分钟/臂
//! （三臂合计 ≥6 分钟，且 quick 模式必然再次退化），而单样本本身无统计意义。
//! 故：**criterion 只注册 10K 档三臂**（多样本统计面在此档可靠）；
//! **100K 档由本 bench 自身的单次计时采样 + 正确性自检 + 裁决打印交付**
//! —— 这正是「一次性裁决数据」所需的口径，与 10K 档末尾的单行采样同款。
//!
//! # 正确性自检
//! 三臂建完后都断言可检索非空（B 臂 `hnsw.search(&query, 10, EF_SEARCH)`；
//! A/C 臂 `store.top_k(&query, 10, "")`）——防止「跑得快但建错图」的假数据。

#![allow(clippy::unwrap_used, clippy::expect_used)] // bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use hnsw_rs::hnsw::Hnsw;
use hnsw_rs::prelude::DistCosine;
use nexus_compute::HnswStore;
use nexus_contracts::{VectorStore, VectorStoreExt};

/// 向量维度（与 `HnswStore` 默认 `DEFAULT_DIM` 对齐）
const DIR: usize = 512;
/// M 参数（`DEFAULT_MAX_NB_CONNECTION`）
const MAX_NB_CONNECTION: usize = 16;
/// 最大层级（`DEFAULT_MAX_LAYER`）
const MAX_LAYER: usize = 16;
/// 构建 ef（`DEFAULT_EF_CONSTRUCTION`）
const EF_CONSTRUCTION: usize = 200;
/// 检索 ef（显式固定，不走自适应档）
const EF_SEARCH: usize = 100;
/// 正确性自检的检索条数
const SELF_CHECK_K: usize = 10;

/// 进 criterion 统计面的档位（单次迭代秒级，quick 模式可拿到有效多样本）
const CRITERION_TIERS: [usize; 1] = [10_000];

/// 只做单次计时采样的档位（根因见文件头「为何 100K 档不进 criterion 统计面」）
const SINGLE_SHOT_TIERS: [usize; 1] = [100_000];

/// 确定性伪随机向量（与 `repo-wiki` 侧 bench 同款 `dim_vec` 口径）
fn dim_vec(seed: u64) -> Vec<f32> {
    (0..DIR)
        .map(|j| {
            let h = seed
                .wrapping_mul(7)
                .wrapping_add((j as u64).wrapping_mul(13))
                .wrapping_mul(31);
            (h % 100003) as f32 / 100003.0 + 0.001
        })
        .collect()
}

fn make_corpus(n: usize) -> Vec<Vec<f32>> {
    (0..n).map(|i| dim_vec(i as u64)).collect()
}

/// A 臂 —— 生产现状：逐条 `HnswStore::upsert`
fn build_arm_a(corpus: &[Vec<f32>]) -> HnswStore {
    let store = HnswStore::with_params(
        DIR,
        MAX_NB_CONNECTION,
        corpus.len().max(1),
        MAX_LAYER,
        EF_CONSTRUCTION,
        EF_SEARCH,
    );
    for (i, vector) in corpus.iter().enumerate() {
        store
            .upsert(&format!("e-{i}"), vector, ())
            .expect("A 臂 upsert");
    }
    store
}

/// C 臂 —— 生产批量路径：`HnswStore::insert_batch`（单写锁内逐条提交）
fn build_arm_c(corpus: &[Vec<f32>]) -> HnswStore {
    let store = HnswStore::with_params(
        DIR,
        MAX_NB_CONNECTION,
        corpus.len().max(1),
        MAX_LAYER,
        EF_CONSTRUCTION,
        EF_SEARCH,
    );
    let entries: Vec<(String, Vec<f32>, ())> = corpus
        .iter()
        .enumerate()
        .map(|(i, vector)| (format!("e-{i}"), vector.clone(), ()))
        .collect();
    store.insert_batch(entries).expect("C 臂 insert_batch");
    store
}

/// B 臂 —— 候选方案：裸 `hnsw_rs::Hnsw::parallel_insert`（无映射/墓碑/锁）
fn build_arm_b(corpus: &[Vec<f32>]) -> Hnsw<'static, f32, DistCosine> {
    let hnsw: Hnsw<'static, f32, DistCosine> = Hnsw::new(
        MAX_NB_CONNECTION,
        corpus.len().max(1),
        MAX_LAYER,
        EF_CONSTRUCTION,
        DistCosine,
    );
    let datas: Vec<(&Vec<f32>, usize)> = corpus.iter().enumerate().map(|(i, v)| (v, i)).collect();
    hnsw.parallel_insert(&datas);
    hnsw
}

fn time_it<F, T>(f: F) -> (Duration, T)
where
    F: FnOnce() -> T,
{
    let started = Instant::now();
    let value = f();
    (started.elapsed(), value)
}

/// 单次计时采样 + 正确性自检 + 硬阈值裁决（10K 与 100K 档共用）
///
/// WHY 逐臂建完即自检即 drop：三臂同时驻留会把 100K 档推到 ~3 份全量向量
/// （corpus + `HnswStore` 的 `entries` 映射 + `hnsw_rs` 图内点表），实测会撞
/// 内存上限；同仓 `mlc-engine` bench 有同款纪律（`benches/hnsw_tiered.rs:11-13`
/// 「每档先测对照实例并 drop，避免三份向量同时驻留把内存压爆」）。
fn sample_and_verdict(n: usize, corpus: &[Vec<f32>]) {
    let query = dim_vec(n as u64 + 7);

    let (t_a, hits_a) = {
        let (elapsed, store) = time_it(|| build_arm_a(corpus));
        let hits = store
            .top_k(&query, SELF_CHECK_K, "")
            .expect("A 臂自检检索");
        (elapsed, hits.len())
    };
    let (t_c, hits_c) = {
        let (elapsed, store) = time_it(|| build_arm_c(corpus));
        let hits = store
            .top_k(&query, SELF_CHECK_K, "")
            .expect("C 臂自检检索");
        (elapsed, hits.len())
    };
    let (t_b, hits_b) = {
        let (elapsed, hnsw) = time_it(|| build_arm_b(corpus));
        let hits = hnsw.search(&query, SELF_CHECK_K, EF_SEARCH);
        (elapsed, hits.len())
    };
    assert!(hits_a > 0, "A 臂建图后必须可检索非空");
    assert!(hits_c > 0, "C 臂建图后必须可检索非空");
    assert!(hits_b > 0, "B 臂建图后必须可检索非空");

    let speedup_a_over_b = t_a.as_secs_f64() / t_b.as_secs_f64();
    let speedup_c_over_b = t_c.as_secs_f64() / t_b.as_secs_f64();
    let speedup_a_over_c = t_a.as_secs_f64() / t_c.as_secs_f64();
    // 硬阈值裁决：< 1.5 否决 / >= 1.5 立项（禁止「视情况」）
    let verdict = if speedup_a_over_b >= 1.5 {
        "立项（须先裁决 bridge/mod.rs:27-33 的 hnsw_rs 全局池例外线程上限）"
    } else {
        "否决（H6 不立项）"
    };
    println!(
        "hnsw_parallel_insert/{n}: A={t_a:?} C={t_c:?} B={t_b:?}  \
         speedup_A_over_B={speedup_a_over_b:.3} speedup_C_over_B={speedup_c_over_b:.3} \
         speedup_A_over_C={speedup_a_over_c:.3}  self_check(A/C/B)={hits_a}/{hits_c}/{hits_b}  \
         裁决={verdict}  [dev-only 一次性裁决数据,无 SLO]"
    );
}

fn bench_parallel_insert(c: &mut Criterion) {
    let mut group = c.benchmark_group("hnsw_parallel_insert");
    group.sample_size(10);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(30));

    for &n in &CRITERION_TIERS {
        let corpus = make_corpus(n);

        // ---- A 臂：逐条 upsert（生产现状） ----
        group.bench_with_input(BenchmarkId::new("A_upsert_each", n), &n, |b, _n| {
            b.iter(|| {
                let store = build_arm_a(&corpus);
                criterion::black_box(store);
            });
        });

        // ---- C 臂：insert_batch（生产批量路径） ----
        group.bench_with_input(BenchmarkId::new("C_insert_batch", n), &n, |b, _n| {
            b.iter(|| {
                let store = build_arm_c(&corpus);
                criterion::black_box(store);
            });
        });

        // ---- B 臂：裸图 parallel_insert（候选方案） ----
        group.bench_with_input(BenchmarkId::new("B_parallel_insert", n), &n, |b, _n| {
            b.iter(|| {
                let hnsw = build_arm_b(&corpus);
                criterion::black_box(hnsw);
            });
        });

        sample_and_verdict(n, &corpus);
    }
    group.finish();

    // 100K 档：只做单次计时采样（根因见文件头），不进 criterion 统计面
    for &n in &SINGLE_SHOT_TIERS {
        let corpus = make_corpus(n);
        sample_and_verdict(n, &corpus);
    }
}

criterion_group!(benches, bench_parallel_insert);
criterion_main!(benches);
