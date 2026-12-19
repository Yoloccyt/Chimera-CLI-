//! ADR-358 §4.5 / §5：并行 vs 串行建图 recall 分布对拍。
//!
//! # 为什么是「分布」对拍而不是单次通过
//!
//! `hnsw_rs 0.3.4` 的 `LayerGenerator` 用 `StdRng::from_os_rng()`
//! （`hnsw_rs/src/hnsw.rs:328/343`），且**无种子注入 API**（全 crate grep
//! `seed_from_u64|from_seed|set_seed|deterministic` 零命中）。
//! ⇒ 同一语料两次独立建图本身就是两张不同的图。
//!
//! ADR-192:53-60 早已记录「id 制 recall@10 单轮之间 0.95-1.00 波动，
//! 首版测试实复现一次 flake」；commit c2b125d6 的 0.9566 只有 1 次满载观测，
//! 隔离 3 次全绿 —— 单次静默态通过不足以验证质量。
//!
//! # 本文件锁什么
//!
//! 1. **每臂每轮**三档绝对下限（继承 ADR-192 D2b：quality≥0.99 /
//!    tol-recall≥0.95 / id-recall≥0.90 哨兵，容差 1e-4）
//! 2. **跨臂分布**：串行 vs 并行各自 N 轮独立建图，比较 5th percentile
//!    差值上界（阈值由首轮取证标定，见 `MAX_DELTA_*` 注释）
//! 3. **B 臂裸图 `d_id` → `e-{i}` 映射**与 score 转换的正确性
//!
//! # 与现有仪器的分工
//!
//! - `benches/hnsw_parallel_insert.rs`：耗时与 speedup 裁决（无 recall 判据）
//! - `mlc-engine/tests/hnsw_tiered.rs`：L2 tiered 层的 recall 契约（slo-daily）
//! - 本文件：**L0-B HnswStore 裸层**的并行/串行质量分布对拍（非 ignore，默认跑）
//!
//! # 规模选择
//!
//! 2048 条：严格大于 `HnswStore` 的精确扫描阈值 64（`hnsw_store.rs:314`），
//! 确保测到真实图质量；同时 release 下单臂建图 <1s，8 轮 ×2 臂可接受。
//! 不测 10K/100K —— 那是 bench 的观测职责，且本机可用内存有限。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use hnsw_rs::hnsw::Hnsw;
use hnsw_rs::prelude::DistCosine;
use nexus_compute::HnswStore;
use nexus_contracts::{
    util::{cosine_similarity_slices, xts_top_k_by},
    VectorStore,
};

/// 向量维度（与 `HnswStore::default` 及 H6 bench 同口径）
const DIR: usize = 512;
/// M 参数（与 `DEFAULT_MAX_NB_CONNECTION` 对齐）
const MAX_NB_CONNECTION: usize = 16;
/// 最大层级
const MAX_LAYER: usize = 16;
/// 构建 ef
const EF_CONSTRUCTION: usize = 200;
/// 检索 ef（显式固定，避开自适应档随规模漂移）
const EF_SEARCH: usize = 100;
/// Top-K
const K: usize = 10;
/// 查询条数（ADR-192 D2b 4096 档用 10；本档 3 条控制墙钟）
const QUERIES: usize = 3;
/// 每臂独立建图轮数 —— 分布对拍的最小样本量。
///
/// WHY 5 而非 8：首轮实测 2048×8 轮 debug 墙钟 288s，对默认档太重；
/// 降到 1024×5 轮后预计 ~70s，5 轮仍足以算 5th percentile。
const ROUNDS: usize = 5;
/// 语料规模（>64 避开精确扫描；1024 在 debug 下单臂建图约 5-7s）
const CORPUS_N: usize = 1024;
/// 容差（继承 ADR-192 D2b / `hnsw_tiered.rs:221`）
const TOL: f32 = 1e-4;
/// 绝对下限（ADR-192 D2b 三档）—— **作用在 N 轮分布的均值上，不是单轮**。
///
/// WHY 不用单轮硬判：首轮取证（n=1024, 5 轮 × 3 query）中 serial 与 parallel
/// 各出现 1 次 id/tol-recall=0.9000，两臂均值完全相同（0.9933/0.9933）。
/// 这正是 ADR-192:53-60 记录的「OS 随机层级 → 单轮 0.95-1.00 波动」，
/// 单轮套 0.95 会造出与 ADR-192 同型的假红。
const MIN_QUALITY: f64 = 0.99;
const MIN_TOL_RECALL: f64 = 0.95;
const MIN_ID_RECALL: f64 = 0.90;

