//! repo-wiki SQLite schema 迁移适配器与版本表。

use nexus_core::schema_migration::{Migration, MigrationConnection};
use nexus_core::NexusError;
use rusqlite::{Connection, OptionalExtension};

use crate::store::{CURRENT_ONLY_PREDICATE, TEMPORAL_TRIGGER_SQL};

/// `schema_meta.entries_schema_version` 的 rusqlite 适配器。
pub struct WikiMigrationConnection<'a> {
    connection: &'a Connection,
}

impl<'a> WikiMigrationConnection<'a> {
    /// 绑定一个 SQLite 连接。
    pub const fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }
}

fn sqlite_error(reason: impl Into<String>) -> NexusError {
    NexusError::SchemaMigrationError(reason.into())
}

impl MigrationConnection for WikiMigrationConnection<'_> {
    fn current_version(&self) -> Result<u32, NexusError> {
        let table_exists: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='schema_meta'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| sqlite_error(format!("检查 schema_meta 失败: {error}")))?;
        if table_exists == 0 {
            return Ok(0);
        }
        let raw: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM schema_meta WHERE key='entries_schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| sqlite_error(format!("读取 entries_schema_version 失败: {error}")))?;
        let Some(raw) = raw else {
            return Ok(0);
        };
        raw.parse::<u32>()
            .map_err(|error| sqlite_error(format!("非法 entries_schema_version={raw}: {error}")))
    }

    fn set_version(&self, version: u32) -> Result<(), NexusError> {
        self.connection
            .execute(
                "INSERT INTO schema_meta (key, value) VALUES ('entries_schema_version', ?1)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [version.to_string()],
            )
            .map_err(|error| sqlite_error(format!("写入 entries_schema_version 失败: {error}")))?;
        Ok(())
    }

    fn has_column(&self, table: &str, column: &str) -> Result<bool, NexusError> {
        let count: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name=?2",
                [table, column],
                |row| row.get(0),
            )
            .map_err(|error| sqlite_error(format!("检查列 {table}.{column} 失败: {error}")))?;
        Ok(count > 0)
    }

    fn execute_batch(&self, sql: &str) -> Result<(), NexusError> {
        self.connection
            .execute_batch(sql)
            .map_err(|error| sqlite_error(format!("执行 repo-wiki 迁移 SQL 失败: {error}")))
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
        "CREATE TABLE IF NOT EXISTS schema_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS entries (
            entry_id      TEXT PRIMARY KEY,
            title         TEXT NOT NULL,
            content       TEXT NOT NULL,
            tags          TEXT NOT NULL,
            embedding     BLOB NOT NULL,
            created_at    TEXT NOT NULL,
            updated_at    TEXT NOT NULL,
            temporal_meta TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_entries_tags ON entries(tags);
        CREATE TABLE IF NOT EXISTS anchors (
            anchor_id   TEXT PRIMARY KEY,
            layer       TEXT NOT NULL,
            crate_name  TEXT NOT NULL,
            entity_id   TEXT NOT NULL,
            created_at  TEXT NOT NULL,
            updated_at  TEXT NOT NULL,
            is_dangling INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_anchors_entity ON anchors(entity_id);
        CREATE INDEX IF NOT EXISTS idx_anchors_layer ON anchors(layer);
        CREATE TABLE IF NOT EXISTS entry_relations (
            relation_id TEXT PRIMARY KEY,
            source_id   TEXT NOT NULL,
            target_id   TEXT NOT NULL,
            kind        TEXT NOT NULL,
            evidence    TEXT NOT NULL,
            confidence  REAL NOT NULL,
            created_at  TEXT NOT NULL,
            FOREIGN KEY (source_id) REFERENCES entries(entry_id),
            FOREIGN KEY (target_id) REFERENCES entries(entry_id)
        );
        CREATE INDEX IF NOT EXISTS idx_relations_source ON entry_relations(source_id);
        CREATE INDEX IF NOT EXISTS idx_relations_target ON entry_relations(target_id);
        CREATE TABLE IF NOT EXISTS distilled_insights (
            insight_id   TEXT PRIMARY KEY,
            content      TEXT NOT NULL,
            tags         TEXT NOT NULL,
            embedding    BLOB NOT NULL,
            confidence   REAL NOT NULL,
            source_count INTEGER NOT NULL,
            created_at   TEXT NOT NULL
        );",
    )
}

fn migrate_v2(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    if !connection.has_column("entries", "temporal_meta")? {
        connection.execute_batch("ALTER TABLE entries ADD COLUMN temporal_meta TEXT;")?;
    }
    Ok(())
}

fn migrate_v3(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch(&format!(
        "DROP TRIGGER IF EXISTS entries_temporal_no_regression;
         {TEMPORAL_TRIGGER_SQL};
         CREATE INDEX IF NOT EXISTS idx_entries_current ON entries(entry_id)
         WHERE {CURRENT_ONLY_PREDICATE};
         CREATE INDEX IF NOT EXISTS idx_entries_invalid_temporal ON entries(entry_id)
         WHERE temporal_meta IS NOT NULL AND NOT json_valid(temporal_meta);"
    ))
}

fn migrate_v4(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS wiki_write_receipts (
            idempotency_key TEXT PRIMARY KEY,
            entry_id TEXT NOT NULL,
            request_digest TEXT NOT NULL,
            created INTEGER NOT NULL,
            changed INTEGER NOT NULL,
            reason TEXT NOT NULL
        );",
    )
}

fn migrate_v5(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch(&format!(
        "CREATE INDEX IF NOT EXISTS idx_entries_current_created ON entries(created_at, entry_id)
         WHERE {CURRENT_ONLY_PREDICATE};"
    ))
}

/// repo-wiki 当前迁移表。
pub const REPO_WIKI_MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "entries-relations-anchors-v1",
        apply: migrate_v1,
    },
    Migration {
        version: 2,
        name: "entries-temporal-meta-v2",
        apply: migrate_v2,
    },
    Migration {
        version: 3,
        name: "current-only-trigger-index-v3",
        apply: migrate_v3,
    },
    Migration {
        version: 4,
        name: "wiki-write-receipts-v4",
        apply: migrate_v4,
    },
    Migration {
        version: 5,
        name: "current-created-pagination-v5",
        apply: migrate_v5,
    },
];
