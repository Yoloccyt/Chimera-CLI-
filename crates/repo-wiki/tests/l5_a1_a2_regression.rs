//! L5 A1/A2 回归测试 — 时间状态单调性、写事务原子性与向量契约。

#![allow(clippy::unwrap_used, clippy::expect_used, deprecated)]

use nexus_contracts::knowledge::WikiEntryId;
use nexus_contracts::{TemporalMeta, TransitionType};
use repo_wiki::{WikiConfig, WikiEntry, WikiError, WikiStore};
use rusqlite::params;

fn entry(id: &str, embedding: Vec<f32>) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("content-{id}"),
        vec![],
        embedding,
    )
}

fn historical_entry(id: &str) -> WikiEntry {
    entry(id, vec![0.5; 512]).with_temporal_meta(TemporalMeta {
        valid_from: 1,
        valid_until: Some(2),
        transition_type: TransitionType::Historical,
        confidence: 0.5,
    })
}

async fn seed_historical(store: &WikiStore, id: &str) {
    store.insert(entry(id, vec![0.5; 512])).await.unwrap();
    store.insert(historical_entry(id)).await.unwrap();
    assert!(store
        .get(id.to_string())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
}

fn assert_temporal_regression(err: WikiError, id: &str) {
    assert!(
        err.to_string().contains("temporal state regression") && err.to_string().contains(id),
        "应返回携带条目 ID 的 TemporalStateRegression,实测 {err:?}"
    );
}

// === A1:Historical 单调性 ===

#[tokio::test]
async fn a1_insert_rejects_historical_resurrection_in_write_transaction() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("temporal-insert.db")).unwrap();
    seed_historical(&store, "archived").await;

    let err = store
        .insert(entry("archived", vec![0.25; 512]))
        .await
        .unwrap_err();
    assert_temporal_regression(err, "archived");
    let stored = store.get("archived".to_string()).await.unwrap().unwrap();
    assert!(stored.is_historical());
    assert_eq!(stored.embedding, vec![0.5; 512]);
}

#[tokio::test]
async fn a1_insert_batch_rejects_resurrection_and_rolls_back_whole_batch() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("temporal-batch.db")).unwrap();
    seed_historical(&store, "archived").await;

    let err = store
        .insert_batch(vec![
            entry("batch-new", vec![0.25; 512]),
            entry("archived", vec![0.25; 512]),
        ])
        .await
        .unwrap_err();
    assert_temporal_regression(err, "archived");
    assert!(store.get("batch-new".to_string()).await.unwrap().is_none());
    assert!(store
        .get("archived".to_string())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
    assert_eq!(store.count().await.unwrap(), 1);
}

#[tokio::test]
async fn a1_contradiction_insert_rejects_resurrection_without_archiving_candidates() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("temporal-contradiction.db")).unwrap();
    seed_historical(&store, "archived").await;
    store
        .insert(entry("candidate", vec![0.5; 512]))
        .await
        .unwrap();

    let err = store
        .insert_with_contradiction_check(entry("archived", vec![0.5; 512]))
        .await
        .unwrap_err();
    assert_temporal_regression(err, "archived");
    assert!(store
        .get("archived".to_string())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
    assert!(store
        .get("candidate".to_string())
        .await
        .unwrap()
        .unwrap()
        .is_current());
}

// === A1:单条 insert/delete 的主表、anchor、FTS 同事务 ===

#[tokio::test]
async fn a1_insert_fts_failure_rolls_back_main_table() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fts-insert.db");
    let store = WikiStore::open(&path).unwrap();
    assert!(store.fts_capability().is_available());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE entries_fts;")
        .unwrap();

    let err = store
        .insert(entry("fts-failure", vec![0.5; 512]))
        .await
        .unwrap_err();
    assert!(matches!(err, WikiError::DatabaseError(_)), "实测 {err:?}");
    assert!(store
        .get("fts-failure".to_string())
        .await
        .unwrap()
        .is_none());
    assert_eq!(store.count().await.unwrap(), 0);
}

#[tokio::test]
async fn a1_delete_fts_failure_rolls_back_main_table_and_anchors() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fts-delete.db");
    let store = WikiStore::open(&path).unwrap();
    assert!(store.fts_capability().is_available());
    store
        .insert(entry("anchored", vec![0.5; 512]))
        .await
        .unwrap();
    let anchor = store
        .create_anchor(
            repo_wiki::Layer::L5_Knowledge,
            "repo-wiki".into(),
            "anchored".into(),
        )
        .await
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE entries_fts;")
        .unwrap();

    let err = store.delete("anchored".to_string()).await.unwrap_err();
    assert!(matches!(err, WikiError::DatabaseError(_)), "实测 {err:?}");
    assert!(store.get("anchored".to_string()).await.unwrap().is_some());
    let anchors = store
        .list_anchors_by_entity("anchored".to_string())
        .await
        .unwrap();
    assert_eq!(anchors.len(), 1);
    assert_eq!(anchors[0].anchor_id, anchor.anchor_id);
    assert!(!anchors[0].is_dangling);
}