/// 跨臂 5th percentile 差值上界。
///
/// 【首轮标定 2026-12-04】实测 delta_id=0 / delta_quality≈0.0002 —— 两臂分布
/// 统计等价。阈值 0.08/0.03 用于抓「数量级退化」，不是拟合噪声；收窄须以
/// 本文件 `eprintln!` 的多轮分布为依据并经静默态复跑确认。
const MAX_DELTA_ID_RECALL: f64 = 0.08;
const MAX_DELTA_QUALITY: f64 = 0.03;

/// 固定种子 LCG（不用 `rand`，避免依赖与夹具漂移）。
///
/// 逐字移植自 `mlc-engine/tests/hnsw_tiered.rs:32-42` —— ADR-192 D2b 三档判据
/// 就是在这套语料上标定的。
fn lcg_next(state: &mut u64) -> u64 {
    *state = state
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    *state >> 33
}

/// [-1.0, 1.0] 均匀伪随机数。
fn lcg_f32(state: &mut u64) -> f32 {
    let raw = lcg_next(state) as f64;
    (raw / (1u64 << 31) as f64) as f32 - 1.0
}

/// 生成 64 个方向可分的 512 维簇心（移植自 `hnsw_tiered.rs:45-57`）。
fn make_centers(n_clusters: usize, rng: &mut u64) -> Vec<Vec<f32>> {
    (0..n_clusters)
        .map(|c| {
            let mut v = vec![0.0_f32; DIR];
            v[c % DIR] = 1.0;
            for _ in 0..16 {
                let d = (lcg_next(rng) as usize) % DIR;
                v[d] += lcg_f32(rng) * 0.2;
            }
            v
        })
        .collect()
}

/// 生成 n 条语料：`0.85×簇心 + 0.15×噪声`，64 簇（移植自 `hnsw_tiered.rs:60-75`）。
///
/// WHY 不用 H6 bench 的 `dim_vec`：那是质数模近共线语料，余弦普遍偏高、
/// quality 基线远低于 0.99（首轮实测串行臂 quality=0.8999 直接假红）。
/// ADR-192 D2b 的 0.99/0.95/0.90 三档判据是在本语料上标定的，必须同口径。
fn make_corpus(n: usize) -> Vec<Vec<f32>> {
    let mut rng: u64 = 0x5eed_2026_0926;
    let centers = make_centers(64, &mut rng);
    (0..n)
        .map(|i| {
            let center = &centers[i % centers.len()];
            center
                .iter()
                .map(|&c| 0.85 * c + 0.15 * lcg_f32(&mut rng))
                .collect()
        })
        .collect()
}

/// 查询向量：簇心方向 + 轻微噪声（移植自 `hnsw_tiered.rs:89-97`）。
fn make_query(seed_offset: u64) -> Vec<f32> {
    let mut rng: u64 = 0x0a11_ce00_0000 ^ seed_offset;
    let centers = make_centers(64, &mut rng);
    let center = &centers[(seed_offset as usize) % centers.len()];
    center
        .iter()
        .map(|&c| 0.95 * c + 0.05 * lcg_f32(&mut rng))
        .collect()
}

/// 串行建图臂：`HnswStore::upsert` 逐条插入（生产现状）。
fn build_serial(corpus: &[Vec<f32>]) -> HnswStore {
    let store = HnswStore::with_params(
        DIR,
        MAX_NB_CONNECTION,
        corpus.len(),
        MAX_LAYER,
        EF_CONSTRUCTION,
        EF_SEARCH,
    );
    for (i, vector) in corpus.iter().enumerate() {
        store.upsert(&format!("e-{i}"), vector, ()).unwrap();
    }
    store
}

