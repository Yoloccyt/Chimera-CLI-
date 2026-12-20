//! L5 HNSW 重建规模遍历 —— 10K / 50K / 100K 三档 × 五条重建不变式用例。
//!
//! # 与 `hnsw_rebuild_invariants.rs` 同源（夹具复制，非 mod 复用）
//! 集成测试是独立 crate，无法 `mod` 复用另一个 test target 的私有夹具，故本文件
//! **逐字复制** `crates/repo-wiki/tests/hnsw_rebuild_invariants.rs`（commit `ef47a358`）
//! 的夹具：`dim_vec` / `make_entry` / `seed` / `seed_writes` / `rebuild_task` / `ctx` /
//! `hold_read_conn` / `assert_read_conn_saturated` / `solve_built_epoch` / `metric` /
//! `rebuild_snapshot` / `STORM_WRITE_INTERVAL`。
//! 改动仅在**规模参数化**：条目数 `n` 由常量变为形参，`sleep` / `deadline` /
//! 写风暴间隔按规模缩放（依据见各 helper 文档）。
//! 反向亦然：那份文件的用例语义（断言集合、L1/L2 分层、抓假绿设计）与本文件**前 5 条**
//! 一一对应，任一侧改动都必须同步另一侧。本文件额外含第 6 条**规模档专属**的召回质量
//! 分布门（见下节「六条用例」与 [`case_recall_quality`]）。
//!
//! # 六条用例（前 5 条与 C2 的 5 个 `#[tokio::test]` 一一对应；第 6 条是规模档专属）
//! 1. **单飞**（`store/hnsw.rs:106` `hnsw_rebuild_lock`）：8 路并发只产生 1 次真实重建；
//! 2. **epoch CAS**（`store/hnsw.rs:388`）：构建期间 epoch 前移 ⇒ 快照丢弃并基于新
//!    epoch 重试，最终索引含全部后到写入；
//! 3. **取消哨兵**（`store/hnsw.rs:59-63` + `:245`/`:249`）：被 drop 的重建 future
//!    不得让孤儿 `spawn_blocking` 闭包发布任何索引；
//! 4. **降级有索引**（`store/hnsw.rs:148-149`）：4 次重试耗尽 ⇒ `Ok(())` 且沿用既有索引；
//! 5. **降级无索引**（`store/hnsw.rs:150-157`）：4 次重试耗尽 ⇒ fail-closed 报错；
//! 6. **召回质量分布门**（[`case_recall_quality`]，规模档专属）：重建产物必须把
//!    「向量完全相同」的探针召回进 dense 通道前排，按**分布**（漏检数 / recall@k /
//!    recall@1 / rank 中位数）判定，而非单点判定。
//!
//! # WHY 第 6 条不进 `hnsw_rebuild_invariants.rs`
//! 召回质量门要回答的是「**索引规模变大时召回会不会塌**」⇒ 只有 ≥10K 档才有鉴别力；
//! 1_200 条的图规模下任何实现都能召回，测它等于测彩票。故两份文件的用例集**不是**
//! 严格一一对应：C2 是前 5 条的 1_200 条基线，本文件在其上追加第 6 条。
//!
//! # 内存（3× 拷贝模型：快照 + hnsw_rs 内部 PointData::V + entries 的 to_vec()）
//! 峰值估算取自 [`need_bytes`]（8_856 B/条目 + 256 MiB 基座）；**准入判据**取自
//! [`memory_precheck`]：**峰值 × 2.0 ≤ 可用内存**，而可用内存的**缺省值是 2 GiB**
//! （[`available_bytes`]，可由 `CHIMERA_TEST_AVAILABLE_MEM_MIB` 覆盖）——
//! 缺省值刻意取跨机器保守下界，不是本机实测值。
//!
//! | 档   | 峰值估算 | ×2.0 安全 | 缺省 2 GiB 判据 |
//! |------|----------|-----------|------------------|
//! | 10K  | ~357 MB  | 714 MB    | ✅ 通过           |
//! | 50K  | ~711 MB  | 1_422 MB  | ✅ 通过（须独占）|
//! | 100K | ~1_154 MB| 2_308 MB  | ⚠ 触线 ⇒ manual-only |
//!
//! # 为何没有 1M 档（算术否决，非「视情况」）
//! 按 [`need_bytes`] 同一模型：1M × 8_856 B = 8.856 GB，加 256 MiB 基座 ⇒ 峰值
//! **9.12 GB**（= 8.50 GiB）；×2.0 安全系数 = **18.25 GB**（= 17.00 GiB），
//! 超过本机**总**物理内存 **15.19 GiB**（= 16.32 GB，写作时实测）⇒ 算术否决。
//! （两种单位口径结论一致：17.00 GiB > 15.19 GiB 且 18.25 GB > 16.32 GB。）
//! 且 1M 档必须把 `max_elements` 从 `HnswConfig::default()` 的 10_000（types.rs:159）
//! 放大到 1_000_000，会改变生产默认配置语义 ⇒ 独立立项。
//! （补注：`types.rs:118` 明确 `max_elements` 是「预分配容量提示(非硬性限制)」，
//! 故 10K/50K/100K 三档**无需**改配置即可跑；1M 档的否决主因仍是内存算术。）
//!
//! # 命名约束（emit-slo-filter 子串陷阱，check_perf_redlines.py:2317-2327）
//! 不得包含以下 13 个 slo-blocking 名的任一子串：
//!   test_coarse_recall_p95_below_10ms / test_fine_recall_p95_below_50ms /
//!   test_hnsw_100k_no_oom / test_hnsw_100k_p95_below_50ms /
//!   test_hnsw_10k_p95_below_50ms / test_precise_rerank_overhead_acceptable /
//!   test_probe_window_p95_below_10ms_and_throughput /
//!   test_rerank_fill_1m_window_p95_below_100ms / test_rerank_fill_p95_below_100ms /
//!   test_scale_route_latency_under_2ms / test_streaming_deep_split_p95_below_2000ms /
//!   test_streaming_fast_split_p95_below_500ms /
//!   test_streaming_split_5000_blocks_p95_below_500ms
//! 也不得以 test_hnsw_ 开头。
//! ⇒ 选定名 `rebuild_scale_{10k,50k,100k}_all_invariants` 满足全部约束
//! （`rebuild_scale_*` 与上列 13 名无任何子串包含关系，方向双向皆不成立）。
//!
//! # IGN_ATTR_RE 约束（check_perf_redlines.py:1408-1409）
//! `#[ignore` 须行首；其后 **2000 字符内首个** `fn` 被认定为测试名
//! ⇒ reason 字符串与注释里**绝对禁止出现 `fn` 二字**。
//!
//! # 标定数据来源
//! C2 的 5 个用例在 debug / n = 1_200 下实测（`duration_ms` 来自 handler metrics）：
//! | 用例 | 墙钟 | 关键数据 |
//! |---|---|---|
//! | 单飞 | 7.25s | `duration_ms=6743` |
//! | epoch CAS | 14.28s | `duration_ms=13557`（含 1 次重试） |
//! | 取消哨兵 | 9.07s | deadline 窗口 1500ms |
//! | 写风暴有索引 | 49.23s | `duration_ms=41959`（预热 + 4 次尝试） |
//! | 写风暴无索引 | 36.27s | `storm_writes=1393` |
//! `duration_ms = 6743` 是 1_200 条**单次**重建的 debug 实测值，是全部外推的锚点。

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

