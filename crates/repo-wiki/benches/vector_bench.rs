//! 向量检索基准套件(HnswStore 生产路径,W1-R1 后唯一向量索引实现)
//!
//! 对应 Task P2-W8.1.3:HnswStore 10K entry KNN p95 < 50ms 红线验证。
//! 对应 Task P2-W8.3.1:HnswStore 100K entry KNN p95 < 50ms 红线验证(spec.md 索引 SLO)。
//!
//! RL-04 恢复 1K HNSW 实体基准 `single_thread_knn_latency`，与
//! `perf_redlines.toml` 的 filter 对拍；10K/100K 组继续守护生产规模。
//!
//! # 基准项
//! ## HnswStore 1K(RL-04)
//! - `single_thread_knn_latency`:1K entry 单线程 KNN 延迟
//!
//! ## HnswStore 10K(HNSW 生产路径,P2-W8.1.3)
//! - `hnsw_10k_search_latency`:10K entry 单线程 KNN 延迟(均值/中位数基线)
//! - `hnsw_10k_p95_search_latency`:10K entry p95 延迟(iter_custom 收集样本计算)
//!
//! ## HnswStore 100K(HNSW 生产路径,P2-W8.3.1,spec 索引 SLO 红线)
//! - `hnsw_100k_search_latency`:100K entry 单线程 KNN 延迟(均值/中位数基线)
//! - `hnsw_100k_p95_search_latency`:100K entry p95 延迟(iter_custom 收集样本计算)
//!
//! # 运行
//! ```bash
//! # 全部基准
//! cargo bench -p repo-wiki --bench vector_bench
//! # 仅 HnswStore 10K 基准(快速验证)
//! cargo bench -p repo-wiki --bench vector_bench -- "hnsw_10k"
//! # 仅 HnswStore 100K 基准(生产规模验证,release 模式推荐)
//! cargo bench --release -p repo-wiki --bench vector_bench -- "hnsw_100k"
//! # 快速验证(不精确测量,仅验证编译与基本运行)
//! cargo bench -p repo-wiki --bench vector_bench -- --quick
//! ```
//!
//! # 设计说明
//! HnswStore 为纯内存结构,基于 HNSW 图算法,支持 10K-100K entry 规模。
//! - `top_k`/`upsert` 均为同步方法(`&self`),无需 spawn_blocking
//! - 10K entry × 512 dim ≈ 20MB 向量数据 + ~60MB HNSW 图 ≈ 80MB 内存,安全
//! - 100K entry × 512 dim ≈ 195MB 向量数据 + ~390MB HNSW 图 ≈ 585MB 内存,安全
//! - 预填充在 setup 阶段执行(不计入测量):10K 约 1-3 秒,100K 约 30-60 秒(release)
//! - 100K 基准建议在 release 模式运行(debug 模式预填充可能 >5 分钟)

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use criterion::{black_box, criterion_group, criterion_main, BenchmarkId, Criterion};
// VectorStore trait 必须在 scope 内才能调用 HnswStore 的 top_k/upsert 方法
// (Rust trait 方法解析要求 trait 在作用域内,即使 impl 已写明)
use nexus_contracts::VectorStore;
use repo_wiki::{HnswStore, WikiMetrics};

/// 向量维度(与 CLV/NexusState 一致,512-dim 潜在语言向量)
const VECTOR_DIM: usize = 512;

/// KNN 返回的 Top-K 数量
const TOP_K: usize = 5;

/// RL-04 的 1K 规模哨兵；必须与 perf_redlines.toml 的 filter 对齐。
const LARGE_SIZE: usize = 1_000;

