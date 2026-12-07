//! HNSW 重建三条正确性不变式的集成测试（`crates/repo-wiki/src/store/hnsw.rs`）
//!
//! # 为什么需要本文件
//! `store/hnsw.rs` 的三条不变式从未在 Rayon 分支（n ≥ 10_000）之外被系统验证，
//! 现有集成测试的规模上限是 1_200 条（`tests/store_read_hardening.rs:27`）。本文件
//! 在默认档 n = 1_200 上把三条不变式钉成**可判别**的断言（不加 `#[ignore]`）：
//!
//! 1. **单飞**（`store/hnsw.rs:106` `hnsw_rebuild_lock`）：N 路并发重建只产生 1 次真实重建；
//! 2. **epoch 闸门**（`store/hnsw.rs:388`）：构建期间 epoch 前移 ⇒ 快照被丢弃并基于
//!    新 epoch 重试，最终索引含全部后到写入；
//! 3. **取消哨兵**（`store/hnsw.rs:59-63` + `:245`/`:249`）：被 drop 的重建 future
//!    不得让孤儿 `spawn_blocking` 闭包发布任何索引。
//!
//! 以及重试耗尽后的**降级双分支**（`store/hnsw.rs:146-157`）：有索引 ⇒ `Ok(())`，
//! 无索引 ⇒ fail-closed `HnswRebuildExhausted`。
//!
//! # 入口方案（路径 B：直调 handler）
//! `ensure_hnsw_index` / `ensure_hnsw_index_for_workflow` / `hnsw_built_epoch` 全是
//! `pub(crate)`，集成测试无法直调，故经生产 handler `WikiIndexRebuildTask::run_async`
//! 进入。选路径 B 而非 `WikiWorkflowPort::submit` 的理由：
//! 1. 绕过端口资源门（`workflow/mod.rs:138` `cpu_concurrency = 8` 信号量会把 N > 8
//!    串行化，测到的就成了信号量而非 `hnsw_rebuild_lock`）；
//! 2. `current_cpu_task_kind()`（`workflow/mod.rs:360-364`）在无 task-local 作用域时
//!    `unwrap_or(TaskKind::Generic)`，与 `WorkflowPortConfig::default().cpu_task_kind`
//!    **逐字一致** ⇒ Rayon 路由判定不受影响；
//! 3. `WorkflowContext`（`workflow_contract.rs:313-321`）字段全 `pub` ⇒ 可确定性控制
//!    取消，无 `sleep` + `abort` 彩票；
//! 4. 单飞断言只能由 `hnsw_rebuild_lock` 解释 ⇒ 鉴别力最强。
//!
//! # 关键语义（决定断言写法）
//! - `RebuildSnapshot` 只有 `total` / `initial_build` / `stale_index` / `failures`
//!   四字段，**无 `success`**（`metrics.rs:127-149`）；
//! - **`failures` 只记真正的错误**：`store/hnsw.rs:135` 的 `Ok(false)`（epoch 被超越**或**被取消）
//!   走 `record_rebuild_discarded(reason)` ⇒ 只计 `total` 与原因计数，**不动** `failures`
//!   （ADR-359 D-06）；`failures` 是「重建出错」的唯一计数，**绝不**当背压计数用；
//! - epoch 只能间接观测：`hnsw_built_epoch` 是 `pub(crate)`，但 `handler.rs:366` 的
//!   `output_digest = sha256_hex(format!("hnsw:{epoch}:{entries}"))` 且 `sha256_hex` 是
//!   `pub` ⇒ 可对候选 epoch 复算比对反解（见 [`solve_built_epoch`]）；
//! - `insert_batch` 的 `epoch_delta` **恒为 1**（`writer.rs:812`），单条 `insert` 也是 1
//!   （`writer.rs:475`）⇒ 推进 K 个 epoch 必须 **K 次独立写调用**，不能靠一个大 batch；
//! - 读连接硬屏障：`read_pool_size = 1` 时所有读路径串行在同一把 `Mutex`
//!   （`reads.rs:704-707` `next_reader.fetch_add(1) % len` + `pool[idx].lock()`）⇒ 可用
//!   [`hold_read_conn`] 阻塞占住，实现确定性时序控制（不靠 sleep 碰运气）。

#![allow(clippy::unwrap_used, clippy::expect_used, deprecated)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nexus_contracts::workflow_contract::{
    WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowTask,
};
use repo_wiki::workflow::handler::{sha256_hex, WikiWorkflowHandlers, WorkflowSinks};
use repo_wiki::{ProgressiveSkillLoader, RebuildSnapshot, WikiConfig, WikiEntry, WikiStore};
use tokio::sync::{mpsc, Barrier};

/// 向量维度（与 `WikiConfig::with_path` 的 `vector_dim = 512` / `CLV::DIMENSION` 对齐）。
const DIM: usize = 512;

/// 默认档条目数。与 `tests/store_read_hardening.rs:27` 的 `REBUILD_WINDOW_ENTRIES`
/// 同值：debug 下 HNSW 建图需数秒，足够覆盖「构建期间并发写」与「构建中取消」窗口。
const SEED_ENTRIES: usize = 1_200;

/// seed 分批大小（沿用 `store_read_hardening.rs:63-65` 先例）。
///
/// WHY 400：`insert_batch` 的 `epoch_delta` 恒为 1（`writer.rs:812`），批大小只影响
/// 内存峰值，**不影响 epoch 语义**。⇒ `seed(1_200)` 恰好推进 3 个 epoch。
const SEED_BATCH: usize = 400;

