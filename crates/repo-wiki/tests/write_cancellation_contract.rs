//! 写取消窗口契约测试 — 「SQLite 已提交、回执未送达」时派生状态必须不丢
//!
//! 目标语义（L5 重构计划 Task 1 的失败边界）：
//! 写 future 在写线程已提交 SQLite 事务、但调用方拿到 oneshot 回执之前被取消，
//! 派生状态（HNSW epoch / 条目计数 gauge / WikiUpdated 事件）必须与 SQLite
//! 提交保持一致，不得静默丢失；随后 dense search 不得看到陈旧索引。
//!
//! # 当前缺口（红灯依据）
//! `WikiStore::insert_inner` 把 `entry_count` 累加、`hnsw_epoch` 前移与
//! `WikiUpdated` 发布全部放在 `rx.await` 之后（调用方 future 内）。
//! 回执前取消 ⇒ SQLite 已落库而 epoch 未前移 ⇒ 惰性 HNSW 索引被判「新鲜」
//! 不再重建 ⇒ dense 检索静默漏掉已提交条目；gauge 与事件同步丢失。
//!
//! # 确定性构造（非时序彩票）
//! 1. `Waker::noop` 手动 poll 一次 insert future：send 同步发生，future 挂起
//!    在 oneshot 上，调用方侧的派生更新一行都不会运行（写线程此刻仍在睡眠，
//!    调度器无法在 send→poll 的纳秒窗口内完成一次完整 SQLite 事务）；
//! 2. 用「写线程 FIFO 探针」`create_anchor` 证明目标写已提交：mpsc 按发送
//!    顺序被写线程消费，探针回执到达 ⇒ 排在它前面的 insert 已提交且回执已发
//!    （此刻精确命中取消窗口：提交完成、回执未消费）；
//! 3. drop future 即「拿到回执前取消」，此后派生更新代码路径不可能再运行。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use nexus_contracts::knowledge::{
    EmbeddingSpec, EncoderId, KnowledgeQuery, QueryEmbedding, SearchLimit,
};
use repo_wiki::{Layer, WikiConfig, WikiEntry, WikiStore};

/// 测试向量维度（小维度加速 HNSW 构建，语义与默认 512 等价）
const DIM: usize = 4;
/// 稀疏通道保证不命中的查询文本（隔离出纯 dense 通道的哨兵词）
const NO_MATCH_QUERY: &str = "qxj-no-such-token";

fn entry(id: &str, title: &str, embedding: [f32; DIM]) -> WikiEntry {
    WikiEntry::new(
        id,
        title,
        format!("{title} body"),
        vec!["write-cancel-contract".into()],
        embedding.to_vec(),
    )
}

fn open_store(tmp: &tempfile::TempDir) -> WikiStore {
    WikiStore::open_with_config(
        WikiConfig::with_path(tmp.path().join("wiki.db"))
            .vector_dim(DIM)
            .fts_enabled(true),
    )
    .expect("打开 WikiStore 失败")
}

/// 以「稀疏必空 + dense 近邻」构造的纯 dense 通道查询。
fn dense_query(embedding: [f32; DIM]) -> (KnowledgeQuery, Option<QueryEmbedding>) {
    (
        KnowledgeQuery {
            text: NO_MATCH_QUERY.to_string(),
            limit: SearchLimit::new(10).expect("合法检索上限"),
        },
        Some(QueryEmbedding {
            spec: EmbeddingSpec {
                dim: DIM,
                encoder: EncoderId::new("write-cancellation-contract"),
            },
            values: embedding.to_vec(),
        }),
    )
}

async fn dense_hit_ids(store: &WikiStore, embedding: [f32; DIM]) -> Vec<String> {
    let (query, query_embedding) = dense_query(embedding);
    store
        .search(query, query_embedding)
        .await
        .expect("dense 检索失败")
        .into_iter()
        .map(|hit| hit.entry_id.as_str().to_string())
        .collect()
}

/// 手动 poll 一次：返回是否挂起在 oneshot 回执上。
///
/// WHY 返回 bool 而非直接断言：send 与首次 poll 之间的纳秒窗口里，重载 CI 上
/// 测试线程可能被抢占，写线程抢先完成 SQLite 提交并送回执 ⇒ 本次未命中窗口，
/// 由调用方以全新 store 重试；若窗口命中则 drop future 即取消。
fn poll_pending<F: Future>(future: &mut Pin<Box<F>>) -> bool {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    matches!(future.as_mut().poll(&mut cx), Poll::Pending)
}

/// 公共前置：写入 entry-a 并暖机 dense 索引（epoch == built，索引含 entry-a）。
async fn store_with_committed_a(tmp: &tempfile::TempDir) -> WikiStore {
    let store = open_store(tmp);
    store
        .insert(entry("entry-a", "alpha", [1.0, 0.0, 0.0, 0.0]))
        .await
        .expect("写入 entry-a 失败");
    let hits = dense_hit_ids(&store, [1.0, 0.0, 0.0, 0.0]).await;
    assert!(
        hits.iter().any(|id| id == "entry-a"),
        "暖机检索必须看到 entry-a（dense 通道健康性旁证）: {hits:?}"
    );
    store
}