/// 生成确定性伪随机向量(避免引入 rand 依赖与 RNG 开销干扰测量)
///
/// WHY:每个分量基于 `(id, dim_index)` 派生,保证:
/// 1. 不同 id 产生不同向量(余弦相似度有意义,非全 1.0)
/// 2. 无零向量(避免除零导致相似度 NaN)
/// 3. 可复现(每次运行结果一致,消除随机性导致的 bench 抖动)
///
/// # 周期分析
/// 模数 100003 为质数,`id * 7 % 100003` 周期 = 100003(因 gcd(7, 100003)=1)。
/// 故 id ∈ [0, 100003) 内向量唯一,覆盖 100K entry 规模(P2-W8.1.4)无重复。
/// 早期版本用模数 1000,周期仅 1000,10K 规模下 id=0 与 id=1000/4000 产生
/// 完全相同向量,导致 HNSW top1 命中不确定条目。
fn make_vector(id: u64, dim: usize) -> Vec<f32> {
    (0..dim)
        .map(|j| {
            // 混合 id 和 dim_index,质数模数 100003 保证周期 > 100K
            let h = id
                .wrapping_mul(7)
                .wrapping_add((j as u64).wrapping_mul(13))
                .wrapping_mul(31);
            let v = (h % 100003) as f32 / 100003.0;
            v + 0.001 // 避免零向量
        })
        .collect()
}

/// 预填充 HNSW 向量存储
///
/// 在 setup 阶段执行(不计入测量)。逐条 `upsert` 而非 `insert_batch`,
/// 因为 `insert_batch` 内部仍是逐条 upsert 循环,无性能差异。
/// 预填充 10K 条目约需 1-3 秒(HNSW 构建开销)。
fn prefill_hnsw(store: &HnswStore, count: usize) {
    for i in 0..count {
        let vec = make_vector(i as u64, VECTOR_DIM);
        store
            .upsert(&format!("hnsw-vec-{i}"), &vec, ())
            .unwrap_or_else(|e| panic!("预填充 hnsw upsert 失败 @#{i}: {e}"));
    }
}

/// RL-04：1K entry 的 HnswStore 引用与查询向量。
struct Hnsw1KFixture {
    store: HnswStore,
    query: Vec<f32>,
}

impl Hnsw1KFixture {
    fn new() -> Self {
        let store = HnswStore::with_dim(VECTOR_DIM);
        prefill_hnsw(&store, LARGE_SIZE);
        let query = make_vector(0, VECTOR_DIM);
        Self { store, query }
    }
}

/// RL-04：1K entry 单线程 KNN 延迟实体基准。
fn single_thread_knn_latency(c: &mut Criterion) {
    let fixture = Hnsw1KFixture::new();
    let mut group = c.benchmark_group("single_thread_knn_latency");
    group.sample_size(100);
    group.bench_with_input(
        BenchmarkId::from_parameter(LARGE_SIZE),
        &fixture,
        |b, fixture| {
            b.iter(|| {
                black_box(
                    fixture
                        .store
                        .top_k(black_box(&fixture.query), black_box(TOP_K), "")
                        .expect("hnsw search 失败"),
                );
            });
        },
    );
    group.finish();
}

// ============================================================
// HnswStore 基准(P2-W8.1.3:10K entry p95 < 50ms)
// ============================================================

/// HNSW 10K entry 规模的 HnswStore 引用与查询向量,供 bench 共用 setup
struct Hnsw10KFixture {
    store: HnswStore,
    query: Vec<f32>,
}

impl Hnsw10KFixture {
    fn new() -> Self {
        let store = HnswStore::with_dim(VECTOR_DIM);
        prefill_hnsw(&store, 10_000);
        // 查询向量与 vec-0 相同,保证命中 top1 且结果稳定
        let query = make_vector(0, VECTOR_DIM);
        Self { store, query }
    }
}

/// HnswStore 10K entry KNN 延迟基准
///
/// 测量 10K entry 规模下 `top_k(query, 5, "")` 的平均延迟。
/// 预期:均值 < 5ms(HNSW 10K 规模下 search 极快)。
///
/// 此基准用于建立延迟基线,具体 p95 阈值断言由
/// `hnsw_10k_p95_search_latency` 通过 `iter_custom` 收集样本计算。
fn hnsw_10k_search_latency(c: &mut Criterion) {
    let fixture = Hnsw10KFixture::new();

    let mut group = c.benchmark_group("hnsw_10k_search_latency");
    // 100 样本保证统计稳定(HNSW search 单次微秒级,100 次总耗时 < 1s)
    group.sample_size(100);

    group.bench_function("knn_top5", |b| {
        b.iter(|| {
            let results = fixture
                .store
                .top_k(black_box(&fixture.query), black_box(TOP_K), "")
                .expect("hnsw search 失败");
            black_box(results);
        });
    });
    group.finish();
}

