//! Wiki ingest 锚点契约测试 — 锚点必须解析到对应条目；ingest 失败必须零残留
//!
//! 目标语义（L5 重构计划 Task 3 的失败边界）：
//! 1. `chimera wiki --ingest` 建立的每个 ISCM 锚点，经 `resolve_anchor` 必须
//!    命中对应 Wiki 条目（不得懒标记悬空）；
//! 2. ingest 中途任一写失败，必须零条目、零锚点（原子沉淀，不得半提交）。
//!
//! # 当前缺口（红灯依据）
//! ① `WikiGenerator` 生成条目的 entry_id = `{quest_id}::{task_id}`，而 ingest
//!   以 entity_id = `quest_id` / `task_id` 建立锚点；`resolve_anchor` 按
//!   entry_id 精确查找 ⇒ 必然 miss 并懒标记悬空（AnchorDangling）。
//! ② ingest 先逐条写 entries、再逐条写 anchors，两段之间无事务边界；中途
//!   失败会留下已写条目（本测试以敏感载荷触发第二条目的写拒绝）。

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use nexus_contracts::task::TaskStatus;
use nexus_contracts::{Quest, Task, ThinkingMode};
use repo_wiki::WikiStore;

const QUEST_ID: &str = "quest-anchor-contract";
const TASK_ID: &str = "task-anchor-contract";
const TASK2_ID: &str = "task-anchor-contract-2";

fn quest(tasks: Vec<Task>) -> Quest {
    Quest {
        quest_id: QUEST_ID.into(),
        title: "锚点契约".into(),
        tasks,
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

fn task(task_id: &str, description: &str) -> Task {
    Task {
        task_id: task_id.into(),
        description: description.into(),
        status: TaskStatus::Completed,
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

#[tokio::test]
async fn every_ingest_anchor_resolves_to_its_entry() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let quest_path = write_quest_json(
        &tmp,
        &quest(vec![task(TASK_ID, "完成锚点契约任务并沉淀可解析条目")]),
    );

    let ingest = run_wiki(&db_path, &["--ingest", quest_path.to_str().unwrap(), "--json"]);
    assert!(
        ingest.status.success(),
        "ingest 应成功: {}",
        String::from_utf8_lossy(&ingest.stderr)
    );

    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    let expected_entry_id = format!("{QUEST_ID}::{TASK_ID}");

    // Quest 锚点 → 必须命中任务条目（不得懒标记悬空）。
    let quest_anchors = store
        .list_anchors_by_entity(QUEST_ID.into())
        .await
        .expect("查询 Quest 锚点失败");
    assert_eq!(quest_anchors.len(), 1, "ingest 应建立恰好一个 Quest 锚点");
    let resolved = store
        .resolve_anchor(quest_anchors[0].anchor_id)
        .await
        .expect("Quest 锚点必须解析到对应条目（不得懒标记悬空）");
    assert_eq!(resolved.entry_id, expected_entry_id);

    // Task 锚点 → 同一任务条目。
    let task_anchors = store
        .list_anchors_by_entity(TASK_ID.into())
        .await
        .expect("查询 Task 锚点失败");
    assert_eq!(task_anchors.len(), 1, "ingest 应建立恰好一个 Task 锚点");
    let resolved = store
        .resolve_anchor(task_anchors[0].anchor_id)
        .await
        .expect("Task 锚点必须解析到对应条目（不得懒标记悬空）");
    assert_eq!(resolved.entry_id, expected_entry_id);

    // 解析是命中而非悬空：成功后锚点不得被误标 dangling。
    for entity in [QUEST_ID, TASK_ID] {
        let anchors = store
            .list_anchors_by_entity(entity.into())
            .await
            .expect("回读锚点失败");
        assert!(
            anchors.iter().all(|anchor| !anchor.is_dangling),
            "成功解析的锚点不得被标记悬空: {entity}"
        );
    }
}

#[tokio::test]
async fn mid_ingest_write_failure_leaves_zero_entries_and_zero_anchors() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    // 第二条目注入私钥 PEM 载荷：默认 ScanPolicy 对 PrivateKeyPem = Block，
    // insert_with_contradiction_check 在调用方侧拒绝写入（确定性失败注入）。
    let quest_path = write_quest_json(
        &tmp,
        &quest(vec![
            task(TASK_ID, "第一条目正常沉淀"),
            task(
                TASK2_ID,
                "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCASswggEnAgEAAoIBAQC7\n-----END PRIVATE KEY-----",
            ),
        ]),
    );

    let ingest = run_wiki(&db_path, &["--ingest", quest_path.to_str().unwrap(), "--json"]);
    assert!(
        !ingest.status.success(),
        "注入敏感载荷后 ingest 必须失败，实际 stdout: {}",
        String::from_utf8_lossy(&ingest.stdout)
    );
    let stderr = String::from_utf8_lossy(&ingest.stderr);
    assert!(
        stderr.contains("Wiki 沉淀失败"),
        "失败必须归因于条目写拒绝: {stderr}"
    );

    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    // 期望语义：原子沉淀 ⇒ 中途失败零条目。当前实现：第一条目已落库（1 条半提交）⇒ 红。
    assert_eq!(
        store.count().await.expect("统计条目失败"),
        0,
        "ingest 中途失败必须零条目（不得半提交）"
    );
    for entity in [QUEST_ID, TASK_ID, TASK2_ID] {
        let anchors = store
            .list_anchors_by_entity(entity.into())
            .await
            .expect("查询锚点失败");
        assert!(
            anchors.is_empty(),
            "ingest 中途失败必须零锚点（不得半提交）: {entity}"
        );
    }
}