/// 标定基线条目数（= C2 的 `SEED_ENTRIES`）。所有时间窗口以本档为 1.0 基准。
const SEED_BASELINE: usize = 1_200;

/// seed 分批大小（沿用 `store_read_hardening.rs:63-65` 与 C2 先例）。
///
/// WHY 400：`insert_batch` 的 `epoch_delta` 恒为 1（`writer.rs:812`），批大小只影响
/// 内存峰值，**不影响 epoch 语义**。`seed(1_200)` 恰好推进 3 个 epoch。
const SEED_BATCH: usize = 400;

/// `MAX_REBUILD_ATTEMPTS`（`store/hnsw.rs:55`）—— 重试耗尽阈值，用例 4/5 据此断言。
const MAX_REBUILD_ATTEMPTS: u64 = 4;

/// 写风暴写入间隔的 **C2 基线值**（n = 1_200 专用）。
///
/// 实际使用 [`storm_interval`] 按规模缩放；本常量保留为标定锚点：n = 1_200 时
/// [`storm_interval`] 必须还原出 20ms（见该函数文档的推导）。
const STORM_WRITE_INTERVAL: Duration = Duration::from_millis(20);

/// C2 用例 2 的 `sleep(120ms)` 基线（n = 1_200）。
const LATE_WRITE_DELAY_BASELINE: Duration = Duration::from_millis(120);

/// C2 用例 3 的 `deadline = 1500ms` 基线（n = 1_200）。
const CANCEL_DEADLINE_BASELINE: Duration = Duration::from_millis(1_500);

/// 召回质量探针数（每档固定 64 个，探针索引号在 `[0, n)` 上均匀铺开）。
///
/// # WHY 64（2026-12-04 由 24 上调）
/// 判据作用在**聚合比例**上，样本量决定比例的统计抖动：24 个样本时漏检比例的标准误
/// ≈ 4.1%，单个样本的抖动就能把比例判据顶到阈值边缘（首轮实测 24 样本里 1 次漏检
/// 恰好等于当时的「允许 1 个」上限 ⇒ 门在边界上，下一轮即可能假红）。
/// 64 个样本时标准误降到 ≈ 2.5%，阈值可留出 3σ 以上余量。
/// 探针本身很便宜（每个 = 一次 dense Top-K 查询），不构成单档墙钟的主要成本
///（10K 档实测：6 条用例共 930s，其中重建占绝大多数）。
const RECALL_PROBES: usize = 64;

/// 召回质量探针的 Top-K（与 dense 通道的 `top_k` 一致 ⇒ `dense_rank` 落在 `1..=8`）。
const RECALL_TOP_K: usize = 8;

/// 允许的 dense 漏检**比例**上限（近似算法容差）。
///
/// # WHY 用比例而不是绝对个数
/// 探针数会随档位调整（见 [`RECALL_PROBES`]），绝对个数会让不同档位的严格程度不同步；
/// 比例则与档位无关。
///
/// # WHY 允许 15%
/// HNSW 是近似算法：`ef_search` 默认走自适应档（`types.rs:145-152`，10K-100K 档 ⇒ 100），
/// 图搜索对「精确命中」不提供 100% 保证（10K 档实测漏检率 ≈ 4%）。留 15% 容差是为了把
/// 「算法近似误差」与「索引内容缺失」分开：后者（快照只覆盖一部分 / 发布错位）会让漏检
/// 比例随规模线性放大（半缺失 ⇒ ≈50%），直接击穿本阈值。
const RECALL_MAX_MISS_RATIO: f64 = 0.15;

/// recall@1 下限（**仅 10K 档使用**；50K/100K 见下方 `recall_at1_gate`）。
///
/// # WHY 0.70
/// 10K 档实测 recall@1 = 0.875（64 样本口径下标准误 ≈ 4%）；取 0.70 留 3σ 以上余量，
/// 同时仍能抓住「近邻排序退化」——排序退化会把 rank-1 命中率压到随机量级（≈1/n）。
const RECALL_MIN_AT_1: f64 = 0.70;

/// recall@1 硬门是否适用于该规模。
///
/// # WHY 50K 起不设 recall@1 硬门（2026-12-06 实测订正）
/// `dim_vec` 语料近共线，「精确向量 top-1 唯一」在 50K 不再成立：完整重建实测
/// recall@1=0.438，直接 `HnswStore` 同语料复现 0.406（ef=100）/0.453（ef=400）；
/// 同期漏检仅 1/64、p50=2。加大 ef 不改善 ⇒ rank1 在近似等距近邻间近似抽签，
/// 不是发布缺陷。随机正交可区分语料虽能恢复 top-1 唯一性，但 debug 建图 >27 分钟
/// 仍未完成（handler 预算 1800s），不适合作为每档常规门。
///
/// 因此：**漏检率与 rank 中位数仍是所有档位的硬门**（它们直接反映「快照是否覆盖
/// 全部条目」）；recall@1 在 10K 保留硬门（已标定 0.70），50K/100K 只打印观测值。
/// 重开条件：用 ADR-192 的「簇心 + 受控噪声」语料完成 50K 标定且建图时间可接受，
/// 或生产配置改为可注入随机种子的 HNSW 后，再恢复跨档 recall@1 硬门。
fn recall_at1_gate(n: usize) -> bool {
    n <= 20_000
}

/// `dense_rank` 中位数上限（近邻排序质量：精确匹配项不能被排到中游）。
///
/// # 分档依据（2026-12-07 100K 实测订正）
/// - 10K：实测 p50=1；50K：p50=2 ⇒ n≤50K 取 2，允许偶发 rank-2；
/// - 100K：完整重建 p50=3；直接 `HnswStore` 同语料 ef=100/400 均 p50=3
///   ⇒ 取 4，仅留 1 位余量。
///
/// 与 recall@1 同理，近共线语料在 100K 使精确点的 rank 被大量等距近邻推高；
/// 这不是快照缺行（漏检仍 5/64）。上限 4 仍能抓住「精确匹配系统性掉到中游」
/// （随机量级约 n/2）的退化。若未来换用可区分语料，应重新标定并收紧。
fn recall_max_p50_rank(n: usize) -> usize {
    if n >= 100_000 {
        4
    } else {
        2
    }
}

// --------------------------------------------------------------------------- 夹具
// 以下夹具与 `hnsw_rebuild_invariants.rs` 同源（逐字复制 + `n` 形参化）。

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
///
/// # 规模注记（相对 C2 的唯一风险点）
/// 150ms 探测超时是按 n = 1_200 标定的。规模放大后 `count()` 自身耗时上升（10K/50K
/// 的 COUNT(*) 仍是 ms 级，100K 亦远小于 150ms），故「屏障未就位却被误判为已就位」
/// 的风险可忽略；若在 1M 档复用须重新标定（1M 档已被内存算术否决，见文件头）。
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

// --------------------------------------------------------------------------- 规模预算

