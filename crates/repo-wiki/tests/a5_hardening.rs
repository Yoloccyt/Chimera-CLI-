//! A5 行为回归 — FTS/schema 硬化、输入预算与矛盾候选错误边界。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use nexus_contracts::{TemporalMeta, TransitionType};
use repo_wiki::agent_grep::{AgentGrep, AgentGrepConfig};
use repo_wiki::store::{MAX_SEARCH_LIMIT, MAX_SEARCH_QUERY_CHARS};
use repo_wiki::{WikiConfig, WikiEntry, WikiError, WikiStore};
use rusqlite::hooks::{AuthAction, Authorization};
use rusqlite::params;

fn entry(id: &str) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("needle-body-{id}"),
        vec!["needle".into()],
        vec![0.25; 4],
    )
}

fn open_store(path: &std::path::Path) -> WikiStore {
    WikiStore::open_with_config(
        WikiConfig::with_path(path.to_path_buf())
            .vector_dim(4)
            .fts_enabled(true),
    )
    .unwrap()
}

#[tokio::test]
async fn a5_blank_sparse_queries_return_empty_instead_of_matching_every_row() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("blank.db"));
    store.insert(entry("one")).await.unwrap();

    for query in ["", " ", "\t\n"] {
        assert!(store
            .search_fulltext_ids(query.to_string(), 10)
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn a5_missing_fts_table_is_fatal_instead_of_silent_like_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("missing-fts.db");
    let store = open_store(&path);
    store.insert(entry("one")).await.unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE entries_fts;")
        .unwrap();

    let error = store
        .search_fulltext_ids("needle".into(), 10)
        .await
        .unwrap_err();
    assert!(matches!(error, WikiError::DatabaseError(_)), "{error:?}");
}

#[tokio::test]
async fn a5_agent_grep_uses_shared_query_budget_and_explicit_empty_semantics() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("grep.db"));
    store.insert(entry("one")).await.unwrap();
    let grep = AgentGrep::new(AgentGrepConfig::default());

    let reports = store
        .with_read_conn_sync(|conn| {
            let blank = grep.search(conn, " \t")?;
            let too_long = grep.search(conn, &"x".repeat(MAX_SEARCH_QUERY_CHARS + 1));
            Ok((blank, too_long))
        })
        .unwrap();
    assert!(reports.0.is_empty(), "空白 query 不得召回全部条目");
    assert!(matches!(
        reports.1,
        Err(WikiError::SearchInputTooLong { .. })
    ));
}

#[test]
fn a5_legacy_config_deserialization_keeps_additive_defaults() {
    let config: WikiConfig = serde_json::from_value(serde_json::json!({
        "db_path": "legacy.db",
        "vector_dim": 4,
        "wal_enabled": true
    }))
    .unwrap();

    assert_eq!(config.read_pool_size, 2);
    assert!(config.fts_enabled);
    assert_eq!(config.hnsw, repo_wiki::HnswConfig::default());
    assert_eq!(
        config.hybrid_search,
        repo_wiki::HybridSearchConfig::default()
    );
}

#[tokio::test]
async fn a5_schema_meta_records_entries_and_fts_contract_digests() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("schema.db"));
    let values = store
        .with_read_conn_sync(|conn| {
            let mut stmt = conn.prepare("SELECT key, value FROM schema_meta")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            rows.collect::<Result<std::collections::BTreeMap<_, _>, _>>()
                .map_err(Into::into)
        })
        .unwrap();

    assert!(values.contains_key("entries_schema_version"));
    assert!(values.contains_key("fts_version"));
    let digest = values.get("fts_schema_digest").unwrap();
    assert_eq!(digest.len(), 64, "FTS schema digest 应为 SHA-256 hex");
    assert!(digest.chars().all(|ch| ch.is_ascii_hexdigit()));
}