/// 命中取消窗口：entry-b 在 SQLite 已提交、回执未消费时被调用方取消。
///
/// 返回 `false` 表示首次 poll 已被写线程抢先完成（未命中窗口，调用方应换新 store 重试）；
/// 返回 `true` 前已旁证：entry-b 确已落库（`get` 经读连接池读到 = 事务已提交）。
async fn cancel_insert_after_commit_before_receipt(store: &WikiStore) -> bool {
    let mut insert_b = Box::pin(store.insert(entry("entry-b", "beta", [0.0, 1.0, 0.0, 0.0])));
    if !poll_pending(&mut insert_b) {
        return false;
    }

    // FIFO 探针：create_anchor 不改条目数/epoch，是无副作用的写线程排队证明。
    // 探针回执到达 ⇒ 排在它前面的 entry-b insert 已提交且 oneshot 回执已发出。
    store
        .create_anchor(
            Layer::L9_Quest,
            "write-cancellation-contract".to_string(),
            "probe-entity".to_string(),
        )
        .await
        .expect("FIFO 探针写入失败");

    // 拿到回执前取消：SQLite 已提交，调用方侧派生更新随 future 一并丢弃。
    drop(insert_b);

    assert!(
        store
            .get("entry-b".into())
            .await
            .expect("读取 entry-b 失败")
            .is_some(),
        "取消窗口构造失败：entry-b 未落库（探针顺序被违反）"
    );
    true
}

const MAX_CANCEL_WINDOW_ATTEMPTS: usize = 16;

/// 构造命中取消窗口的 store（entry-a 已提交并暖机 dense，entry-b 在回执前被取消）。
///
/// 重试只发生在首次 poll 未挂起（未命中窗口）时；16 次仍无法命中视作构造逻辑失效。
async fn cancelled_store_after_commit() -> (tempfile::TempDir, WikiStore) {
    for _ in 0..MAX_CANCEL_WINDOW_ATTEMPTS {
        let tmp = tempfile::tempdir().expect("创建临时目录失败");
        let store = store_with_committed_a(&tmp).await;
        if cancel_insert_after_commit_before_receipt(&store).await {
            return (tmp, store);
        }
        drop(store);
        drop(tmp);
    }
    panic!("{MAX_CANCEL_WINDOW_ATTEMPTS} 次尝试均未命中取消窗口（首次 poll 均被写线程抢先完成）");
}

#[tokio::test]
async fn cancelled_insert_must_not_leave_stale_dense_index() {
    let (_tmp, store) = cancelled_store_after_commit().await;

    // 期望行为：派生状态与 SQLite 提交一致 ⇒ dense 索引必须包含 entry-b。
    // 当前实现：epoch 前移随 future 丢失，索引被判「新鲜」而静默漏条目 ⇒ 红。
    let hits = dense_hit_ids(&store, [0.0, 1.0, 0.0, 0.0]).await;
    assert!(
        hits.iter().any(|id| id == "entry-b"),
        "dense 检索不得看到陈旧索引：entry-b 已提交却未命中（派生 epoch 已丢失）: {hits:?}"
    );
}

#[tokio::test]
async fn cancelled_insert_must_not_lose_entry_count() {
    let (_tmp, store) = cancelled_store_after_commit().await;

    assert_eq!(
        store.count().await.expect("count 失败"),
        2,
        "SQLite 真值应为 2（取消窗口构造旁证）"
    );
    // 期望行为：gauge 与 SQLite 提交一致。当前实现：累加随 future 丢失 ⇒ 红。
    assert_eq!(
        store.metrics().entries_total.get(),
        2,
        "条目计数 gauge 必须与 SQLite 提交一致，回执前取消不得丢失"
    );
}

#[tokio::test]
async fn cancelled_insert_must_not_lose_wiki_updated_event() {
    let (_tmp, _store, mut rx) = {
        let mut hit = None;
        for _ in 0..MAX_CANCEL_WINDOW_ATTEMPTS {
            let tmp = tempfile::tempdir().expect("创建临时目录失败");
            let bus = event_bus::EventBus::new();
            let rx = bus.subscribe();
            let store = open_store(&tmp).with_event_bus(bus);

            store
                .insert(entry("entry-a", "alpha", [1.0, 0.0, 0.0, 0.0]))
                .await
                .expect("写入 entry-a 失败");
            if cancel_insert_after_commit_before_receipt(&store).await {
                hit = Some((tmp, store, rx));
                break;
            }
            drop(store);
            drop(tmp);
        }
        hit.expect("未命中取消窗口：首次 poll 均被写线程抢先完成")
    };

    // 期望行为：每次真实提交对应恰好一条 WikiUpdated（entry-a、entry-b 各一）。
    // 当前实现：entry-b 的事件发布在 future 尾部，随取消丢失 ⇒ 红。
    let mut wiki_updated = 0usize;
    while let Ok(Some(event)) = rx.try_recv() {
        if matches!(event, event_bus::NexusEvent::WikiUpdated { .. }) {
            wiki_updated += 1;
        }
    }
    assert_eq!(
        wiki_updated, 2,
        "WikiUpdated 事件必须与每次真实提交一一对应，回执前取消不得丢事件"
    );
}