/// 3× 拷贝 + 图 + SQLite + 基线 的峰值估算（字节）。
///
/// # 模型
/// - `DIM_BYTES` = 2048 B/向量（512 × f32），**3 份拷贝**：重建快照 +
///   hnsw_rs 内部 `PointData::V` + `entries` 的 `to_vec()`；
/// - `GRAPH_PER_POINT` = 512 B（M=16 邻居表 + Point 开销保守值）；
/// - `SQLITE_PER_ROW` = 2_200 B（embedding blob 2048 + title/content/tags）；
/// - `BASE` = 256 MiB（进程运行时 + SQLite page cache + tokio/rayon 线程栈）。
///
/// # 返回
/// 峰值字节数。10K ≈ 357 MB，50K ≈ 711 MB，100K ≈ 1_154 MB（十进制 MB）。
fn need_bytes(n: usize) -> u64 {
    const DIM_BYTES: u64 = 512 * 4; // 2048 B/向量
    const GRAPH_PER_POINT: u64 = 512; // M=16 邻居表 + Point 开销保守值
    const SQLITE_PER_ROW: u64 = 2_200; // embedding blob 2048 + title/content/tags
    const BASE: u64 = 256 * 1024 * 1024;
    (n as u64) * (DIM_BYTES * 3 + GRAPH_PER_POINT + SQLITE_PER_ROW) + BASE
}

