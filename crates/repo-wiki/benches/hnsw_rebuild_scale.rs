//! L5 HNSW 全量重建规模基准 —— 6 档（1K/5K/10K/20K/50K/100K）× Inline/Rayon 路由归因
//!
//! 对应架构层：**L5 Knowledge**（repo-wiki）
//!
//! # 口径
//! - 度量：一次「行快照 → 建图 → 三重闸门发布」全链路的墙钟；
//! - 入口：**必须**经公开 handler（`WikiWorkflowHandlers::into_registry` →
//!   `WorkflowKind::WikiIndexRebuild` 的 `WorkflowTask::run_async`）——
//!   `WikiStore::ensure_hnsw_index_for_workflow` 是 `pub(crate)`
//!   （`store/hnsw.rs:146`），bench 是外部 crate 不可直调；公开 handler 是
//!   唯一能测到「快照 + 建图 + 三重闸门发布」全链路的路径；
//! - 路由归因：`workflow/mod.rs:360-364` 的 `current_cpu_task_kind()` 在无
//!   task-local 作用域时回退 `TaskKind::Generic`，与
//!   `WorkflowPortConfig::default().cpu_task_kind`（`workflow/mod.rs:104`）
//!   **逐字一致** ⇒ 本 bench 的路由与生产默认完全相同；
//! - 路由边界（HTS `Generic` 阈值 = 10_000，`hts/mod.rs:49`/`default_entry`）：
//!   `row_count < 10_000` ⇒ `DispatchPlan::Inline`（1K/5K 档）；
//!   `row_count >= 10_000` ⇒ `DispatchPlan::Rayon`（10K/20K/50K/100K 档）。
//!   每次迭代打印 `bridge().route(TaskKind::Generic, n)` 的 `Debug` 输出作为
//!   实际路由证据。
//!
//! # H6 命题（本 bench 的取证目标）
//! `store/hnsw.rs:265` 的 `bridge().spawn_compute_batch(kind, vec![build_index])`
//! **只传单个闭包**；`bridge/batch.rs:44` 的 `n = 1`、`:110-111` 的
//! `pool.scope` 只 spawn 1 个任务 ⇒ **Rayon 分支零数据并行**（把整张图的构建
//! 交给池里的 1 个线程，与 Inline 分支的差别只剩「换线程执行 + 调度开销」）。
//! 若实测 Rayon 臂 ≈ Inline 臂，即为 H6 的立项/否决判据。
//!
//! # 严禁 `bridge().update_threshold`
//! 本 bench **绝不**调用 `bridge().update_threshold`（`bridge/route.rs:40` 是
//! `pub`）：它会改写进程级 HTS 表使 10_000 分档边界漂移，破坏本 bench 的
//! Inline/Rayon 归因前提，也会污染同进程后续测量。
//!
//! # 为何不实现 1M 档（算术否决，非「视情况」）
//! 1. 内存：单次重建期间同时驻留三份向量（SQLite 行快照 `Vec<(String, Vec<f32>)>` +
//!    `HnswStore.entries` 映射 + `hnsw_rs` 图内点表），1M × 512 × 4B ≈ 2.05 GB/份
//!    （= 1.91 GiB）⇒ 三份向量本体 ≈ 6.14 GB；再叠加图结构 + SQLite 行 + 进程基座
//!    （与测试档 `need_bytes` 同一模型，见 `tests/hnsw_rebuild_scale.rs`）⇒ 峰值
//!    **9.12 GB**（= 8.50 GiB）；按同一套 ×2.0 安全系数算需 **18.25 GB**（= 17.00 GiB），
//!    超过本机**总**物理内存 **15.19 GiB**（= 16.32 GB，写作时实测）⇒ 算术否决。
//!    （两种单位口径结论一致：17.00 GiB > 15.19 GiB 且 18.25 GB > 16.32 GB。）
//! 2. 语义：1M 档必须把 `max_elements` 从 `HnswConfig::default()` 的 `10_000`
//!    （`types.rs:159`）放大到 `1_000_000` 才不至于退化成纯预分配浪费，
//!    而那会**改变生产默认配置语义**，使本 bench 不再等价于生产默认路径。
//!
//! 结论：1M 档是算术否决，不留「视情况再补」的开口。
//!
//! # 50K/100K 档的显式开关
//! 缺省只跑 1K/5K/10K/20K；50K（峰值 ≈0.71 GiB）与 100K（峰值 ≈1.15 GiB）
//! 需 `CHIMERA_HNSW_REBUILD_BENCH_FULL=1` 显式开启（先例：`mlc-engine` 的
//! `CHIMERA_HNSW_BENCH_FULL`，`crates/mlc-engine/benches/hnsw_tiered.rs:33`）。
//! 未开启时打印 `[SKIP]` 行，不静默省略。
//!
//! # 确定性向量
//! 与 `tests/store_read_hardening.rs:29-40` 同款 `dim_vec(seed)`；
//! seed 分批 400/批经 `insert_batch` 灌入（`writer.rs:799` 的 `epoch_delta`
//! 恒为 1，批大小只影响灌入期内存峰值，不影响重建口径）。
//!
//! # 为何必须 `iter_batched` + setup 推进 epoch
//! `store/hnsw.rs:84-89` 的 `is_fresh` 快路径会在 `hnsw_built_epoch ==
//! hnsw_epoch` 且索引已构建时直接 `Ok(())`，第二次迭代起就测不到重建。
//! 故 setup 里用 `store.insert(...)`（`writer.rs:470` 的 `epoch_delta = 1`）
//! 推进数据 epoch，routine 才真正走一遍重建；并断言 `rebuild_attempts == 1.0`
//! 证明重建确实发生（`handler.rs:340-347` 的 metrics）。

