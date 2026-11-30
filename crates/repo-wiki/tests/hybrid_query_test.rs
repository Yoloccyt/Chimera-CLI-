//! P1-2:WikiStore::hybrid_query 混合检索集成测试
//!
//! 覆盖:
//! - sparse-only 退化模式(query_embedding = None)
//! - dense + sparse RRF 融合
//! - 查询嵌入维度不匹配的显式报错
//! - 惰性 HNSW 索引在写操作后脏重建

#![allow(clippy::unwrap_used, clippy::expect_used, deprecated)] // test/bench code idiom; E-5 targets production code
use std::time::Duration;

use repo_wiki::{WikiEntry, WikiError, WikiStore};

fn make_entry(id: &str, content: &str, embedding: Vec<f32>) -> WikiEntry {
    WikiEntry::new(id, "标题", content, vec!["test".into()], embedding)
}

fn dim_vec() -> Vec<f32> {
    vec![0.0; 512]
}

/// sparse-only 模式:无查询嵌入时走 FTS5 单通道,dense_rank 恒 None
#[tokio::test]
async fn test_hybrid_query_sparse_only_degradation() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("wiki.db")).unwrap();
    store
        .insert(make_entry("a", "Rust 异步编程入门", dim_vec()))
        .await
        .unwrap();
    store
        .insert(make_entry("b", "Rust 异步编程进阶", dim_vec()))
        .await
        .unwrap();
    store
        .insert(make_entry("c", "SQLite 调优指南", dim_vec()))
        .await
        .unwrap();

    let results = store.hybrid_query("异步编程", None, 5).await.unwrap();
    assert!(!results.is_empty());
    // 退化模式断言:sparse 路全命中,dense 路全未命中
    assert!(results.iter().all(|r| r.sparse_rank.is_some()));
    assert!(results.iter().all(|r| r.dense_rank.is_none()));
    // 命中条目 a 与 b(内容含"异步编程"),不含 c
    let ids: Vec<&str> = results.iter().map(|r| r.doc_id.as_str()).collect();
    assert!(ids.contains(&"a"));
    assert!(ids.contains(&"b"));
    assert!(!ids.contains(&"c"));
}

/// dense + sparse 融合:双通道命中的条目 RRF 分数最高排最前
#[tokio::test]
async fn test_hybrid_query_dense_sparse_fusion() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("wiki.db")).unwrap();

    // 构造向量:query 用 v_a;v_a 与自身余弦相似度 1.0 最高
    let v_a: Vec<f32> = (0..512)
        .map(|i| if i % 2 == 0 { 1.0 } else { 0.0 })
        .collect();
    let v_b: Vec<f32> = (0..512)
        .map(|i| if i % 3 == 0 { 1.0 } else { 0.0 })
        .collect();
    let v_c: Vec<f32> = (0..512).map(|_| -1.0).collect();

    store
        .insert(make_entry("a", "向量检索语义召回", v_a.clone()))
        .await
        .unwrap();
    store
        .insert(make_entry("b", "向量检索混合融合", v_b.clone()))
        .await
        .unwrap();
    store
        .insert(make_entry("c", "数据库事务隔离", v_c.clone()))
        .await
        .unwrap();

    let results = store.hybrid_query("向量检索", Some(&v_a), 3).await.unwrap();
    assert!(!results.is_empty());
    // dense 通道命中(索引已惰性构建)
    assert!(results.iter().any(|r| r.dense_rank.is_some()));
    // 条目 a 两路命中(dense 相似度最高 + sparse 关键词命中),应排最前
    assert_eq!(results[0].doc_id, "a");
}

/// 查询嵌入维度与 WikiConfig.vector_dim 不一致时显式报错
#[tokio::test]
async fn test_hybrid_query_dimension_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("wiki.db")).unwrap();
    store
        .insert(make_entry("a", "内容", dim_vec()))
        .await
        .unwrap();

    // 256 维查询向量 vs vector_dim=512
    let bad = vec![0.0; 256];
    let err = store.hybrid_query("内容", Some(&bad), 5).await.unwrap_err();
    assert!(matches!(
        err,
        WikiError::EmbeddingDimensionMismatch {
            expected: 512,
            actual: 256
        }
    ));
}

/// 写操作后惰性索引置脏,下次 dense 检索重建并召回新条目
#[tokio::test]
async fn test_hybrid_query_dirty_rebuild_after_insert() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("wiki.db")).unwrap();

    let v_a: Vec<f32> = (0..512)
        .map(|i| if i % 2 == 0 { 1.0 } else { 0.0 })
        .collect();
    store
        .insert(make_entry("a", "检索", v_a.clone()))
        .await
        .unwrap();
    // 首次 dense 检索:惰性构建索引
    let r1 = store.hybrid_query("检索", Some(&v_a), 5).await.unwrap();
    assert!(r1.iter().any(|r| r.doc_id == "a"));

    // 新增条目后索引应置脏,下次检索重建并召回新条目
    let v_b: Vec<f32> = (0..512)
        .map(|i| if i % 2 == 0 { 1.0 } else { 0.0 })
        .collect();
    store
        .insert(make_entry("b", "检索", v_b.clone()))
        .await
        .unwrap();
    let r2 = store.hybrid_query("检索", Some(&v_a), 5).await.unwrap();
    assert!(r2.iter().any(|r| r.doc_id == "b"));
}

