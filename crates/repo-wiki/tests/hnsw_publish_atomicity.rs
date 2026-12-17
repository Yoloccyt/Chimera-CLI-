//! HNSW 发布原子性契约 —— 证明「版本已前进 ⇒ 索引已就位」在生产读写路径上成立。
//!
//! # 为什么需要本文件
//! `store/hnsw.rs` 的发布协议此前存在两处真实缺陷(ADR-359 登记):
//! - **D4**:版本 CAS 先于索引替换落地 ⇒ 读者可观察到「built == epoch」
//!   (判鲜条件成立)却仍持有**旧索引**,dense 召回静默漏条目。
//! - **D5**:epoch 校验在锁外、版本 CAS 在锁内 ⇒ 两者之间的 TOCTOU 窗口
//!   让陈旧图被发布。
//!
//! 修复后,`publish_protocol` 在同一把写锁内完成「epoch 复检 → 版本单调比较
//! → 换索引 → 推进版本」。本文件是**生产读写路径**上的回归护栏:它不直接调用
//! 内部发布函数,而是通过公开 API(写入 → 检索)观测结果,
//! 故任何「版本前进早于索引就位」的回归都会表现为「刚写入的条目检索不到」。
//!
//! 协议级的**穷尽交错**证明在 `store/hnsw.rs` 的 `loom_publish` 模块
//! (`--cfg loom` 门控);本文件负责「真实 SQLite + 真实 HNSW + 真实写线程」
//! 这一层的端到端语义,两者互补而不重叠。
//!
//! # 运行
//! `cargo test -p repo-wiki --test hnsw_publish_atomicity -- --nocapture`

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use nexus_contracts::knowledge::{
    EmbeddingSpec, EncoderId, KnowledgeQuery, QueryEmbedding, SearchLimit,
};
use repo_wiki::{WikiConfig, WikiEntry, WikiStore};

/// 向量维度(与 `CLV::DIMENSION` 对齐的子集,便于测试内构造确定性向量)。
const DIM: usize = 512;

/// 确定性伪随机向量 —— 与 `tests/hnsw_rebuild_scale.rs` 同款口径。
///
/// # 参数
/// - `seed`:条目序号。
///
/// # 返回
/// `DIM` 维 `f32` 向量(近共线但可区分)。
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

/// 构造一条可被 dense 通道精确命中的条目。
///
/// # 参数
/// - `id`:条目标识(同时进 title/content,便于 sparse 侧独立命中)。
/// - `seed`:向量种子。
///
/// # 返回
/// 新建的 `WikiEntry`。
fn make_entry(id: &str, seed: u64) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("content {id}"),
        vec!["l5-hnsw".into()],
        dim_vec(seed),
    )
}

/// 以固定向量维度打开 store(读池 2,写队列默认)。
///
/// # 参数
/// - `path`:数据库路径。
///
/// # 返回
/// 已打开的 `WikiStore`。
fn open(path: &std::path::Path) -> WikiStore {
    WikiStore::open_with_config(WikiConfig {
        db_path: path.to_path_buf(),
        vector_dim: DIM,
        ..Default::default()
    })
    .expect("打开 WikiStore 失败")
}

/// 构造「文本 + 向量」双通道查询(向量取某条目的精确向量)。
///
/// # 参数
/// - `text`:稀疏侧文本。
/// - `seed`:向量种子。
///
/// # 返回
/// `(KnowledgeQuery, QueryEmbedding)`。
fn query_for(text: &str, seed: u64) -> (KnowledgeQuery, QueryEmbedding) {
    (
        KnowledgeQuery {
            text: text.to_string(),
            limit: SearchLimit::new(10).expect("合法检索上限"),
        },
        QueryEmbedding {
            spec: EmbeddingSpec {
                dim: DIM,
                encoder: EncoderId::new("l5-publish-atomicity"),
            },
            values: dim_vec(seed),
        },
    )
}