/// `MAX_REBUILD_ATTEMPTS`（`store/hnsw.rs:55`）—— 重试耗尽阈值，用例 4a/4b 据此断言。
const MAX_REBUILD_ATTEMPTS: u64 = 4;

/// 写风暴的写入间隔 —— 用例 4a/4b 共用。
///
/// WHY 必须限速（否则测试自身失控）：`insert` 是 µs 级 SQLite 写入，HNSW 建图是秒级
/// （`SEED_ENTRIES = 1_200` 实测 `duration_ms = 6743`）。两者速率差 6 个数量级，无上限的
/// `while !stop { insert }` 会在**单次重建窗口内**插入数万条 ⇒ 快照膨胀 ⇒ 建图更慢
/// ⇒ 窗口更长 ⇒ 插入更多，形成正反馈失控（实测 4 次尝试叠加超 500s 被 SIGTERM）。
///
/// 风暴的目的是「让每次重建期间 epoch 都前移」，而 `epoch_delta` 恒为 1
/// （`writer.rs:812`）⇒ 每个窗口几十条即足够，不需要无限量。20ms 把速率压到约
/// 50 条/秒：单次 6.7s 窗口内约 335 条，快照膨胀可控（1_200 → ~1_535，
/// 建图耗时增幅约 28%）。
const STORM_WRITE_INTERVAL: Duration = Duration::from_millis(20);

/// 确定性伪随机向量（与 `tests/store_read_hardening.rs:29-40` 同款）。
///
/// # 参数
/// - `seed`：条目序号；质数模 `100_003` 保证 `seed ∈ [0, 100_003)` 内向量唯一。
///
/// # 返回
/// `DIM` 维 `f32` 向量（近共线但可区分）。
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

/// 构造一条 `WikiEntry`。
///
/// # 参数
/// - `id`：条目 ID（同时用于 title/content，使 FTS sparse 通道可独立命中）；
/// - `embedding`：512 维向量。
///
/// # 返回
/// `tags = ["l5-hnsw"]` 的新条目（时间戳由 `WikiEntry::new` 自动填充）。
fn make_entry(id: &str, embedding: Vec<f32>) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("content {id}"),
        vec!["l5-hnsw".into()],
        embedding,
    )
}

/// 分批 seed 条目。
///
/// # 参数
/// - `store`：目标 store；
/// - `n`：条目总数。
///
/// # WHY 分批（`SEED_BATCH = 400`）
/// `insert_batch` 的 `epoch_delta` 恒为 1（`writer.rs:812`），批大小只影响内存峰值，
/// 不影响 epoch 语义；分批避免单批过大。**注意**：本函数推进
/// `n.div_ceil(SEED_BATCH)` 个 epoch，调用方在反解 epoch 上界时必须计入。
async fn seed(store: &WikiStore, n: usize) {
    let batch: Vec<WikiEntry> = (0..n)
        .map(|i| make_entry(&format!("seed-{i}"), dim_vec(i as u64)))
        .collect();
    for chunk in batch.chunks(SEED_BATCH) {
        store.insert_batch(chunk.to_vec()).await.unwrap();
    }
}

/// `seed(n)` 触发的写调用次数（= 推进的 epoch 数）。
///
/// # 参数
/// - `n`：条目总数。
///
/// # 返回
/// `n.div_ceil(SEED_BATCH)`（每批 `insert_batch` 的 `epoch_delta` 恒为 1）。
fn seed_writes(n: usize) -> usize {
    n.div_ceil(SEED_BATCH)
}

/// 生产 handler（与 `handler.rs:560` 内嵌单测同源；与 L10 组合根用同一份
/// `into_registry`）。
///
/// # 参数
/// - `store`：已 seed 的 store。
///
/// # 返回
/// 注册表中的 `WorkflowKind::WikiIndexRebuild` 执行体（`Arc<dyn WorkflowTask>`）。
///
/// # WHY 取 registry 里的那份而非自造
/// 锁的就是生产装配面：自造 handler 等于测自己写的胶水，鉴别力归零。
fn rebuild_task(store: &WikiStore) -> Arc<dyn WorkflowTask> {
    let mut registry = WikiWorkflowHandlers::new(store.clone(), ProgressiveSkillLoader::new(0.5))
        .into_registry(Arc::new(WorkflowSinks::default()));
    registry
        .remove(&WorkflowKind::WikiIndexRebuild)
        .expect("WikiIndexRebuild handler 必须已注册")
}

/// 构造 `WorkflowContext`（字段全 `pub`，`workflow_contract.rs:313-321`）。
///
/// # 参数
/// - `budget`：距今的 deadline 预算。
///
/// # 返回
/// `cancelled = false` / `deadline = Instant::now() + budget` / `attempt = 1` 的上下文。
///
/// # WHY `cancelled` 恒 false
/// 取消路径由 `deadline` 驱动（`handler.rs:347` 的 `timeout_at` 到期 = drop 重建
/// future → `store/hnsw.rs:59-63` 置位 `cancel_flag`），与协作旗标无关；
/// 用 deadline 可确定性控制取消时点，无 `sleep` + `abort` 彩票。
fn ctx(budget: Duration) -> WorkflowContext {
    WorkflowContext {
        cancelled: Arc::new(AtomicBool::new(false)),
        deadline: Instant::now() + budget,
        attempt: 1,
    }
}