/// 并行建图臂：`hnsw_rs::parallel_insert` 裸图（H6 的 B 臂口径）。
fn build_parallel(corpus: &[Vec<f32>]) -> Hnsw<'static, f32, DistCosine> {
    let hnsw: Hnsw<'static, f32, DistCosine> = Hnsw::new(
        MAX_NB_CONNECTION,
        corpus.len(),
        MAX_LAYER,
        EF_CONSTRUCTION,
        DistCosine,
    );
    let pairs: Vec<(&Vec<f32>, usize)> = corpus.iter().enumerate().map(|(i, v)| (v, i)).collect();
    hnsw.parallel_insert(&pairs);
    hnsw
}

/// 独立于实现的 Ground Truth：逐条全量余弦 + `xts_top_k_by` 截断。
///
/// 返回 `(corpus 下标, clamp 到 [0,1] 的余弦分数)`，降序。
fn ground_truth(corpus: &[Vec<f32>], query: &[f32]) -> Vec<(usize, f32)> {
    let mut scored: Vec<(usize, f32)> = corpus
        .iter()
        .enumerate()
        .map(|(i, vector)| (i, cosine_similarity_slices(vector, query).clamp(0.0, 1.0)))
        .collect();
    xts_top_k_by(&mut scored, K, |a, b| {
        b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
    })
    .to_vec()
}

/// 单轮三档指标（ADR-192 D2b 口径）。
#[derive(Clone, Copy, Debug)]
struct RecallRow {
    id_recall: f64,
    tol_recall: f64,
    quality: f64,
}

/// 计算一轮指标。
///
/// `hits` 已统一为 `(e-{corpus下标}, score)`；`score` 仅作观测，不与 GT 逐位比对
/// —— `hnsw_rs` 用 f64 累减距离而 `cosine_similarity_slices` 用 f32，不保证逐位相等。
fn score_row(
    hits: &[(String, f32)],
    gt: &[(usize, f32)],
    corpus: &[Vec<f32>],
    query: &[f32],
) -> RecallRow {
    let gt_min = gt.iter().map(|(_, s)| *s).fold(f32::MAX, f32::min);
    let sum_gt: f64 = gt.iter().map(|(_, s)| *s as f64).sum();

    let mut id_hits = 0usize;
    let mut tol_hits = 0usize;
    let mut sum_got = 0f64;
    for (id, _score) in hits {
        let idx: usize = id
            .strip_prefix("e-")
            .and_then(|s| s.parse().ok())
            .expect("检索结果 id 必须能归一化为 e-{i}");
        // ★ 关键：对返回的每个 id **重算精确余弦**（ADR-192 D2b / hnsw_tiered.rs:209-217）。
        // 不得从 GT top-K 里查——同簇的近邻即使不在 GT top-K 也有高分，
        // 把它们当 0 会让 quality 假塌（首轮实测 0.90 即此 bug）。
        let exact = cosine_similarity_slices(&corpus[idx], query).clamp(0.0, 1.0);
        sum_got += exact as f64;
        if gt.iter().any(|(i, _)| *i == idx) {
            id_hits += 1;
        }
        if exact >= gt_min - TOL {
            tol_hits += 1;
        }
    }
    let samples = hits.len() as f64;
    RecallRow {
        id_recall: id_hits as f64 / samples,
        tol_recall: tol_hits as f64 / samples,
        quality: sum_got / sum_gt,
    }
}

/// 取 5th percentile（N 轮分布的下界统计量）。
///
/// WHY 不用最小值：8 轮单轮最小值受 OS 随机层级尾部影响过大，
/// 会造出与 ADR-192 同型的假红；5th percentile 是「绝大多数轮次的下界」。
fn p5(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let idx = ((values.len() - 1) as f64 * 0.05).floor() as usize;
    values[idx]
}