/// HnswStore 10K entry p95 延迟基准(iter_custom 收集单次延迟样本)
///
/// 验证 spec.md P2-W8.1.3 红线:**10K entry p95 < 50ms**。
///
/// # 设计
/// `iter_custom` 让我们手动控制每次迭代的计时,收集每单次 `top_k` 调用的
/// 延迟样本。criterion 调用 `iters` 次(由 --measurement-time 决定,通常 100-3000),
/// 收集后我们排序取 p95,通过 `eprintln!` 输出供人工核验。
///
/// # 红线断言
/// 真正的"p95 < 50ms"红线断言不在此 bench 中(因 `iter_custom` 返回 `Duration`
/// 总耗时而非单次,且 bench 不应 panic 失败 CI)。红线断言由独立测试
/// `tests/hnsw_p95_test.rs::test_hnsw_10k_p95_below_50ms` 守护,在 CI 中可执行。
///
/// # 输出示例
/// ```text
/// [hnsw_10k_p95] samples=100, mean=1.2ms, p50=1.1ms, p95=2.3ms, p99=3.8ms, p95<50ms=true
/// ```
fn hnsw_10k_p95_search_latency(c: &mut Criterion) {
    let fixture = Hnsw10KFixture::new();

    let mut group = c.benchmark_group("hnsw_10k_p95_search_latency");
    group.sample_size(100);

    group.bench_function("p95_latency", |b| {
        b.iter_custom(|iters| {
            let mut latencies: Vec<Duration> = Vec::with_capacity(iters as usize);
            let start_total = Instant::now();
            for _ in 0..iters {
                let start = Instant::now();
                black_box(
                    fixture
                        .store
                        .top_k(black_box(&fixture.query), black_box(TOP_K), "")
                        .expect("hnsw search 失败"),
                );
                latencies.push(start.elapsed());
            }
            let total = start_total.elapsed();

            // 排序后取百分位
            latencies.sort_unstable();
            let n = latencies.len();
            // WHY 括号包裹 cast:`as usize` 优先级低于方法调用,
            // 不加括号会被解析为 `n as (f64 * 0.95 as usize).min(...)`,编译失败
            let p50 = latencies[((n as f64 * 0.50) as usize).min(n.saturating_sub(1))];
            let p95 = latencies[((n as f64 * 0.95) as usize).min(n.saturating_sub(1))];
            let p99 = latencies[((n as f64 * 0.99) as usize).min(n.saturating_sub(1))];
            let mean = latencies.iter().sum::<Duration>() / n.max(1) as u32;

            eprintln!(
                "[hnsw_10k_p95] samples={n}, mean={mean:?}, p50={p50:?}, p95={p95:?}, p99={p99:?}, \
                 p95<50ms={}",
                p95 < Duration::from_millis(50)
            );

            total
        })
    });
    group.finish();
}

// ============================================================
// HnswStore 100K 基准(P2-W8.3.1:100K entry p95 < 50ms,spec 索引 SLO)
// ============================================================

/// HNSW 100K entry 规模的 HnswStore 引用与查询向量,供 bench 共用 setup
///
/// 100K entry 预填充约需 30-60 秒(release 模式),debug 模式可能 >5 分钟。
/// 建议在 release 模式运行:
/// ```bash
/// cargo bench --release -p repo-wiki --bench vector_bench -- "hnsw_100k"
/// ```
struct Hnsw100KFixture {
    store: HnswStore,
    query: Vec<f32>,
}

impl Hnsw100KFixture {
    fn new() -> Self {
        let store = HnswStore::with_dim(VECTOR_DIM);
        prefill_hnsw(&store, 100_000);
        // 查询向量与 vec-0 相同,保证命中 top1 且结果稳定
        let query = make_vector(0, VECTOR_DIM);
        Self { store, query }
    }
}

