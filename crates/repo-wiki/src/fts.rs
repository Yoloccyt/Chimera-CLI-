//! FTS5 全文索引 — standalone 镜像、版本迁移与数据库触发器同步。
//!
//! 对应架构层:L5 Knowledge。列、tokenizer、触发器 SQL、版本与内容摘要共同构成
//! schema 契约;任一项漂移都在事务内重建。tokenizer 缺失仅触发 LIKE 兼容降级,
//! 数据库损坏、表缺失与迁移失败均显式传播。

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::error::WikiError;
use crate::row::{collect_entries, EntryRow};
use crate::store::{CURRENT_ONLY_PREDICATE, MAX_SEARCH_LIMIT};
use crate::types::WikiEntry;

/// FTS5 虚拟表名 — `entries` 表的全文索引镜像。
pub const FTS_TABLE: &str = "entries_fts";
/// 当前触发器索引 schema 版本。
pub const FTS_SCHEMA_VERSION: &str = "2";
const FTS_COLUMNS: [&str; 3] = ["entry_id", "title", "content"];

const INSERT_TRIGGER_SQL: &str =
    "CREATE TRIGGER entries_fts_after_insert AFTER INSERT ON entries BEGIN
    INSERT INTO entries_fts(rowid, entry_id, title, content)
    VALUES (new.rowid, new.entry_id, new.title, new.content);
END";
const DELETE_TRIGGER_SQL: &str =
    "CREATE TRIGGER entries_fts_after_delete AFTER DELETE ON entries BEGIN
    DELETE FROM entries_fts WHERE rowid = old.rowid;
END";
const UPDATE_TRIGGER_SQL: &str =
    "CREATE TRIGGER entries_fts_after_update AFTER UPDATE ON entries BEGIN
    DELETE FROM entries_fts WHERE rowid = old.rowid;
    INSERT INTO entries_fts(rowid, entry_id, title, content)
    VALUES (new.rowid, new.entry_id, new.title, new.content);
END";

/// FTS5 tokenizer 能力等级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FtsCapability {
    /// trigram 可用,支持 CJK 三字以上子串 MATCH。
    AvailableTrigram,
    /// unicode61 可用,CJK 子串可能需要 LIKE 兜底。
    AvailableUnicode61,
    /// FTS5 不可用,查询降级 LIKE。
    Unavailable,
}

impl FtsCapability {
    /// 是否可用。
    pub fn is_available(self) -> bool {
        matches!(self, Self::AvailableTrigram | Self::AvailableUnicode61)
    }
}

/// 初始化或迁移 FTS5。schema 漂移时在单事务内重建并更新版本与摘要。
pub fn init_fts_table(conn: &mut Connection) -> Result<FtsCapability, WikiError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );",
    )?;
    let version = schema_meta_value(conn, "fts_version")?;
    let stored_digest = schema_meta_value(conn, "fts_schema_digest")?;
    let tokenizer = existing_tokenizer(conn)?;
    if let Some(tokenizer) = tokenizer.as_deref() {
        let digest = fts_schema_digest(tokenizer)?;
        if version.as_deref() == Some(FTS_SCHEMA_VERSION)
            && stored_digest.as_deref() == Some(digest.as_str())
            && schema_matches(conn, tokenizer)?
        {
            return Ok(capability_for(tokenizer));
        }
    }

    let tokenizer = match tokenizer.as_deref() {
        Some("trigram") if probe_tokenizer(conn, "trigram")? => "trigram".to_string(),
        Some("unicode61") if probe_tokenizer(conn, "unicode61")? => "unicode61".to_string(),
        _ if probe_tokenizer(conn, "trigram")? => "trigram".to_string(),
        _ if probe_tokenizer(conn, "unicode61")? => "unicode61".to_string(),
        _ => return Ok(FtsCapability::Unavailable),
    };
    let capability = capability_for(&tokenizer);
    let digest = fts_schema_digest(&tokenizer)?;

    let tx = conn.transaction()?;
    tx.execute_batch(
        "DROP TRIGGER IF EXISTS entries_fts_after_insert;
         DROP TRIGGER IF EXISTS entries_fts_after_update;
         DROP TRIGGER IF EXISTS entries_fts_after_delete;
         DROP TABLE IF EXISTS entries_fts;",
    )?;
    tx.execute_batch(&format!(
        "CREATE VIRTUAL TABLE {FTS_TABLE} USING fts5(
             entry_id UNINDEXED, title, content, tokenize='{tokenizer}'
         );"
    ))?;
    tx.execute_batch(&format!(
        "INSERT INTO {FTS_TABLE}(rowid, entry_id, title, content)
         SELECT rowid, entry_id, title, content FROM entries;"
    ))?;
    create_triggers(&tx)?;
    write_schema_meta(&tx, "fts_version", FTS_SCHEMA_VERSION)?;
    write_schema_meta(&tx, "fts_schema_digest", &digest)?;
    tx.commit()?;
    Ok(capability)
}

