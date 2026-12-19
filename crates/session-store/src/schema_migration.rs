//! session-store SQLite schema 迁移适配器。

use nexus_core::schema_migration::{Migration, MigrationConnection};
use nexus_core::NexusError;
use rusqlite::{Connection, OptionalExtension};

/// `index_meta.schema_version` 的 rusqlite 适配器。
pub struct SqliteMigrationConnection<'a> {
    connection: &'a Connection,
}

impl<'a> SqliteMigrationConnection<'a> {
    /// 绑定一个 SQLite 连接。
    pub const fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }
}

fn sqlite_error(reason: impl Into<String>) -> NexusError {
    NexusError::SchemaMigrationError(reason.into())
}

impl MigrationConnection for SqliteMigrationConnection<'_> {
    fn current_version(&self) -> Result<u32, NexusError> {
        let table_exists: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='index_meta'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| sqlite_error(format!("检查 index_meta 失败: {error}")))?;
        if table_exists == 0 {
            return Ok(0);
        }
        let raw: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM index_meta WHERE key='schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| sqlite_error(format!("读取 schema_version 失败: {error}")))?;
        let Some(raw) = raw else {
            return Ok(0);
        };
        raw.parse::<u32>()
            .map_err(|error| sqlite_error(format!("非法 schema_version={raw}: {error}")))
    }

    fn set_version(&self, version: u32) -> Result<(), NexusError> {
        self.connection
            .execute(
                "INSERT INTO index_meta (key, value) VALUES ('schema_version', ?1)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [version.to_string()],
            )
            .map_err(|error| sqlite_error(format!("写入 schema_version 失败: {error}")))?;
        Ok(())
    }

    fn execute_batch(&self, sql: &str) -> Result<(), NexusError> {
        self.connection
            .execute_batch(sql)
            .map_err(|error| sqlite_error(format!("执行迁移 SQL 失败: {error}")))
    }

    fn begin(&self) -> Result<(), NexusError> {
        self.execute_batch("BEGIN IMMEDIATE")
    }

    fn commit(&self) -> Result<(), NexusError> {
        self.execute_batch("COMMIT")
    }

    fn rollback(&self) -> Result<(), NexusError> {
        self.execute_batch("ROLLBACK")
    }
}

fn migrate_v1(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS segments (
            segment_id        TEXT    PRIMARY KEY,
            session_id        TEXT    NOT NULL,
            segment_index     INTEGER NOT NULL,
            parent_segment_id TEXT,
            start_offset      INTEGER NOT NULL,
            end_offset        INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_segments_session
            ON segments(session_id, segment_index);
        CREATE TABLE IF NOT EXISTS events (
            offset     INTEGER NOT NULL,
            session_id TEXT    NOT NULL,
            segment_id TEXT    NOT NULL,
            payload    BLOB    NOT NULL,
            PRIMARY KEY (session_id, offset)
        );
        CREATE INDEX IF NOT EXISTS idx_events_session_offset
            ON events(session_id, offset);
        CREATE TABLE IF NOT EXISTS index_meta (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );",
    )
}

/// session-store 当前迁移表。
pub const SESSION_STORE_MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "segments-events-index-meta-v1",
    apply: migrate_v1,
}];
