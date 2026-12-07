//! L5 HNSW 单次重建峰值 RSS 探针 —— 供 `scripts/run_l5_hnsw_scale.ps1` 采样。
//!
//! # 为什么是独立 test target
//! `measure_rss.ps1` 采的是**进程生命周期**的 `PeakWorkingSet64`。若把多个档位放在
//! 同一进程顺序执行，分配器（glibc / Windows heap）不一定把内存归还 OS，后一档的
//! 峰值会被前一档的高水位污染。故本文件**每个进程只跑一个 n**，由外部脚本逐档启动
//! 三次（取一致的峰值），进程退出即释放。
//!
//! # 与 `hnsw_rebuild_scale.rs` 的分工
//! - 本文件只回答「一次真实重建的峰值 RSS 是多少」，**不断言性能阈值**；
//! - `hnsw_rebuild_scale.rs` 回答「六条不变式在规模档是否成立」；
//! - `benches/hnsw_rebuild_scale.rs` 回答「重建耗时与 Inline/Rayon 路由归因」。
//!
//! # 口径
//! 走与生产完全相同的公开 handler（`WikiIndexRebuild`），包含 seed 灌入（分批 400）
//! 与一次真实全量重建；因此峰值 RSS **包含 seed 阶段**，是「重建任务端到端」的峰值，
//! 不是纯建图增量。与 `need_bytes(n)` 估算模型（快照 + 图 + SQLite + 基座）对拍时
//! 必须沿用同一口径（该模型同样包含 SQLite 行与进程基座）。
//!
//! # 运行
//! ```powershell
//! cargo test -p repo-wiki --test hnsw_rebuild_rss_probe -- `
//!   --ignored --nocapture --test-threads=1 --exact rebuild_rss_probe
//! $env:CHIMERA_L5_RSS_N = '10000'  # 默认 10000
//! ```
//! 本用例恒为 `#[ignore]`：它只服务显式内存采样，不进入常规回归。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom
#![forbid(unsafe_code)]

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nexus_contracts::workflow_contract::{WorkflowContext, WorkflowKind};
use repo_wiki::workflow::handler::{WikiWorkflowHandlers, WorkflowSinks};
use repo_wiki::{ProgressiveSkillLoader, WikiConfig, WikiEntry, WikiStore};

const DIM: usize = 512;
const SEED_BATCH: usize = 400;

/// 与 `hnsw_rebuild_scale.rs` 的 `dim_vec` 逐字同源，保证不同测试目标构造的语料一致。
fn dim_vec(seed: u64) -> Vec<f32> {
    (0..DIM)
        .map(|j| {
            let h = seed
                .wrapping_mul(7)
                .wrapping_add((j as u64).wrapping_mul(13))
                .wrapping_mul(31);
            (h % 100_003) as f32 / 100_003.0 + 0.001
        })
        .collect()
}

fn make_entry(id: &str, embedding: Vec<f32>) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("content {id}"),
        vec!["l5-rss".into()],
        embedding,
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "RSS/路由 A/B 采样专用：每进程单档，由 scripts/run_l5_hnsw_scale.ps1 显式启动"]
async fn rebuild_rss_probe() {
    let n: usize = std::env::var("CHIMERA_L5_RSS_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10_000);
    assert!(n > 0, "CHIMERA_L5_RSS_N 必须为正整数");

    // 可选路由覆盖：仅用于**独立进程**里的同规模 Inline/Rayon 拐点 A/B。
    // 主 bench 刻意绝不调用 update_threshold（见其文件头），因为同进程改写 HTS
    // 会污染后续测量；本探针每进程只跑一次重建，故覆盖不会影响任何其他用例。
    let forced_threshold: Option<usize> = std::env::var("CHIMERA_L5_FORCE_GENERIC_THRESHOLD")
        .ok()
        .and_then(|v| v.parse().ok());
    if let Some(threshold) = forced_threshold {
        nexus_compute::bridge().update_threshold(
            nexus_compute::TaskKind::Generic,
            threshold,
            64,
            nexus_compute::ThresholdSource::OfflineMeasured { measured_at: 0 },
        );
        eprintln!("[route-ab n={n}] forced Generic threshold={threshold}");
    }
    let route = nexus_compute::bridge().route(nexus_compute::TaskKind::Generic, n);
    eprintln!("[route-ab n={n}] route={route:?}");

    let tmp = tempfile::tempdir().expect("临时目录");
    let mut config = WikiConfig::with_path(tmp.path().join("rss-probe.db"));
    // 与规模档用例一致：2 条读连接，避免池大小成为额外变量。
    config.read_pool_size = 2;
    let store = WikiStore::open_with_config(config).expect("打开 store");

    let seed_started = Instant::now();
    let mut start = 0usize;
    while start < n {
        let end = (start + SEED_BATCH).min(n);
        let batch: Vec<WikiEntry> = (start..end)
            .map(|i| make_entry(&format!("seed-{i}"), dim_vec(i as u64)))
            .collect();
        store.insert_batch(batch).await.expect("seed 灌入");
        start = end;
    }
    let seed_elapsed = seed_started.elapsed();

    let mut registry = WikiWorkflowHandlers::new(store.clone(), ProgressiveSkillLoader::new(0.5))
        .into_registry(Arc::new(WorkflowSinks::default()));
    let task = registry
        .remove(&WorkflowKind::WikiIndexRebuild)
        .expect("WikiIndexRebuild handler 必须已注册");

    let context = WorkflowContext {
        cancelled: Arc::new(AtomicBool::new(false)),
        // 100K 档 debug 单次重建外推 < 1800s；RSS 探针不做超时截断，避免把
        // 「超时被杀」误记成正常峰值。
        deadline: Instant::now() + Duration::from_secs(7_200),
        attempt: 1,
    };

    let rebuild_started = Instant::now();
    let output = task
        .run_async(&[], &context)
        .await
        .expect("RSS 探针：重建必须成功");
    let rebuild_elapsed = rebuild_started.elapsed();

    let attempts = output
        .metrics
        .iter()
        .find(|(k, _)| k == "rebuild_attempts")
        .map(|(_, v)| *v)
        .unwrap_or_default();
    assert_eq!(attempts, 1.0, "本次必须真实触发一次重建");

    eprintln!(
        "[rss-probe n={n}] route={route:?} seed={seed_elapsed:?} rebuild={rebuild_elapsed:?} \
         entries={} attempts={attempts} pid={}",
        output
            .metrics
            .iter()
            .find(|(k, _)| k == "total_entries")
            .map(|(_, v)| *v)
            .unwrap_or_default(),
        std::process::id()
    );

    // 显式 drop，确保进程退出前的资源释放路径不产生额外 panic 噪声。
    drop(store);
    drop(tmp);
}
