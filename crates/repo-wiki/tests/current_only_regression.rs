//! A3 回归 — 默认检索仅召回 Current，归档状态不可逆向升级。

#![allow(clippy::unwrap_used, clippy::expect_used, deprecated)]

use nexus_contracts::knowledge::{SearchLimit, WikiEntryId};
use nexus_contracts::{TemporalMeta, TransitionType};
use repo_wiki::store::MAX_SEARCH_LIMIT;
use repo_wiki::{ArchiveReason, WikiConfig, WikiEntry, WikiError, WikiStore};
use rusqlite::params;

fn entry(id: &str, state: TransitionType) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("current-only-keyword-{id}"),
        vec!["current-only".into()],
        vec![1.0; 512],
    )
    .with_temporal_meta(TemporalMeta {
        valid_from: 1,
        valid_until: None,
        transition_type: state,
        confidence: 0.75,
    })
}

async fn seed_states(store: &WikiStore) {
    store
        .insert(entry("current", TransitionType::Current))
        .await
        .unwrap();
    store
        .insert(entry("historical", TransitionType::Historical))
        .await
        .unwrap();
    store
        .insert(entry("transition", TransitionType::Transition))
        .await
        .unwrap();
}

#[tokio::test]
async fn a3_fts_default_recall_is_current_only() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("fts.db")).unwrap();
    assert!(store.fts_capability().is_available());
    seed_states(&store).await;

    let ids = store
        .search_fulltext_ids("current-only-keyword".into(), 10)
        .await
        .unwrap();
    assert_eq!(ids, vec!["current"], "FTS 默认召回必须排除归档态: {ids:?}");

    let sync_store = store.clone();
    let materialized = tokio::task::spawn_blocking(move || {
        sync_store
            .with_read_conn_sync(|conn| repo_wiki::fts::search_fts(conn, "current-only-keyword"))
    })
    .await
    .unwrap()
    .unwrap();
    let materialized_ids: Vec<&str> = materialized
        .iter()
        .map(|hit| hit.entry_id.as_str())
        .collect();
    assert_eq!(
        materialized_ids,
        vec!["current"],
        "FTS 物化路径也必须过滤: {materialized_ids:?}"
    );
}

#[tokio::test]
async fn a3_like_default_recall_is_current_only() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open_with_config(
        WikiConfig::with_path(tmp.path().join("like.db")).fts_enabled(false),
    )
    .unwrap();
    seed_states(&store).await;

    let ids = store
        .search_fulltext_ids("current-only-keyword".into(), 10)
        .await
        .unwrap();
    assert_eq!(ids, vec!["current"], "LIKE 默认召回必须排除归档态: {ids:?}");

    let sync_store = store.clone();
    let materialized = tokio::task::spawn_blocking(move || {
        sync_store
            .with_read_conn_sync(|conn| repo_wiki::fts::search_like(conn, "current-only-keyword"))
    })
    .await
    .unwrap()
    .unwrap();
    let materialized_ids: Vec<&str> = materialized
        .iter()
        .map(|hit| hit.entry_id.as_str())
        .collect();
    assert_eq!(
        materialized_ids,
        vec!["current"],
        "LIKE 物化路径也必须过滤: {materialized_ids:?}"
    );
}

#[tokio::test]
async fn a3_hnsw_and_hybrid_default_recall_are_current_only() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("dense.db")).unwrap();
    seed_states(&store).await;

    let results = store
        .hybrid_query("current-only-keyword", Some(&[1.0; 512]), 10)
        .await
        .unwrap();
    let ids: Vec<&str> = results.iter().map(|hit| hit.doc_id.as_str()).collect();
    assert_eq!(ids, vec!["current"], "dense/hybrid 必须排除归档态: {ids:?}");
    assert_eq!(results[0].dense_rank, Some(1));
    assert_eq!(results[0].sparse_rank, Some(1));

    let dense_only = store
        .hybrid_query("no-sparse-match", Some(&[1.0; 512]), 10)
        .await
        .unwrap();
    let dense_ids: Vec<&str> = dense_only.iter().map(|hit| hit.doc_id.as_str()).collect();
    assert_eq!(
        dense_ids,
        vec!["current"],
        "纯 dense 召回必须排除归档态: {dense_ids:?}"
    );
    assert_eq!(dense_only[0].sparse_rank, None);
}

#[tokio::test]
async fn a3_insert_rejects_transition_to_current() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("api-regression.db")).unwrap();
    store
        .insert(entry("transition", TransitionType::Transition))
        .await
        .unwrap();

    let err = store
        .insert(entry("transition", TransitionType::Current))
        .await
        .unwrap_err();
    assert!(
        matches!(err, WikiError::TemporalStateRegression { entry_id } if entry_id == "transition")
    );
    let stored = store.get("transition".into()).await.unwrap().unwrap();
    assert_eq!(
        stored.temporal_meta.unwrap().transition_type,
        TransitionType::Transition
    );

    store
        .insert(entry("historical", TransitionType::Historical))
        .await
        .unwrap();
    let err = store
        .insert(entry("historical", TransitionType::Current))
        .await
        .unwrap_err();
    assert!(
        matches!(err, WikiError::TemporalStateRegression { entry_id } if entry_id == "historical")
    );
}