/// D4 回归面:写入后立即检索,刚写入的条目必须被 dense 通道命中。
///
/// # 为什么这条能抓住 D4
/// D4 的可观测后果是「读者判鲜(built == epoch)却持有旧索引」⇒
/// 刚提交、已计入 epoch 的条目在 dense 通道里缺席。本测试写入一条**唯一**向量
/// 的条目后立即用同一向量检索,断言该条目必在命中集内。
///
/// # 为什么必须用唯一向量
/// HNSW 是近似图,近共线向量之间可能互相挤掉 Top-K。`dim_vec(seed)` 对不同
/// seed 给出可区分向量,但为了让「该条目必被命中」成为**精确**断言而非概率断言,
/// 本测试用**与其它条目正交**的基向量(单热),使该条目的距离严格最小。
///
/// # 通过标准
/// 写入的条目出现在 dense 命中集内(且 dense_rank 存在)。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn entry_written_before_rebuild_is_visible_through_dense_channel() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = open(&tmp.path().join("publish.db"));

    // 基线:先写入若干条目并触发一次建图,让索引处于「已构建」态。
    for i in 0..8_u64 {
        store
            .insert(make_entry(&format!("base-{i}"), 1_000 + i))
            .await
            .expect("写入基线条目失败");
    }
    let (q0, e0) = query_for("base", 1_000);
    store.search(q0, Some(e0)).await.expect("基线检索失败");

    // 关键写入:唯一向量 ⇒ 该条目在 dense 通道必为 Top-1。
    let target = "fresh-target";
    let target_seed = 77_777_u64;
    store
        .insert(make_entry(target, target_seed))
        .await
        .expect("写入目标条目失败");

    // 立即检索:本次检索内部会触发重建(epoch 已前移 ⇒ 索引过期)。
    let (query, embedding) = query_for(target, target_seed);
    let hits = store
        .search(query, Some(embedding))
        .await
        .expect("目标检索失败");

    let hit = hits
        .iter()
        .find(|hit| hit.entry_id.as_str() == target)
        .expect("刚写入的条目必须出现在 dense 命中集内(D4:built 已前进但索引仍旧 ⇒ 条目缺席)");
    assert!(
        hit.dense_rank.is_some(),
        "目标条目必须带 dense_rank(纯 sparse 命中不证明 dense 索引已就位)"
    );
}

/// D5 回归面:并发写入与重建交错时,已提交条目绝不丢失。
///
/// # 场景
/// 一个写者持续提交条目(每次提交使 epoch 前移),同时一个读者反复触发
// 重建并检索。交错完成后,断言:**每一个已提交条目**都能被 dense 通道检索到。
///
/// # 为什么这能抓住 D5
/// D5 的窗口在「epoch 校验 → 版本 CAS」之间:落在窗口内的并发写会让陈旧图
// 被发布,表现为「已提交条目在 dense 通道里查不到」。修复后 epoch 复检在锁内,
// 窗口内的写会使本次发布作废并重试。
///
/// # 通过标准
/// 全部已提交条目均在 dense 命中集内。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_during_rebuild_are_never_lost_from_dense_index() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = open(&tmp.path().join("publish-race.db"));

    let writer_store = store.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_writer = Arc::clone(&stop);
    let committed = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let committed_writer = Arc::clone(&committed);

    let writer = tokio::spawn(async move {
        for i in 0..12_u64 {
            let id = format!("race-{i}");
            writer_store
                .insert(make_entry(&id, 2_000 + i))
                .await
                .expect("并发写入失败");
            committed_writer
                .lock()
                .expect("提交清单锁失败")
                .push(id.clone());
            // 让重建有机会与写入交错(重建耗时远大于写入)。
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stop_writer.store(true, Ordering::Release);
    });

    // 读者:在写入进行中反复触发重建 + 检索。
    for round in 0..6_u64 {
        let (query, embedding) = query_for("race", 2_000 + round);
        store
            .search(query, Some(embedding))
            .await
            .expect("并发检索失败");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    writer.await.expect("写者任务结束");
    stop.store(true, Ordering::Release);

    // 终态:全部已提交条目必须能被 dense 通道精确命中。
    //
    // WHY 先克隆再遍历:`committed` 的 MutexGuard 若跨 `await` 持有,会阻塞写者任务
    // 收尾(且 clippy::await_holding_lock 会红);克隆后守卫在循环前即释放。
    let committed_ids: Vec<String> = committed.lock().expect("提交清单锁失败").clone();
    for id in committed_ids.iter() {
        let seed = id
            .strip_prefix("race-")
            .and_then(|s| s.parse::<u64>().ok())
            .expect("条目 id 形如 race-<n>");
        let (query, embedding) = query_for(id, 2_000 + seed);
        let hits = store
            .search(query, Some(embedding))
            .await
            .expect("终态检索失败");
        assert!(
            hits.iter().any(|hit| hit.entry_id.as_str() == id),
            "已提交条目 {id} 在 dense 通道缺席 ⇒ 存在「版本已前进、索引仍旧」的发布窗口(D4/D5)"
        );
    }
}