/// HnswStore 100K entry KNN 延迟基准
///
/// 测量 100K entry 规模下 `top_k(query, 5, "")` 的平均延迟。
/// 预期:均值 < 10ms(HNSW O(log N) 搜索,100K 规模仍极快)。
///
/// 此基准用于建立延迟基线,具体 p95 阈值断言由
/// `hnsw_100k_p95_search_latency` 通过 `iter_custom` 收集样本计算,
/// 真正的"p95 < 50ms"红线断言由独立测试守护(见 `tests/hnsw_p95_test.rs`)。
fn hnsw_100k_search_latency(c: &mut Criterion) {
    let fixture = Hnsw100KFixture::new();

    let mut group = c.benchmark_group("hnsw_100k_search_latency");
    // 100 样本保证统计稳定(HNSW search 单次微秒级,100 次总耗时 < 1s)
    group.sample_size(100);

    group.bench_function("knn_top5", |b| {
        b.iter(|| {
            let results = fixture
                .store
                .top_k(black_box(&fixture.query), black_box(TOP_K), "")
                .expect("hnsw search 失败");
            black_box(results);
        });
    });
    group.finish();
}

/// HnswStore 100K entry p95 延迟基准(iter_custom 收集单次延迟样本)
///
/// 验证 spec.md P2-W8.3.1 红线:**100K entry p95 < 50ms**(索引 SLO)。
///
/// # 设计
/// 与 `hnsw_10k_p95_search_latency` 结构一致,`iter_custom` 手动控制每次迭代的计时,
/// 收集每单次 `top_k` 调用的延迟样本。criterion 调用 `iters` 次,
/// 收集后排序取 p95,通过 `eprintln!` 输出供人工核验。
///
/// # 红线断言
/// 真正的"p95 < 50ms"红线断言不在此 bench 中(因 `iter_custom` 返回 `Duration`
/// 总耗时而非单次,且 bench 不应 panic 失败 CI)。红线断言由独立测试
/// `tests/hnsw_p95_test.rs::test_hnsw_100k_p95_below_50ms` 守护。
///
/// # 输出示例
/// ```text
/// [hnsw_100k_p95] samples=100, mean=2.5ms, p50=2.2ms, p95=5.1ms, p99=8.3ms, p95<50ms=true
/// ```
fn hnsw_100k_p95_search_latency(c: &mut Criterion) {
    let fixture = Hnsw100KFixture::new();

    let mut group = c.benchmark_group("hnsw_100k_p95_search_latency");
    group.sample_size(100);

    group.bench_function("p95_latency", |b| {
        b.iter_custom(|iters| {
            let mut latencies: Vec<Duration> = Vec::with_capacity(iters as usize);
            let start_total = Instant::now();
            for _ in 0..iters {
                let start = Instant::now();
                black_box(
                    fixture
                        .store
                        .top_k(black_box(&fixture.query), black_box(TOP_K), "")
                        .expect("hnsw search 失败"),
                );
                latencies.push(start.elapsed());
            }
            let total = start_total.elapsed();

            // 排序后取百分位
            latencies.sort_unstable();
            let n = latencies.len();
            let p50 = latencies[((n as f64 * 0.50) as usize).min(n.saturating_sub(1))];
            let p95 = latencies[((n as f64 * 0.95) as usize).min(n.saturating_sub(1))];
            let p99 = latencies[((n as f64 * 0.99) as usize).min(n.saturating_sub(1))];
            let mean = latencies.iter().sum::<Duration>() / n.max(1) as u32;

            eprintln!(
                "[hnsw_100k_p95] samples={n}, mean={mean:?}, p50={p50:?}, p95={p95:?}, p99={p99:?}, \
                 p95<50ms={}",
                p95 < Duration::from_millis(50)
            );

            total
        })
    });
    group.finish();
}

/// A13：低开销观测本身的原子记录成本基线（不设阈值，防回归时人工对比）。
fn metrics_overhead(c: &mut Criterion) {
    let metrics = WikiMetrics::new();
    let mut group = c.benchmark_group("metrics_overhead");
    group.bench_function("record_fixed_duration", |b| {
        b.iter(|| {
            metrics
                .sparse_latency
                .record(black_box(Duration::from_nanos(1)))
        });
    });
    group.finish();
}

criterion_group!(
    benches,
    single_thread_knn_latency,
    metrics_overhead,
    hnsw_10k_search_latency,
    hnsw_10k_p95_search_latency,
    hnsw_100k_search_latency,
    hnsw_100k_p95_search_latency
);
criterion_main!(benches);