/// 读连接硬屏障 —— 占住唯一读连接直到 `release` 收到信号。
///
/// # 参数
/// - `store`：**必须**以 `read_pool_size = 1` 打开（否则屏障无法饱和读路径）。
///
/// # 返回
/// 放行信号发送端；`send(())` 后屏障线程归还读连接。
///
/// # WHY 可行
/// `read_pool_size = 1` 时所有读路径串行在同一把 `Mutex`
/// （`reads.rs:704-707` 的 `next_reader.fetch_add(1) % len` + `pool[idx].lock()`，
/// `len == 1` ⇒ `idx` 恒 0）。`with_read_conn_sync`（`reads.rs:698`）在锁内执行闭包，
/// 闭包内 `blocking_recv` 即可确定性占住该连接，使后续 `count()` /
/// `snapshot_current_embeddings()` 阻塞。
fn hold_read_conn(store: &WikiStore) -> mpsc::Sender<()> {
    let (tx, mut rx) = mpsc::channel::<()>(1);
    let store = store.clone();
    tokio::task::spawn_blocking(move || {
        let _ = store.with_read_conn_sync(|_conn| {
            // 锁内阻塞：屏障在此处确定性占住唯一读连接。
            let _ = rx.blocking_recv();
            Ok(())
        });
    });
    tx
}

/// 断言读连接屏障已就位（前置条件断言，失败即响亮报错 —— 不是彩票）。
///
/// # 参数
/// - `store`：`read_pool_size = 1` 的 store；
/// - `what`：调用点标识，写进失败信息便于定位。
///
/// # WHY 轮询 + 断言
/// `hold_read_conn` 是异步起线程的，占锁时点不可预先断言。轮询「`count()` 必须
/// 超时」直到成立，即把「屏障已就位」变成**已验证的前置条件**，而不是靠固定 sleep
/// 碰运气；始终不成立则 panic，绝不静默降级。
///
/// # 副作用
/// 每次超时探测会留下一个排队中的 `spawn_blocking` COUNT(*) 任务；屏障放行后它们
/// 依次执行完毕，不影响被测语义。
async fn assert_read_conn_saturated(store: &WikiStore, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saturated = false;
    while Instant::now() < deadline {
        if tokio::time::timeout(Duration::from_millis(150), store.count())
            .await
            .is_err()
        {
            saturated = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        saturated,
        "[{what}] 读连接屏障未就位：read_pool_size=1 下 count() 5s 内从未阻塞。\
         前置条件不成立，后续时序断言全部无意义（hold_read_conn 未占住唯一读连接，\
         或 read_pool_size 不是 1）"
    );
}

/// 反解 `hnsw_built_epoch`。
///
/// # 背景
/// `hnsw_built_epoch` 是 `pub(crate)`（`store/hnsw.rs:170`），集成测试无法直读；
/// 但 `handler.rs:366` 的 `output_digest = sha256_hex(format!("hnsw:{epoch}:{entries}"))`
/// 且 `sha256_hex` 是 `pub`（`handler.rs:44`）⇒ 对候选 epoch 复算比对即可反解。
///
/// # 参数
/// - `digest`：handler 返回的 `WorkflowOutput::output_digest`；
/// - `entries`：同一 output 的 `total_entries` metric（`handler.rs:343` 的 `count()` 值）；
/// - `upper`：候选 epoch 上界（**必须 ≥ 实际 epoch**）。
///
/// # 返回
/// - `Some(usize::MAX)`：digest 对应 `"unchanged"` 哨兵（`handler.rs:358`，从未成功构建）；
/// - `Some(epoch)`：`0..=upper` 内唯一匹配的 epoch；
/// - `None`：`0..=upper` 内无匹配（上界给小了，或 `entries` 传错）。
///
/// # WHY 先试 "unchanged"
/// `handler.rs:354-358` 在 `hnsw_built_epoch()` 为 `None` 时写入字符串 `"unchanged"`，
/// 与任何数字 epoch 都不冲突，故先试哨兵可把「从未发布」与「已发布」明确分开。
fn solve_built_epoch(digest: &str, entries: u32, upper: usize) -> Option<usize> {
    if sha256_hex(format!("hnsw:unchanged:{entries}").as_bytes()) == digest {
        return Some(usize::MAX);
    }
    (0..=upper).find(|epoch| sha256_hex(format!("hnsw:{epoch}:{entries}").as_bytes()) == digest)
}

/// 从 `WorkflowOutput::metrics` 取一个指标值。
///
/// # 参数
/// - `output`：handler 产出；
/// - `key`：指标键（`handler.rs:370-377` 产出 `total_entries` / `rebuild_attempts`
///   / `duration_ms`）。
///
/// # 返回
/// 指标值；键缺失即 panic（`handler.rs` 的 metric 集合是契约面，缺失必须响亮）。
fn metric(output: &WorkflowOutput, key: &str) -> f64 {
    output
        .metrics
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| *value)
        .unwrap_or_else(|| {
            panic!(
                "WorkflowOutput.metrics 缺少 `{key}`；实测 keys = {:?}",
                output.metrics.iter().map(|(k, _)| k).collect::<Vec<_>>()
            )
        })
}

/// 读重建计数快照（`store.metrics().rebuilds.snapshot()`，`metrics.rs:142`）。
fn rebuild_snapshot(store: &WikiStore) -> RebuildSnapshot {
    store.metrics().rebuilds.snapshot()
}

