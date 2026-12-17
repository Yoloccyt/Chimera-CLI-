//! L5 重构 Task 4 读路径硬化契约测试
//!
//! 覆盖(brief Step 6 测试矩阵):
//! - **pool=1 读池**:HNSW 重建期间并发读必须可调度(D-10:重建不得长期
//!   占用读连接——快照释放后建图不占任何 SQLite 连接)
//! - **pool=2 写读并发**:写入与读/dense 检索交错,最终一致性不丢失效信号
//! - **取消重建**:建图中途取消(abort)后,后续 dense 检索必须拿到新鲜
//!   结果(陈旧图不得顶替新状态)
//! - **Current-only 单快照**:`search_fulltext` 单 SQL 物化后归档条目不得
//!   泄漏进结果(D-12)
//! - **list 有界(D-13)**:`get_many` / `list_*` 上限 fail-closed,
//!   默认上限兼容既有调用,Current-only 变体过滤归档行
//! - **RRF 权重 fail-closed**:NaN/Inf/负值权重显式拒绝

#![allow(clippy::unwrap_used, clippy::expect_used, deprecated)] // test/bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::time::Duration;

use nexus_contracts::knowledge::WikiEntryId;
use repo_wiki::search::HybridSearchConfig;
use repo_wiki::store::MAX_SEARCH_LIMIT;
use repo_wiki::{ArchiveReason, WikiConfig, WikiEntry, WikiError, WikiStore};

/// 测试条目数(重建窗口):debug 下 HNSW 建图需数秒,保证 cancel/并发窗口
#[allow(clippy::identity_op)]
const REBUILD_WINDOW_ENTRIES: usize = 1200;

fn dim_vec(seed: u64) -> Vec<f32> {
    // 与 hnsw_p95_test 同款的确定性伪随机向量(近共线但可区分)
    (0..512)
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
        vec!["t4".into()],
        embedding,
    )
}

async fn seed(store: &WikiStore, n: usize) {
    let batch: Vec<WikiEntry> = (0..n)
        .map(|i| {
            make_entry(
                &format!("seed-{i}"),
                &format!("seed content {i}"),
                dim_vec(i as u64),
            )
        })
        .collect();
    // 分批写入,避免单批过大
    for chunk in batch.chunks(400) {
        store.insert_batch(chunk.to_vec()).await.unwrap();
    }
}

/// 触发一次 dense 检索(惰性重建/按需重建的入口)
async fn dense_probe(
    store: &WikiStore,
    query: &[f32],
    top_k: usize,
) -> Vec<(String, Option<usize>)> {
    store
        .hybrid_query("probe", Some(query), top_k)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.doc_id, r.dense_rank))
        .collect()
}

/// D-10 + pool=1:重建期间并发读必须可调度(读连接不被建图长期占用)。
#[tokio::test]
async fn read_pool_one_concurrent_reads_during_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("pool1.db"));
    config.read_pool_size = 1;
    let store = WikiStore::open_with_config(config).unwrap();
    seed(&store, REBUILD_WINDOW_ENTRIES).await;
    let probe_vec = dim_vec(42);
    store
        .insert(make_entry("probe-1", "probe content", probe_vec.clone()))
        .await
        .unwrap();

    // 首次 dense 检索触发全量建图(数秒级);建图期间读池只有 1 个连接,
    // 若建图占用读连接(D-10 旧实现),并发读会被拖到建图完成。
    let rebuild_store = store.clone();
    let probe_for_task = probe_vec.clone();
    let rebuild_task =
        tokio::spawn(async move { dense_probe(&rebuild_store, &probe_for_task, 8).await });

    // 给快照阶段留启动时间,随后在读池只有 1 个连接的条件下并发读
    tokio::time::sleep(Duration::from_millis(100)).await;
    for i in 0..24u32 {
        let id = format!("seed-{}", i * 7);
        tokio::time::timeout(Duration::from_secs(5), store.get(id))
            .await
            .expect("pool=1 下 get 不得被重建饿死(超时)")
            .expect("get 应成功")
            .expect("条目应存在");
        tokio::time::timeout(
            Duration::from_secs(5),
            store.search_fulltext_ids("seed".into(), 10),
        )
        .await
        .expect("pool=1 下 sparse 检索不得被重建饿死(超时)")
        .expect("sparse 检索应成功");
    }

    rebuild_task.await.expect("重建任务 join 失败");
    // 重建完成后 dense 必须召回 probe(近精确向量)
    let results = dense_probe(&store, &probe_vec, 8).await;
    assert!(
        results
            .iter()
            .any(|(id, dense_rank)| id == "probe-1" && dense_rank.is_some()),
        "dense 通道必须召回 probe-1,实测 {results:?}"
    );
}