fn capability_for(tokenizer: &str) -> FtsCapability {
    if tokenizer == "trigram" {
        FtsCapability::AvailableTrigram
    } else {
        FtsCapability::AvailableUnicode61
    }
}

fn schema_meta_value(conn: &Connection, key: &str) -> Result<Option<String>, WikiError> {
    conn.query_row(
        "SELECT value FROM schema_meta WHERE key = ?1",
        params![key],
        |row| row.get(0),
    )
    .optional()
    .map_err(Into::into)
}

fn write_schema_meta(conn: &Connection, key: &str, value: &str) -> Result<(), WikiError> {
    conn.execute(
        "INSERT INTO schema_meta(key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn existing_tokenizer(conn: &Connection) -> Result<Option<String>, WikiError> {
    let sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![FTS_TABLE],
            |row| row.get(0),
        )
        .optional()?;
    let Some(sql) = sql else { return Ok(None) };
    let normalized = normalize_sql(&sql);
    let Some((_, tail)) = normalized.split_once("tokenize=") else {
        return Ok(None);
    };
    let tail = tail.trim_start();
    let quote = tail.chars().next();
    if !matches!(quote, Some('\'') | Some('"') | Some('`')) {
        return Ok(None);
    }
    let quote = quote.unwrap_or('\'');
    let Some((tokenizer, _)) = tail[quote.len_utf8()..].split_once(quote) else {
        return Ok(None);
    };
    Ok(matches!(tokenizer, "trigram" | "unicode61").then(|| tokenizer.to_string()))
}