#[tokio::test]
async fn a5_reopen_repairs_trigger_sql_even_when_all_schema_objects_exist() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("trigger.db");
    let store = open_store(&path);
    store.insert(entry("one")).await.unwrap();
    drop(store);

    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "DROP TRIGGER entries_fts_after_update;
         CREATE TRIGGER entries_fts_after_update AFTER UPDATE ON entries BEGIN
             SELECT 1;
         END;",
    )
    .unwrap();
    drop(conn);

    let repaired = open_store(&path);
    repaired
        .insert(WikiEntry::new(
            "one",
            "title-one",
            "trigger-probe-content",
            vec![],
            vec![0.25; 4],
        ))
        .await
        .unwrap();
    assert_eq!(
        repaired
            .search_fulltext_ids("trigger-probe-content".into(), 10)
            .await
            .unwrap(),
        vec!["one"]
    );
}

#[tokio::test]
async fn a5_contradiction_candidates_do_not_decode_archived_corrupt_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("candidate.db");
    let store = open_store(&path);
    store.insert(entry("good")).await.unwrap();
    let archived = entry("archived").with_temporal_meta(TemporalMeta {
        valid_from: 1,
        valid_until: Some(2),
        transition_type: TransitionType::Historical,
        confidence: 0.5,
    });
    store.insert(archived).await.unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE entries SET embedding = ?1 WHERE entry_id = 'archived'",
            params![vec![0_u8; 3]],
        )
        .unwrap();

    let result = store
        .insert_with_contradiction_check(entry("new-current"))
        .await
        .unwrap();
    assert!(result.inserted);
    assert!(result
        .contradictions
        .iter()
        .all(|item| item.target_id != "archived"));
}

#[tokio::test]
async fn a5_contradiction_candidates_propagate_current_corrupt_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("candidate-corrupt.db");
    let store = open_store(&path);
    store.insert(entry("broken-current")).await.unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE entries SET embedding = ?1 WHERE entry_id = 'broken-current'",
            params![vec![0_u8; 3]],
        )
        .unwrap();

    let error = store
        .insert_with_contradiction_check(entry("new-current"))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        WikiError::CorruptEntry { ref entry_id, .. } if entry_id == "broken-current"
    ));
}

#[tokio::test]
async fn a5_reopen_repairs_every_fts_schema_contract_drift() {
    for case in ["version", "digest", "columns", "tokenizer"] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(format!("{case}.db"));
        let store = open_store(&path);
        store.insert(entry("one")).await.unwrap();
        drop(store);

        let conn = rusqlite::Connection::open(&path).unwrap();
        match case {
            "version" => {
                conn.execute(
                    "UPDATE schema_meta SET value = 'stale' WHERE key = 'fts_version'",
                    [],
                )
                .unwrap();
            }
            "digest" => {
                conn.execute(
                    "UPDATE schema_meta SET value = ?1 WHERE key = 'fts_schema_digest'",
                    params!["0".repeat(64)],
                )
                .unwrap();
            }
            "columns" => conn
                .execute_batch(
                    "DROP TABLE entries_fts;
                     CREATE VIRTUAL TABLE entries_fts USING fts5(
                         entry_id UNINDEXED, title, content, extra, tokenize='trigram'
                     );",
                )
                .unwrap(),
            "tokenizer" => conn
                .execute_batch(
                    "DROP TABLE entries_fts;
                     CREATE VIRTUAL TABLE entries_fts USING fts5(
                         entry_id UNINDEXED, title, content, tokenize='unicode61'
                     );",
                )
                .unwrap(),
            _ => unreachable!("known schema drift case"),
        }
        drop(conn);

        let repaired = open_store(&path);
        assert_eq!(
            repaired
                .search_fulltext_ids("needle".into(), 10)
                .await
                .unwrap(),
            vec!["one"],
            "reopen must repair {case} drift"
        );
        repaired
            .with_read_conn_sync(|conn| {
                let version: String = conn.query_row(
                    "SELECT value FROM schema_meta WHERE key = 'fts_version'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(version, repo_wiki::fts::FTS_SCHEMA_VERSION);
                let digest: String = conn.query_row(
                    "SELECT value FROM schema_meta WHERE key = 'fts_schema_digest'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(digest.len(), 64);
                let columns: Vec<String> = conn
                    .prepare("PRAGMA table_info(entries_fts)")?
                    .query_map([], |row| row.get(1))?
                    .collect::<Result<_, _>>()?;
                assert_eq!(columns, ["entry_id", "title", "content"]);
                let triggers: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'trigger' AND name LIKE 'entries_fts_%'",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(triggers, 3);
                Ok(())
            })
            .unwrap();
    }
}

#[tokio::test]
async fn a5_future_entries_schema_version_rolls_back_partial_migration() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("future-schema.db");
    drop(open_store(&path));
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "DROP INDEX idx_entries_current;
         UPDATE schema_meta SET value = '999' WHERE key = 'entries_schema_version';",
    )
    .unwrap();
    drop(conn);

    let result = WikiStore::open_with_config(
        WikiConfig::with_path(path.clone())
            .vector_dim(4)
            .fts_enabled(true),
    );
    assert!(
        matches!(result, Err(WikiError::SchemaMigration(_))),
        "未来 schema 版本必须归因于迁移失败（D10），不得伪装成 rusqlite 参数错误"
    );

    let conn = rusqlite::Connection::open(&path).unwrap();
    let index_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'idx_entries_current'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let version: String = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'entries_schema_version'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        index_count, 0,
        "failed migration must not partially recreate schema"
    );
    assert_eq!(version, "999");
}