#![allow(clippy::unwrap_used, clippy::expect_used)] // bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion};
use nexus_compute::{bridge, TaskKind};
use nexus_contracts::workflow_contract::{WorkflowContext, WorkflowKind};
use repo_wiki::workflow::handler::{WikiWorkflowHandlers, WorkflowSinks};
use repo_wiki::{ProgressiveSkillLoader, WikiEntry, WikiStore};

/// 向量维度（与 `WikiConfig::default().vector_dim` = 512 对齐）
const DIM: usize = 512;

/// `insert_batch` 灌入批大小（只影响灌入期内存峰值，重建口径不变）
const SEED_BATCH: usize = 400;

/// 缺省跑的 4 档（50K/100K 需 `CHIMERA_HNSW_REBUILD_BENCH_FULL=1`）
const BASE_TIERS: [usize; 4] = [1_000, 5_000, 10_000, 20_000];

/// 需显式开关的 2 档（内存峰值 0.71 / 1.15 GiB）
const FULL_TIERS: [usize; 2] = [50_000, 100_000];

/// 单节点 deadline（覆盖最慢档的单次重建）
const NODE_DEADLINE: Duration = Duration::from_secs(1_800);

/// 确定性伪随机向量 —— 与 `tests/store_read_hardening.rs:29-40` 同款
fn dim_vec(seed: u64) -> Vec<f32> {
    (0..DIM)
        .map(|j| {
            let h = seed
                .wrapping_mul(7)
                .wrapping_add((j as u64).wrapping_mul(13))
                .wrapping_mul(31);
            (h % 100003) as f32 / 100003.0 + 0.001
        })
        .collect()
}

fn make_entry(id: &str, content: &str, embedding: Vec<f32>) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        content.to_string(),
        vec!["bench".into()],
        embedding,
    )
}

/// 灌入 n 条种子条目（400/批）
fn seed_store(rt: &tokio::runtime::Runtime, store: &WikiStore, n: usize) {
    let mut start = 0usize;
    while start < n {
        let end = (start + SEED_BATCH).min(n);
        let batch: Vec<WikiEntry> = (start..end)
            .map(|i| {
                make_entry(
                    &format!("seed-{i}"),
                    &format!("seed content {i}"),
                    dim_vec(i as u64),
                )
            })
            .collect();
        rt.block_on(store.insert_batch(batch)).expect("种子灌入");
        start = end;
    }
}

/// 推进数据 epoch 的 UPSERT —— 复用既有 id 使 `row_count` 恒等于 n，
/// 路由分档边界不随迭代漂移（`writer.rs:470` 的 `epoch_delta = 1`）。
fn bump_epoch(rt: &tokio::runtime::Runtime, store: &WikiStore, tick: u64) {
    let entry = make_entry(
        "seed-0",
        &format!("epoch bump {tick}"),
        dim_vec(tick.wrapping_add(1_000_003)),
    );
    rt.block_on(store.insert(entry)).expect("epoch 推进");
}

