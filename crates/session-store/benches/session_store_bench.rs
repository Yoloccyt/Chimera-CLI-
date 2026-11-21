//! session_store_bench — 单条直写 vs CBMR 微批写 + WAL 崩溃恢复回放基准
//!
//! 对应任务: **P2-T2**（手册 W9 T-07 / ADR-108;T8/T9 固定 n 单次采样模式）
//!
//! # 指标
//!
//! - **syscall_reduction_pct（Windows 代理指标 = 写操作计数对比）**:
//!   单条直写 N 条 = N 次 SQLite 写事务;微批写 N 条 = ceil(N/64) 次。
//!   `syscall_reduction_pct = (1 - batch_count/single_count) * 100`。
//!   门禁要求 ≥80%（64 批下理论值 = 1 - 16/1024 ≈ 98.4%）。
//! - **wal_replay_seconds（预研指标）**:微批写 → 重开恢复（截断校验）
//!   → 全量回放的墙钟耗时。
//!
//! # 模式
//!
//! `syscall_reduction_probe` / `wal_replay_probe` 为固定 n 单次采样
//! （T8/T9 模式,打印到 stdout）,criterion 其余组为迭代基准。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench code idiom; E-5 targets production code
use criterion::{criterion_group, criterion_main, Criterion};
use session_store::{
    CbmrWriter, EventRow, Offset, SegmentId, SessionEvent, SessionId, StoreConfig, TreeIndex,
};
// ADR-328 W3-1：SegmentWriter 已从 crate 根摘除 ⇒ bench 改走模块路径
use session_store::segment::SegmentWriter;
use std::time::Instant;

/// 固定采样规模（T8/T9 固定 n 单次采样）
const PROBE_N: usize = 1024;
/// 微批上限（与 StoreConfig::default().batch_size 一致）
const BATCH_SIZE: usize = 64;

fn ev(i: u64) -> SessionEvent {
    SessionEvent::with_payload(format!("ev-{i}"), vec![i as u8])
}

fn current_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("构建 tokio runtime")
}

/// T8/T9 固定 n 单次采样:打印 syscall_reduction_pct（门禁 ≥80%）
fn probe_syscall_reduction() -> (u64, u64, f64) {
    let rt = current_thread_runtime();
    let n = PROBE_N;

    // --- 单条直写:N 条 = N 次 SQLite 写事务 ---
    let tree = TreeIndex::open_in_memory().expect("内存树索引");
    let sid = SessionId::new("probe-single");
    let seg_id = SegmentId::new("probe-seg");
    for i in 0..n {
        let row = EventRow {
            offset: i as u64,
            session_id: sid.clone(),
            segment_id: seg_id.clone(),
            event: ev(i as u64),
        };
        tree.insert_events(&[row]).expect("单条直写");
    }
    let single_count = tree.transaction_count();

    // --- 微批写:N 条 = ceil(N/64) 次 SQLite 写事务 ---
    let dir = tempfile::tempdir().expect("临时目录");
    let mut cfg = StoreConfig::with_dir(dir.path());
    cfg.spawn_flush_loop = false; // 确定性:仅满批触发
    let writer = CbmrWriter::new(cfg).expect("CbmrWriter");
    rt.block_on(async {
        for i in 0..n {
            writer
                .append(&sid, ev(i as u64))
                .await
                .expect("微批 append");
        }
    });
    let batch_count = writer.transactions();

    let pct = (1.0 - batch_count as f64 / single_count as f64) * 100.0;
    println!("\n================ syscall_reduction_pct 采样 (n={n}) ================");
    println!("single_write_count = {single_count}   (单条直写: N 条 = N 次 SQLite 写)");
    println!("batch_write_count  = {batch_count}   (CBMR 微批: ceil(N/{BATCH_SIZE}) 次)");
    println!("syscall_reduction_pct = {pct:.2}%  (门禁: ≥80%)");
    println!("=====================================================================\n");
    (single_count, batch_count, pct)
}

/// T8/T9 固定 n 单次采样:打印 WAL 崩溃恢复回放耗时（预研指标）
fn probe_wal_replay() -> f64 {
    let rt = current_thread_runtime();
    let dir = tempfile::tempdir().expect("临时目录");
    let n = 4096usize;
    let sid = SessionId::new("probe-replay");

    let start = Instant::now();
    // 阶段 1:微批写 n 条
    let mut cfg = StoreConfig::with_dir(dir.path());
    cfg.spawn_flush_loop = false;
    let writer = CbmrWriter::new(cfg).expect("CbmrWriter");
    rt.block_on(async {
        for i in 0..n {
            writer
                .append(&sid, ev(i as u64))
                .await
                .expect("微批 append");
        }
    });
    // 阶段 2:drop 模拟崩溃后重启,重开段(截断校验)+ 树索引
    drop(writer);
    let tree = TreeIndex::open(&dir.path().join("sessions.sqlite3"), 0).expect("重开树索引");
    let _recovered = SegmentWriter::open_or_create(dir.path(), &sid, 0, 0).expect("重开段");
    // 阶段 3:全量回放(树索引读回)
    let stored = tree.read_events(&sid, None).expect("全量回放");
    assert_eq!(stored.len(), n, "崩溃恢复后事件数必须完整");
    let elapsed = start.elapsed();

    println!("\n================ wal_replay_seconds 采样 (n={n}) ================");
    println!(
        "wal_replay_seconds = {:.6}  (微批写 + 重开恢复 + 全量回放,墙钟)",
        elapsed.as_secs_f64()
    );
    println!("==================================================================\n");
    elapsed.as_secs_f64()
}

