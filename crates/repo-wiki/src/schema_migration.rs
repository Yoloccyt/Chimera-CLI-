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
];

/// `schema_meta.workflow_schema_version` 的 rusqlite 适配器（独立版本键）。
///
/// # WHY 独立键（x-23 Task 9 Step 6）
/// 工作流审计表与 entries 主表**版本解耦**:旧 repo-wiki 二进制的
/// `WikiMigrationConnection::current_version` 只读 `entries_schema_version`,
/// 新表的存在与该键无关——entries 版本不升级,旧二进制打开新库可正常回滚;
/// 未来二进制同理只按自己的键迁移。
pub struct WorkflowMigrationConnection<'a> {
    connection: &'a Connection,
}

impl<'a> WorkflowMigrationConnection<'a> {
    /// 绑定一个 SQLite 连接。
    pub const fn new(connection: &'a Connection) -> Self {
        Self { connection }
    }
}

impl MigrationConnection for WorkflowMigrationConnection<'_> {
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
                "SELECT value FROM schema_meta WHERE key='workflow_schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| sqlite_error(format!("读取 workflow_schema_version 失败: {error}")))?;
        let Some(raw) = raw else {
            return Ok(0);
        };
        raw.parse::<u32>()
            .map_err(|error| sqlite_error(format!("非法 workflow_schema_version={raw}: {error}")))
    }

    fn set_version(&self, version: u32) -> Result<(), NexusError> {
        self.connection
            .execute(
                "INSERT INTO schema_meta (key, value) VALUES ('workflow_schema_version', ?1)
                 ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                [version.to_string()],
            )
            .map_err(|error| sqlite_error(format!("写入 workflow_schema_version 失败: {error}")))?;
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
            .map_err(|error| sqlite_error(format!("执行 workflow 迁移 SQL 失败: {error}")))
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

/// 工作流审计表 v1 —— append-only,只存 digest/artifact ref/状态/耗时
/// （正文与向量不进审计库,x-23 计划 Assumption 4）
fn migrate_workflow_v1(connection: &dyn MigrationConnection) -> Result<(), NexusError> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS workflow_runs (
            run_id            TEXT PRIMARY KEY,
            dag_id            TEXT NOT NULL,
            state             TEXT NOT NULL,
            started_at        TEXT NOT NULL,
            finished_at       TEXT,
            node_total        INTEGER NOT NULL,
            node_succeeded    INTEGER NOT NULL,
            node_failed       INTEGER NOT NULL,
            node_skipped      INTEGER NOT NULL,
            node_cancelled    INTEGER NOT NULL,
            error             TEXT
        );
        CREATE TABLE IF NOT EXISTS workflow_node_audit (
            seq            INTEGER PRIMARY KEY AUTOINCREMENT,
            run_id         TEXT NOT NULL,
            node_id        TEXT NOT NULL,
            kind           TEXT NOT NULL,
            state          TEXT NOT NULL,
            attempts       INTEGER NOT NULL,
            input_digest   TEXT NOT NULL,
            output_digest  TEXT,
            artifacts      TEXT,
            duration_ms    INTEGER,
            error          TEXT,
            recorded_at    TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_wf_node_audit_run ON workflow_node_audit(run_id);",
    )
}

/// 工作流审计迁移表 —— 与 `REPO_WIKI_MIGRATIONS` 并行、版本键独立。
pub const WORKFLOW_MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "workflow-audit-v1",
    apply: migrate_workflow_v1,
}];