#[tokio::test]
async fn a3_explicit_archive_is_idempotent_and_keeps_physical_row() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("archive.db")).unwrap();
    store
        .insert(entry("current", TransitionType::Current))
        .await
        .unwrap();

    let receipt = store
        .archive(WikiEntryId::new("current"), ArchiveReason::Explicit)
        .await
        .unwrap();
    assert!(receipt.changed);
    assert_eq!(receipt.entry_id, "current");
    assert_eq!(receipt.reason, ArchiveReason::Explicit);
    assert!(store
        .get("current".into())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
    assert_eq!(store.count().await.unwrap(), 1, "归档不得物理删除");

    let repeated = store
        .archive(WikiEntryId::new("current"), ArchiveReason::Superseded)
        .await
        .unwrap();
    assert!(!repeated.changed);
    assert_eq!(repeated.reason, ArchiveReason::Superseded);
    assert!(store
        .search_fulltext_ids("current-only-keyword".into(), 10)
        .await
        .unwrap()
        .is_empty());
    assert!(store
        .hybrid_query("current-only-keyword", Some(&[1.0; 512]), 10)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a3_archive_transition_succeeds_and_missing_entry_is_explicit() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("archive-transition.db")).unwrap();
    store
        .insert(entry("transition", TransitionType::Transition))
        .await
        .unwrap();
    let receipt = store
        .archive(WikiEntryId::new("transition"), ArchiveReason::Expired)
        .await
        .unwrap();
    assert!(receipt.changed);
    assert!(store
        .get("transition".into())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
    assert!(matches!(
        store
                    .archive(WikiEntryId::new("missing"), ArchiveReason::Explicit)
                    .await,
        Err(WikiError::EntryNotFound(id)) if id == "missing"
    ));
}

#[tokio::test]
async fn a3_delete_of_archived_entry_remains_physical_delete() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("archive-delete.db")).unwrap();
    store
        .insert(entry("archived", TransitionType::Current))
        .await
        .unwrap();
    store
        .archive(WikiEntryId::new("archived"), ArchiveReason::Explicit)
        .await
        .unwrap();

    store.delete("archived".into()).await.unwrap();
    assert!(store.get("archived".into()).await.unwrap().is_none());
    assert_eq!(store.count().await.unwrap(), 0);
    store
        .insert(entry("archived", TransitionType::Current))
        .await
        .unwrap();
    assert!(store
        .get("archived".into())
        .await
        .unwrap()
        .unwrap()
        .is_current());
}

#[tokio::test]
async fn a3_external_sql_rejects_archived_regression_and_allows_legacy_null_to_current() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sql-regression.db");
    let store = WikiStore::open(&path).unwrap();
    store
        .insert(entry("transition", TransitionType::Transition))
        .await
        .unwrap();
    store
        .insert(entry("historical", TransitionType::Historical))
        .await
        .unwrap();
    store
        .insert(WikiEntry::new(
            "legacy",
            "legacy",
            "legacy",
            vec![],
            vec![1.0; 512],
        ))
        .await
        .unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    let current_meta = serde_json::to_string(
        &entry("unused", TransitionType::Current)
            .temporal_meta
            .unwrap(),
    )
    .unwrap();

    let err = conn
        .execute(
            "UPDATE entries SET temporal_meta = ?1 WHERE entry_id = 'transition'",
            params![current_meta],
        )
        .unwrap_err();
    assert!(
        err.to_string().contains("temporal state regression"),
        "{err}"
    );
    let state: String = conn
        .query_row(
            "SELECT json_extract(temporal_meta, '$.transition_type') FROM entries WHERE entry_id = 'transition'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "Transition");

    conn.execute(
        "UPDATE entries SET temporal_meta = NULL WHERE entry_id = 'transition'",
        [],
    )
    .unwrap_err();
    conn.execute(
        "UPDATE entries SET temporal_meta = ?1 WHERE entry_id = 'historical'",
        params![&current_meta],
    )
    .unwrap_err();

    conn.execute(
        "UPDATE entries SET temporal_meta = ?1 WHERE entry_id = 'legacy'",
        params![current_meta],
    )
    .unwrap();
    let state: String = conn
        .query_row(
            "SELECT json_extract(temporal_meta, '$.transition_type') FROM entries WHERE entry_id = 'legacy'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "Current");
}

#[tokio::test]
async fn a3_corrupt_temporal_json_is_never_treated_as_current() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("corrupt-temporal.db");
    let store = WikiStore::open(&path).unwrap();
    store
        .insert(entry("current", TransitionType::Current))
        .await
        .unwrap();

    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute(
        "UPDATE entries SET temporal_meta = '{broken-json' WHERE entry_id = 'current'",
        [],
    )
    .unwrap();

    assert!(matches!(
        store.get("current".into()).await,
        Err(WikiError::CorruptEntry { entry_id, .. }) if entry_id == "current"
    ));
    assert!(matches!(
        store
            .search_fulltext_ids("current-only-keyword".into(), 10)
            .await,
        Err(WikiError::CorruptEntry { entry_id, .. }) if entry_id == "current"
    ));
    assert!(matches!(
        store
            .hybrid_query("current-only-keyword", Some(&[1.0; 512]), 10)
            .await,
        Err(WikiError::CorruptEntry { entry_id, .. }) if entry_id == "current"
    ));
}