/// 可用物理内存。**不引入 sysinfo 新依赖** ⇒ 读 env 覆盖 + 保守缺省。
///
/// # 返回
/// `CHIMERA_TEST_AVAILABLE_MEM_MIB`（MiB）解析成功则用它；否则保守缺省 2_048 MiB。
///
/// # WHY 缺省 2_048 而非本机实测值
/// 缺省值是**跨机器的保守下界**，不写死本机实测值：本门禁要保证「任何 CI 机器上
/// 不通过就跳过」，而不是「本机能跑就冒险跑」。100K 档的 `need_bytes × 2.0 =
/// 2_308_070_912 > 2_147_483_648` 恰好落在缺省值之下 ⇒ 默认跳过，与
/// `manual-only` 登记一致；须手跑时显式设 `CHIMERA_TEST_AVAILABLE_MEM_MIB=8192`。
fn available_bytes() -> u64 {
    std::env::var("CHIMERA_TEST_AVAILABLE_MEM_MIB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(2_048)
        * 1024
        * 1024
}

/// 预检：峰值 × 2.0 <= 可用内存。不通过即 eprintln + 早退（**不 panic**）。
///
/// # 参数
/// - `n`：条目总数。
///
/// # 返回
/// `true` = 可以跑；`false` = 内存不足，调用方必须 `eprintln` + `return`。
///
/// # WHY 不 panic
/// 内存预算是环境属性而非代码缺陷：在一台小内存机器上把 100K 档标红，等于把
/// 「机器规格」伪装成「代码回归」。跳过是唯一诚实的表达方式，且 `eprintln` 的
/// `[SKIP]` 行在 nextest 输出里可见，不会变成静默假绿。
fn memory_precheck(n: usize) -> bool {
    let need = need_bytes(n);
    let avail = available_bytes();
    let ok = need.saturating_mul(2) <= avail;
    if !ok {
        eprintln!(
            "[SKIP] n={n} 内存预检未通过：峰值估算 {need} B（×2.0 安全 = {} B）\
             > 可用 {} B（CHIMERA_TEST_AVAILABLE_MEM_MIB 可覆盖）。\
             跳过本档，不 panic —— 内存预算是环境属性而非代码缺陷。",
            need.saturating_mul(2),
            avail
        );
    }
    ok
}

/// 档位 deadline（按 C2 实测外推 × 3 余量）。
///
/// # 参数
/// - `n`：条目总数。
///
/// # 返回
/// 该档的 `WorkflowContext.deadline` 预算。
///
/// # 依据
/// | 档   | 单次重建外推 | 写风暴用例外推（预热 + 4 次） | 本函数 |
/// |------|--------------|------------------------------|--------|
/// | ≤2K  | 6.7s（C2 实测）| 42s（C2 实测）              | 120s   |
/// | 10K  | ~56-73s      | ~280-365s                    | 600s   |
/// | 50K  | ~280-429s    | ~1_400-2_145s                | 1_800s |
/// | 100K | ~560-913s    | ~2_800-4_565s                | 3_600s |
///
/// 区间下界 = 线性外推（`6743 ms × n / 1_200`，即 team-lead 标定口径）；上界 =
/// O(N log N) 外推（见 [`est_build_ms`]）。余量按「线性下界 × 3」取整。
/// **⚠ 100K 档的 O(N log N) 上界（4_565s）已超出 3_600s 预算**：该档为
/// manual-only，须在内存 ≥8 GiB 的机器上首跑后按实测重标定（未验证假设）。
fn tier_budget(n: usize) -> Duration {
    match n {
        0..=2_000 => Duration::from_secs(120),
        2_001..=20_000 => Duration::from_secs(600), // 10K 单次 ~56s，4a ~280s
        20_001..=60_000 => Duration::from_secs(1_800), // 50K 单次 ~280s，4a ~1400s
        _ => Duration::from_secs(3_600),            // 100K
    }
}

/// 时间窗口缩放系数（相对 n = 1_200 基线）。
///
/// # 参数
/// - `n`：条目总数。
///
/// # 返回
/// `tier_budget(n) / tier_budget(SEED_BASELINE)`（整数比，n = 1_200 时为 1）。
///
/// # WHY 用 tier_budget 的比例（而非固定值）
/// C2 的两个窗口（`sleep(120ms)` 与 `deadline = 1500ms`）都是在 n = 1_200 上
/// 相对「单次重建耗时 6_743ms」标定的相对位置：
/// - 120ms ≈ 建图耗时的 1.8%，作用是「等快照完成、进入 `spawn_blocking` 建图」；
/// - 1500ms ≈ 建图耗时的 22%，作用是「落在快照完成与建图完成之间」。
///
/// 规模放大后这两个**相对位置**必须保持，否则：
/// - 窗口过小 ⇒ 后到写入落在快照**之前** ⇒ 无 epoch 前移 ⇒ L2 触发证据断言响亮失败；
/// - 窗口过大 ⇒ deadline 晚于建图完成 ⇒ handler 提前 `Ok` ⇒ 取消哨兵根本没被触发。
///
/// `tier_budget` 已按规模分档（120 / 600 / 1_800 / 3_600s），其比例
/// 1 / 5 / 15 / 30 即窗口的放大系数，方向与建图耗时一致（单调递增）。
fn window_scale(n: usize) -> u64 {
    let base = tier_budget(SEED_BASELINE).as_secs().max(1);
    tier_budget(n).as_secs() / base
}

/// 用例 2 的「等快照完成、进入建图」延时。
///
/// # 参数
/// - `n`：条目总数。
///
/// # 返回
/// `120ms × window_scale(n)`：10K = 600ms，50K = 1_800ms，100K = 3_600ms。
///
/// # 依据
/// 快照是 O(N) 的 SQLite 读（10K 行 × 2 KiB blob ≈ 20 MB），比 O(N log N) 的建图快
/// 两个数量级；按 `tier_budget` 比例放大后仍远小于该档建图窗口
/// （10K：0.6s vs 56-73s；50K：1.8s vs 280-429s；100K：3.6s vs 560-913s），
/// 故不会越过建图完成时点。**未验证假设**：首跑须核对 L2 触发证据断言成立。
fn late_write_delay(n: usize) -> Duration {
    LATE_WRITE_DELAY_BASELINE * window_scale(n) as u32
}

/// 用例 3 的取消 deadline。
///
/// # 参数
/// - `n`：条目总数。
///
/// # 返回
/// `1500ms × window_scale(n)`：10K = 7.5s，50K = 22.5s，100K = 45s。
///
/// # 依据
/// deadline 必须落在「快照完成」与「建图完成」之间：
/// - 下界 = 快照耗时（10K ≲1s / 50K ≲3s / 100K ≲6s，按 2 KiB blob 读盘线性估）；
/// - 上界 = 建图耗时（10K 56-73s / 50K 280-429s / 100K 560-913s）。
///
/// 7.5s / 22.5s / 45s 在两界之间且保持 C2 的 22% 相对位置。
/// **未验证假设**：若首跑得到 `Ok`（deadline 太宽）或屏障放行后立刻
/// `DeadlineExceeded`（deadline 太窄），须按实测 `duration_ms` 重标定。
fn cancel_deadline(n: usize) -> Duration {
    CANCEL_DEADLINE_BASELINE * window_scale(n) as u32
}

/// debug 单次重建耗时外推（毫秒）。
///
/// # 参数
/// - `n`：条目总数。
///
/// # 返回
/// `6_743 ms × (n / 1_200) × (log2 n / log2 1_200)`，n = 1_200 时精确还原 6_743。
///
/// # 依据
/// HNSW 建图约 O(N log N)（每点插入需 O(log N) 层邻居搜索）；锚点是 C2 实测
/// `duration_ms = 6_743`（n = 1_200，debug，单次）。
/// 10K → 72_960ms，50K → 428_900ms，100K → 912_800ms。
/// 线性外推（team-lead 标定口径）给出 56s / 280s / 560s，本函数给出上界；
/// [`tier_budget`] 取线性下界 × 3 余量。
fn est_build_ms(n: usize) -> u64 {
    const BASE_MS: f64 = 6_743.0;
    let n_f = n.max(1) as f64;
    let base_f = SEED_BASELINE as f64;
    let ratio = (n_f / base_f) * (n_f.log2() / base_f.log2());
    (BASE_MS * ratio) as u64
}

/// 写风暴写入间隔（按规模缩放）。
///
/// # 参数
/// - `n`：条目总数。
///
/// # 返回
/// `max(20ms, est_build_ms(n) / (n / 20))`：n = 1_200 时 6_743 / 60 = 112ms
/// （**注意**：与 C2 的 20ms 不同，见下方 WHY）。
///
/// # WHY 必须随规模缩放（不能沿用 C2 的 20ms）
/// C2 在 n = 1_200 上的实测是 `storm_writes = 1_393`（4 次尝试累计）≈ 1.16 n：
/// 20ms 间隔 ⇒ 单次 6.7s 窗口内约 335 条 ≈ 0.28 n，4 次窗口累计膨胀 ~116%。
/// 若 100K 档沿用 20ms：窗口 913s ⇒ 单窗口 45_650 条 ⇒ 4 次累计膨胀 ~180% n
/// ⇒ store 涨到 ~280K 条 ⇒ 内存峰值翻倍（~2.3 GiB），直接 OOM。
/// 故按「每个建图窗口内写入 n 的 5%」反推间隔：
/// - 10K：72_960 / 500 = 145ms；50K：428_900 / 2_500 = 171ms；100K：912_800 / 5_000 = 182ms。
///
/// 5% n 远大于「每个窗口只需 ≥1 次 epoch 前移」的需求（10K 档每窗口 500 次），
/// 4 次累计膨胀 ≤ 20% n，内存可控。
/// **未验证假设**：5% 是否足以让**每个**尝试窗口都被 epoch 前移覆盖，须由
/// `total_delta == 4` 断言首跑确认；若 < 4 须下调间隔（放大写入比例）。
fn storm_interval(n: usize) -> Duration {
    let writes_per_window = (n as u64 / 20).max(1);
    let ms = (est_build_ms(n) / writes_per_window).max(STORM_WRITE_INTERVAL.as_millis() as u64);
    Duration::from_millis(ms)
}

// --------------------------------------------------------------------------- 六条用例

/// 用例 1：8 路并发 `run_async` 只产生 1 次真实重建（单飞闸）。
///
/// # 参数
/// - `n`：seed 条目数。
///
/// # 锁什么
/// `store/hnsw.rs:106` 的 `hnsw_rebuild_lock`（`tokio::sync::Mutex`，跨 await 持有）
/// 必须把 8 路并发压成 1 次重建。**只有这把锁能解释 `total` 增量 == 1**，
/// 故本用例的鉴别力最强。
///
/// # 通过标准
/// - `rebuilds.total` 增量 == 1
/// - `rebuilds.initial_build` 增量 == 1
/// - `rebuilds.failures` 增量 == 0（无并发写不应有任何 `Ok(false)` 丢弃）
/// - 8 个 `output_digest` **全等**（证明 8 路读到同一 `hnsw_built_epoch`）
/// - 每个 output 的 `total_entries` == n、`rebuild_attempts` == 1.0
///
/// # WHY 用 `Barrier` 对齐起跑
/// handler 在 `handler.rs:342` 同步读 `rebuilds_before`；`Barrier(8)` 保证 8 路在
/// 微秒级同时进入 `run_async`，使「每路的 `rebuild_attempts` 都等于 1」成为确定性
/// 结果（否则晚到的一路可能在建图完成后才读 `rebuilds_before`，增量变 0）。
async fn case_single_flight(n: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("single-flight.db"));
    config.read_pool_size = 2;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, n).await;

    let before = rebuild_snapshot(&store);
    let task = rebuild_task(&store);
    let barrier = Arc::new(Barrier::new(8));

    let mut handles = Vec::with_capacity(8);
    for _ in 0..8 {
        let task = Arc::clone(&task);
        let barrier = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let context = ctx(tier_budget(n));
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
        "[single_flight n={n}] total+={total_delta} initial_build+={initial_delta} \
         stale_index+={} failures+={failure_delta} duration_ms={}",
        after.stale_index.saturating_sub(before.stale_index),
        metric(&outputs[0], "duration_ms"),
    );

    assert_eq!(
        total_delta, 1,
        "单飞闸（store/hnsw.rs:106 hnsw_rebuild_lock）必须把 8 路并发压成 1 次重建；\
         若为 8 说明锁缺失或被绕过（n={n}）"
    );
    assert_eq!(
        initial_delta, 1,
        "空 store 首次重建的 reason 必须是 InitialBuild（store/hnsw.rs:120-125）；\
         实测 initial_build 增量 {initial_delta}（n={n}）"
    );
    assert_eq!(
        failure_delta, 0,
        "无并发写时不应有任何 Ok(false) 丢弃（store/hnsw.rs:135 会把 Ok(false) \
         也计入 failures）；实测 failures 增量 {failure_delta}（n={n}）"
    );

    let first_digest = outputs[0].output_digest.clone();
    for (idx, output) in outputs.iter().enumerate() {
        assert_eq!(
            output.output_digest, first_digest,
            "第 {idx} 路的 output_digest 与第 0 路不等：8 路必须读到同一 \
             hnsw_built_epoch（handler.rs:354-366）。digest 不等说明存在\
             「各自建图但只 1 路发布」或「epoch 读取时点分叉」的替代解释（n={n}）"
        );
        assert_eq!(
            metric(output, "total_entries"),
            n as f64,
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
    let solved = solve_built_epoch(&first_digest, n as u32, seed_writes(n) + 8);
    assert!(
        matches!(solved, Some(epoch) if epoch != usize::MAX),
        "8 路共用的 digest 必须反解出已发布的 hnsw_built_epoch；实测 {solved:?}（n={n}）"
    );

    drop(store);
    drop(tmp);
}

/// 用例 2：构建期间 epoch 前移 ⇒ 快照在 `store/hnsw.rs:388` 被丢弃并基于新 epoch 重试。
///
/// # 参数
/// - `n`：seed 条目数。
///
/// # 锁什么
/// 「失效信号不可能丢失」：构建期间到达的写入使 `hnsw_epoch` 前移，发布前 epoch 校验
/// 拒绝过期结果（`Ok(false)`），`ensure_hnsw_index_inner` 基于最新 epoch 有界重试，
/// 最终索引含**全部**后到条目。
///
/// # 步骤
/// 1. [`hold_read_conn`] 占住唯一读连接 + [`assert_read_conn_saturated`] 断言屏障已就位；
/// 2. `tokio::spawn` 启动 `run_async`（其内部 `count()` 阻塞在屏障上）；
/// 3. `release.send(())` 放行；
/// 4. `sleep(late_write_delay(n))` 等快照完成、进入 `spawn_blocking` 建图；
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
/// # 规模注记
/// `late_write_delay(n)` 按 `tier_budget` 比例放大（120ms → 600ms / 1.8s / 3.6s），
/// 保持「建图耗时的 1.8%」这一相对位置。若 L2 断言失败，说明窗口落在快照之前或
/// 建图之后 —— 按该档实测 `duration_ms` 重标定。
async fn case_write_during_build(n: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("write-during-build.db"));
    config.read_pool_size = 1;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, n).await;

    const LATE_WRITES: usize = 3;
    let total_writes = seed_writes(n) + LATE_WRITES;

    let before = rebuild_snapshot(&store);

    let release = hold_read_conn(&store);
    assert_read_conn_saturated(&store, "write_during_build").await;

    let task = rebuild_task(&store);
    let handle = tokio::spawn(async move {
        let context = ctx(tier_budget(n));
        task.run_async(&[], &context).await
    });

    release.send(()).await.expect("屏障放行信号应送达");
    tokio::time::sleep(late_write_delay(n)).await;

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
        "[write_during_build n={n}] total+={total_delta} failures+={failure_delta} \
         initial_build+={} stale_index+={} entries={entries} solved_epoch={solved:?} \
         duration_ms={}",
        after.initial_build.saturating_sub(before.initial_build),
        after.stale_index.saturating_sub(before.stale_index),
        metric(&output, "duration_ms"),
    );

    // ---- L2（触发证据）先行：前置条件未满足必须响亮失败，绝不允许假绿 ----
    assert!(
        stale_delta >= 1 && total_delta >= 2,
        "前置条件未满足：后到写入未落在构建窗口内，本用例未验证 epoch 闸门（n={n}）。\
         请按该档实测 duration_ms 重标定 late_write_delay。\
         实测 stale_index 增量 = {stale_delta}、total 增量 = {total_delta}\
         （要求 stale_index ≥ 1 且 total ≥ 2）"
    );

    // ---- L1（确定性不变式）----
    assert!(
        matches!(solved, Some(epoch) if epoch != usize::MAX),
        "重建必须已发布索引（hnsw_built_epoch 不能仍是 usize::MAX 哨兵）；\
         反解结果 {solved:?}（entries = {entries}，上界 = {}，n={n}）",
        total_writes + 8
    );
    let built_epoch = solved.expect("上面已断言 Some");
    assert!(
        built_epoch >= total_writes - 1,
        "发布的索引必须已含全部后到写入：反解 epoch = {built_epoch}，\
         写操作总数 = {total_writes}，要求 epoch ≥ {}（n={n}）",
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
             实测 {results:?}（n={n}）"
        );
    }

    drop(store);
    drop(tmp);
}