/// 用例 1：8 路并发 `run_async` 只产生 1 次真实重建（单飞闸）。
///
/// # 锁什么
/// `store/hnsw.rs:106` 的 `hnsw_rebuild_lock`（`tokio::sync::Mutex`，跨 await 持有）
/// 必须把 8 路并发压成 1 次重建。**只有这把锁能解释 `total` 增量 == 1**，
/// 故本用例的鉴别力最强。
///
/// # 前置
/// 空 store + `seed(1_200)`；`read_pool_size` 默认 2；**无并发写**。
///
/// # 通过标准
/// - `rebuilds.total` 增量 == 1
/// - `rebuilds.initial_build` 增量 == 1
/// - `rebuilds.failures` 增量 == 0（无并发写不应有任何 `Ok(false)` 丢弃）
/// - 8 个 `output_digest` **全等**（证明 8 路读到同一 `hnsw_built_epoch`，
///   排除「各自建图但只 1 路发布」的替代解释）
/// - 每个 output 的 `total_entries` == 1200.0、`rebuild_attempts` == 1.0
///
/// # WHY 用 `Barrier` 对齐起跑
/// handler 在 `handler.rs:342` 同步读 `rebuilds_before`；`Barrier(8)` 保证 8 路在
/// 微秒级同时进入 `run_async`，使「每路的 `rebuild_attempts` 都等于 1」成为确定性
/// 结果（否则晚到的一路可能在建图完成后才读 `rebuilds_before`，增量变 0）。
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn single_flight_concurrent_rebuilds_record_exactly_one_attempt() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("single-flight.db"));
    config.read_pool_size = 2;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, SEED_ENTRIES).await;

    let before = rebuild_snapshot(&store);
    let task = rebuild_task(&store);
    let barrier = Arc::new(Barrier::new(8));

    let mut handles = Vec::with_capacity(8);
    for _ in 0..8 {
        let task = Arc::clone(&task);
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let context = ctx(Duration::from_secs(300));
            task.run_async(&[], &context).await
        }));
    }

    // 顺序 await 收集（repo-wiki dev-deps 无 futures，不用 join_all）。
    let mut outputs = Vec::with_capacity(8);
    for handle in handles {
        outputs.push(
            handle
                .await
                .expect("并发重建 task join 失败")
                .expect("并发重建应全部成功"),
        );
    }
    let after = rebuild_snapshot(&store);

    let total_delta = after.total.saturating_sub(before.total);
    let initial_delta = after.initial_build.saturating_sub(before.initial_build);
    let failure_delta = after.failures.saturating_sub(before.failures);

    eprintln!(
        "[single_flight] total+={total_delta} initial_build+={initial_delta} \
         stale_index+={} failures+={failure_delta} duration_ms={}",
        after.stale_index.saturating_sub(before.stale_index),
        metric(&outputs[0], "duration_ms"),
    );

    assert_eq!(
        total_delta, 1,
        "单飞闸（store/hnsw.rs:106 hnsw_rebuild_lock）必须把 8 路并发压成 1 次重建；\
         若为 8 说明锁缺失或被绕过"
    );
    assert_eq!(
        initial_delta, 1,
        "空 store 首次重建的 reason 必须是 InitialBuild（store/hnsw.rs:120-125）；\
         实测 initial_build 增量 {initial_delta}"
    );
    assert_eq!(
        failure_delta, 0,
        "无并发写时不应有任何 Ok(false) 丢弃（store/hnsw.rs:135 会把 Ok(false) \
         也计入 failures）；实测 failures 增量 {failure_delta}"
    );

    let first_digest = outputs[0].output_digest.clone();
    for (idx, output) in outputs.iter().enumerate() {
        assert_eq!(
            output.output_digest, first_digest,
            "第 {idx} 路的 output_digest 与第 0 路不等：8 路必须读到同一 \
             hnsw_built_epoch（handler.rs:354-366）。digest 不等说明存在\
             「各自建图但只 1 路发布」或「epoch 读取时点分叉」的替代解释"
        );
        assert_eq!(
            metric(output, "total_entries"),
            SEED_ENTRIES as f64,
            "第 {idx} 路的 total_entries 必须等于 seed 条目数（handler.rs:343 count()）"
        );
        assert_eq!(
            metric(output, "rebuild_attempts"),
            1.0,
            "第 {idx} 路的 rebuild_attempts 必须为 1.0（handler.rs:359-365 \
             total 增量）；实测 {}",
            metric(output, "rebuild_attempts")
        );
    }

    // 反解出的 epoch 必须是真实数字（已发布），不能是 "unchanged" 哨兵。
    let solved = solve_built_epoch(
        &first_digest,
        SEED_ENTRIES as u32,
        seed_writes(SEED_ENTRIES) + 8,
    );
    assert!(
        matches!(solved, Some(epoch) if epoch != usize::MAX),
        "8 路共用的 digest 必须反解出已发布的 hnsw_built_epoch；实测 {solved:?}"
    );
}