/// pool=1/2 下 sparse 与 dense 必须并行；dense 不能等待被占用的读连接。
#[tokio::test]
async fn test_hybrid_query_pool_sizes_and_parallel_channels() {
    for pool_size in [1, 2] {
        let tmp = tempfile::tempdir().unwrap();
        let store = WikiStore::open_with_config(
            repo_wiki::WikiConfig::with_path(tmp.path().join("pool.db")).read_pool_size(pool_size),
        )
        .unwrap();
        let v: Vec<f32> = (0..512)
            .map(|i| if i % 2 == 0 { 1.0 } else { 0.0 })
            .collect();
        store
            .insert(make_entry("seed", "parallel keyword", v.clone()))
            .await
            .unwrap();
        store.hybrid_query("parallel", Some(&v), 5).await.unwrap();

        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocker_store = store.clone();
        let blocker = tokio::task::spawn_blocking(move || {
            blocker_store.with_read_conn_sync(move |_| {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
        });
        started_rx.await.unwrap();

        let query_store = store.clone();
        let query_v = v.clone();
        let query = tokio::spawn(async move {
            query_store
                .hybrid_query("parallel", Some(&query_v), 5)
                .await
        });
        // dense 通道必须能在 sparse 等待读连接时完成；串行实现会卡在此处。
        tokio::time::timeout(Duration::from_secs(2), async {
            while store.metrics().dense_latency.snapshot().calls == 1 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("dense channel did not run in parallel with blocked sparse read");
        release_tx.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        let result = query.await.unwrap().unwrap();
        assert!(result.iter().any(|hit| hit.doc_id == "seed"));
    }
}

/// W0-F3 回归:并发写入与 dense 检索竞争时,任何一次写入的失效信号都不得丢失。
///
/// 触发方式:首次检索构建索引后,并发执行"插入新条目 × dense 查询"——
/// 旧布尔脏标记实现下,若某次插入落在重建窗口内会被收尾的无条件清脏吞掉
/// (该条目从此在 dense 通道静默消失);epoch 版本计数实现下最终检索必须
/// 召回全部条目。
#[tokio::test]
async fn test_hybrid_query_concurrent_write_never_lost() {
    const N: usize = 8;
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("wiki.db")).unwrap();

    let v_seed: Vec<f32> = (0..512)
        .map(|i| if i % 2 == 0 { 1.0 } else { 0.0 })
        .collect();
    store
        .insert(make_entry("seed", "检索基准", v_seed.clone()))
        .await
        .unwrap();
    // 先构建一次索引(built_epoch 推进)
    let _ = store.hybrid_query("检索", Some(&v_seed), 5).await.unwrap();

    // 并发:N 路插入(全部与 seed 同向量,保证 dense 必然命中)与 dense 查询竞争
    let mut tasks = Vec::new();
    for i in 0..N {
        let store = store.clone();
        let v = v_seed.clone();
        tasks.push(tokio::spawn(async move {
            store
                .insert(make_entry(&format!("w{i}"), "并发检索", v))
                .await
                .unwrap();
        }));
    }
    // 同时持续触发 dense 查询(驱动可能的重建与单飞闸竞争)
    let query_store = store.clone();
    let q = v_seed.clone();
    let query_task = tokio::spawn(async move {
        for _ in 0..N {
            let _ = query_store.hybrid_query("检索", Some(&q), 20).await;
        }
    });
    for t in tasks {
        t.await.unwrap();
    }
    query_task.await.unwrap();

    // 最终一致性:全部 N 个并发写入 + seed 都在 dense 召回结果中
    // (断言 dense_rank.is_some() 而非仅 doc_id 出现——sparse 通道独立
    // 于 HNSW 索引,单独查 ids 无法检出 dense 失效信号丢失)
    let results = store.hybrid_query("检索", Some(&v_seed), 20).await.unwrap();
    for i in 0..N {
        let id = format!("w{i}");
        assert!(
            results
                .iter()
                .any(|r| r.doc_id == id && r.dense_rank.is_some()),
            "并发写入 w{i} 必须在 dense 召回中(失效信号丢失回归)"
        );
    }
    assert!(results
        .iter()
        .any(|r| r.doc_id == "seed" && r.dense_rank.is_some()));
}