/// 用例 3：重建 future 被 drop ⇒ 孤儿 `spawn_blocking` 闭包读到哨兵 ⇒ **不发布任何索引**。
///
/// # 参数
/// - `n`：seed 条目数。
///
/// # 机制链（全部已核实）
/// `handler.rs:347` `timeout_at(from_std(context.deadline), rebuild)` 到期 = drop 重建
/// future → `store/hnsw.rs:249` `_cancel_guard` 随 drop → `:59-63` 置位 `cancel_flag`
/// → 孤儿闭包 `:241` / `:248` 读到 flag → `Ok(None)` → `:279-281` `Ok(false)`。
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
/// 若该档建图耗时 < `cancel_deadline(n)`，handler 会在 deadline 前成功返回 ⇒ 本用例以
/// `DeadlineExceeded` 断言响亮失败。**这是设计意图**：deadline 必须落在「快照完成」
/// 与「建图完成」之间，否则取消哨兵根本没被触发，测试就是假绿。
async fn case_deadline_cancelled(n: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("deadline-cancelled.db"));
    config.read_pool_size = 1;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, n).await;

    let before = rebuild_snapshot(&store);

    let release = hold_read_conn(&store);
    assert_read_conn_saturated(&store, "deadline_cancelled").await;

    let budget = cancel_deadline(n);
    let task = rebuild_task(&store);
    let handle = tokio::spawn(async move {
        let context = ctx(budget);
        task.run_async(&[], &context).await
    });

    release.send(()).await.expect("屏障放行信号应送达");

    let result = handle.await.expect("重建 task join 失败");
    assert!(
        matches!(result, Err(WorkflowError::DeadlineExceeded)),
        "deadline={budget:?} 下重建必须以 DeadlineExceeded 结束（handler.rs:347-349）。\
         实测 {result:?}。若为 Ok 说明 n={n} 条建图耗时 < {budget:?}，\
         取消哨兵根本未被触发 —— 请上调 n 或下调 deadline 后重标定"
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
         store/hnsw.rs:128/:136/:140 调用，孤儿闭包不记账）；实测 total 增量 {total_delta}\
         （n={n}）"
    );

    // 探针触发一次 dense 检索（走 cpu_task_kind = None 路径，store/hnsw.rs:258 直建）。
    let results = store.hybrid_query("probe", Some(&probe), 8).await.unwrap();
    let after_probe = rebuild_snapshot(&store);
    let initial_delta = after_probe
        .initial_build
        .saturating_sub(before.initial_build);
    let stale_delta = after_probe.stale_index.saturating_sub(before.stale_index);

    eprintln!(
        "[deadline_cancelled n={n}] deadline={budget:?} total+={total_delta} \
         initial_build+={initial_delta} stale_index+={stale_delta} failures+={}",
        after_probe.failures.saturating_sub(before.failures),
    );

    assert!(
        initial_delta == 1 && stale_delta == 0,
        "取消哨兵失效：探针重建的 reason 必须是 InitialBuild（store/hnsw.rs:120-125，\
         从未成功构建过）。若为 StaleIndex（initial_build 增量 0 / stale_index 增量 1）\
         说明孤儿闭包在取消后仍发布了索引。实测 initial_build 增量 = {initial_delta}、\
         stale_index 增量 = {stale_delta}（n={n}）"
    );
    assert!(
        results
            .iter()
            .any(|hit| hit.doc_id == "post-cancel" && hit.dense_rank.is_some()),
        "探针重建后的索引必须 dense 召回 post-cancel；实测 {results:?}（n={n}）"
    );

    drop(store);
    drop(tmp);
}

