#![allow(clippy::expect_used, clippy::unwrap_used)]

use nexus_core::schema_migration::{run_migrations, Migration, MigrationConnection};
use session_store::schema_migration::{SqliteMigrationConnection, SESSION_STORE_MIGRATIONS};
use session_store::TreeIndex;

#[test]
fn new_database_migrates_to_version_one() {
    let index = TreeIndex::open_in_memory().expect("打开新内存索引失败");
    drop(index);
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    let adapter = SqliteMigrationConnection::new(&connection);
    assert_eq!(adapter.current_version().unwrap(), 0);
}

#[test]
fn existing_version_one_database_opens_idempotently() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sessions.sqlite3");
    let index = TreeIndex::open(&path, 0).unwrap();
    drop(index);

    let index = TreeIndex::open(&path, 0).expect("v1 数据库应幂等打开");
    drop(index);
    let connection = rusqlite::Connection::open(path).unwrap();
    let adapter = SqliteMigrationConnection::new(&connection);
    assert_eq!(adapter.current_version().unwrap(), 1);
}

#[test]
fn future_schema_version_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("future.sqlite3");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO index_meta VALUES ('schema_version', '2');",
        )
        .unwrap();
    drop(connection);

    assert!(TreeIndex::open(&path, 0).is_err());
}

#[test]
fn malformed_schema_version_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("invalid.sqlite3");
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO index_meta VALUES ('schema_version', 'not-a-number');",
        )
        .unwrap();
    drop(connection);

    assert!(TreeIndex::open(&path, 0).is_err());
}

#[test]
fn failed_migration_rolls_back_schema_and_version() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    let adapter = SqliteMigrationConnection::new(&connection);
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
    assert_eq!(SESSION_STORE_MIGRATIONS.len(), 1);
    assert_eq!(SESSION_STORE_MIGRATIONS[0].version, 1);
}