// === A2:所有写入口校验维度与有限性 ===

fn invalid_embeddings() -> [Vec<f32>; 3] {
    let mut nan = vec![0.0; 512];
    nan[7] = f32::NAN;
    let mut inf = vec![0.0; 512];
    inf[9] = f32::INFINITY;
    [vec![0.0; 256], nan, inf]
}

#[tokio::test]
async fn a2_insert_rejects_wrong_dimension_nan_and_inf() {
    for embedding in invalid_embeddings() {
        let tmp = tempfile::tempdir().unwrap();
        let store = WikiStore::open(&tmp.path().join("invalid-insert.db")).unwrap();
        let err = store.insert(entry("invalid", embedding)).await.unwrap_err();
        assert!(err.to_string().contains("embedding"), "实测 {err:?}");
        assert_eq!(store.count().await.unwrap(), 0);
    }
}

#[tokio::test]
async fn a2_insert_batch_rejects_mixed_invalid_embeddings_atomically() {
    for embedding in invalid_embeddings() {
        let tmp = tempfile::tempdir().unwrap();
        let store = WikiStore::open(&tmp.path().join("invalid-batch.db")).unwrap();
        let err = store
            .insert_batch(vec![
                entry("valid", vec![0.0; 512]),
                entry("invalid", embedding),
            ])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("embedding"), "实测 {err:?}");
        assert_eq!(store.count().await.unwrap(), 0);
        assert!(store.get("valid".to_string()).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn a2_contradiction_insert_rejects_wrong_dimension_nan_and_inf() {
    for embedding in invalid_embeddings() {
        let tmp = tempfile::tempdir().unwrap();
        let store = WikiStore::open(&tmp.path().join("invalid-contradiction.db")).unwrap();
        let err = store
            .insert_with_contradiction_check(entry("invalid", embedding))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("embedding"), "实测 {err:?}");
        assert_eq!(store.count().await.unwrap(), 0);
    }
}

#[tokio::test]
async fn a2_writes_accept_configured_non_default_dimension() {
    let tmp = tempfile::tempdir().unwrap();
    let config = WikiConfig::with_path(tmp.path().join("dim-256.db")).vector_dim(256);
    let store = WikiStore::open_with_config(config).unwrap();
    store
        .insert_batch(vec![entry("dim-256", vec![0.25; 256])])
        .await
        .unwrap();
    assert_eq!(
        store
            .get("dim-256".to_string())
            .await
            .unwrap()
            .unwrap()
            .embedding
            .len(),
        256
    );
}

// === A7:FTS5 旧库迁移、触发器与稀疏 ID 检索 ===

fn legacy_db(path: &std::path::Path) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE entries (
           entry_id TEXT PRIMARY KEY, title TEXT NOT NULL, content TEXT NOT NULL,
           tags TEXT NOT NULL, embedding BLOB NOT NULL, created_at TEXT NOT NULL,
           updated_at TEXT NOT NULL, temporal_meta TEXT);
         CREATE VIRTUAL TABLE entries_fts USING fts5(
           entry_id UNINDEXED, title, content, tokenize='trigram');",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO entries VALUES ('legacy', '旧库', '旧库回填内容', '[]', x'00000000', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO entries_fts VALUES ('stale', '陈旧索引', '陈旧索引')",
        [],
    )
    .unwrap();
}

#[tokio::test]
async fn a7_legacy_fts_is_rebuilt_and_versioned_in_one_migration() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("legacy.db");
    legacy_db(&path);
    let store = WikiStore::open(&path).unwrap();
    assert_eq!(
        store
            .search_fulltext_ids("旧库回填内容".into(), 10)
            .await
            .unwrap(),
        vec!["legacy"]
    );
    assert!(store
        .search_fulltext_ids("陈旧索引".into(), 10)
        .await
        .unwrap()
        .is_empty());
    store
        .with_read_conn_sync(|conn| {
            let version: String = conn
                .query_row(
                    "SELECT value FROM schema_meta WHERE key = 'fts_version'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(version, repo_wiki::fts::FTS_SCHEMA_VERSION);
            let triggers: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name LIKE 'entries_fts_%'",
            [], |r| r.get(0)).unwrap();
            assert_eq!(triggers, 3);
            Ok(())
        })
        .unwrap();
}