/// 用例 2：构建期间 epoch 前移 ⇒ 快照在 `store/hnsw.rs:388` 被丢弃并基于新 epoch 重试。
///
/// # 锁什么
/// 「失效信号不可能丢失」：构建期间到达的写入使 `hnsw_epoch` 前移，发布前 epoch 校验
/// 拒绝过期结果（`Ok(false)`），`ensure_hnsw_index_inner` 基于最新 epoch 有界重试，
/// 最终索引含**全部**后到条目。
///
/// # 前置
/// `read_pool_size = 1` + 读连接屏障；`seed(1_200)`。
///
/// # 步骤
/// 1. [`hold_read_conn`] 占住唯一读连接 + [`assert_read_conn_saturated`] 断言屏障已就位；
/// 2. `tokio::spawn` 启动 `run_async`（其内部 `count()` 阻塞在屏障上）；
/// 3. `release.send(())` 放行；
/// 4. `sleep(120ms)` 等快照完成、进入 `spawn_blocking` 建图；
/// 5. **3 次独立 `insert`**（不是一次 `insert_batch`：`epoch_delta` 恒为 1，
///    `writer.rs:475`/`:812`）推进 epoch；
/// 6. await handler 结果。
///
/// # 通过标准（两层）
/// - **L1（确定性不变式）**：[`solve_built_epoch`] 反解出的 epoch ≠ `usize::MAX`（已发布）
///   且 ≥ 写操作总数 - 1（已含全部后到写入）；且 `hybrid_query` 能 dense 召回全部 3 个
///   `late-{i}` 条目（`dense_rank.is_some()`）。
/// - **L2（触发证据）**：`failures` 增量 ≥ 1 且 `total` 增量 ≥ 2。**L2 不满足必须 panic**
///   并明确说明前置条件未满足 —— 绝不允许假绿。
///
/// # WHY `solve_built_epoch` 用「写操作总数 + 8」作上界
/// 不依赖 `hnsw_epoch` 初值（`store.rs:371` 的初值对测试是实现细节），
/// 只用本用例自己数得清的写调用次数 + 余量。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_during_build_discards_stale_snapshot_and_retries() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("write-during-build.db"));
    config.read_pool_size = 1;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, SEED_ENTRIES).await;

    const LATE_WRITES: usize = 3;
    let total_writes = seed_writes(SEED_ENTRIES) + LATE_WRITES;

    let before = rebuild_snapshot(&store);

    let release = hold_read_conn(&store);
    assert_read_conn_saturated(&store, "write_during_build").await;

    let task = rebuild_task(&store);
    let handle = tokio::spawn(async move {
        let context = ctx(Duration::from_secs(300));
        task.run_async(&[], &context).await
    });

    release.send(()).await.expect("屏障放行信号应送达");
    tokio::time::sleep(Duration::from_millis(120)).await;

    // 3 次独立 insert ⇒ 推进 3 个 epoch（单次 insert 的 epoch_delta 恒为 1）。
    for i in 0..LATE_WRITES {
        store
            .insert(make_entry(&format!("late-{i}"), dim_vec(10_000 + i as u64)))
            .await
            .unwrap();
    }

    let output = handle
        .await
        .expect("重建 task join 失败")
        .expect("写入并发下重建应最终成功");
    let after = rebuild_snapshot(&store);

    let total_delta = after.total.saturating_sub(before.total);
    let failure_delta = after.failures.saturating_sub(before.failures);
    let stale_delta = after.stale_index.saturating_sub(before.stale_index);
    let entries = metric(&output, "total_entries") as u32;
    let solved = solve_built_epoch(&output.output_digest, entries, total_writes + 8);

    eprintln!(
        "[write_during_build] total+={total_delta} failures+={failure_delta} \
         initial_build+={} stale_index+={} entries={entries} solved_epoch={solved:?} \
         duration_ms={}",
        after.initial_build.saturating_sub(before.initial_build),
        after.stale_index.saturating_sub(before.stale_index),
        metric(&output, "duration_ms"),
    );

    // ---- L2（触发证据）先行：前置条件未满足必须响亮失败，绝不允许假绿 ----
    assert!(
        stale_delta >= 1 && total_delta >= 2,
        "前置条件未满足：后到写入未落在构建窗口内，本用例未验证 epoch 闸门。\
         请增大 N 或缩短 sleep。实测 stale_index 增量 = {stale_delta}、\
         total 增量 = {total_delta}（要求 stale_index ≥ 1 且 total ≥ 2）"
    );

    // ---- L1（确定性不变式）----
    assert!(
        matches!(solved, Some(epoch) if epoch != usize::MAX),
        "重建必须已发布索引（hnsw_built_epoch 不能仍是 usize::MAX 哨兵）；\
         反解结果 {solved:?}（entries = {entries}，上界 = {}）",
        total_writes + 8
    );
    let built_epoch = solved.expect("上面已断言 Some");
    assert!(
        built_epoch >= total_writes - 1,
        "发布的索引必须已含全部后到写入：反解 epoch = {built_epoch}，\
         写操作总数 = {total_writes}，要求 epoch ≥ {}",
        total_writes - 1
    );

    // 索引内容验证：3 个 late-{i} 必须全部被 dense 通道召回。
    for i in 0..LATE_WRITES {
        let id = format!("late-{i}");
        let probe = dim_vec(10_000 + i as u64);
        let results = store.hybrid_query("probe", Some(&probe), 8).await.unwrap();
        assert!(
            results
                .iter()
                .any(|hit| hit.doc_id == id && hit.dense_rank.is_some()),
            "dense 通道必须召回 {id}（后到写入被丢在 :284 epoch 闸门外 = 失效信号丢失）；\
             实测 {results:?}"
        );
    }
}