fn make_context() -> WorkflowContext {
    WorkflowContext {
        cancelled: Arc::new(AtomicBool::new(false)),
        deadline: Instant::now() + NODE_DEADLINE,
        attempt: 1,
    }
}

fn metric(output: &nexus_contracts::workflow_contract::WorkflowOutput, key: &str) -> f64 {
    output
        .metrics
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| *value)
        .unwrap_or_else(|| panic!("handler 未回 {key} metric"))
}

fn bench_rebuild_scale(c: &mut Criterion) {
    // criterion 未启用 async_tokio 特性：同步 iter + runtime block_on
    // （先例 benches/workflow_scheduler.rs:183-196）
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("tokio runtime");

    let full = std::env::var("CHIMERA_HNSW_REBUILD_BENCH_FULL").as_deref() == Ok("1");
    let mut tiers: Vec<usize> = BASE_TIERS.to_vec();
    if full {
        tiers.extend_from_slice(&FULL_TIERS);
    } else {
        for tier in FULL_TIERS {
            println!(
                "[SKIP] hnsw_rebuild_scale/{tier}: 需 CHIMERA_HNSW_REBUILD_BENCH_FULL=1 \
                 (内存峰值 {} GiB)",
                if tier == 50_000 { "0.71" } else { "1.15" }
            );
        }
    }

    let mut group = c.benchmark_group("hnsw_rebuild_scale");
    // 单次 iter = 一次全量重建（秒级），采样数压到 10
    group.sample_size(10);
    group.warm_up_time(Duration::from_secs(1));
    group.measurement_time(Duration::from_secs(30));

    for &n in &tiers {
        let tmp = tempfile::tempdir().expect("临时目录");
        let store = WikiStore::open(&tmp.path().join("wiki.db")).expect("打开 store");
        seed_store(&rt, &store, n);

        // 实际路由证据（只读 HTS 表，绝不 update_threshold）
        let plan = bridge().route(TaskKind::Generic, n);
        println!("hnsw_rebuild_scale/{n}: route(TaskKind::Generic, {n}) = {plan:?}");

        let sinks = Arc::new(WorkflowSinks::default());
        let registry = WikiWorkflowHandlers::new(store.clone(), ProgressiveSkillLoader::new(0.5))
            .into_registry(sinks);
        let task = Arc::clone(
            registry
                .get(&WorkflowKind::WikiIndexRebuild)
                .expect("WikiIndexRebuild handler"),
        );

        let tick = std::cell::Cell::new(0u64);
        group.bench_with_input(BenchmarkId::from_parameter(n), &n, |b, _n| {
            b.iter_batched(
                || {
                    // setup：推进 epoch，否则第二次 iter 命中 is_fresh 快路径
                    tick.set(tick.get() + 1);
                    bump_epoch(&rt, &store, tick.get());
                    make_context()
                },
                |context| {
                    let output = rt
                        .block_on(task.run_async(&[], &context))
                        .expect("重建节点应成功");
                    let attempts = metric(&output, "rebuild_attempts");
                    assert_eq!(
                        attempts, 1.0,
                        "本次 iter 必须真实触发一次重建（is_fresh 快路径会返回 0）"
                    );
                    criterion::black_box(output.output_digest);
                },
                BatchSize::PerIteration,
            );
        });

        // 单行采样打印（先例 benches/workflow_scheduler.rs:199-207）
        bump_epoch(&rt, &store, 9_000_000 + n as u64);
        let context = make_context();
        let started = Instant::now();
        let output = rt
            .block_on(task.run_async(&[], &context))
            .expect("采样重建应成功");
        let elapsed = started.elapsed();
        println!(
            "hnsw_rebuild_scale/{n}: {elapsed:?}  route={plan:?}  entries={}  attempts={}  \
             handler_duration_ms={}  [dev-only 取证,无 SLO]",
            metric(&output, "total_entries"),
            metric(&output, "rebuild_attempts"),
            metric(&output, "duration_ms"),
        );
    }
    group.finish();
}

criterion_group!(benches, bench_rebuild_scale);
criterion_main!(benches);
