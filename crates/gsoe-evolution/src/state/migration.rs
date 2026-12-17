//! v1 迁移 — 独立 SQLite 状态库 schema 初始化与版本守卫(Task 6 / D-07)
//!
//! # 三表结构(计划 §3.7 Step 2)
//!
//! ```sql
//! schema_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL)  -- schema_version 行
//! state(id INTEGER PRIMARY KEY CHECK (id = 1),
//!       schema_version INTEGER NOT NULL,
//!       revision INTEGER NOT NULL,
//!       payload BLOB NOT NULL,        -- EvolutionSnapshot (MessagePack)
//!       updated_at TEXT NOT NULL)     -- RFC3339 UTC
//! outbox(seq INTEGER PRIMARY KEY AUTOINCREMENT,
//!        revision INTEGER NOT NULL,
//!        event_kind TEXT NOT NULL,     -- 运维可读 variant 名
//!        payload BLOB NOT NULL,        -- NexusEvent (MessagePack)
//!        published INTEGER NOT NULL DEFAULT 0)
//! ```
//!
//! # 版本守卫(回滚安全)
//!
//! 打开时读取 `schema_meta.schema_version`:**大于**当前代码的
//! `SCHEMA_VERSION` 即返回 `FutureSchema` 拒绝打开——旧二进制绝不
//! 打开新 schema 文件(可能含旧代码无法解读的载荷),保证降级回滚安全。
//! 小于等于当前版本一律可读:同构 schema 内新增字段以 serde 默认值
//! 兼容(首版 v1 即当前,向前兼容在 v2 引入时生效)。

use rusqlite::Connection;

use super::store::GsoeStateError;

/// 当前代码可读的 schema 版本。v1 = Task 6 首版(2026-11 批次)。
///
/// 递增规则:任何不兼容载荷变更(删字段/改类型/改语义)必须 +1,
/// 并在打开侧保持 `FutureSchema` 拒绝逻辑生效。
pub const SCHEMA_VERSION: u32 = 1;

const META_KEY_SCHEMA_VERSION: &str = "schema_version";

/// 打开连接后执行迁移与版本守卫(同步;rusqlite 本身同步,见 AGENTS.md §4.4 反模式 2)。
///
/// - 空库(无 schema_meta 表)→ 创建三表,置 `schema_version = SCHEMA_VERSION`。
/// - 已有库且版本 ≤ 当前 → 无操作(同构兼容)。
/// - 已有库且版本 > 当前 → `FutureSchema`(旧二进制不打开新文件)。
///
/// # 错误
/// - `FutureSchema`:文件 schema 版本高于当前代码。
/// - `Unavailable`:SQL 执行失败(文件损坏/权限不足等)。
pub(crate) fn migrate_and_guard(conn: &Connection) -> Result<(), GsoeStateError> {
    let has_meta = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'schema_meta'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(unavailable)?
        > 0;

    if !has_meta {
        create_v1(conn)?;
        return Ok(());
    }

    let stored = read_schema_version(conn)?;
    if stored > SCHEMA_VERSION {
        return Err(GsoeStateError::FutureSchema {
            found: stored,
            supported: SCHEMA_VERSION,
        });
    }
    Ok(())
}

/// 读取 `schema_meta.schema_version`;缺失该行视为损坏(`Unavailable`)。
fn read_schema_version(conn: &Connection) -> Result<u32, GsoeStateError> {
    let value: String = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key = ?1",
            [META_KEY_SCHEMA_VERSION],
            |row| row.get(0),
        )
        .map_err(|error| GsoeStateError::Unavailable {
            reason: format!("读取 schema_meta.schema_version 失败: {error}"),
        })?;
    value
        .parse::<u32>()
        .map_err(|error| GsoeStateError::Unavailable {
            reason: format!("schema_meta.schema_version 非 u32: {error}"),
        })
}

/// 创建 v1 三表并登记版本。
fn create_v1(conn: &Connection) -> Result<(), GsoeStateError> {
    let tx = conn.unchecked_transaction().map_err(unavailable)?;
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS schema_meta (
            key   TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        INSERT INTO schema_meta (key, value) VALUES ('schema_version', '1');

        CREATE TABLE IF NOT EXISTS state (
            id             INTEGER PRIMARY KEY CHECK (id = 1),
            schema_version INTEGER NOT NULL,
            revision       INTEGER NOT NULL,
            payload        BLOB NOT NULL,
            updated_at     TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS outbox (
            seq         INTEGER PRIMARY KEY AUTOINCREMENT,
            revision    INTEGER NOT NULL,
            event_kind  TEXT NOT NULL,
            payload     BLOB NOT NULL,
            published   INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_outbox_unpublished
            ON outbox (published, seq);
        ",
    )
    .map_err(unavailable)?;
    tx.commit().map_err(unavailable)?;
    Ok(())
}

/// rusqlite 错误统一包 `Unavailable`(打开/迁移阶段唯一的失败语义)。
fn unavailable(error: rusqlite::Error) -> GsoeStateError {
    GsoeStateError::Unavailable {
        reason: format!("SQLite 状态库操作失败: {error}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn fresh_connection_creates_v1_schema() {
        let conn = Connection::open_in_memory().unwrap();
        migrate_and_guard(&conn).expect("空库应迁移成功");
        assert_eq!(read_schema_version(&conn).unwrap(), SCHEMA_VERSION);
        // 三表齐备
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'
                 AND name IN ('schema_meta', 'state', 'outbox')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tables, 3);
    }

    #[test]
    fn migrate_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        migrate_and_guard(&conn).unwrap();
        migrate_and_guard(&conn).expect("重复迁移应幂等");
    }

    #[test]
    fn future_schema_version_is_rejected() {
        let conn = Connection::open_in_memory().unwrap();
        migrate_and_guard(&conn).unwrap();
        conn.execute(
            "UPDATE schema_meta SET value = '99' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
        assert!(matches!(
            migrate_and_guard(&conn),
            Err(GsoeStateError::FutureSchema {
                found: 99,
                supported: SCHEMA_VERSION
            })
        ));
    }

    #[test]
    fn missing_version_row_is_corruption() {
        let conn = Connection::open_in_memory().unwrap();
        migrate_and_guard(&conn).unwrap();
        conn.execute("DELETE FROM schema_meta", []).unwrap();
        assert!(matches!(
            migrate_and_guard(&conn),
            Err(GsoeStateError::Unavailable { .. })
        ));
    }
}