/// 固定 n 单次采样组（T8/T9 模式,非迭代基准）
fn probe_metrics(_c: &mut Criterion) {
    probe_syscall_reduction();
    probe_wal_replay();
}

/// 单条直写基准:每事件一次 SQLite 事务的耗时（写路径基线）
///
/// # WHY 每迭代新建内存树
/// events 主键 = (session_id, offset);criterion 的 `iter` 测量机制会
/// 重复调用闭包,复用同一树索引必然第二次迭代起 UNIQUE 冲突。
/// 每次迭代新建内存树保证数据隔离（建表开销两边基准对称,对比公平）。
fn bench_single_write(c: &mut Criterion) {
    let rt = current_thread_runtime();
    let sid = SessionId::new("bench-single");
    let seg_id = SegmentId::new("bench-seg");
    c.bench_function("single_write_per_event_txn", |b| {
        b.iter(|| {
            let tree = TreeIndex::open_in_memory().expect("内存树索引");
            for i in 0..BATCH_SIZE {
                let row = EventRow {
                    offset: i as u64,
                    session_id: sid.clone(),
                    segment_id: seg_id.clone(),
                    event: ev(i as u64),
                };
                tree.insert_events(&[row]).expect("单条直写");
            }
            tree.transaction_count()
        })
    });
    drop(rt);
}

/// 微批写基准:64 条攒批 + 1 次 flush 的耗时（写路径优化后基线）
///
/// # WHY 每迭代新会话
/// 事件 offset 按会话从 0 起,复用同一会话每次迭代会写相同
/// (session_id, offset) → UNIQUE 冲突;新会话隔离迭代间数据。
fn bench_microbatch(c: &mut Criterion) {
    let rt = current_thread_runtime();
    let dir = tempfile::tempdir().expect("临时目录");
    let mut cfg = StoreConfig::with_dir(dir.path());
    cfg.spawn_flush_loop = false;
    let writer = CbmrWriter::new(cfg).expect("CbmrWriter");
    c.bench_function("microbatch_write_64_in_one_flush", |b| {
        let mut iter = 0u64;
        b.iter(|| {
            let sid = SessionId::new(format!("bench-micro-{iter}"));
            iter += 1;
            rt.block_on(async {
                for i in 0..BATCH_SIZE {
                    writer
                        .append(&sid, ev(i as u64))
                        .await
                        .expect("微批 append");
                }
            });
            writer.transactions()
        })
    });
    drop(rt);
}

/// WAL 崩溃恢复回放基准:写 → 重开 → 全量读回的完整循环
fn bench_wal_replay(c: &mut Criterion) {
    let rt = current_thread_runtime();
    c.bench_function("wal_replay_cycle", |b| {
        b.iter(|| {
            let dir = tempfile::tempdir().expect("临时目录");
            let sid = SessionId::new("bench-replay");
            let mut cfg = StoreConfig::with_dir(dir.path());
            cfg.spawn_flush_loop = false;
            let writer = CbmrWriter::new(cfg).expect("CbmrWriter");
            rt.block_on(async {
                for i in 0..64 {
                    writer.append(&sid, ev(i as u64)).await.expect("append");
                }
            });
            drop(writer);
            let tree = TreeIndex::open(&dir.path().join("sessions.sqlite3"), 0).expect("重开");
            let stored = tree.read_events(&sid, None).expect("回放");
            assert_eq!(stored.len(), 64);
            stored.len()
        })
    });
    drop(rt);
}

/// 跨会话并行 flush 基准（ADR-328 S5-7,W5-7 记录项——不设门【待验证】）
///
/// 对照组 = `bench_microbatch`（单会话 64 条,串行路径）;本基准 = 8 会话 × 8 条
/// 交错 append 后一次显式 flush(并行组路径:IoBudget 额度 4 + OrderedCollector
/// 提交序归位 + 组自治执行)。同轮同机配对才可比,数字只入执行报告不进阈值表。
fn bench_microbatch_parallel(c: &mut Criterion) {
    let rt = current_thread_runtime();
    let dir = tempfile::tempdir().expect("临时目录");
    let mut cfg = StoreConfig::with_dir(dir.path());
    cfg.spawn_flush_loop = false;
    cfg.batch_size = 1024; // 不满批——由显式 flush 一次性并行处理 64 条
    let writer = CbmrWriter::new(cfg).expect("CbmrWriter");
    c.bench_function("microbatch_parallel_8sessions_flush", |b| {
        let mut iter = 0u64;
        b.iter(|| {
            let base = iter * 100;
            iter += 1;
            let sids: Vec<SessionId> = (0..8)
                .map(|i| SessionId::new(format!("bench-par-{iter}-{i}")))
                .collect();
            rt.block_on(async {
                // 8 会话交错 append（组 = 单会话切片;交错保证一次 flush 出 8 组）
                for round in 0..8u64 {
                    for sid in &sids {
                        writer
                            .append(sid, ev(base + round))
                            .await
                            .expect("append");
                    }
                }
                writer.flush().await.expect("并行 flush");
            });
        })
    });
    drop(rt);
}