#[tokio::test]
async fn a3_bulk_reads_are_current_only_bounded_and_pageable() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open_with_config(
        WikiConfig::with_path(tmp.path().join("bulk-read.db")).read_pool_size(1),
    )
    .unwrap();
    seed_states(&store).await;
    let page_entries: Vec<WikiEntry> = (0..MAX_SEARCH_LIMIT + 2)
        .map(|i| {
            WikiEntry::new(
                format!("page-{i:04}"),
                format!("title-{i}"),
                "current-only-keyword",
                vec!["page".into()],
                vec![1.0; 512],
            )
        })
        .collect();
    store.insert_batch(page_entries).await.unwrap();

    let all = store.list_all().await.unwrap();
    assert_eq!(all.len(), MAX_SEARCH_LIMIT);
    assert!(all.iter().all(WikiEntry::is_current));

    let tagged = store.list_by_tag("current-only".into()).await.unwrap();
    assert_eq!(tagged.len(), 1);
    assert_eq!(tagged[0].entry_id, "current");
    let page = store
        .list_by_tag_page("page".into(), 2, SearchLimit::new(3).unwrap())
        .await
        .unwrap();
    assert_eq!(page.len(), 3);
    assert!(page.iter().all(|entry| entry.entry_id.starts_with("page-")));

    let all_page = store
        .list_all_page(1, SearchLimit::new(2).unwrap())
        .await
        .unwrap();
    assert_eq!(all_page.len(), 2);
    assert!(all_page.iter().all(WikiEntry::is_current));

    let ids = vec![
        WikiEntryId::new("historical"),
        WikiEntryId::new("current"),
        WikiEntryId::new("transition"),
        WikiEntryId::new("current"),
    ];
    let fetched = store.get_many(ids).await.unwrap();
    assert_eq!(
        fetched
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["current", "current"]
    );
    let fetched_page = store
        .get_many_page(
            vec![
                WikiEntryId::new("historical"),
                WikiEntryId::new("current"),
                WikiEntryId::new("transition"),
            ],
            1,
            SearchLimit::new(1).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fetched_page.len(), 1);
    assert_eq!(fetched_page[0].entry_id, "current");
}

#[tokio::test]
async fn a3_legacy_database_migrates_without_rewriting_current_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("legacy.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE entries (
                 entry_id TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 content TEXT NOT NULL,
                 tags TEXT NOT NULL,
                 embedding BLOB NOT NULL,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             );
             INSERT INTO entries VALUES (
                 'legacy', 'legacy title', 'legacy-current-only-keyword', '[]',
                 zeroblob(2048), '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00'
             );",
        )
        .unwrap();
        let before: (String, String) = conn
            .query_row(
                "SELECT title, content FROM entries WHERE entry_id='legacy'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            before,
            ("legacy title".into(), "legacy-current-only-keyword".into())
        );
    }

    let store = WikiStore::open(&path).unwrap();
    let legacy = store.get("legacy".into()).await.unwrap().unwrap();
    assert_eq!(legacy.title, "legacy title");
    assert_eq!(legacy.content, "legacy-current-only-keyword");
    assert!(legacy.temporal_meta.is_none(), "旧行不得被迁移重写");
    assert_eq!(
        store
            .search_fulltext_ids("legacy-current-only-keyword".into(), 10)
            .await
            .unwrap(),
        vec!["legacy"]
    );

    let receipt = store
        .archive(WikiEntryId::new("legacy"), ArchiveReason::Explicit)
        .await
        .unwrap();
    assert!(receipt.changed, "NULL 元数据的旧 Current 行也应可显式归档");
    assert!(store
        .get("legacy".into())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
    assert!(store
        .search_fulltext_ids("legacy-current-only-keyword".into(), 10)
        .await
        .unwrap()
        .is_empty());

    let conn = rusqlite::Connection::open(&path).unwrap();
    let current_indexes: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_entries_current'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let guards: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name='entries_temporal_no_regression'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(current_indexes, 1);
    assert_eq!(guards, 1);
}
