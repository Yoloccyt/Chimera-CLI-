#![allow(clippy::unwrap_used)]

use std::sync::atomic::Ordering;
use std::time::Duration;

use nexus_contracts::knowledge::{
    EmbeddingSpec, IdempotencyKey, KnowledgeQuery, QueryEmbedding, SearchLimit, WikiEntryId,
};
use nexus_contracts::{VectorStore, WikiEntry};
use repo_wiki::{HnswStore, IndexRebuildReason, WikiConfig, WikiError, WikiMetrics, WikiStore};
use rusqlite::Connection;

fn entry(id: &str) -> WikiEntry {
    WikiEntry {
        entry_id: id.into(),
        title: id.into(),
        content: format!("needle {id}"),
        tags: vec!["tag".into()],
        embedding: vec![1.0, 0.0, 0.0],
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        temporal_meta: None,
    }
}

fn open(path: &std::path::Path) -> WikiStore {
    WikiStore::open_with_config(WikiConfig {
        db_path: path.to_path_buf(),
        vector_dim: 3,
        ..Default::default()
    })
    .unwrap()
}

#[test]
fn latency_semantics_are_calls_total_ns_and_max_not_percentiles() {
    let metrics = WikiMetrics::new();
    metrics.sparse_latency.record(Duration::from_micros(10));
    metrics.sparse_latency.record(Duration::from_micros(30));
    assert_eq!(metrics.sparse_latency.snapshot().calls, 2);
    assert_eq!(metrics.sparse_latency.snapshot().total_ns, 40_000);
    assert_eq!(metrics.sparse_latency.snapshot().max_ns, 30_000);
    assert_eq!(metrics.dense_latency.snapshot().calls, 0);
}

#[test]
fn rebuild_reasons_and_corrupt_rows_have_distinct_counters() {
    let metrics = WikiMetrics::new();
    metrics.record_rebuild(IndexRebuildReason::InitialBuild, true);
    metrics.record_rebuild(IndexRebuildReason::StaleIndex, false);
    let snapshot = metrics.rebuilds.snapshot();
    assert_eq!(snapshot.total, 2);
    assert_eq!(snapshot.initial_build, 1);
    assert_eq!(snapshot.stale_index, 1);
    assert_eq!(snapshot.failures, 1);
    metrics.record_corrupt_row();
    assert_eq!(metrics.corrupt_rows.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn store_records_stage_latencies_and_rebuild_reasons_across_clones() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp.path().join("wiki.db"));
    let clone = store.clone();
    store
        .upsert_current(entry("a"), IdempotencyKey::new("obs-a"))
        .await
        .unwrap();

    let hits = clone
        .search(
            KnowledgeQuery {
                text: "needle".into(),
                limit: SearchLimit::new(10).unwrap(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(clone.metrics().sparse_latency.snapshot().calls, 1);
    assert_eq!(clone.metrics().rrf_latency.snapshot().calls, 1);
    assert_eq!(clone.metrics().dense_latency.snapshot().calls, 0);
    assert_eq!(clone.metrics().rebuilds.snapshot().total, 0);

    let _ = store
        .search(
            KnowledgeQuery {
                text: "needle".into(),
                limit: SearchLimit::new(10).unwrap(),
            },
            Some(QueryEmbedding {
                spec: EmbeddingSpec {
                    dim: 3,
                    encoder: nexus_contracts::knowledge::EncoderId::new("test"),
                },
                values: vec![1.0, 0.0, 0.0],
            }),
        )
        .await
        .unwrap();
    assert_eq!(store.metrics().dense_latency.snapshot().calls, 1);
    assert_eq!(store.metrics().rebuilds.snapshot().initial_build, 1);

    store
        .upsert_current(entry("b"), IdempotencyKey::new("obs-b"))
        .await
        .unwrap();
    let query = KnowledgeQuery {
        text: "needle".into(),
        limit: SearchLimit::new(10).unwrap(),
    };
    let embedding = Some(QueryEmbedding {
        spec: EmbeddingSpec {
            dim: 3,
            encoder: nexus_contracts::knowledge::EncoderId::new("test"),
        },
        values: vec![1.0, 0.0, 0.0],
    });
    let _ = clone
        .search(query.clone(), embedding.clone())
        .await
        .unwrap();
    let _ = clone.search(query, embedding).await.unwrap();
    let rebuilds = clone.metrics().rebuilds.snapshot();
    assert_eq!(rebuilds.total, 2);
    assert_eq!(rebuilds.stale_index, 1);

    let ids = [WikiEntryId::new("a"), WikiEntryId::new("missing")];
    assert_eq!(clone.get_many(ids).await.unwrap().len(), 1);
    assert_eq!(clone.metrics().get_many_latency.snapshot().calls, 1);
}

#[tokio::test]
async fn corrupt_rows_are_counted_without_changing_fail_closed_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    let store = open(&path);
    store
        .upsert_current(entry("good"), IdempotencyKey::new("obs-good"))
        .await
        .unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE entries SET tags = '{broken' WHERE entry_id = 'good'",
        [],
    )
    .unwrap();
    drop(conn);

    let err = store
        .get_many([WikiEntryId::new("good")])
        .await
        .unwrap_err();
    assert!(matches!(err, WikiError::CorruptEntry { .. }));
    assert_eq!(store.metrics().corrupt_rows.load(Ordering::Relaxed), 1);
    assert_eq!(store.metrics().get_many_latency.snapshot().calls, 1);
}

#[test]
fn hnsw_1k_fixture_is_real() {
    let store = HnswStore::with_dim(3);
    for i in 0..1000 {
        store
            .upsert(&format!("v{i}"), &[1.0, i as f32, 0.0], ())
            .unwrap();
    }
    let hits = store.top_k(&[1.0, 0.0, 0.0], 5, "").unwrap();
    assert!(!hits.is_empty(), "1K fixture 应可执行真实 HNSW 检索");
    assert!(hits.len() <= 5, "Top-K 结果不得越过请求上限");
}

#[tokio::test]
async fn empty_sparse_query_still_records_latency() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open(&tmp.path().join("wiki.db"));
    let hits = store.search_fulltext_ids("   ".into(), 10).await.unwrap();
    assert!(hits.is_empty());
    assert_eq!(store.metrics().sparse_latency.snapshot().calls, 1);
}