/// 读连接池基准（ADR-328 S5-7,W5-7 记录项——不设门【待验证】）
///
/// 对照 = `read_pool_read_1`（单读者连接）;并行组 = `read_pool_read_4`
/// （4 读者轮询）。预写 256 条后反复全量读回——衡量 WAL 多读者对纯读
/// 吞吐的影响（单任务轮询下池轮询生效,真并发收益由负载决定）。
fn bench_read_pool_read(c: &mut Criterion) {
    for pool in [1usize, 4] {
        let rt = current_thread_runtime();
        let dir = tempfile::tempdir().expect("临时目录");
        let mut cfg = StoreConfig::with_dir(dir.path());
        cfg.read_pool_size = pool;
        cfg.spawn_flush_loop = false;
        let sid = SessionId::new("bench-pool-read");
        let writer = rt.block_on(async {
            let w = CbmrWriter::new(cfg).expect("CbmrWriter");
            for i in 0..256u64 {
                w.append(&sid, ev(i)).await.expect("append");
            }
            w.flush().await.expect("flush");
            w
        });
        c.bench_function(&format!("read_pool_read_256_events_pool{pool}"), |b| {
            b.iter(|| {
                let stored = rt
                    .block_on(async { writer.read_events(&sid, None).await })
                    .expect("读回");
                stored.len()
            })
        });
        drop(writer);
        drop(rt);
    }
}

/// 读池**真并发**基准（ADR-329 W-E,回填 ADR-328 D5c【待验证】——不设门）
///
/// # 与 `bench_read_pool_read` 的区别（对照组设计）
/// 后者是**单任务轮询**（current_thread + 顺序 read_events）——W5-7 首轮
/// 实测 pool4 比 pool1 慢 2.4×（读者连接各自冷页缓存 + 轮询切换开销）。
/// 本基准改为 **multi-thread runtime + N 任务并发 replay**：4 个会话同时
/// 回放（各走独立读者连接）,这才是读池的目标负载形状——「并发读者」
/// （多会话同时回放,如 ADR-292 threads 404 恢复的多线程并发场景）。
///
/// # 判定
/// 若真并发下 pool4 ≤ pool1,则 D5c 负向发现被限定为「单任务轮询」场景,
/// 读池的并发价值实证成立;若 pool4 仍慢,则负向发现升级为「读池在该负载
/// 下无收益」,需重审 read_pool_size 默认值。
fn bench_read_pool_concurrent_replay(c: &mut Criterion) {
    for pool in [1usize, 4] {
        // WHY multi-thread runtime:单线程 runtime 会序列化 task（ADR-329 W-E
        // 移植自 chimera-cli/benches/config_concurrency_bench.rs 的样板）。
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio multi-thread runtime");
        let dir = tempfile::tempdir().expect("临时目录");
        let mut cfg = StoreConfig::with_dir(dir.path());
        cfg.read_pool_size = pool;
        cfg.spawn_flush_loop = false;
        // 4 个会话各 256 条,并发回放的目标数据面
        let sids: Vec<SessionId> = (0..4)
            .map(|i| SessionId::new(format!("bench-pool-replay-{pool}-{i}")))
            .collect();
        let writer = rt.block_on(async {
            let w = CbmrWriter::new(cfg).expect("CbmrWriter");
            for sid in &sids {
                for i in 0..256u64 {
                    w.append(sid, ev(i)).await.expect("append");
                }
            }
            w.flush().await.expect("flush");
            w
        });
        let mut group = c.benchmark_group("read_pool_concurrent_replay");
        group.sample_size(10); // 并发回放较重,降采样防单 bench 超时（样板惯例）
        group.bench_function(&format!("4_sessions_replay_pool{pool}"), |b| {
            b.iter(|| {
                rt.block_on(async {
                    // 4 任务并发,每任务回放一个会话（纯读,走读池轮询）
                    let mut handles = Vec::with_capacity(sids.len());
                    for sid in &sids {
                        let w = writer.clone();
                        let sid = sid.clone();
                        handles.push(tokio::spawn(async move {
                            w.replay_session(&sid, Offset::new(0, 0)).await
                        }));
                    }
                    let total: usize = futures::future::join_all(handles)
                        .await
                        .into_iter()
                        .map(|r| {
                            r.expect("并发回放任务 panic")
                                .expect("replay_session 成功")
                                .len()
                        })
                        .sum();
                    total
                })
            })
        });
        group.finish();
        drop(writer);
        drop(rt);
    }
}

criterion_group!(
    benches,
    probe_metrics,
    bench_single_write,
    bench_microbatch,
    bench_wal_replay,
    bench_microbatch_parallel,
    bench_read_pool_read,
    bench_read_pool_concurrent_replay
);
criterion_main!(benches);
