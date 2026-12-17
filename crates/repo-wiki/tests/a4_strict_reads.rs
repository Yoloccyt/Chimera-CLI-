//! A4 回归：持久化行损坏必须显式传播，公开 HNSW 入口拒绝非有限浮点数。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use nexus_contracts::knowledge::WikiEntryId;
use nexus_contracts::{VectorStore, VectorStoreExt};
use repo_wiki::{HnswStore, WikiConfig, WikiEntry, WikiError, WikiStore};
use rusqlite::params;

fn entry(id: &str) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        "needle strict-row-content".to_string(),
        vec!["strict".into()],
        vec![0.25; 4],
    )
}

async fn assert_corrupt_reads(
    path: &std::path::Path,
    update_sql: &str,
    value: impl rusqlite::ToSql,
    field: &str,
) {
    let store = WikiStore::open_with_config(
        WikiConfig::with_path(path.to_path_buf())
            .vector_dim(4)
            .fts_enabled(true),
    )
    .unwrap();
    store.insert(entry("broken")).await.unwrap();

    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute(update_sql, params![value]).unwrap();
    drop(conn);

    let errors = [
        store.get("broken".into()).await.unwrap_err(),
        store
            .get_many(vec![WikiEntryId::new("broken")])
            .await
            .unwrap_err(),
        store.search_fulltext("needle".into()).await.unwrap_err(),
    ];
    for error in errors {
        assert!(
            matches!(error, WikiError::CorruptEntry { ref entry_id, ref reason } if entry_id == "broken" && reason.contains(field)),
            "损坏行不得静默降级且应指出字段 {field}: {error:?}"
        );
    }
}

#[tokio::test]
async fn a4_bad_embedding_blobs_are_corrupt_entries() {
    for (name, blob) in [
        ("odd", vec![0_u8, 1, 2]),
        ("wrong-dim", vec![0_u8; 8]),
        ("nan", {
            let mut bytes = Vec::new();
            for value in [0.25_f32, 0.25, f32::NAN, 0.25] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            bytes
        }),
        ("inf", {
            let mut bytes = Vec::new();
            for value in [0.25_f32, 0.25, f32::INFINITY, 0.25] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            bytes
        }),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        assert_corrupt_reads(
            &tmp.path().join(format!("{name}.db")),
            "UPDATE entries SET embedding = ?1 WHERE entry_id = 'broken'",
            blob,
            "embedding",
        )
        .await;
    }
}

#[tokio::test]
async fn a4_bad_json_and_timestamps_are_corrupt_entries() {
    let cases: [(&str, &str, &str); 4] = [
        (
            "tags",
            "UPDATE entries SET tags = ?1 WHERE entry_id = 'broken'",
            "not-json",
        ),
        (
            "temporal_meta",
            "UPDATE entries SET temporal_meta = ?1 WHERE entry_id = 'broken'",
            "not-json",
        ),
        (
            "created_at",
            "UPDATE entries SET created_at = ?1 WHERE entry_id = 'broken'",
            "not-a-timestamp",
        ),
        (
            "updated_at",
            "UPDATE entries SET updated_at = ?1 WHERE entry_id = 'broken'",
            "not-a-timestamp",
        ),
    ];
    for (name, sql, value) in cases {
        let tmp = tempfile::tempdir().unwrap();
        assert_corrupt_reads(&tmp.path().join(format!("{name}.db")), sql, value, name).await;
    }
}

#[test]
fn a4_public_hnsw_rejects_non_finite_upsert_query_and_batch() {
    let store = HnswStore::with_dim(3);
    store.upsert("good", &[1.0, 0.0, 0.0], ()).unwrap();

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(store.upsert("bad", &[1.0, bad, 0.0], ()).is_err());
        assert!(store.top_k(&[1.0, bad, 0.0], 1, "").is_err());
        assert!(store
            .insert_batch(vec![
                ("batch-good".into(), vec![0.0, 1.0, 0.0], ()),
                ("batch-bad".into(), vec![1.0, bad, 0.0], ()),
            ])
            .is_err());
    }

    let hits = store.top_k(&[1.0, 0.0, 0.0], 10, "").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "good", "失败 batch 不得部分提交");
}

#[tokio::test]
async fn a4_public_hnsw_async_query_rejects_non_finite_values() {
    let store = HnswStore::with_dim(2);
    assert!(store.top_k_blocking(vec![f32::NAN, 0.0], 1).await.is_err());
}