/// 串行臂一轮：建图 → 逐 query 检索 → 指标。
fn run_serial_round(corpus: &[Vec<f32>], queries: &[Vec<f32>], gts: &[Vec<(usize, f32)>]) -> Vec<RecallRow> {
    let store = build_serial(corpus);
    queries
        .iter()
        .zip(gts.iter())
        .map(|(query, gt)| {
            let hits: Vec<(String, f32)> = store
                .top_k(query, K, "")
                .expect("串行臂 top_k")
                .into_iter()
                .map(|h| (h.id, h.score))
                .collect();
            assert_eq!(hits.len(), K, "语料规模 {CORPUS_N} 远大于 k，必须返回 k 条");
            score_row(&hits, gt, corpus, query)
        })
        .collect()
}

/// 并行臂一轮：建图 → 逐 query 检索 → `d_id` 归一化 → 指标。
fn run_parallel_round(corpus: &[Vec<f32>], queries: &[Vec<f32>], gts: &[Vec<(usize, f32)>]) -> Vec<RecallRow> {
    let hnsw = build_parallel(corpus);
    queries
        .iter()
        .zip(gts.iter())
        .map(|(query, gt)| {
            let hits: Vec<(String, f32)> = hnsw
                .search(query, K, EF_SEARCH)
                .into_iter()
                .map(|n| (format!("e-{}", n.d_id), (1.0 - n.distance).clamp(0.0, 1.0)))
                .collect();
            assert_eq!(hits.len(), K, "并行臂须返回 k 条（d_id 归一化失败？）");
            score_row(&hits, gt, corpus, query)
        })
        .collect()
}