/// 写读并发(pool=2):写入与读/dense 检索交错,最终一致性完整。
#[tokio::test]
async fn read_pool_two_interleaved_write_read_dense() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = WikiConfig::with_path(tmp.path().join("pool2.db"));
    config.read_pool_size = 2;
    let store = WikiStore::open_with_config(config).unwrap();
    let shared = dim_vec(999);

    let writer = {
        let store = store.clone();
        let shared = shared.clone();
        tokio::spawn(async move {
            for i in 0..64 {
                store
                    .insert(make_entry(
                        &format!("w-{i}"),
                        &format!("并发写入 {i}"),
                        shared.clone(),
                    ))
                    .await
                    .unwrap();
            }
        })
    };
    let reader = {
        let store = store.clone();
        tokio::spawn(async move {
            for _ in 0..32 {
                let _ = store.get("w-0".to_string()).await;
                let _ = store.search_fulltext_ids("并发".into(), 10).await;
                tokio::task::yield_now().await;
            }
        })
    };
    writer.await.expect("writer join 失败");
    reader.await.expect("reader join 失败");

    // 最终一致性:全部 64 条写入在 dense 召回中(失效信号不丢)
    let results = dense_probe(&store, &shared, 64).await;
    for i in 0..64 {
        let id = format!("w-{i}");
        assert!(
            results
                .iter()
                .any(|(rid, rank)| rid == &id && rank.is_some()),
            "dense 必须召回 {id}(写读并发丢失效信号?)"
        );
    }
}

/// 取消重建安全:建图中途 abort 后,后续 dense 检索必须拿到新鲜结果——
/// 被取消的孤儿建图闭包不得把陈旧图发布为最新状态。
#[tokio::test]
async fn cancelled_rebuild_publishes_no_stale_index() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("cancel.db")).unwrap();
    seed(&store, REBUILD_WINDOW_ENTRIES).await;
    let probe_vec = dim_vec(7);
    store
        .insert(make_entry("early-1", "early", probe_vec.clone()))
        .await
        .unwrap();

    // 第一次 dense 检索:构建 v1 索引(只含 early-1)
    let r1 = dense_probe(&store, &probe_vec, 8).await;
    assert!(r1.iter().any(|(id, _)| id == "early-1"));

    // 写入使 epoch 前移 ⇒ 索引置脏
    let late_vec = dim_vec(8);
    store
        .insert(make_entry("late-1", "late", late_vec.clone()))
        .await
        .unwrap();

    // 触发重建并在建图窗口内取消
    let cancel_store = store.clone();
    let rebuild_task = tokio::spawn(async move { dense_probe(&cancel_store, &probe_vec, 8).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    rebuild_task.abort();

    // 留出让孤儿闭包跑到发布点的时间;此后查询必须自愈合为新鲜索引
    tokio::time::sleep(Duration::from_millis(500)).await;
    let results = tokio::time::timeout(Duration::from_secs(60), dense_probe(&store, &late_vec, 8))
        .await
        .expect("取消后 dense 检索超时");
    assert!(
        results
            .iter()
            .any(|(id, rank)| id == "late-1" && rank.is_some()),
        "取消重建后 dense 必须召回 late-1(陈旧图顶替了新状态?)"
    );
}

/// D-12:search_fulltext 单 SQL 物化 Current 快照——归档条目不得泄漏。
#[tokio::test]
async fn search_fulltext_is_current_only_after_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("fts.db")).unwrap();
    store
        .insert(make_entry("keep-1", "快照锚定关键词 保留", dim_vec(1)))
        .await
        .unwrap();
    store
        .insert(make_entry("drop-1", "快照锚定关键词 归档", dim_vec(2)))
        .await
        .unwrap();

    let found = store.search_fulltext("快照锚定".to_string()).await.unwrap();
    assert_eq!(found.len(), 2, "归档前应命中 2 条");

    let receipt = store
        .archive(WikiEntryId::new("drop-1"), ArchiveReason::Explicit)
        .await
        .unwrap();
    assert!(receipt.changed);

    let found = store.search_fulltext("快照锚定".to_string()).await.unwrap();
    let ids: Vec<&str> = found.iter().map(|e| e.entry_id.as_str()).collect();
    assert_eq!(ids, vec!["keep-1"], "归档条目不得出现在单快照检索结果中");
}