#[tokio::test]
async fn a5_sparse_materialization_is_bounded_and_uses_no_n_plus_one_queries() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("bounded.db"));
    let entries = (0..MAX_SEARCH_LIMIT + 1)
        .map(|index| {
            WikiEntry::new(
                format!("bulk-{index}"),
                format!("title-{index}"),
                "bulkneedle shared content",
                vec![],
                vec![0.25; 4],
            )
        })
        .collect();
    store.insert_batch(entries).await.unwrap();

    let selects = Arc::new(AtomicUsize::new(0));
    // rusqlite 0.41 的 authorizer 需要 &mut Connection,而 D-02 关闭后 store 公开
    // 读连接只交付 &Connection(query_only=ON),不再能提供 &mut——测试改为直连
    // 库文件设置 authorizer,拦截行为断言不变;authorizer 与 query_only 是
    // 互补双层,只读契约由 read_only_connection_contract 契约测试守护。
    let path = tmp.path().join("bounded.db");
    let materialized = {
        let mut conn = rusqlite::Connection::open(&path).unwrap();
        conn.authorizer(Some({
            let selects = Arc::clone(&selects);
            move |context: rusqlite::hooks::AuthContext<'_>| {
                if matches!(context.action, AuthAction::Select) {
                    selects.fetch_add(1, Ordering::SeqCst);
                }
                Authorization::Allow
            }
        }))
        .unwrap();
        repo_wiki::fts::search_fts(&conn, "bulkneedle").unwrap()
    };
    assert_eq!(materialized.len(), MAX_SEARCH_LIMIT);
    assert!(
        selects.load(Ordering::SeqCst) <= 64,
        "sparse materialization must stay bounded; actual SELECTs={}, SQLite 3.54/FTS5 固定准备开销为 41，仍须远低于 1001 行 N+1 量级",
        selects.load(Ordering::SeqCst)
    );

    for requested_limit in [-1, MAX_SEARCH_LIMIT as i64 + 1] {
        let ids = store
            .with_read_conn_sync(|conn| {
                repo_wiki::fts::search_fts_ids(conn, "bulkneedle", requested_limit)
            })
            .unwrap();
        assert_eq!(
            ids.len(),
            MAX_SEARCH_LIMIT,
            "public sparse ID APIs must enforce the shared result budget"
        );
    }
}

#[tokio::test]
async fn a5_like_escapes_wildcards_instead_of_matching_every_row() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("like.db"));
    store.insert(entry("plain")).await.unwrap();
    store
        .insert(WikiEntry::new(
            "literal",
            "literal",
            "100% complete",
            vec![],
            vec![0.25; 4],
        ))
        .await
        .unwrap();

    let ids = store
        .with_read_conn_sync(|conn| repo_wiki::fts::search_like_ids(conn, "%", 10))
        .unwrap();
    assert_eq!(ids, vec!["literal"]);
}