#[tokio::test]
async fn a7_external_update_and_delete_are_trigger_atomic() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("triggers.db");
    let store = WikiStore::open(&path).unwrap();
    store
        .insert(WikiEntry::new(
            "trigger",
            "旧标题",
            "唯一旧内容",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE entries SET title='新标题', content='唯一新内容' WHERE entry_id='trigger'",
            [],
        )
        .unwrap();
    assert!(store
        .search_fulltext_ids("唯一旧内容".into(), 10)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .search_fulltext_ids("唯一新内容".into(), 10)
            .await
            .unwrap(),
        vec!["trigger"]
    );
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM entries WHERE entry_id='trigger'", [])
        .unwrap();
    assert!(store
        .search_fulltext_ids("唯一新内容".into(), 10)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a7_trigram_probe_is_scoped_and_preserves_real_probe_id() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("probe.db");
    let store = WikiStore::open(&path).unwrap();
    store
        .insert(WikiEntry::new(
            "__trigram_probe__",
            "生产条目",
            "生产内容",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap();
    drop(store);
    let reopened = WikiStore::open(&path).unwrap();
    assert_eq!(
        reopened
            .get("__trigram_probe__".into())
            .await
            .unwrap()
            .unwrap()
            .content,
        "生产内容"
    );
    assert_eq!(
        reopened
            .search_fulltext_ids("生产内容".into(), 10)
            .await
            .unwrap(),
        vec!["__trigram_probe__"]
    );
}

#[tokio::test]
async fn a7_sparse_ids_limit_and_batch_fetch_preserve_rank_order() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("ids.db")).unwrap();
    for i in 0..8 {
        store
            .insert(WikiEntry::new(
                format!("id-{i}"),
                format!("标题{i}"),
                "共同关键词",
                vec![],
                vec![0.5; 512],
            ))
            .await
            .unwrap();
    }
    let ids = store
        .search_fulltext_ids("共同关键词".into(), 3)
        .await
        .unwrap();
    assert_eq!(ids.len(), 3);
    let typed_ids: Vec<WikiEntryId> = ids.iter().cloned().map(WikiEntryId::new).collect();
    let entries = store.get_many(typed_ids).await.unwrap();
    assert_eq!(
        entries
            .iter()
            .map(|e| e.entry_id.as_str())
            .collect::<Vec<_>>(),
        ids
    );
    let duplicated = store
        .get_many(vec![
            WikiEntryId::new(ids[2].clone()),
            WikiEntryId::new(ids[0].clone()),
            WikiEntryId::new(ids[2].clone()),
            WikiEntryId::new("missing"),
        ])
        .await
        .unwrap();
    assert_eq!(
        duplicated
            .iter()
            .map(|e| e.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec![ids[2].as_str(), ids[0].as_str(), ids[2].as_str()]
    );
    assert!(store
        .search_fulltext_ids("x".repeat(1025), 3)
        .await
        .is_err());
    assert!(store
        .search_fulltext_ids("共同关键词".into(), 1001)
        .await
        .is_err());
}

#[tokio::test]
async fn a7_like_treats_percent_and_underscore_as_literals() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("like.db");
    let store =
        WikiStore::open_with_config(WikiConfig::with_path(&path).fts_enabled(false)).unwrap();
    store
        .insert(WikiEntry::new(
            "literal",
            "百分号",
            "a%b_c",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap();
    store
        .insert(WikiEntry::new(
            "wildcard",
            "通配符",
            "axbqyc",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap();
    assert_eq!(
        store.search_fulltext_ids("a%b_c".into(), 10).await.unwrap(),
        vec!["literal"]
    );
}

// === A2:BLOB 重建拒绝坏长度、错维度、NaN/Inf ===

#[tokio::test]
async fn a2_hnsw_rebuild_rejects_malformed_wrong_dimension_and_non_finite_blobs() {
    let nan_blob: Vec<u8> = {
        let mut values = vec![0.0f32; 512];
        values[3] = f32::NAN;
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    };
    let inf_blob: Vec<u8> = {
        let mut values = vec![0.0f32; 512];
        values[5] = f32::NEG_INFINITY;
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    };
    let wrong_dim_blob: Vec<u8> = vec![0.0f32; 256]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let cases = [
        ("malformed", vec![0u8; 3]),
        ("wrong-dimension", wrong_dim_blob),
        ("nan", nan_blob),
        ("inf", inf_blob),
    ];

    for (label, blob) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(format!("blob-{label}.db"));
        let store = WikiStore::open(&path).unwrap();
        store.insert(entry("blob", vec![0.5; 512])).await.unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE entries SET embedding = ?1 WHERE entry_id = 'blob'",
                params![blob],
            )
            .unwrap();

        let err = store
            .hybrid_query("no-sparse-match", Some(&[0.5; 512]), 1)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("embedding"),
            "{label}: 实测 {err:?}"
        );
    }
}
