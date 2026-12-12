#![allow(clippy::expect_used, clippy::unwrap_used)]

use nexus_core::schema_migration::{run_migrations, Migration, MigrationConnection};
use repo_wiki::schema_migration::{
    WikiMigrationConnection, WorkflowMigrationConnection, REPO_WIKI_MIGRATIONS, WORKFLOW_MIGRATIONS,
};
use repo_wiki::workflow::audit::{
    node_record, read_run_row, AuditEvent, SqliteAuditWriter, WorkflowAuditWriter,
};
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
fn new_database_migrates_to_version_four() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    let store = WikiStore::open(&path).unwrap();
    drop(store);
    let connection = Connection::open(path).unwrap();
    let adapter = WikiMigrationConnection::new(&connection);
    assert_eq!(adapter.current_version().unwrap(), 4);
}

#[test]
fn legacy_v1_database_upgrades_without_data_loss() {
    let (_tmp, path) = open_legacy(1);
    let store = WikiStore::open(&path).expect("v1 应升级到 v4");
    drop(store);

    let connection = Connection::open(path).unwrap();
    let adapter = WikiMigrationConnection::new(&connection);
    assert_eq!(adapter.current_version().unwrap(), 4);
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
fn version_four_database_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    drop(WikiStore::open(&path).unwrap());
    drop(WikiStore::open(&path).expect("v4 应幂等打开"));
    let connection = Connection::open(path).unwrap();
    assert_eq!(
        WikiMigrationConnection::new(&connection)
            .current_version()
            .unwrap(),
        4
    );
}

#[test]
fn future_schema_version_is_rejected() {
    let (_tmp, path) = open_legacy(5);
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
    assert_eq!(REPO_WIKI_MIGRATIONS.len(), 4);
    for (index, migration) in REPO_WIKI_MIGRATIONS.iter().enumerate() {
        assert_eq!(migration.version, index as u32 + 1);
    }
}

/// 工作流审计迁移表同样必须从 1 起连续编号（`run_migrations` 的硬前置）。
#[test]
fn workflow_migration_table_is_continuous() {
    assert_eq!(WORKFLOW_MIGRATIONS.len(), 2);
    for (index, migration) in WORKFLOW_MIGRATIONS.iter().enumerate() {
        assert_eq!(migration.version, index as u32 + 1);
    }
}

