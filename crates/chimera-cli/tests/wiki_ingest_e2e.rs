//! Wiki ingest E2E — CLI 单调用沉淀、计数语义、幂等、空 Quest 与失败出口码
//!
//! 覆盖 L5 重构计划 Task 3 / §3.6 的 CLI 面完成标准(锚点解析与半提交
//! 回滚由 `wiki_ingest_anchor_resolution.rs` 契约测试钉死,此处不重复):
//! - `--json` 回执计数 = 本次真实写入(摘要条目 + Completed Task 条目;
//!   Quest 锚点 + Completed Task 锚点;非 Completed Task 无锚点);
//! - 重复 ingest 同一 Quest:计数全零,存储状态不变(幂等);
//! - 空 Quest:仅摘要条目 + Quest 锚点,rc=0;
//! - 敏感载荷注入:非零退出码,stderr 归因,stdout 无成功计数(半提交
//!   的计数不得被打印为成功)。

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use nexus_contracts::task::TaskStatus;
use nexus_contracts::{Quest, Task, ThinkingMode};
use repo_wiki::{Layer, WikiStore};
use serde_json::Value;

const QUEST_ID: &str = "quest-ingest-e2e";

fn quest(quest_id: &str, tasks: Vec<Task>) -> Quest {
    Quest {
        quest_id: quest_id.into(),
        title: "ingest e2e".into(),
        tasks,
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

fn task(task_id: &str, description: &str, status: TaskStatus) -> Task {
    Task {
        task_id: task_id.into(),
        description: description.into(),
        status,
        dependencies: Vec::new(),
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

fn write_quest_json(tmp: &tempfile::TempDir, quest: &Quest) -> std::path::PathBuf {
    let path = tmp.path().join("quest.json");
    std::fs::write(&path, serde_json::to_vec(quest).expect("Quest 序列化失败"))
        .expect("写入 Quest JSON 失败");
    path
}

/// `--json` 回执的 data 载荷(stdout 为 `{ "status":"ok","data":... }` 信封)
fn ingest_json(output: &std::process::Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let envelope: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout 应为 JSON 信封: {e}; 实际: {stdout}"));
    assert_eq!(
        envelope["status"].as_str().unwrap_or_default(),
        "ok",
        "ingest 应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    envelope["data"].clone()
}

#[tokio::test]
async fn ingest_persists_entries_and_layered_anchors() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let quest_path = write_quest_json(
        &tmp,
        &quest(
            QUEST_ID,
            vec![task(
                "t-1",
                "将完成的 Quest 任务沉淀为可检索 Wiki 条目",
                TaskStatus::Completed,
            )],
        ),
    );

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
    // 1 摘要 + 1 任务条目
    assert_eq!(store.count().await.expect("统计条目失败"), 2);
    let entry = store
        .get(format!("{QUEST_ID}::t-1"))
        .await
        .expect("读取条目失败")
        .expect("生成的任务条目应存在");
    assert!(entry.tags.iter().any(|tag| tag == QUEST_ID));

    // Quest 锚点:L9_Quest 层,entity_id = quest_id,指向摘要条目
    let anchors = store
        .list_anchors_by_entity(QUEST_ID.into())
        .await
        .expect("查询 Quest 锚点失败");
    assert_eq!(anchors.len(), 1);
    assert_eq!(anchors[0].layer, Layer::L9_Quest);
    assert_eq!(anchors[0].crate_name, "repo-wiki");

    // Task 锚点:L7_Execution 层,entity_id = {quest_id}::{task_id},解析到任务条目
    let task_entity = format!("{QUEST_ID}::t-1");
    let task_anchors = store
        .list_anchors_by_entity(task_entity.clone())
        .await
        .expect("查询 Task 锚点失败");
    assert_eq!(task_anchors.len(), 1);
    assert_eq!(task_anchors[0].layer, Layer::L7_Execution);
    let resolved = store
        .resolve_anchor(task_anchors[0].anchor_id)
        .await
        .expect("Task 锚点必须可解析");
    assert_eq!(resolved.entry_id, task_entity);

    // `--anchors` CLI 查询路径仍可达
    let query = run_wiki(&db_path, &["--anchors", &task_entity, "--json"]);
    assert!(
        query.status.success(),
        "anchors 查询应成功: {}",
        String::from_utf8_lossy(&query.stderr)
    );
    let stdout = String::from_utf8_lossy(&query.stdout);
    assert!(stdout.contains(&task_entity));
    assert!(stdout.contains("L7_Execution"));
}

#[tokio::test]
async fn ingest_reports_real_write_counts() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    // 2 Completed + 1 Pending:Pending 任务不产条目、不产锚点(§3.6 过滤口径)
    let quest_path = write_quest_json(
        &tmp,
        &quest(
            QUEST_ID,
            vec![
                task("t-1", "第一条已完成任务", TaskStatus::Completed),
                task("t-2", "第二条已完成任务", TaskStatus::Completed),
                task("t-3", "未完成任务不沉淀", TaskStatus::Pending),
            ],
        ),
    );

    let output = run_wiki(
        &db_path,
        &["--ingest", quest_path.to_str().unwrap(), "--json"],
    );
    assert!(
        output.status.success(),
        "ingest 应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data = ingest_json(&output);
    assert_eq!(data["quest_id"].as_str().unwrap_or_default(), QUEST_ID);
    assert_eq!(
        data["entries_written"].as_u64().unwrap_or_default(),
        3,
        "1 摘要 + 2 Completed 任务条目"
    );
    assert_eq!(
        data["anchors_written"].as_u64().unwrap_or_default(),
        3,
        "1 Quest 锚点 + 2 Completed Task 锚点"
    );

    // 存储侧复核:条目与锚点一一落地,Pending 任务零存在
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    assert_eq!(store.count().await.expect("计数"), 3);
    assert_eq!(
        store
            .list_anchors_by_entity(format!("{QUEST_ID}::t-3"))
            .await
            .expect("查询 Pending 任务锚点")
            .len(),
        0,
        "非 Completed Task 不得建锚点"
    );
    for entity in [
        QUEST_ID.to_string(),
        format!("{QUEST_ID}::t-1"),
        format!("{QUEST_ID}::t-2"),
    ] {
        assert_eq!(
            store
                .list_anchors_by_entity(entity.clone())
                .await
                .expect("查询锚点")
                .len(),
            1,
            "每个实体恰一个锚点: {entity}"
        );
    }
}

#[tokio::test]
async fn repeat_ingest_is_idempotent() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let quest_path = write_quest_json(
        &tmp,
        &quest(
            QUEST_ID,
            vec![task("t-1", "幂等任务", TaskStatus::Completed)],
        ),
    );

    let first = run_wiki(
        &db_path,
        &["--ingest", quest_path.to_str().unwrap(), "--json"],
    );
    assert!(first.status.success());
    let data = ingest_json(&first);
    assert_eq!(data["entries_written"].as_u64().unwrap_or_default(), 2);
    assert_eq!(data["anchors_written"].as_u64().unwrap_or_default(), 2);

    // 第二次 ingest 同一 Quest:UPSERT 命中 + 锚点已存在 ⇒ 全零计数
    let second = run_wiki(
        &db_path,
        &["--ingest", quest_path.to_str().unwrap(), "--json"],
    );
    assert!(
        second.status.success(),
        "重复 ingest 应成功(幂等非错误): {}",
        String::from_utf8_lossy(&second.stderr)
    );
    let data = ingest_json(&second);
    assert_eq!(
        data["entries_written"].as_u64().unwrap_or_default(),
        0,
        "重复 ingest 不得重复计数条目"
    );
    assert_eq!(
        data["anchors_written"].as_u64().unwrap_or_default(),
        0,
        "重复 ingest 不得重复计数锚点"
    );

    // 存储状态不变:2 条目(摘要 + 任务)、每实体恰 1 锚点
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    assert_eq!(store.count().await.expect("计数"), 2);
    for entity in [QUEST_ID.to_string(), format!("{QUEST_ID}::t-1")] {
        assert_eq!(
            store
                .list_anchors_by_entity(entity.clone())
                .await
                .expect("查询锚点")
                .len(),
            1,
            "重复 ingest 不得重复建锚点: {entity}"
        );
    }
}

#[tokio::test]
async fn ingest_empty_quest_writes_summary_only() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let quest_path = write_quest_json(&tmp, &quest(QUEST_ID, vec![]));

    let output = run_wiki(
        &db_path,
        &["--ingest", quest_path.to_str().unwrap(), "--json"],
    );
    assert!(
        output.status.success(),
        "空 Quest ingest 应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data = ingest_json(&output);
    assert_eq!(
        data["entries_written"].as_u64().unwrap_or_default(),
        1,
        "空 Quest 只写 Quest 摘要条目"
    );
    assert_eq!(
        data["anchors_written"].as_u64().unwrap_or_default(),
        1,
        "空 Quest 只写 Quest 锚点"
    );

    // Quest 锚点解析到摘要条目(entry_id = quest_id)
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    assert_eq!(store.count().await.expect("计数"), 1);
    let anchors = store
        .list_anchors_by_entity(QUEST_ID.into())
        .await
        .expect("查询 Quest 锚点");
    assert_eq!(anchors.len(), 1);
    let resolved = store
        .resolve_anchor(anchors[0].anchor_id)
        .await
        .expect("Quest 锚点必须可解析");
    assert_eq!(resolved.entry_id, QUEST_ID);
}

#[tokio::test]
async fn ingest_failure_exits_nonzero_without_partial_counts() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let quest_path = write_quest_json(
        &tmp,
        &quest(
            QUEST_ID,
            vec![
                task("t-1", "正常任务", TaskStatus::Completed),
                task(
                    "t-2",
                    "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCASswggEnAgEAAoIBAQC7\n-----END PRIVATE KEY-----",
                    TaskStatus::Completed,
                ),
            ],
        ),
    );

    let output = run_wiki(
        &db_path,
        &["--ingest", quest_path.to_str().unwrap(), "--json"],
    );
    assert!(
        !output.status.success(),
        "敏感载荷注入后 ingest 必须非零退出,实际 stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Wiki 沉淀失败"),
        "stderr 必须归因沉淀失败: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("entries_written"),
        "失败时不得打印成功计数: {stdout}"
    );

    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    assert_eq!(
        store.count().await.expect("计数"),
        0,
        "失败必须零条目(与契约测试同一原子性语义)"
    );
}
