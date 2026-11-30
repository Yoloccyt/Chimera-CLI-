//! D-02：公开读连接只能查询，不能成为写线程的旁路。
#![allow(clippy::expect_used, clippy::unwrap_used)]
#![forbid(unsafe_code)]

use repo_wiki::{WikiConfig, WikiEntry, WikiError, WikiStore};

async fn seed(store: &WikiStore) {
    store
        .insert(WikiEntry::new(
            "read-only-seed",
            "read-only seed",
            "read-only content",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .expect("写入只读契约夹具失败");
}

fn assert_write_rejected<T: std::fmt::Debug>(result: Result<T, WikiError>, operation: &str) {
    let error = match result {
        Ok(value) => {
            panic!("with_read_conn_sync 的 {operation} 必须被 SQLite 拒绝，实际成功: {value:?}")
        }
        Err(error) => error,
    };
    match error {
        WikiError::DatabaseError(rusqlite::Error::SqliteFailure(sqlite_error, _)) => {
            assert_eq!(
                sqlite_error.code,
                rusqlite::ffi::ErrorCode::ReadOnly,
                "{operation} 必须返回 SQLITE_READONLY，实际 SQLite 错误: {sqlite_error:?}"
            );
        }
        other => panic!("{operation} 应返回 rusqlite SqliteFailure，实际: {other:?}"),
    }
}

#[tokio::test]
async fn every_read_connection_enables_query_only() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let pool_size = 3;
    let store = WikiStore::open_with_config(
        WikiConfig::with_path(tmp.path().join("query-only.db")).read_pool_size(pool_size),
    )
    .expect("打开数据库失败");

    for _ in 0..pool_size {
        let (query_only, read_only, journal_mode): (bool, bool, String) = store
            .with_read_conn_sync(|conn| {
                Ok((
                    conn.query_row("PRAGMA query_only", [], |row| row.get(0))?,
                    conn.is_readonly("main")?,
                    conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?,
                ))
            })
            .expect("读取读连接保护状态失败");
        assert!(query_only, "读连接池中的每个连接都必须启用 query_only");
        assert!(
            read_only,
            "读连接池中的每个连接都必须由 SQLite 只读模式打开"
        );
        assert_eq!(journal_mode, "wal", "只读连接必须保持 WAL 并发读模式");
    }
}

#[tokio::test]
async fn disabling_query_only_cannot_enable_writes_on_any_read_connection() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let pool_size = 3;
    let store = WikiStore::open_with_config(
        WikiConfig::with_path(tmp.path().join("irreversible-read-only.db"))
            .read_pool_size(pool_size),
    )
    .expect("打开数据库失败");
    seed(&store).await;

    for reader in 0..pool_size {
        let (read_only, results) = store
            .with_read_conn_sync(|conn| {
                conn.execute_batch("PRAGMA query_only = OFF;")?;
                let query_only: bool =
                    conn.query_row("PRAGMA query_only", [], |row| row.get(0))?;
                assert!(!query_only, "测试必须先实际撤销 query_only 纵深防御");

                let results = [
                    conn.execute(
                        "INSERT INTO entries(entry_id,title,content,tags,embedding,created_at,updated_at)
                         VALUES ('bypass','bypass','bypass','[]',x'00000000','2026-01-01','2026-01-01')",
                        [],
                    )
                    .map_err(WikiError::from),
                    conn.execute("UPDATE entries SET title='bypass'", [])
                        .map_err(WikiError::from),
                    conn.execute("DELETE FROM entries", [])
                        .map_err(WikiError::from),
                    conn.execute("CREATE TABLE read_connection_bypass(id INTEGER PRIMARY KEY)", [])
                        .map_err(WikiError::from),
                ];
                Ok((conn.is_readonly("main")?, results))
            })
            .expect("在公共读连接上执行写操作失败");

        for (operation, result) in ["INSERT", "UPDATE", "DELETE", "DDL"]
            .into_iter()
            .zip(results)
        {
            assert_write_rejected(result, &format!("reader {reader} {operation}"));
        }
        assert!(
            read_only,
            "reader {reader} 必须是不可撤销的 SQLite 只读连接"
        );
    }

    store
        .insert(WikiEntry::new(
            "writer-still-writable",
            "writer still writable",
            "read-only pool flags must not affect the dedicated writer",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .expect("读池改为只读后，写线程必须仍可提交");
    assert_eq!(store.count().await.expect("读取写线程提交失败"), 2);
}

#[tokio::test]
async fn read_connection_rejects_insert() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("insert.db")).expect("打开数据库失败");
    seed(&store).await;

    let result = store.with_read_conn_sync(|conn| {
        Ok(conn.execute(
            "INSERT INTO entries(entry_id,title,content,tags,embedding,created_at,updated_at)
             VALUES ('bypass','bypass','bypass','[]',x'00000000','2026-01-01','2026-01-01')",
            [],
        )?)
    });
    assert_write_rejected(result, "INSERT");
}

#[tokio::test]
async fn read_connection_rejects_update() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("update.db")).expect("打开数据库失败");
    seed(&store).await;

    let result = store
        .with_read_conn_sync(|conn| Ok(conn.execute("UPDATE entries SET title='bypass'", [])?));
    assert_write_rejected(result, "UPDATE");
}

#[tokio::test]
async fn read_connection_rejects_delete() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("delete.db")).expect("打开数据库失败");
    seed(&store).await;

    let result = store.with_read_conn_sync(|conn| Ok(conn.execute("DELETE FROM entries", [])?));
    assert_write_rejected(result, "DELETE");
}

#[tokio::test]
async fn read_connection_rejects_ddl() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = WikiStore::open(&tmp.path().join("ddl.db")).expect("打开数据库失败");

    let result = store.with_read_conn_sync(|conn| {
        Ok(conn.execute_batch("CREATE TABLE read_connection_bypass(id INTEGER PRIMARY KEY);")?)
    });
    assert_write_rejected(result, "DDL");
}