/// 上一版本（workflow v1，**无** `error_code` 列）的审计库升级路径。
///
/// 锁三件事：
/// 1. 迁移成功且 `workflow_schema_version` 递增到 v2；
/// 2. **旧行不丢**、其 `error_code` 读出为 `None` —— additive `ADD COLUMN` 对
///    既有行的语义就是「该行产生时还没有稳定码」，不是把历史抹掉；
/// 3. 升级后新写入的行带稳定错误码（与文案列并存）。
const WORKFLOW_V1_SCHEMA: &str = r#"
CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT INTO schema_meta VALUES ('workflow_schema_version', '1');
CREATE TABLE workflow_runs (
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
CREATE TABLE workflow_node_audit (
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
CREATE INDEX idx_wf_node_audit_run ON workflow_node_audit(run_id);
"#;

#[test]
fn legacy_workflow_v1_audit_upgrades_additively_and_keeps_old_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    {
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(WORKFLOW_V1_SCHEMA).unwrap();
        connection
            .execute(
                "INSERT INTO workflow_node_audit
                 (run_id, node_id, kind, state, attempts, input_digest, error, recorded_at)
                 VALUES ('run-old','n-old','wiki_ingest','failed',1,'sha256:old','boom',
                         '2026-01-01T00:00:00Z')",
                [],
            )
            .unwrap();
    }

    // 打开即迁移：v1 → v2（additive ADD COLUMN）
    let writer = SqliteAuditWriter::open(&path).expect("旧审计库应可升级打开");
    writer.submit(AuditEvent::Node(node_record(
        "run-old",
        "n-new",
        "wiki_search",
        "failed",
        1,
        "sha256:new",
        None,
        None,
        Some(3),
        Some("search limit exceeded".to_string()),
        Some("wiki.search_limit_exceeded".to_string()),
    )));
    let flush = writer.flush().expect("flush 入队");
    drop(writer);
    flush.blocking_recv().expect("flush ack");

    let connection = Connection::open(&path).unwrap();
    assert_eq!(
        WorkflowMigrationConnection::new(&connection)
            .current_version()
            .unwrap(),
        2,
        "workflow 版本键必须递增到 v2"
    );
    let has_column: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('workflow_node_audit') WHERE name='error_code'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(has_column, 1, "v2 必须 additive 增列");

    let rows: Vec<(String, Option<String>, Option<String>)> = {
        let mut statement = connection
            .prepare(
                "SELECT node_id, error, error_code FROM workflow_node_audit
                 WHERE run_id='run-old' ORDER BY seq",
            )
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        rows,
        vec![
            ("n-old".to_string(), Some("boom".to_string()), None),
            (
                "n-new".to_string(),
                Some("search limit exceeded".to_string()),
                Some("wiki.search_limit_exceeded".to_string()),
            ),
        ],
        "旧行必须保留且 error_code 为 NULL；新行必须带稳定码"
    );
}

/// 「旧二进制读新库」第一向：**旧 schema 形态（无 `error_code` 列）的审计库 ⇒
/// 新二进制可读且行为正确**。
///
/// # 与 `legacy_workflow_v1_audit_upgrades_additively_and_keeps_old_rows` 的分工
/// 那条锁「升级本身」（版本键递增 / 增列 / 旧行保留）；本条锁**新二进制的读路径**
/// 对旧形态数据的可读性与行为正确性：
/// - 旧二进制写的 `workflow_runs` 行经生产读路径 `read_run_row` 逐字段读回；
/// - 旧二进制写的节点行经**带 `error_code` 的新列清单**读回不报错，且 `error_code`
///   为 `NULL`（「该行产生时还没有稳定码」）。
#[test]
fn legacy_v1_audit_database_is_readable_by_the_new_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");
    {
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(WORKFLOW_V1_SCHEMA).unwrap();
        // 旧二进制形态的运行头 + 节点行（均不含 error_code 列）
        connection
            .execute(
                "INSERT INTO workflow_runs
                 (run_id, dag_id, state, started_at, finished_at, node_total,
                  node_succeeded, node_failed, node_skipped, node_cancelled, error)
                 VALUES ('run-legacy','dag-legacy','partial','2026-01-01T00:00:00Z',
                         '2026-01-01T00:01:00Z',2,1,1,0,0,NULL)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO workflow_node_audit
                 (run_id, node_id, kind, state, attempts, input_digest, error, recorded_at)
                 VALUES ('run-legacy','n-legacy','wiki_ingest','failed',1,'sha256:legacy','boom',
                         '2026-01-01T00:00:30Z')",
                [],
            )
            .unwrap();
    }

    // 新二进制打开即升级（v1 → v2），读路径对新旧行都必须成立。
    let writer = SqliteAuditWriter::open(&path).expect("新二进制应可打开旧形态审计库");
    let flush = writer.flush().expect("flush 入队");
    drop(writer);
    flush.blocking_recv().expect("flush ack");

    let connection = Connection::open(&path).unwrap();
    assert_eq!(
        WorkflowMigrationConnection::new(&connection)
            .current_version()
            .unwrap(),
        2
    );

    // 生产读路径（read_run_row）对旧二进制写的运行头逐字段可读。
    let run = read_run_row(&connection, "run-legacy")
        .expect("读 workflow_runs 失败")
        .expect("旧二进制写的运行头必须可读");
    assert_eq!(run.state, "partial");
    assert_eq!(
        run.finished_at.as_deref(),
        Some("2026-01-01T00:01:00Z"),
        "旧二进制写的终局时刻必须原样读回"
    );
    assert_eq!(
        (
            run.node_total,
            run.node_succeeded,
            run.node_failed,
            run.node_skipped,
            run.node_cancelled
        ),
        (2, 1, 1, 0, 0),
        "旧二进制写的四类计数必须原样读回"
    );

    // 新列清单读旧行：列存在（additive），旧行 error_code 为 NULL。
    let row: (String, String, Option<String>) = connection
        .query_row(
            "SELECT node_id, state, error_code FROM workflow_node_audit
             WHERE run_id='run-legacy' ORDER BY seq",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("新二进制按新列清单读旧行必须成功");
    assert_eq!(
        row,
        ("n-legacy".to_string(), "failed".to_string(), None),
        "旧二进制写的行必须可读且 error_code 为 NULL"
    );
}

/// 「旧二进制读新库」第二向：**新 schema 形态的库 ⇒ 模拟旧二进制仍可读可写**。
///
/// 「模拟旧二进制」= 只按 v1 的列清单 `SELECT`、用 v1 的 `INSERT` 语句写入（两处都
/// 不含 `error_code`）。additive `ADD COLUMN` 保证二者都不受影响；旧二进制写入的行
/// 新列保持 `NULL`，新二进制随后仍可正常打开并读回全部行。
#[test]
fn new_v2_audit_database_stays_readable_for_an_old_binary_shape() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("wiki.db");

    // 新二进制建库并写入一行带稳定码的节点审计。
    let writer = SqliteAuditWriter::open(&path).expect("新二进制建库");
    writer.submit(AuditEvent::Node(node_record(
        "run-new",
        "n-new",
        "wiki_search",
        "failed",
        1,
        "sha256:new",
        None,
        None,
        Some(3),
        Some("boom".to_string()),
        Some("wiki.database_error".to_string()),
    )));
    let flush = writer.flush().expect("flush 入队");
    drop(writer);
    flush.blocking_recv().expect("flush ack");

    let connection = Connection::open(&path).unwrap();
    assert_eq!(
        WorkflowMigrationConnection::new(&connection)
            .current_version()
            .unwrap(),
        2,
        "新库必须已是 v2"
    );

    // —— 模拟旧二进制 ①：只 SELECT v1 列清单（不含 error_code）——
    let old_view: (String, String, String, i64, String, Option<String>) = connection
        .query_row(
            "SELECT run_id, node_id, kind, attempts, input_digest, error
             FROM workflow_node_audit WHERE run_id='run-new' ORDER BY seq",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .expect("旧二进制按 v1 列清单 SELECT 新库必须成功");
    assert_eq!(
        old_view,
        (
            "run-new".to_string(),
            "n-new".to_string(),
            "wiki_search".to_string(),
            1,
            "sha256:new".to_string(),
            Some("boom".to_string())
        ),
        "旧列清单读回必须逐字段正确（多余列不影响旧查询）"
    );

    // —— 模拟旧二进制 ②：用 v1 的 INSERT 语句写入（不含 error_code）——
    connection
        .execute(
            "INSERT INTO workflow_node_audit (
                run_id, node_id, kind, state, attempts,
                input_digest, output_digest, artifacts, duration_ms, error, recorded_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            rusqlite::params![
                "run-new",
                "n-old-binary",
                "wiki_ingest",
                "failed",
                1,
                "sha256:old",
                Option::<String>::None,
                Option::<String>::None,
                Option::<i64>::None,
                "legacy boom",
                "2026-01-01T00:00:00Z",
            ],
        )
        .expect("旧二进制用 v1 INSERT 语句写新库必须成功");

    // 旧二进制写入的行：新列保持 NULL（additive 列可空）。
    let code: Option<String> = connection
        .query_row(
            "SELECT error_code FROM workflow_node_audit WHERE node_id='n-old-binary'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(code, None, "旧二进制不写该列 ⇒ 新列必须保持 NULL");
    drop(connection);

    // 新二进制随后仍可正常打开并读回两行（版本键不变、无需再迁移）。
    let writer = SqliteAuditWriter::open(&path).expect("新二进制应可重新打开");
    let flush = writer.flush().expect("flush 入队");
    drop(writer);
    flush.blocking_recv().expect("flush ack");

    let connection = Connection::open(&path).unwrap();
    assert_eq!(
        WorkflowMigrationConnection::new(&connection)
            .current_version()
            .unwrap(),
        2,
        "旧二进制读写不得改变 workflow 版本键"
    );
    let codes: Vec<(String, Option<String>)> = {
        let mut statement = connection
            .prepare(
                "SELECT node_id, error_code FROM workflow_node_audit
                 WHERE run_id='run-new' ORDER BY seq",
            )
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        codes,
        vec![
            ("n-new".to_string(), Some("wiki.database_error".to_string())),
            ("n-old-binary".to_string(), None),
        ],
        "新行带稳定码、旧二进制写的行 error_code 为 NULL"
    );
}
