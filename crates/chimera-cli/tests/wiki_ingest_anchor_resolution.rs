//! D-03：wiki ingest 的每个 ISCM 锚点必须可解析，部分写入必须整体回滚。
#![allow(clippy::expect_used, clippy::unwrap_used)]
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use nexus_contracts::task::TaskStatus;
use nexus_contracts::{Quest, Task, ThinkingMode};
use repo_wiki::{Layer, WikiStore};

fn sample_quest() -> Quest {
    Quest {
        quest_id: "quest-anchor".into(),
        title: "锚点解析契约".into(),
        tasks: vec![
            Task {
                task_id: "task-first".into(),
                description: "第一个已完成任务".into(),
                status: TaskStatus::Completed,
                dependencies: Vec::new(),
            },
            Task {
                task_id: "task-second".into(),
                description: "第二个已完成任务".into(),
                status: TaskStatus::Completed,
                dependencies: Vec::new(),
            },
            Task {
                task_id: "task-pending".into(),
                description: "尚未完成的任务不应建锚点".into(),
                status: TaskStatus::Pending,
                dependencies: Vec::new(),
            },
        ],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

fn write_quest(tmp: &Path, quest: &Quest) -> std::path::PathBuf {
    let path = tmp.join("quest.json");
    std::fs::write(&path, serde_json::to_vec(quest).expect("序列化 Quest 失败"))
        .expect("写入 Quest JSON 失败");
    path
}

fn run_ingest(db_path: &Path, quest_path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_chimera"))
        .arg("wiki")
        .arg("--ingest")
        .arg(quest_path)
        .arg("--json")
        .env("CHIMERA_REPO_WIKI__DB_PATH", db_path)
        .output()
        .expect("执行 chimera wiki --ingest 失败")
}

fn anchor_count(store: &WikiStore) -> i64 {
    store
        .with_read_conn_sync(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM anchors", [], |row| row.get(0))?)
        })
        .expect("统计锚点失败")
}

#[tokio::test]
async fn every_ingest_anchor_resolves_to_its_corresponding_entry() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("anchors.db");
    let quest = sample_quest();
    let quest_path = write_quest(tmp.path(), &quest);
    let output = run_ingest(&db_path, &quest_path);
    assert!(
        output.status.success(),
        "ingest 应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    let mut anchors = store
        .list_anchors_by_layer(Layer::L9_Quest)
        .await
        .expect("读取 Quest 锚点失败");
    anchors.extend(
        store
            .list_anchors_by_layer(Layer::L7_Execution)
            .await
            .expect("读取 Task 锚点失败"),
    );
    assert_eq!(anchors.len(), 3, "Quest 与两个 Task 均应有一个锚点");

    let expected = BTreeSet::from([
        "quest-anchor".to_string(),
        "quest-anchor::task-first".to_string(),
        "quest-anchor::task-second".to_string(),
    ]);
    let actual: BTreeSet<_> = anchors
        .iter()
        .map(|anchor| anchor.entity_id.clone())
        .collect();
    assert_eq!(
        actual, expected,
        "锚点 entity_id 集合必须与 Quest/Completed Task 条目 ID 精确相等"
    );
    let mut failures = Vec::new();
    for anchor in anchors {
        let Some(target) = expected.get(&anchor.entity_id) else {
            failures.push(format!("锚点 entity_id 未与条目对齐: {}", anchor.entity_id));
            continue;
        };
        match store.resolve_anchor(anchor.anchor_id).await {
            Ok(entry) if &entry.entry_id == target => {}
            Ok(entry) => failures.push(format!(
                "{} 解析到 {}，期望 {}",
                anchor.entity_id, entry.entry_id, anchor.entity_id
            )),
            Err(error) => failures.push(format!("{} 解析失败: {error}", anchor.entity_id)),
        }
    }
    assert!(failures.is_empty(), "锚点契约失败: {failures:#?}");
}

#[tokio::test]
async fn injected_mid_ingest_write_failure_leaves_zero_entries_and_anchors() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("atomic.db");
    drop(WikiStore::open(&db_path).expect("初始化数据库失败"));
    let injector = rusqlite::Connection::open(&db_path).expect("打开故障注入连接失败");
    injector
        .execute_batch(
            "CREATE TRIGGER fail_second_ingest_entry
             BEFORE INSERT ON entries
             WHEN NEW.entry_id = 'quest-anchor::task-second'
             BEGIN SELECT RAISE(ABORT, 'injected mid-ingest failure'); END;",
        )
        .expect("注入中途写失败失败");

    let quest = sample_quest();
    let quest_path = write_quest(tmp.path(), &quest);
    let output = run_ingest(&db_path, &quest_path);
    assert!(!output.status.success(), "故障注入必须使 ingest 失败");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("injected mid-ingest failure"),
        "失败必须由注入的写错误触发，实际 stderr: {stderr}"
    );

    let store = WikiStore::open(&db_path).expect("打开提交结果失败");
    let entries = store.count().await.expect("统计部分提交条目失败");
    let anchors = anchor_count(&store);
    assert_eq!((entries, anchors), (0, 0), "中途失败不得留下部分条目或锚点");
}

#[tokio::test]
async fn injected_second_anchor_failure_rolls_back_entries_fts_and_first_anchor() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("anchor-atomic.db");
    drop(WikiStore::open(&db_path).expect("初始化数据库失败"));
    let injector = rusqlite::Connection::open(&db_path).expect("打开故障注入连接失败");
    injector
        .execute_batch(
            "CREATE TRIGGER fail_second_ingest_anchor
             BEFORE INSERT ON anchors
             WHEN NEW.entity_id = 'quest-anchor::task-second'
             BEGIN SELECT RAISE(ABORT, 'injected anchor failure'); END;",
        )
        .expect("注入锚点写失败失败");

    let quest = sample_quest();
    let quest_path = write_quest(tmp.path(), &quest);
    let output = run_ingest(&db_path, &quest_path);
    assert!(!output.status.success(), "锚点故障注入必须使 ingest 失败");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("injected anchor failure"),
        "失败必须由注入的锚点写错误触发，实际 stderr: {stderr}"
    );

    let store = WikiStore::open(&db_path).expect("打开提交结果失败");
    assert_eq!(store.count().await.expect("统计部分提交条目失败"), 0);
    assert_eq!(anchor_count(&store), 0);
    let fts_count: i64 = store
        .with_read_conn_sync(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM entries_fts", [], |row| row.get(0))?)
        })
        .expect("统计 FTS 部分提交失败");
    assert_eq!(fts_count, 0, "锚点失败必须同时回滚 FTS 索引");
}