fn schema_matches(conn: &Connection, tokenizer: &str) -> Result<bool, WikiError> {
    let mut stmt = conn.prepare("PRAGMA table_info(entries_fts);")?;
    let columns: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<Result<_, _>>()?;
    if columns != FTS_COLUMNS {
        return Ok(false);
    }
    let table_sql: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name=?1",
            params![FTS_TABLE],
            |row| row.get(0),
        )
        .optional()?;
    let Some(table_sql) = table_sql else {
        return Ok(false);
    };
    let normalized = normalize_sql(&table_sql);
    if !normalized.contains("entry_id unindexed, title, content")
        || !normalized.contains(&format!("tokenize='{tokenizer}'"))
        || !normalized.contains("using fts5(")
    {
        return Ok(false);
    }
    for (name, expected) in [
        ("entries_fts_after_insert", INSERT_TRIGGER_SQL),
        ("entries_fts_after_update", UPDATE_TRIGGER_SQL),
        ("entries_fts_after_delete", DELETE_TRIGGER_SQL),
    ] {
        let actual: Option<String> = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='trigger' AND name=?1",
                params![name],
                |row| row.get(0),
            )
            .optional()?;
        if actual.as_deref().map(normalize_sql).as_deref() != Some(normalize_sql(expected).as_str())
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn normalize_sql(sql: &str) -> String {
    sql.split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn fts_schema_digest(tokenizer: &str) -> Result<String, WikiError> {
    let mut hasher = Sha256::new();
    for part in [
        FTS_SCHEMA_VERSION,
        &FTS_COLUMNS.join(","),
        tokenizer,
        INSERT_TRIGGER_SQL,
        UPDATE_TRIGGER_SQL,
        DELETE_TRIGGER_SQL,
    ] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// 仅 tokenizer 模块缺失属于可兼容降级;其余 SQLite 失败必须传播。
pub(crate) fn is_compatible_fts_error(error: &WikiError) -> bool {
    let WikiError::DatabaseError(error) = error else {
        return false;
    };
    let message = error.to_string().to_ascii_lowercase();
    message.contains("no such module")
        || message.contains("no such tokenizer")
        || message.contains("fts5: syntax error")
        || message.contains("unterminated string")
        || message.contains("syntax error near")
}

fn probe_tokenizer(conn: &Connection, tokenizer: &str) -> Result<bool, WikiError> {
    let result = (|| -> Result<(), WikiError> {
        conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE temp.a7_tokenizer_probe USING fts5(content, tokenize='{tokenizer}')"
        ))?;
        conn.execute(
            "INSERT INTO temp.a7_tokenizer_probe(content) VALUES ('性能分析报告')",
            [],
        )?;
        let _: i64 = conn.query_row(
            "SELECT COUNT(*) FROM temp.a7_tokenizer_probe WHERE a7_tokenizer_probe MATCH '分析报告'",
            [],
            |row| row.get(0),
        )?;
        Ok(())
    })();
    let cleanup = conn.execute_batch("DROP TABLE IF EXISTS temp.a7_tokenizer_probe;");
    match result {
        Ok(()) => {
            cleanup.map_err(WikiError::DatabaseError)?;
            Ok(true)
        }
        Err(error) if is_compatible_fts_error(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

fn create_triggers(conn: &Connection) -> Result<(), WikiError> {
    conn.execute_batch(&format!(
        "{INSERT_TRIGGER_SQL};\n{DELETE_TRIGGER_SQL};\n{UPDATE_TRIGGER_SQL};"
    ))?;
    Ok(())
}

/// 安全化 FTS5 MATCH 表达式,每个 token 转为字面量 phrase。
pub(crate) fn sanitize_fts5_query(query: &str) -> String {
    query
        .split_whitespace()
        .map(|token| token.replace('"', ""))
        .filter(|token| !token.is_empty())
        .map(|token| format!("\"{token}\""))
        .collect::<Vec<_>>()
        .join(" ")
}

/// 按 FTS5 rank 返回稀疏 ID;零上限返回空,负值使用共享默认上限。
pub fn search_fts_ids(
    conn: &Connection,
    query: &str,
    limit: i64,
) -> Result<Vec<String>, WikiError> {
    let limit = bounded_limit(limit);
    let sanitized = sanitize_fts5_query(query);
    if sanitized.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT f.entry_id FROM {FTS_TABLE} f
         JOIN entries e ON e.entry_id = f.entry_id
         WHERE ({CURRENT_ONLY_PREDICATE}) AND {FTS_TABLE} MATCH ?1
         ORDER BY rank, f.rowid LIMIT ?2;"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![sanitized, limit], |row| row.get(0))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// LIKE 字面子串检索,转义 `%`、`_` 与反斜杠并应用共享上限。
pub fn search_like_ids(
    conn: &Connection,
    query: &str,
    limit: i64,
) -> Result<Vec<String>, WikiError> {
    let limit = bounded_limit(limit);
    if limit == 0 || query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{escaped}%");
    let sql = format!(
        "SELECT e.entry_id FROM entries e
         WHERE ({CURRENT_ONLY_PREDICATE})
           AND (e.title LIKE ?1 ESCAPE char(92) OR e.content LIKE ?1 ESCAPE char(92))
         ORDER BY e.rowid LIMIT ?2;"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![pattern, limit], |row| row.get(0))?;
    rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
}

/// 单语句物化版 FTS5 检索(L5 重构计划 Task 4 / D-12):排名、
/// Current-only 过滤与条目物化在**一条 SELECT** 内完成——单条语句
/// 即单个 WAL 读快照,消除「先取 ranked id 再回取条目」两阶段之间
/// 归档/写入穿插造成的 Current-only 中间态。语义与 `search_fts_ids`
/// 逐一对应(同 sanitize、同 `bounded_limit`、同 ORDER BY)。
pub fn search_fts_entries(
    conn: &Connection,
    query: &str,
    limit: i64,
    expected_dim: Option<usize>,
) -> Result<Vec<WikiEntry>, WikiError> {
    let limit = bounded_limit(limit);
    let sanitized = sanitize_fts5_query(query);
    if sanitized.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT e.entry_id, e.title, e.content, e.tags, e.embedding, e.created_at, e.updated_at, e.temporal_meta
         FROM {FTS_TABLE} f
         JOIN entries e ON e.entry_id = f.entry_id
         WHERE ({CURRENT_ONLY_PREDICATE}) AND {FTS_TABLE} MATCH ?1
         ORDER BY rank, f.rowid LIMIT ?2;"
    );
    let mut stmt = conn.prepare(&sql)?;
    let entries = collect_entries(
        stmt.query_map(params![sanitized, limit], EntryRow::from_row)?,
        expected_dim,
    )?;
    Ok(entries)
}

/// 单语句物化版 LIKE 检索(L5 重构计划 Task 4 / D-12):与
/// `search_like_ids` 同谓词、同转义、同排序,一条 SELECT 直接物化
/// Current 条目(单 WAL 读快照)。
pub fn search_like_entries(
    conn: &Connection,
    query: &str,
    limit: i64,
    expected_dim: Option<usize>,
) -> Result<Vec<WikiEntry>, WikiError> {
    let limit = bounded_limit(limit);
    if limit == 0 || query.trim().is_empty() {
        return Ok(Vec::new());
    }
    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let pattern = format!("%{escaped}%");
    let sql = format!(
        "SELECT e.entry_id, e.title, e.content, e.tags, e.embedding, e.created_at, e.updated_at, e.temporal_meta
         FROM entries e
         WHERE ({CURRENT_ONLY_PREDICATE})
           AND (e.title LIKE ?1 ESCAPE char(92) OR e.content LIKE ?1 ESCAPE char(92))
         ORDER BY e.rowid LIMIT ?2;"
    );
    let mut stmt = conn.prepare(&sql)?;
    let entries = collect_entries(
        stmt.query_map(params![pattern, limit], EntryRow::from_row)?,
        expected_dim,
    )?;
    Ok(entries)
}

fn bounded_limit(limit: i64) -> i64 {
    if limit < 0 {
        MAX_SEARCH_LIMIT as i64
    } else {
        limit.min(MAX_SEARCH_LIMIT as i64)
    }
}

/// 按 ranked ID 顺序物化;JSON1 保留重复项,SQL 自身执行有界 LIMIT。
pub(crate) fn materialize_ids(
    conn: &Connection,
    ids: &[String],
    expected_dim: Option<usize>,
) -> Result<Vec<WikiEntry>, WikiError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let requested = serde_json::to_string(ids)?;
    let limit = i64::try_from(ids.len()).map_err(|_| {
        WikiError::DatabaseError(rusqlite::Error::InvalidParameterName(
            "materialization ID count exceeds SQLite LIMIT".into(),
        ))
    })?;
    let mut stmt = conn.prepare(
        "SELECT e.entry_id, e.title, e.content, e.tags, e.embedding, e.created_at, e.updated_at, e.temporal_meta
         FROM json_each(?1) requested
         JOIN entries e ON e.entry_id = requested.value
         WHERE requested.key < ?2
         ORDER BY requested.key LIMIT ?2;",
    )?;
    let entries = collect_entries(
        stmt.query_map(params![requested, limit], EntryRow::from_row)?,
        expected_dim,
    )?;
    Ok(entries)
}

/// 兼容物化 API:先取有界 ranked ID,再一次 SQL 回取。
pub fn search_fts(conn: &Connection, query: &str) -> Result<Vec<WikiEntry>, WikiError> {
    let ids = search_fts_ids(conn, query, MAX_SEARCH_LIMIT as i64)?;
    materialize_ids(conn, &ids, None)
}

/// 兼容物化 API:先取有界 ranked ID,再一次 SQL 回取。
pub fn search_like(conn: &Connection, query: &str) -> Result<Vec<WikiEntry>, WikiError> {
    let ids = search_like_ids(conn, query, MAX_SEARCH_LIMIT as i64)?;
    materialize_ids(conn, &ids, None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn test_sanitize_queries() {
        assert_eq!(sanitize_fts5_query("rust async"), "\"rust\" \"async\"");
        assert_eq!(
            sanitize_fts5_query("rust\" OR \"1"),
            "\"rust\" \"OR\" \"1\""
        );
        assert!(sanitize_fts5_query(" \t\n").is_empty());
        assert_eq!(sanitize_fts5_query("索引 优化"), "\"索引\" \"优化\"");
    }

    #[test]
    fn test_fts_capability_equality() {
        assert!(FtsCapability::AvailableTrigram.is_available());
        assert!(FtsCapability::AvailableUnicode61.is_available());
        assert!(!FtsCapability::Unavailable.is_available());
        assert_ne!(
            FtsCapability::AvailableTrigram,
            FtsCapability::AvailableUnicode61
        );
    }

    #[test]
    fn a5_only_tokenizer_capability_errors_are_compatible() {
        for message in [
            "no such module: fts5",
            "no such tokenizer: trigram",
            "fts5: syntax error near \"MATCH\"",
        ] {
            let error = WikiError::DatabaseError(rusqlite::Error::InvalidParameterName(
                message.to_string(),
            ));
            assert!(is_compatible_fts_error(&error), "{message}");
        }

        for message in [
            "no such table: entries_fts",
            "database disk image is malformed",
            "database is locked",
        ] {
            let error = WikiError::DatabaseError(rusqlite::Error::InvalidParameterName(
                message.to_string(),
            ));
            assert!(!is_compatible_fts_error(&error), "{message}");
        }
    }

    #[test]
    fn a7_backfill_failure_rolls_back_migration_and_is_not_silent() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE entries(entry_id TEXT PRIMARY KEY, title TEXT, content TEXT) WITHOUT ROWID;
             CREATE TABLE schema_meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE VIRTUAL TABLE entries_fts USING fts5(entry_id UNINDEXED, title, content);
             INSERT INTO schema_meta VALUES ('fts_version', '0');",
        )
        .unwrap();
        let err = init_fts_table(&mut conn).unwrap_err();
        assert!(err.to_string().contains("rowid"), "{err:?}");
        let version: String = conn
            .query_row(
                "SELECT value FROM schema_meta WHERE key='fts_version'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(version, "0");
        let table: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='entries_fts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(table, 1);
    }
}
