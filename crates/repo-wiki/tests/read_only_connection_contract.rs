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

fn assert_write_rejected(result: Result<usize, WikiError>, operation: &str) {
    assert!(
        result.is_err(),
        "with_read_conn_sync 的 {operation} 必须被 SQLite 拒绝，实际成功"
    );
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
        let query_only: bool = store
            .with_read_conn_sync(|conn| {
                Ok(conn.query_row("PRAGMA query_only", [], |row| row.get(0))?)
            })
            .expect("读取 query_only 状态失败");
        assert!(query_only, "读连接池中的每个连接都必须启用 query_only");
    }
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
    assert!(
        result.is_err(),
        "with_read_conn_sync 的 DDL 必须被 SQLite 拒绝"
    );
}
