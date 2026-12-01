//! 只读连接契约测试 — `with_read_conn_sync` 暴露的连接必须拒绝一切写语句
//!
//! 目标语义（L5 重构计划 Task 2 的失败边界）：
//! `with_read_conn_sync` 把读连接池中的连接暴露给同步消费方（如 AgentGrep
//! 知识通道）。该连接处于只读模式：INSERT / UPDATE / DELETE / DDL 必须失败，
//! 且不得篡改持久态。
//!
//! # 当前缺口（红灯依据）
//! `open_with_config` 用普通 `Connection::open` 构造读连接池（store.rs），
//! 未施加 `PRAGMA query_only` / 只读 URI；`with_read_conn_sync` 直接交付
//! `&mut Connection`。四类写语句在当前实现下全部执行成功 ⇒ 红。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use repo_wiki::{WikiConfig, WikiEntry, WikiError, WikiStore};

const DIM: usize = 4;

fn entry(id: &str) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("body-{id}"),
        vec!["read-only-contract".into()],
        vec![0.25; DIM],
    )
}

fn open_store(tmp: &tempfile::TempDir) -> WikiStore {
    WikiStore::open_with_config(
        WikiConfig::with_path(tmp.path().join("wiki.db"))
            .vector_dim(DIM)
            .fts_enabled(true),
    )
    .expect("打开 WikiStore 失败")
}

/// 在读连接上执行一条写语句。Ok = 违反只读契约（当前实现），Err = 期望语义。
fn attempt_write(store: &WikiStore, sql: &str) -> Result<(), WikiError> {
    store.with_read_conn_sync(|conn| {
        conn.execute(sql, [])
            .map(|_| ())
            .map_err(WikiError::from)
    })
}

#[tokio::test]
async fn read_only_connection_rejects_insert_update_delete_and_ddl() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let store = open_store(&tmp);
    store
        .insert(entry("ro-1"))
        .await
        .expect("写入种子条目失败");

    let insert = attempt_write(
        &store,
        "INSERT INTO entries (entry_id, title, content, tags, embedding, created_at, updated_at)
         VALUES ('ro-evil', 'evil', 'evil', '[]', X'00000000000000000000000000000000',
                 '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');",
    );
    let update = attempt_write(&store, "UPDATE entries SET title = 'hacked' WHERE entry_id = 'ro-1';");
    let delete = attempt_write(&store, "DELETE FROM entries WHERE entry_id = 'ro-1';");
    let ddl = attempt_write(&store, "CREATE TABLE ro_ddl (x INTEGER);");

    // 期望语义：四类写语句在只读连接上全部失败。当前实现四者全 Ok ⇒ 红。
    assert!(insert.is_err(), "只读连接执行 INSERT 必须失败");
    assert!(update.is_err(), "只读连接执行 UPDATE 必须失败");
    assert!(delete.is_err(), "只读连接执行 DELETE 必须失败");
    assert!(ddl.is_err(), "只读连接执行 DDL 必须失败");

    // 持久态完整性：只读通道不得留下任何写痕迹。
    assert_eq!(
        store.count().await.expect("count 失败"),
        1,
        "只读连接不得篡改条目数"
    );
    assert!(
        store
            .get("ro-evil".into())
            .await
            .expect("读取 ro-evil 失败")
            .is_none(),
        "只读连接不得插入条目"
    );
    let seed = store
        .get("ro-1".into())
        .await
        .expect("读取 ro-1 失败")
        .expect("种子条目必须存在");
    assert_eq!(seed.title, "title-ro-1", "只读连接不得改写既有条目");
}