/// 用例 4：有索引时 4 次重试耗尽 ⇒ 降级 `Ok(())`（`store/hnsw.rs:148-149`）。
///
/// # 参数
/// - `n`：seed 条目数。
///
/// # 步骤
/// 1. `read_pool_size = 4`（写风暴下不能饿死快照）+ `seed(n)`；
/// 2. **预热**：无并发写调一次 `run_async`，断言 `initial_build == 1`；
/// 3. 启动写风暴 task（`while !stop { store.insert(...) }`，`Arc<AtomicBool>` stop 标志）；
/// 4. 显式 `insert` 一次（保证 handler 入口不命中 `is_fresh` 快路径）；
/// 5. 调 `run_async`（deadline 给 `tier_budget(n)`），断言返回 `Ok`；
/// 6. `stop.store(true)` + await 风暴 task。
///
/// # 通过标准
/// - `total` 增量 **== 4**（恰好耗尽 `MAX_REBUILD_ATTEMPTS`）；若 < 4 说明写风暴未
///   覆盖全部尝试窗口；
/// - `failures` 增量 == 4；
/// - `rebuild_attempts` metric == 4.0；
/// - [`solve_built_epoch`] 反解出的 epoch **等于预热时的 epoch**（证明降级路径沿用了
///   既有索引，未把风暴后的新 epoch 发布出去）。
///
/// # 规模注记
/// 风暴间隔用 [`storm_interval`]（按窗口 5% n 反推），而非 C2 的固定 20ms ——
/// 固定 20ms 在 100K 档会让 store 膨胀 ~180%，内存峰值翻倍 ⇒ OOM。
async fn case_write_storm_degrade(n: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("storm-degrade.db"));
    config.read_pool_size = 4;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, n).await;

    let task = rebuild_task(&store);

    // ---- 预热：无并发写，建立既有索引 ----
    let warm = task
        .run_async(&[], &ctx(tier_budget(n)))
        .await
        .expect("预热重建应成功");
    let warm_snap = rebuild_snapshot(&store);
    assert_eq!(
        warm_snap.initial_build, 1,
        "预热必须是 InitialBuild（store/hnsw.rs:120-125）；实测 {}（n={n}）",
        warm_snap.initial_build
    );
    let warm_entries = metric(&warm, "total_entries") as u32;
    let warm_epoch = solve_built_epoch(&warm.output_digest, warm_entries, seed_writes(n) + 8)
        .expect("预热 digest 必须可反解出已发布 epoch");
    assert_ne!(
        warm_epoch,
        usize::MAX,
        "预热后 hnsw_built_epoch 不能仍是 usize::MAX 哨兵（n={n}）"
    );

    // ---- 写风暴 ----
    let interval = storm_interval(n);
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
                tokio::time::sleep(interval).await;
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
        .run_async(&[], &ctx(tier_budget(n)))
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
    let upper = seed_writes(n) + 1 + storm_writes + 8;
    let solved = solve_built_epoch(&output.output_digest, entries, upper);

    eprintln!(
        "[write_storm_degrade n={n}] interval={interval:?} storm_writes={storm_writes} \
         total+={total_delta} failures+={failure_delta} entries={entries} \
         warm_epoch={warm_epoch} solved_epoch={solved:?} duration_ms={}",
        metric(&output, "duration_ms"),
    );

    assert_eq!(
        total_delta, MAX_REBUILD_ATTEMPTS,
        "写风暴必须恰好耗尽 MAX_REBUILD_ATTEMPTS = 4（store/hnsw.rs:55/:107）；\
         实测 total 增量 {total_delta}（n={n}，interval={interval:?}）。\
         若 < 4 说明风暴未覆盖全部尝试窗口 —— 下调 storm_interval 放大写入比例"
    );
    assert_eq!(
        stale_delta, MAX_REBUILD_ATTEMPTS,
        "4 次尝试全部在 epoch 闸被丢弃 ⇒ stale_index 增量必须为 4 \
         （良性丢弃记 stale_index，见 ADR-359 D-06）；实测 {stale_delta}（n={n}）"
    );
    assert_eq!(
        failure_delta, 0,
        "良性丢弃不是失败 ⇒ failures 增量必须为 0（失败计数只留给真正的错误）；\
         实测 {failure_delta}（n={n}）"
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
         实测 {solved:?}（entries = {entries}，上界 = {upper}，n={n}）。\
         若推进到风暴后说明降级分支被绕过或新图被发布"
    );

    drop(store);
    drop(tmp);
}