/// 用例 3：重建 future 被 drop ⇒ 孤儿 `spawn_blocking` 闭包读到哨兵 ⇒ **不发布任何索引**。
///
/// # 机制链（全部已核实）
/// `handler.rs:347` `timeout_at(from_std(context.deadline), rebuild)` 到期 = drop 重建
/// future → `store/hnsw.rs:249` `_cancel_guard` 随 drop → `:59-63` 置位 `cancel_flag`
/// → 孤儿闭包 `:241` / `:248` 读到 flag → `Ok(None)` → `:279-281` `Ok(false)`。
///
/// # 前置
/// `read_pool_size = 1` + 屏障；`seed(1_200)`。
///
/// # 通过标准
/// - handler 返回 `Err(WorkflowError::DeadlineExceeded)`；
/// - `rebuilds.total` 增量 == 0（被 drop 的 future 不得记录任何 attempt：
///   `record_rebuild` 只在 async 侧 `store/hnsw.rs:128/:136/:140` 调用）；
/// - 立即 `insert` 一条 `post-cancel` 推进 epoch（把「孤儿迟到发布」在 `:284` /
///   `publish_hnsw` 两处钉死）；
/// - `hybrid_query` 探针触发一次 dense 检索后，`initial_build` 增量 == 1、
///   `stale_index` 增量 == 0（探针重建的 reason 必须是 `InitialBuild` = 从未成功构建过）。
///
/// # 抓假绿设计
/// 若 release 下 1_200 条建图 < 1.5s，handler 会在 deadline 前成功返回 ⇒ 本用例以
/// `DeadlineExceeded` 断言响亮失败。**这是设计意图**：deadline 必须落在「快照完成」
/// 与「建图完成」之间，否则取消哨兵根本没被触发，测试就是假绿。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deadline_cancelled_rebuild_publishes_no_index() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("deadline-cancelled.db"));
    config.read_pool_size = 1;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, SEED_ENTRIES).await;

    let before = rebuild_snapshot(&store);

    let release = hold_read_conn(&store);
    assert_read_conn_saturated(&store, "deadline_cancelled").await;

    let task = rebuild_task(&store);
    let handle = tokio::spawn(async move {
        // 1.5s：足够 check_entry + count + 快照通过，远小于 1_200 条 debug 建图耗时。
        let context = ctx(Duration::from_millis(1_500));
        task.run_async(&[], &context).await
    });

    release.send(()).await.expect("屏障放行信号应送达");

    let result = handle.await.expect("重建 task join 失败");
    assert!(
        matches!(result, Err(WorkflowError::DeadlineExceeded)),
        "deadline=1.5s 下重建必须以 DeadlineExceeded 结束（handler.rs:347-349）。\
         实测 {result:?}。若为 Ok 说明 1_200 条建图耗时 < 1.5s，\
         取消哨兵根本未被触发 —— 请上调 SEED_ENTRIES 或下调 deadline 后重标定"
    );

    // 立即推进 epoch：把「孤儿迟到发布」在 :284 epoch 闸与 publish_hnsw 版本单调 CAS
    // 两处同时钉死。
    let probe = dim_vec(20_000);
    store
        .insert(make_entry("post-cancel", probe.clone()))
        .await
        .unwrap();

    let after_cancel = rebuild_snapshot(&store);
    let total_delta = after_cancel.total.saturating_sub(before.total);
    assert_eq!(
        total_delta, 0,
        "被 drop 的重建 future 不得记录任何 attempt（record_rebuild 只在 async 侧 \
         store/hnsw.rs:128/:136/:140 调用，孤儿闭包不记账）；实测 total 增量 {total_delta}"
    );

    // 探针触发一次 dense 检索（走 cpu_task_kind = None 路径，store/hnsw.rs:258 直建）。
    let results = store.hybrid_query("probe", Some(&probe), 8).await.unwrap();
    let after_probe = rebuild_snapshot(&store);
    let initial_delta = after_probe
        .initial_build
        .saturating_sub(before.initial_build);
    let stale_delta = after_probe.stale_index.saturating_sub(before.stale_index);

    eprintln!(
        "[deadline_cancelled] total+={total_delta} initial_build+={initial_delta} \
         stale_index+={stale_delta} failures+={}",
        after_probe.failures.saturating_sub(before.failures),
    );

    assert!(
        initial_delta == 1 && stale_delta == 0,
        "取消哨兵失效：探针重建的 reason 必须是 InitialBuild（store/hnsw.rs:120-125，\
         从未成功构建过）。若为 StaleIndex（initial_build 增量 0 / stale_index 增量 1）\
         说明孤儿闭包在取消后仍发布了索引。实测 initial_build 增量 = {initial_delta}、\
         stale_index 增量 = {stale_delta}"
    );
    assert!(
        results
            .iter()
            .any(|hit| hit.doc_id == "post-cancel" && hit.dense_rank.is_some()),
        "探针重建后的索引必须 dense 召回 post-cancel；实测 {results:?}"
    );
}

