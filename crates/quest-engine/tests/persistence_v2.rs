//! W2 持久化 v2 红测：路径边界、单文件 envelope 与旧格式兼容。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use nexus_contracts::{Quest, Task, TaskStatus, ThinkingMode};
use quest_engine::CheckpointManager;
use tempfile::tempdir;

fn quest(quest_id: &str) -> Quest {
    Quest {
        quest_id: quest_id.to_string(),
        title: "persistence".into(),
        tasks: vec![Task {
            task_id: "task-0".into(),
            description: "persist".into(),
            status: TaskStatus::Pending,
            dependencies: vec![],
        }],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

#[tokio::test]
async fn invalid_quest_id_is_rejected_before_creating_directories() {
    let tmp = tempdir().unwrap();
    let manager = CheckpointManager::new(tmp.path().to_path_buf());
    let escaped_name = format!("escape-{}", std::process::id());
    let escaped_dir = tmp.path().parent().unwrap().join(&escaped_name);

    let result = manager
        .save(Arc::new(quest(&format!("../{escaped_name}"))))
        .await;

    assert!(result.is_err(), "包含路径分隔符/.. 的 quest_id 必须被拒绝");
    assert!(!escaped_dir.exists(), "拒绝前不得在根目录外创建目录");
}

#[tokio::test]
async fn save_writes_envelope_and_keeps_legacy_files_for_rollback() {
    let tmp = tempdir().unwrap();
    let manager = CheckpointManager::new(tmp.path().to_path_buf());

    let checkpoint = manager.save(Arc::new(quest("q-envelope"))).await.unwrap();
    let quest_dir = tmp.path().join("q-envelope");

    let cpk = quest_dir.join(format!("{}.cpk", checkpoint.checkpoint_id));
    let bin = quest_dir.join(format!("{}.bin", checkpoint.checkpoint_id));
    assert!(cpk.exists(), "新格式必须写出单文件 .cpk envelope");
    assert!(bin.exists(), "过渡期必须保留旧 .bin 以支持回滚");

    let loaded = manager
        .load_latest("q-envelope")
        .await
        .unwrap()
        .expect("应能读回最新检查点");
    assert_eq!(loaded.checkpoint_id, checkpoint.checkpoint_id);
}

#[tokio::test]
async fn corrupt_envelope_falls_back_to_legacy_bin() {
    let tmp = tempdir().unwrap();
    let manager = CheckpointManager::new(tmp.path().to_path_buf());
    let checkpoint = manager.save(Arc::new(quest("q-fallback"))).await.unwrap();
    let cpk = tmp
        .path()
        .join("q-fallback")
        .join(format!("{}.cpk", checkpoint.checkpoint_id));
    std::fs::write(&cpk, b"not-a-valid-envelope").unwrap();

    let loaded = manager
        .load_latest("q-fallback")
        .await
        .unwrap()
        .expect("新格式损坏应回退旧 .bin");
    assert_eq!(loaded.checkpoint_id, checkpoint.checkpoint_id);
}