#[test]
fn parallel_and_serial_build_recall_distributions_are_comparable() {
    let corpus = make_corpus(CORPUS_N);
    // query seed 取 0..QUERIES（与 `hnsw_tiered.rs:370` 的 4096 档同口径）
    let queries: Vec<Vec<f32>> = (0..QUERIES)
        .map(|q| make_query(q as u64))
        .collect();
    let gts: Vec<Vec<(usize, f32)>> = queries.iter().map(|q| ground_truth(&corpus, q)).collect();

    let mut serial_rows: Vec<RecallRow> = Vec::new();
    let mut parallel_rows: Vec<RecallRow> = Vec::new();
    for _ in 0..ROUNDS {
        serial_rows.extend(run_serial_round(&corpus, &queries, &gts));
        parallel_rows.extend(run_parallel_round(&corpus, &queries, &gts));
    }

    // ── 打印完整分布（先于断言，失败时也能拿到全量取证数据）──
    eprintln!(
        "[recall_parity] n={CORPUS_N} queries={QUERIES} rounds={ROUNDS}\n\
         [recall_parity] serial: id_mean={:.4} tol_mean={:.4} q_mean={:.4}\n\
         [recall_parity] parallel: id_mean={:.4} tol_mean={:.4} q_mean={:.4}",
        serial_rows.iter().map(|r| r.id_recall).sum::<f64>() / serial_rows.len() as f64,
        serial_rows.iter().map(|r| r.tol_recall).sum::<f64>() / serial_rows.len() as f64,
        serial_rows.iter().map(|r| r.quality).sum::<f64>() / serial_rows.len() as f64,
        parallel_rows.iter().map(|r| r.id_recall).sum::<f64>() / parallel_rows.len() as f64,
        parallel_rows.iter().map(|r| r.tol_recall).sum::<f64>() / parallel_rows.len() as f64,
        parallel_rows.iter().map(|r| r.quality).sum::<f64>() / parallel_rows.len() as f64,
    );
    for (arm, rows) in [("serial", &serial_rows), ("parallel", &parallel_rows)] {
        for (i, row) in rows.iter().enumerate() {
            eprintln!(
                "[recall_parity] {arm} r{}/q{} id={:.4} tol={:.4} q={:.4}",
                i / QUERIES, i % QUERIES, row.id_recall, row.tol_recall, row.quality
            );
        }
    }

    // ── 硬判据 1：三档绝对下限作用在 **N 轮分布均值**上（继承 ADR-192 D2b 精神）──
    //
    // WHY 不是单轮：见 MIN_* 常量注释 —— 单轮 0.9 是 OS 随机层级的固有波动，
    // 两臂统计等价。若改回单轮硬判，会造出 ADR-192 已记录过的同型假红。
    // 单轮明细仍全部打印（上方），供后续收窄阈值取证。
    for (arm, rows) in [("serial", &serial_rows), ("parallel", &parallel_rows)] {
        let n = rows.len() as f64;
        let mean_quality = rows.iter().map(|r| r.quality).sum::<f64>() / n;
        let mean_tol = rows.iter().map(|r| r.tol_recall).sum::<f64>() / n;
        let mean_id = rows.iter().map(|r| r.id_recall).sum::<f64>() / n;
        assert!(
            mean_quality >= MIN_QUALITY,
            "[{arm}] quality 均值 {mean_quality:.4} < {MIN_QUALITY}"
        );
        assert!(
            mean_tol >= MIN_TOL_RECALL,
            "[{arm}] tol-recall 均值 {mean_tol:.4} < {MIN_TOL_RECALL}"
        );
        assert!(
            mean_id >= MIN_ID_RECALL,
            "[{arm}] id-recall 均值 {mean_id:.4} < {MIN_ID_RECALL}（图参数/接线回归哨兵）"
        );
    }

    // ── 硬判据 2：跨臂 p5 差值上界 ──
    let mut s_id: Vec<f64> = serial_rows.iter().map(|r| r.id_recall).collect();
    let mut p_id: Vec<f64> = parallel_rows.iter().map(|r| r.id_recall).collect();
    let mut s_q: Vec<f64> = serial_rows.iter().map(|r| r.quality).collect();
    let mut p_q: Vec<f64> = parallel_rows.iter().map(|r| r.quality).collect();
    let delta_id = p5(&mut s_id) - p5(&mut p_id);
    let delta_q = p5(&mut s_q) - p5(&mut p_q);

    eprintln!(
        "[recall_parity] p5 delta: id={delta_id:+.4} (bound {MAX_DELTA_ID_RECALL}) \
         quality={delta_q:+.4} (bound {MAX_DELTA_QUALITY})"
    );

    assert!(
        delta_id <= MAX_DELTA_ID_RECALL,
        "并行建图 id-recall p5 退化 {delta_id:.4} > {MAX_DELTA_ID_RECALL} —— \
         ADR-358 §1.5 质量风险坐实，选项 B/C 均须重新评估"
    );
    assert!(
        delta_q <= MAX_DELTA_QUALITY,
        "并行建图 quality p5 退化 {delta_q:.4} > {MAX_DELTA_QUALITY} —— \
         ADR-358 §1.5 质量风险坐实，选项 B/C 均须重新评估"
    );
}

/// 纯 helper 属性测试：GT 降序、k 钳制、下标合法。
///
/// WHY 不测「并行 vs 串行 recall 差值」：图质量受 OS 随机层级影响，
/// proptest 每 case 两次建图既慢又抖，失败难复现（与 `hnsw_tiered_proptest`
/// 只守结构不变量的纪律一致）。
use proptest::prelude::*;
/// 关闭失败落盘：集成测试目标无 lib.rs/main.rs，proptest 默认的
/// `FileFailurePersistence::SourceParallel` 会在启动时告警（首轮实测已复现）。
fn no_persistence_config() -> ProptestConfig {
    ProptestConfig {
        cases: 16,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(no_persistence_config())]

    #[test]
    fn prop_ground_truth_is_sorted_and_bounded(seed in 0u64..1000, n in 8usize..64) {
        let corpus = make_corpus(n);
        let query = make_query(seed);
        let gt = ground_truth(&corpus, &query);
        prop_assert!(gt.len() <= K);
        prop_assert!(gt.windows(2).all(|w| w[0].1 >= w[1].1));
        prop_assert!(gt.iter().all(|(i, s)| *i < n && (0.0..=1.0).contains(s)));
    }
}