/// 用例 4a：有索引时 4 次重试耗尽 ⇒ 降级 `Ok(())`（`store/hnsw.rs:148-149`）。
///
/// # 步骤
/// 1. `read_pool_size = 4`（写风暴下不能饿死快照）+ `seed(1_200)`；
/// 2. **预热**：无并发写调一次 `run_async`，断言 `initial_build == 1`；
/// 3. 启动写风暴 task（`while !stop { store.insert(...) }`，`Arc<AtomicBool>` stop 标志）；
/// 4. 显式 `insert` 一次（保证 handler 入口不命中 `is_fresh` 快路径）；
/// 5. 调 `run_async`（deadline 给 300s），断言返回 `Ok`；
/// 6. `stop.store(true)` + await 风暴 task。
///
/// # 通过标准
/// - `total` 增量 **== 4**（恰好耗尽 `MAX_REBUILD_ATTEMPTS`）；若 < 4 说明写风暴未
///   覆盖全部尝试窗口；
/// - `failures` 增量 == 4；
/// - `rebuild_attempts` metric == 4.0；
/// - [`solve_built_epoch`] 反解出的 epoch **等于预热时的 epoch**（证明降级路径沿用了
///   既有索引，未把风暴后的新 epoch 发布出去）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_storm_exhausts_attempts_and_degrades_to_existing_index() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("storm-degrade.db"));
    config.read_pool_size = 4;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, SEED_ENTRIES).await;

    let task = rebuild_task(&store);

    // ---- 预热：无并发写，建立既有索引 ----
    let warm = task
        .run_async(&[], &ctx(Duration::from_secs(300)))
        .await
        .expect("预热重建应成功");
    let warm_snap = rebuild_snapshot(&store);
    assert_eq!(
        warm_snap.initial_build, 1,
        "预热必须是 InitialBuild（store/hnsw.rs:120-125）；实测 {}",
        warm_snap.initial_build
    );
    let warm_entries = metric(&warm, "total_entries") as u32;
    let warm_epoch = solve_built_epoch(
        &warm.output_digest,
        warm_entries,
        seed_writes(SEED_ENTRIES) + 8,
    )
    .expect("预热 digest 必须可反解出已发布 epoch");
    assert_ne!(
        warm_epoch,
        usize::MAX,
        "预热后 hnsw_built_epoch 不能仍是 usize::MAX 哨兵"
    );

    // ---- 写风暴 ----
    //
    // WHY 必须限速（否则测试自身失控）：`insert` 是 µs 级 SQLite 写入，而 HNSW 建图是
    // 秒级（SEED_ENTRIES=1_200 实测 6.7s）。无上限的风暴会在单次重建窗口内插入数万条
    // ⇒ 快照膨胀 ⇒ 建图更慢 ⇒ 窗口更长 ⇒ 插入更多，形成正反馈失控（实测 4 次尝试叠加
    // 超 500s）。风暴的目的是「让每次重建期间 epoch 都前移」，而 `epoch_delta` 恒为 1
    // （writer.rs:812）⇒ 每窗口几十条即足够。20ms 间隔把速率压到约 50 条/秒，
    // 单次 6.7s 窗口内约 335 条，快照膨胀可控（1_200 → ~1_535，建图耗时增幅约 28%）。
    let stop = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(AtomicUsize::new(0));
    let storm = {
        let store = store.clone();
        let stop = Arc::clone(&stop);
        let writes = Arc::clone(&writes);
        tokio::spawn(async move {
            let mut i = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let entry = make_entry(&format!("storm-{i}"), dim_vec(30_000 + i));
                if store.insert(entry).await.is_ok() {
                    writes.fetch_add(1, Ordering::Relaxed);
                } else {
                    tokio::task::yield_now().await;
                }
                i += 1;
                tokio::time::sleep(STORM_WRITE_INTERVAL).await;
            }
        })
    };

    // 显式推进一次 epoch：保证 handler 入口不命中 is_fresh 快路径（store/hnsw.rs:98-103）。
    store
        .insert(make_entry("storm-kick", dim_vec(40_000)))
        .await
        .unwrap();

    let before = rebuild_snapshot(&store);
    let output = task
        .run_async(&[], &ctx(Duration::from_secs(300)))
        .await
        .expect("有索引时 4 次重试耗尽必须降级 Ok(())（store/hnsw.rs:148-149）");
    let after = rebuild_snapshot(&store);

    stop.store(true, Ordering::Relaxed);
    storm.await.expect("写风暴 task join 失败");

    let storm_writes = writes.load(Ordering::Relaxed);
    let total_delta = after.total.saturating_sub(before.total);
    let failure_delta = after.failures.saturating_sub(before.failures);
    let stale_delta = after.stale_index.saturating_sub(before.stale_index);
    let entries = metric(&output, "total_entries") as u32;
    let upper = seed_writes(SEED_ENTRIES) + 1 + storm_writes + 8;
    let solved = solve_built_epoch(&output.output_digest, entries, upper);

    eprintln!(
        "[write_storm_degrade] storm_writes={storm_writes} total+={total_delta} \
         failures+={failure_delta} entries={entries} warm_epoch={warm_epoch} \
         solved_epoch={solved:?} duration_ms={}",
        metric(&output, "duration_ms"),
    );

    assert_eq!(
        total_delta, MAX_REBUILD_ATTEMPTS,
        "写风暴必须恰好耗尽 MAX_REBUILD_ATTEMPTS = 4（store/hnsw.rs:55/:107）；\
         实测 total 增量 {total_delta}。若 < 4 说明写风暴未覆盖全部尝试窗口"
    );
    assert_eq!(
        stale_delta, MAX_REBUILD_ATTEMPTS,
        "4 次尝试全部在 epoch 闸被丢弃 ⇒ stale_index 增量必须为 4 \
         （良性丢弃记 stale_index，见 ADR-359 D-06）；实测 {stale_delta}"
    );
    assert_eq!(
        failure_delta, 0,
        "良性丢弃不是失败 ⇒ failures 增量必须为 0（失败计数只留给真正的错误）；\
         实测 {failure_delta}"
    );
    assert_eq!(
        metric(&output, "rebuild_attempts"),
        MAX_REBUILD_ATTEMPTS as f64,
        "rebuild_attempts metric 必须为 4.0（handler.rs:359-365）；实测 {}",
        metric(&output, "rebuild_attempts")
    );
    assert_eq!(
        solved,
        Some(warm_epoch),
        "降级路径必须沿用既有索引：反解 epoch 必须等于预热 epoch {warm_epoch}；\
         实测 {solved:?}（entries = {entries}，上界 = {upper}）。\
         若推进到风暴后说明降级分支被绕过或新图被发布"
    );
}

