#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use nexus_contracts::task::TaskStatus;
use nexus_contracts::{Quest, Task, ThinkingMode};
use repo_wiki::{Layer, WikiEntry, WikiStore};

fn sample_quest() -> Quest {
    Quest {
        quest_id: "quest-ingest".into(),
        title: "知识沉淀端到端".into(),
        tasks: vec![Task {
            task_id: "task-ingest".into(),
            description: "将完成的 Quest 任务沉淀为可检索 Wiki 条目".into(),
            status: TaskStatus::Completed,
            dependencies: Vec::new(),
        }],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

fn run_wiki(db_path: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_chimera"))
        .arg("wiki")
        .args(args)
        .env("CHIMERA_REPO_WIKI__DB_PATH", db_path)
        .output()
        .expect("执行 chimera wiki 失败")
}

fn run_grep(db_path: &Path, pattern: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_chimera"))
        .args(["grep", pattern, "--json"])
        .env("CHIMERA_REPO_WIKI__DB_PATH", db_path)
        .output()
        .expect("执行 chimera grep 失败")
}

#[tokio::test]
async fn ingest_persists_generated_entries_and_iscm_anchors() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let quest_path = tmp.path().join("quest.json");
    std::fs::write(&quest_path, serde_json::to_vec(&sample_quest()).unwrap())
        .expect("写入 Quest JSON 失败");

    let ingest = run_wiki(
        &db_path,
        &["--ingest", quest_path.to_str().unwrap(), "--json"],
    );
    assert!(
        ingest.status.success(),
        "ingest 应成功: {}",
        String::from_utf8_lossy(&ingest.stderr)
    );

    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    assert_eq!(store.count().await.expect("统计条目失败"), 1);
    let entry = store
        .get("quest-ingest::task-ingest".into())
        .await
        .expect("读取条目失败")
        .expect("生成的条目应存在");
    assert!(entry.tags.iter().any(|tag| tag == "quest-ingest"));

    let anchors = store
        .list_anchors_by_entity("quest-ingest".into())
        .await
        .expect("查询 Quest 锚点失败");
    assert_eq!(anchors.len(), 1);
    assert_eq!(anchors[0].layer, Layer::L9_Quest);

    let task_anchors = store
        .list_anchors_by_entity("task-ingest".into())
        .await
        .expect("查询 Task 锚点失败");
    assert_eq!(task_anchors.len(), 1);
    assert_eq!(task_anchors[0].layer, Layer::L7_Execution);

    let query = run_wiki(&db_path, &["--anchors", "quest-ingest", "--json"]);
    assert!(
        query.status.success(),
        "anchors 查询应成功: {}",
        String::from_utf8_lossy(&query.stderr)
    );
    let stdout = String::from_utf8_lossy(&query.stdout);
    assert!(stdout.contains("quest-ingest"));
    assert!(stdout.contains("L9_Quest"));
}

#[tokio::test]
async fn grep_smoke_returns_a_seeded_nonempty_knowledge_hit() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("grep.db");
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    store
        .insert(WikiEntry::new(
            "grep-nonempty-seed",
            "只读连接契约",
            "nonemptygrepneedle 必须通过真实 CLI 检索返回非空命中",
            vec!["grep-smoke".into()],
            vec![0.5; 512],
        ))
        .await
        .expect("写入 grep 冒烟夹具失败");
    drop(store);

    let output = run_grep(&db_path, "nonemptygrepneedle");
    assert!(
        output.status.success(),
        "grep 应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("grep --json 应输出合法 JSON");
    assert_eq!(report["status"], "ok");
    let hits = report["data"]["knowledge_hits"]
        .as_array()
        .expect("grep 报告应包含 knowledge_hits 数组");
    assert_eq!(hits.len(), 1, "非空知识库不得返回空命中假绿: {report}");
    assert_eq!(hits[0]["entry_id"], "grep-nonempty-seed");
}