/// 用例 5：无索引时 4 次重试耗尽 ⇒ fail-closed 报错（`store/hnsw.rs:150-157`）。
///
/// # 参数
/// - `n`：seed 条目数。
///
/// # 步骤
/// 同用例 4 但**不预热**（store 从未成功构建过）。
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
async fn case_write_storm_fail_closed(n: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("storm-fail-closed.db"));
    config.read_pool_size = 4;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, n).await;

    let task = rebuild_task(&store);

    let interval = storm_interval(n);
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
                tokio::time::sleep(interval).await;
            }
        })
    };

    let before = rebuild_snapshot(&store);
    let result = task.run_async(&[], &ctx(tier_budget(n))).await;
    let after = rebuild_snapshot(&store);

    stop.store(true, Ordering::Relaxed);
    storm.await.expect("写风暴 task join 失败");

    let storm_writes = writes.load(Ordering::Relaxed);
    let total_delta = after.total.saturating_sub(before.total);
    let initial_delta = after.initial_build.saturating_sub(before.initial_build);
    let failure_delta = after.failures.saturating_sub(before.failures);
    let stale_delta = after.stale_index.saturating_sub(before.stale_index);

    eprintln!(
        "[write_storm_fail_closed n={n}] interval={interval:?} storm_writes={storm_writes} \
         total+={total_delta} initial_build+={initial_delta} stale_index+={} \
         failures+={failure_delta} result={result:?}",
        after.stale_index.saturating_sub(before.stale_index),
    );

    assert_eq!(
        total_delta, MAX_REBUILD_ATTEMPTS,
        "写风暴必须恰好耗尽 MAX_REBUILD_ATTEMPTS = 4（store/hnsw.rs:55/:107）；\
         实测 total 增量 {total_delta}（n={n}，interval={interval:?}）。\
         若 < 4 说明风暴未覆盖全部尝试窗口 —— 下调 storm_interval 放大写入比例"
    );
    assert_eq!(
        initial_delta, 0,
        "4 次尝试全部被丢弃、从未成功发布 ⇒ initial_build（已成功发布的初始构建数）\
         增量必须为 0（ADR-359 D-06：未发布的尝试不计入）；实测 {initial_delta}（n={n}）"
    );
    assert_eq!(
        stale_delta, MAX_REBUILD_ATTEMPTS,
        "4 次尝试全部在 epoch 闸被丢弃 ⇒ 丢弃的**专属**信号是 stale_index，\
         增量必须为 4（ADR-359 D-06：良性丢弃记 stale_index，不动 failures）；\
         实测 {stale_delta}（n={n}）"
    );
    assert_eq!(
        failure_delta, 0,
        "良性丢弃不是失败 ⇒ failures 增量必须为 0；实测 {failure_delta}（n={n}）"
    );

    match result {
        Err(WorkflowError::Permanent(message)) => assert!(
            message.contains("hnsw rebuild repeatedly raced with concurrent writes"),
            "Permanent 消息必须含 store/hnsw.rs:154-156 的原文片段；实测 {message:?}（n={n}）"
        ),
        other => panic!(
            "无索引时 4 次重试耗尽必须 fail-closed 报 \
             Err(Permanent(\"…hnsw rebuild repeatedly raced with concurrent writes\"))\
             （store/hnsw.rs:150-157 + handler.rs:93）；实测 {other:?}（n={n}）"
        ),
    }

    drop(store);
    drop(tmp);
}

/// 用例 6：规模档召回质量分布门 —— 重建产物必须把「向量完全相同」的探针召回进
/// dense 通道前排。
///
/// # 参数
/// - `n`：seed 条目数。
///
/// # 锁什么
/// 「重建出来的东西能不能用」。前 5 条用例锁的是**重建流程**（单飞 / epoch / 取消 /
/// 降级），没有一条验证**重建产物的检索质量**：快照少覆盖了一批条目、发布时点错位、
/// 图结构退化 —— 这些缺陷对 5 条不变式全部隐形，却让召回塌到随机水平。本用例把
/// 「规模」与「召回质量」两个轴接起来。
///
/// # 步骤
/// 1. [`seed`] n 条（向量取 `dim_vec(i)`，512 维伪随机 ⇒ 任意两条几乎正交）；
/// 2. 经生产 handler 显式重建一次（[`rebuild_task`] + [`ctx`]）——
///    必须测**重建产物**，不能测惰性构建前的旧索引；
/// 3. 取 [`RECALL_PROBES`] 个探针，探针索引号 `i = k × n / RECALL_PROBES` 均匀铺开；
///    每个探针用 `dim_vec(i)` 查询，标准答案 = `seed-{i}`（向量与被索引向量
///    **完全相同** ⇒ 距离 0 ⇒ 理论 top-1 唯一）；
/// 4. 记录标准答案的 `dense_rank`（`None` = dense 通道完全没召回）。
///
/// # 通过标准
/// - **前置条件**：`rebuild_attempts ≥ 1`（重建真的发生了）；非成员探针的 dense
///   通道必须返回满 [`RECALL_TOP_K`] 条（索引点数充足且可服务 —— 否则召回统计会因
///   「索引里根本没点」而全 0，变成假绿）；
/// - **分布门**：漏检数 ≤ 探针数 × [`RECALL_MAX_MISS_RATIO`]、`dense_rank` 中位数 ≤
///   [`recall_max_p50_rank(n)`]（10K/50K=2，100K=4）；recall@1 仅在
///   [`recall_at1_gate`] 为真的 10K 档受 [`RECALL_MIN_AT_1`] 约束，50K/100K 只观测。
///   （recall@Top-K 与漏检数同源——dense 通道只返回前 K 条，故 `dense_rank` 必落在
///   `1..=K`，「被召回」等价于「漏检数 = 探针数 − 命中数」——故只留漏检比例一个口径。）
///
/// # WHY 用分布门而非单点断言
/// HNSW 是近似算法，「每个探针必须命中」是彩票断言（跑一次绿一次红，不能当门）；
/// 分布门把近似误差容忍成「少数几个漏检 + 多数指标达标」，同时对「索引内容缺失」
/// 仍然敏感（漏检数随规模线性放大，直接击穿 [`RECALL_MAX_MISS`]）。
///
/// # WHY `dense_rank` 可直接当召回名次
/// dense 通道的结果由 `nexus-compute` 的 `xts_top_k_by` 按相似度降序产出
/// （`vector/hnsw_store.rs:335-338`），`rrf_fuse` 再按出现次序赋 1-based 名次
/// （`search.rs:210-226`）⇒ `dense_rank` 是真名次，不是插入序。
async fn case_recall_quality(n: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("recall-quality.db"));
    config.read_pool_size = 2;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, n).await;

    // 显式重建（生产 handler 路径）—— 必须测「重建产物」。
    let task = rebuild_task(&store);
    let output = task
        .run_async(&[], &ctx(tier_budget(n)))
        .await
        .expect("规模档召回质量用例：重建必须成功（handler 返回了错误）");
    let attempts = metric(&output, "rebuild_attempts");
    assert!(
        attempts >= 1.0,
        "前置条件未满足：rebuild_attempts = {attempts}（须 ≥ 1）—— 本次没有真正重建，
        后面测的是陈旧索引而非重建产物（n={n}）"
    );

    // 前置条件：非成员探针（seed 取 n+7 ⇒ 必不在 `[0, n)` 的 seed 区间内）必须拿到
    // 满 top-k，证明重建后的索引点数充足且可服务。
    let outsider = dim_vec(n as u64 + 7);
    let outsider_hits = store
        .hybrid_query("recall-outsider", Some(&outsider), RECALL_TOP_K)
        .await
        .unwrap();
    assert_eq!(
        outsider_hits.len(),
        RECALL_TOP_K,
        "前置条件未满足：非成员探针的 dense 通道只返回 {} 条（应满 {RECALL_TOP_K} 条），
        说明重建后的索引点数不足或不可服务（n={n}）",
        outsider_hits.len()
    );

    // 分布采样：探针向量与被索引向量完全相同 ⇒ 理论 top-1 唯一（距离 0）。
    let mut ranks: Vec<Option<usize>> = Vec::with_capacity(RECALL_PROBES);
    for k in 0..RECALL_PROBES {
        let idx = (k * n) / RECALL_PROBES;
        let ground_truth = format!("seed-{idx}");
        let probe = dim_vec(idx as u64);
        let hits = store
            .hybrid_query("recall-probe", Some(&probe), RECALL_TOP_K)
            .await
            .unwrap();
        ranks.push(
            hits.iter()
                .find(|hit| hit.doc_id == ground_truth)
                .and_then(|hit| hit.dense_rank),
        );
    }

    let total = RECALL_PROBES as f64;
    let misses = ranks.iter().filter(|r| r.is_none()).count();
    let at_1 = ranks.iter().filter(|r| **r == Some(1)).count();
    let mut sorted: Vec<usize> = ranks.iter().filter_map(|r| *r).collect();
    sorted.sort_unstable();
    let p50 = sorted.get(sorted.len() / 2).copied().unwrap_or(usize::MAX);
    let recall = 1.0 - misses as f64 / total;
    let recall_at_1 = at_1 as f64 / total;
    // 漏检上限按比例折算（见 RECALL_MAX_MISS_RATIO）⇒ 与档位/探针数无关。
    let max_miss = (total * RECALL_MAX_MISS_RATIO).floor() as usize;

    eprintln!(
        "[recall_quality n={n}] probes={RECALL_PROBES} rebuild_attempts={attempts} \
         misses={misses}/{max_miss} recall={recall:.3} \
         recall@1={recall_at_1:.3} p50_rank={p50} ranks={ranks:?}"
    );

    assert!(
        misses <= max_miss,
        "dense 漏检 {misses} 个（上限 {max_miss} = {RECALL_PROBES} × \
         {RECALL_MAX_MISS_RATIO:.2}）：重建产物没能召回绝大多数探针的精确匹配项 \
         ⇒ 索引内容缺失或图质量崩塌；实测 recall={recall:.3} ranks={ranks:?}（n={n}）"
    );
    if recall_at1_gate(n) {
        assert!(
            recall_at_1 >= RECALL_MIN_AT_1,
            "recall@1 = {recall_at_1:.3} < 下限 {RECALL_MIN_AT_1:.2}：精确匹配的探针没能 \
             排进 dense 第一位 ⇒ 近邻排序退化；实测 ranks={ranks:?}（n={n}）"
        );
    } else {
        eprintln!(
            "[recall_quality n={n}] recall@1={recall_at_1:.3} 仅观测、不设硬门：\
             近共线语料在 ≥50K 时 top-1 不唯一（详见 recall_at1_gate 文档）"
        );
    }
    let max_p50 = recall_max_p50_rank(n);
    assert!(
        p50 <= max_p50,
        "dense_rank 中位数 {p50} > 上限 {max_p50}：重建产物把精确匹配项 \
         排到了中游 ⇒ 图搜索质量退化；实测 ranks={ranks:?}（n={n}）"
    );

    drop(store);
    drop(tmp);
}

