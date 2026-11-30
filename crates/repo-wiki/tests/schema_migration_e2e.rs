#![allow(clippy::expect_used, clippy::unwrap_used)]

use nexus_core::schema_migration::{run_migrations, Migration, MigrationConnection};
use repo_wiki::schema_migration::{WikiMigrationConnection, REPO_WIKI_MIGRATIONS};
use repo_wiki::WikiStore;
use rusqlite::Connection;

const V1_SCHEMA: &str = r#"
CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO schema_meta VALUES ('entries_schema_version', '1');
CREATE TABLE entries (
    entry_id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    content TEXT NOT NULL,
    tags TEXT NOT NULL,
    embedding BLOB NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX idx_entries_tags ON entries(tags);
CREATE TABLE anchors (
    anchor_id TEXT PRIMARY KEY,
    layer TEXT NOT NULL,
    crate_name TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    is_dangling INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE entry_relations (
    relation_id TEXT PRIMARY KEY,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    evidence TEXT NOT NULL,
    confidence REAL NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (source_id) REFERENCES entries(entry_id),
    FOREIGN KEY (target_id) REFERENCES entries(entry_id)
);
CREATE TABLE distilled_insights (
    insight_id TEXT PRIMARY KEY,
    content TEXT NOT NULL,
    tags TEXT NOT NULL,
    embedding BLOB NOT NULL,
    confidence REAL NOT NULL,
    source_count INTEGER NOT NULL,
    created_at TEXT NOT NULL
);
"#;

fn open_legacy(version: u32) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch(V1_SCHEMA).unwrap();
    if version >= 2 {
        connection
            .execute_batch("ALTER TABLE entries ADD COLUMN temporal_meta TEXT;")
            .unwrap();
    }
    connection
        .execute(
            "UPDATE schema_meta SET value=?1 WHERE key='entries_schema_version'",
            [version.to_string()],
        )
        .unwrap();
    drop(connection);
    (tmp, path)
}

#[test]
fn new_database_migrates_to_version_five() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    let store = WikiStore::open(&path).unwrap();
    drop(store);
    let connection = Connection::open(path).unwrap();
    let adapter = WikiMigrationConnection::new(&connection);
    assert_eq!(adapter.current_version().unwrap(), 5);
    let pagination_indexes: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type='index' AND name='idx_entries_current_created'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pagination_indexes, 1);
}

#[test]
fn legacy_v1_database_upgrades_without_data_loss() {
    let (_tmp, path) = open_legacy(1);
    let store = WikiStore::open(&path).expect("v1 应升级到 v5");
    drop(store);

    let connection = Connection::open(path).unwrap();
    let adapter = WikiMigrationConnection::new(&connection);
    assert_eq!(adapter.current_version().unwrap(), 5);
    let temporal_columns: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('entries') WHERE name='temporal_meta'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(temporal_columns, 1);
    let receipts: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='wiki_write_receipts'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(receipts, 1);
}

#[test]
fn version_five_database_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    drop(WikiStore::open(&path).unwrap());
    drop(WikiStore::open(&path).expect("v5 应幂等打开"));
    let connection = Connection::open(path).unwrap();
    assert_eq!(
        WikiMigrationConnection::new(&connection)
            .current_version()
            .unwrap(),
        5
    );
}

#[test]
fn future_schema_version_is_rejected() {
    let (_tmp, path) = open_legacy(6);
    assert!(WikiStore::open(&path).is_err());
}

#[test]
fn malformed_schema_version_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO schema_meta VALUES ('entries_schema_version', 'bad');",
        )
        .unwrap();
    drop(connection);
    assert!(WikiStore::open(&path).is_err());
}

#[test]
fn failed_migration_rolls_back_schema_and_version() {
    let connection = Connection::open_in_memory().unwrap();
    let adapter = WikiMigrationConnection::new(&connection);
    let migrations = [
        Migration {
            version: 1,
            name: "create-table",
            apply: |connection| {
                connection.execute_batch("CREATE TABLE migration_probe (id INTEGER);")
            },
        },
        Migration {
            version: 2,
            name: "fail",
            apply: |_| Err(nexus_core::NexusError::SchemaMigrationError("boom".into())),
        },
    ];
    assert!(run_migrations(&adapter, &migrations).is_err());
    assert_eq!(adapter.current_version().unwrap(), 0);
    let exists: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='migration_probe'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(exists, 0);
}

#[test]
fn migration_table_is_continuous() {
    assert_eq!(REPO_WIKI_MIGRATIONS.len(), 5);
    for (index, migration) in REPO_WIKI_MIGRATIONS.iter().enumerate() {
        assert_eq!(migration.version, index as u32 + 1);
    }
}