/// D-13:有界 list API —— 默认上限兼容、超限 fail-closed、Current 过滤。
#[tokio::test]
async fn list_bounds_fail_closed_and_paginated() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("list.db")).unwrap();
    for i in 0..12 {
        let tag = if i % 2 == 0 { "even" } else { "odd" };
        let entry = WikiEntry::new(
            format!("e-{i}"),
            format!("title-{i}"),
            format!("list entry {i}"),
            vec![tag.to_string()],
            dim_vec(i as u64),
        );
        store.insert(entry).await.unwrap();
    }

    // 默认上限兼容:12 条全量返回
    let all = store.list_all().await.unwrap();
    assert_eq!(all.len(), 12, "默认上限(1000)内 list_all 应全量返回");

    // 分页:两页不相交且并集大小正确
    let page0 = store.list_all_page(5, 0).await.unwrap();
    let page1 = store.list_all_page(5, 5).await.unwrap();
    assert_eq!(page0.len(), 5);
    assert_eq!(page1.len(), 5);
    let ids0: std::collections::HashSet<_> = page0.iter().map(|e| e.entry_id.as_str()).collect();
    let ids1: std::collections::HashSet<_> = page1.iter().map(|e| e.entry_id.as_str()).collect();
    assert!(ids0.is_disjoint(&ids1), "分页窗口不得重叠");
    assert_eq!(ids0.len() + ids1.len(), 10);

    // 超限 fail-closed(静默截断违反 fail-closed 纪律)
    let err = store
        .list_all_page(MAX_SEARCH_LIMIT + 1, 0)
        .await
        .expect_err("超过 MAX_SEARCH_LIMIT 的分页必须显式拒绝");
    assert!(matches!(err, WikiError::SearchLimitExceeded { .. }));
    let err = store
        .list_by_tag_bounded("even".into(), MAX_SEARCH_LIMIT + 1)
        .await
        .expect_err("超过 MAX_SEARCH_LIMIT 的 tag 过滤必须显式拒绝");
    assert!(matches!(err, WikiError::SearchLimitExceeded { .. }));

    // get_many 超限 fail-closed
    let too_many: Vec<WikiEntryId> = (0..MAX_SEARCH_LIMIT + 1)
        .map(|i| WikiEntryId::new(format!("missing-{i}")))
        .collect();
    let err = store
        .get_many(too_many)
        .await
        .expect_err("get_many 超过 MAX_SEARCH_LIMIT 必须显式拒绝");
    assert!(matches!(err, WikiError::SearchLimitExceeded { .. }));

    // Current-only 变体:归档行被过滤,旧签名保留含 Historical 的语义
    for id in ["e-1", "e-3"] {
        store
            .archive(WikiEntryId::new(id), ArchiveReason::Explicit)
            .await
            .unwrap();
    }
    let current = store.list_all_current(100).await.unwrap();
    assert_eq!(current.len(), 10, "list_all_current 不得含归档行");
    assert!(
        current
            .iter()
            .all(|e| e.entry_id != "e-1" && e.entry_id != "e-3"),
        "归档行泄漏进 Current-only 列表"
    );
    let all_after = store.list_all().await.unwrap();
    assert_eq!(
        all_after.len(),
        12,
        "list_all(旧签名)保留含 Historical 的审计语义"
    );

    let even_current = store.list_by_tag_current("even".into(), 100).await.unwrap();
    assert!(
        even_current
            .iter()
            .all(|e| e.entry_id != "e-1" && e.entry_id != "e-3"),
        "list_by_tag_current 不得含归档行"
    );
    assert!(!even_current.is_empty());
}

/// RRF 权重 fail-closed:NaN / 负值权重必须显式拒绝。
#[tokio::test]
async fn rrf_weight_validation_fail_closed() {
    for bad_weight in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
        let tmp = tempfile::tempdir().unwrap();
        let mut config = WikiConfig::with_path(tmp.path().join("rrf.db"));
        config.hybrid_search = HybridSearchConfig::new(60, bad_weight, 1.0);
        let store = WikiStore::open_with_config(config).unwrap();
        store
            .insert(make_entry("rrf-1", "rrf 权重校验", dim_vec(1)))
            .await
            .unwrap();

        let err = store
            .hybrid_query("rrf", Some(&dim_vec(1)), 5)
            .await
            .expect_err("NaN/Inf/负值 dense 权重必须 fail-closed");
        assert!(
            matches!(err, WikiError::InvalidInput(_)),
            "应报 InvalidInput,实测 {err:?}"
        );

        let mut config = WikiConfig::with_path(tmp.path().join("rrf2.db"));
        config.hybrid_search = HybridSearchConfig::new(60, 1.0, bad_weight);
        let store = WikiStore::open_with_config(config).unwrap();
        store
            .insert(make_entry("rrf-2", "rrf 权重校验", dim_vec(1)))
            .await
            .unwrap();
        let err = store
            .hybrid_query("rrf", Some(&dim_vec(1)), 5)
            .await
            .expect_err("NaN/Inf/负值 sparse 权重必须 fail-closed");
        assert!(matches!(err, WikiError::InvalidInput(_)), "实测 {err:?}");
    }
}

/// RRF 权重合法时混合检索照常工作(校验不误伤默认配置)。
#[tokio::test]
async fn rrf_weight_validation_passes_default_config() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("rrf-ok.db")).unwrap();
    let v = dim_vec(3);
    store
        .insert(make_entry("ok-1", "默认权重 正常检索", v.clone()))
        .await
        .unwrap();
    let results = store.hybrid_query("默认权重", Some(&v), 5).await.unwrap();
    assert_eq!(
        results[0].doc_id, "ok-1",
        "默认等权配置下近精确向量应排最前"
    );
}