/// 用例 4b：无索引时 4 次重试耗尽 ⇒ fail-closed 报错（`store/hnsw.rs:150-157`）。
///
/// # 步骤
/// 同 4a 但**不预热**（store 从未成功构建过）。
///
/// # 通过标准
/// - `total` 增量 == 4；`stale_index` 增量 == 4；`initial_build` 增量 == 0；
///   `failures` 增量 == 0（良性丢弃不是失败，且未发布的尝试不计入 initial_build）；
/// - 返回 `Err(WorkflowError::Permanent(msg))` 且 `msg` 含 `store/hnsw.rs:154-156`
///   的原文片段 `"hnsw rebuild repeatedly raced with concurrent writes"`。
///
/// # WHY 期望 `Permanent`（ADR-359 D-15）
/// 重建 fail-closed 已从 `WikiError::VectorIndexError`（字符串袋）拆为**专属变体**
/// `WikiError::HnswRebuildExhausted`，工作流层映射为 `Permanent`：内部
/// `MAX_REBUILD_ATTEMPTS` 有界重试已耗尽，外层再退避重试只是重放必然失败的
/// 重建（应等写入静默后重新提交运行）。这同时使「重建 fail-closed」与
/// 「写队列满（背压可重试 → Transient）」在错误分类上真正可区分。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_storm_without_index_fails_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("storm-fail-closed.db"));
    config.read_pool_size = 4;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, SEED_ENTRIES).await;

    let task = rebuild_task(&store);

    let stop = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(AtomicUsize::new(0));
    let storm = {
        let store = store.clone();
        let stop = Arc::clone(&stop);
        let writes = Arc::clone(&writes);
        tokio::spawn(async move {
            let mut i = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let entry = make_entry(&format!("storm-{i}"), dim_vec(50_000 + i));
                if store.insert(entry).await.is_ok() {
                    writes.fetch_add(1, Ordering::Relaxed);
                } else {
                    tokio::task::yield_now().await;
                }
                i += 1;
                // WHY 限速：同 4a —— 无上限风暴会在单次重建窗口内插入数万条导致正反馈失控。
                tokio::time::sleep(STORM_WRITE_INTERVAL).await;
            }
        })
    };

    let before = rebuild_snapshot(&store);
    let result = task.run_async(&[], &ctx(Duration::from_secs(300))).await;
    let after = rebuild_snapshot(&store);

    stop.store(true, Ordering::Relaxed);
    storm.await.expect("写风暴 task join 失败");

    let storm_writes = writes.load(Ordering::Relaxed);
    let total_delta = after.total.saturating_sub(before.total);
    let initial_delta = after.initial_build.saturating_sub(before.initial_build);
    let failure_delta = after.failures.saturating_sub(before.failures);
    let stale_delta = after.stale_index.saturating_sub(before.stale_index);

    eprintln!(
        "[write_storm_fail_closed] storm_writes={storm_writes} total+={total_delta} \
         initial_build+={initial_delta} stale_index+={} failures+={failure_delta} \
         result={result:?}",
        after.stale_index.saturating_sub(before.stale_index),
    );

    assert_eq!(
        total_delta, MAX_REBUILD_ATTEMPTS,
        "写风暴必须恰好耗尽 MAX_REBUILD_ATTEMPTS = 4（store/hnsw.rs:55/:107）；\
         实测 total 增量 {total_delta}。若 < 4 说明写风暴未覆盖全部尝试窗口"
    );
    assert_eq!(
        initial_delta, 0,
        "4 次尝试全部被丢弃、从未成功发布 ⇒ initial_build（已成功发布的初始构建数）\
         增量必须为 0（ADR-359 D-06：未发布的尝试不计入）；实测 {initial_delta}"
    );
    assert_eq!(
        stale_delta, MAX_REBUILD_ATTEMPTS,
        "4 次尝试全部在 epoch 闸被丢弃 ⇒ 丢弃的**专属**信号是 stale_index，\
         增量必须为 4（ADR-359 D-06：良性丢弃记 stale_index，不动 failures）；\
         实测 {stale_delta}"
    );
    assert_eq!(
        failure_delta, 0,
        "良性丢弃不是失败 ⇒ failures 增量必须为 0；实测 {failure_delta}"
    );

    match result {
        Err(WorkflowError::Permanent(message)) => assert!(
            message.contains("hnsw rebuild repeatedly raced with concurrent writes"),
            "Permanent 消息必须含 store/hnsw.rs:154-156 的原文片段；实测 {message:?}"
        ),
        other => panic!(
            "无索引时 4 次重试耗尽必须 fail-closed 报 \
             Err(Permanent(\"…hnsw rebuild repeatedly raced with concurrent writes\"))\
             （store/hnsw.rs:150-157 + handler.rs:93）；实测 {other:?}"
        ),
    }
}