// --------------------------------------------------------------------------- 档位驱动

/// 顺序跑完一档的六条用例，每档每用例独立 tempdir + 独立 store。
///
/// # 参数
/// - `n`：seed 条目数（10_000 / 50_000 / 100_000）。
///
/// # 行为
/// 1. [`memory_precheck`] 不通过 ⇒ `eprintln!("[SKIP] ...")` 后 **return**（不 panic）；
/// 2. 顺序跑 6 个用例（单飞 / epoch CAS / 取消哨兵 / 降级有索引 / 降级无索引 /
///    召回质量分布门），
///    每个用例自建 tempdir + store，用完立即 `drop`（用例函数末尾显式 drop）释放内存；
/// 3. 每个用例的 `WorkflowContext.deadline` 用 [`tier_budget`]（用例 3 用
///    [`cancel_deadline`]，它必须落在快照完成与建图完成之间）；
/// 4. 每档跑完 `eprintln!` 实际耗时，供后续标定。
///
/// # WHY 顺序而非并发
/// 50K 档的内存峰值（~711 MB）已要求独占机器；并发跑 6 个用例会把峰值叠加 6 倍
/// ⇒ 必然 OOM。顺序跑 + 立即 drop 是唯一能让 50K 档在 2 GiB 缺省预检线上成立的形状。
///
/// # WHY 内存预检不通过只跳过不 panic
/// 见 [`memory_precheck`]：内存预算是环境属性，把机器规格标红等于把环境问题
/// 伪装成代码回归。
async fn run_all_invariants(n: usize) {
    if !memory_precheck(n) {
        return;
    }

    let started = Instant::now();
    eprintln!(
        "[scale n={n}] 开始：峰值估算 {} MB ×2.0 = {} MB，可用 {} MB，\
         tier_budget={:?} est_build_ms={} late_write_delay={:?} \
         cancel_deadline={:?} storm_interval={:?}",
        need_bytes(n) / 1_000_000,
        need_bytes(n).saturating_mul(2) / 1_000_000,
        available_bytes() / 1_000_000,
        tier_budget(n),
        est_build_ms(n),
        late_write_delay(n),
        cancel_deadline(n),
        storm_interval(n),
    );

    // 诊断/标定入口：CHIMERA_L5_SCALE_CASE=<case> 时只跑指定用例。
    // 默认不设置 ⇒ 六条顺序全跑，生产/CI 口径不变。
    let selected = std::env::var("CHIMERA_L5_SCALE_CASE").unwrap_or_default();
    match selected.as_str() {
        "single_flight" => case_single_flight(n).await,
        "write_during_build" => case_write_during_build(n).await,
        "deadline_cancelled" => case_deadline_cancelled(n).await,
        "storm_degrade" => case_write_storm_degrade(n).await,
        "storm_fail_closed" => case_write_storm_fail_closed(n).await,
        "recall_quality" => case_recall_quality(n).await,
        "" => {
            case_single_flight(n).await;
            case_write_during_build(n).await;
            case_deadline_cancelled(n).await;
            case_write_storm_degrade(n).await;
            case_write_storm_fail_closed(n).await;
            case_recall_quality(n).await;
        }
        other => panic!(
            "未知 CHIMERA_L5_SCALE_CASE={other:?}；合法值：single_flight / \
             write_during_build / deadline_cancelled / storm_degrade / \
             storm_fail_closed / recall_quality（或留空跑全部）"
        ),
    }

    eprintln!(
        "[scale n={n}] 用例组完成（selection={selected:?}）：墙钟 {:?}（供后续标定 tier_budget / 窗口）",
        started.elapsed()
    );
}

// --------------------------------------------------------------------------- 三个档位入口
// 命名约束：见文件头「命名约束」节 —— 不得包含 13 个 slo-blocking 名的任一子串，
// 也不得以 test_hnsw_ 开头。
// IGN_ATTR_RE 约束：reason 字符串与紧随其后的属性里绝对禁止出现 `fn` 二字
// （check_perf_redlines.py:1408-1409 取 `#[ignore` 后 2000 字符内首个 `fn`）。

#[ignore = "10K 档：debug 建图 >60s + 内存峰值 ~356 MB；进每日 slo-daily 观测"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rebuild_scale_10k_all_invariants() {
    run_all_invariants(10_000).await;
}

#[ignore = "50K 档：内存峰值 ~711 MB 须独占机器；进每日 slo-daily 观测"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rebuild_scale_50k_all_invariants() {
    run_all_invariants(50_000).await;
}

#[ignore = "100K 档：内存峰值 ~1_154 MB（×2.0 = 2_308 MB）超过缺省 2 GiB 预检线；刻意不接入自动通道，须在内存 >=8 GiB 的机器上手跑"]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rebuild_scale_100k_all_invariants() {
    run_all_invariants(100_000).await;
}
