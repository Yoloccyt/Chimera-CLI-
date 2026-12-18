//! 检查点原子写、WAL 接线与并发保存契约测试。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use nexus_contracts::{Checkpoint, Quest, Task, TaskStatus, ThinkingMode};
use quest_engine::error::QuestError;
use quest_engine::wal::CheckpointWal;
use quest_engine::{CheckpointManager, CheckpointPolicy, QuestErrorKind, SatelliteState};
use sha2::{Digest, Sha256};
use tempfile::tempdir;

fn make_quest(id: &str, title: &str, task_count: usize) -> Quest {
    let tasks = (0..task_count)
        .map(|i| Task {
            task_id: format!("task-{i}"),
            description: format!("任务 {i}"),
            status: TaskStatus::Pending,
            dependencies: if i == 0 {
                vec![]
            } else {
                vec![format!("task-{}", i - 1)]
            },
        })
        .collect();
    Quest {
        quest_id: id.into(),
        title: title.into(),
        tasks,
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

fn policy(wal_enabled: bool) -> CheckpointPolicy {
    CheckpointPolicy {
        max_keep: 5,
        wal_enabled,
        fsync: true,
        max_checkpoint_bytes: 64 * 1024 * 1024,
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

#[tokio::test]
async fn save_with_policy_writes_atomic_files_and_wal() {
    let tmp = tempdir().unwrap();
    let cm = CheckpointManager::with_policy(tmp.path(), policy(true)).unwrap();
    let quest = make_quest("q-1", "atomic", 3);

    let cp = cm
        .save_with_satellite(
            Arc::new(quest),
            Some(&SatelliteState {
                tree: vec![1, 2, 3],
                map: vec![4, 5, 6],
            }),
        )
        .await
        .unwrap();

    assert!(tmp.path().join("checkpoint.wal").exists());
    let quest_dir = tmp.path().join("q-1");
    let mut names: Vec<String> = std::fs::read_dir(&quest_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert!(names.contains(&format!("{}.bin", cp.checkpoint_id)));
    assert!(names.contains(&format!("{}.sat", cp.checkpoint_id)));
    assert!(!names.iter().any(|n| n.ends_with(".tmp")));

    let loaded = cm.load("q-1", &cp.checkpoint_id).await.unwrap();
    assert_eq!(loaded.checkpoint_id, cp.checkpoint_id);
}

#[tokio::test]
async fn recover_pending_replays_uncommitted_wal_idempotently() {
    let tmp = tempdir().unwrap();
    let quest = make_quest("q-wal", "recover", 2);
    let serialized_state = rmp_serde::to_vec_named(&quest).unwrap();
    let hash = sha256_hex(&serialized_state);
    let cp = Checkpoint::new("q-wal", "cp-wal-1", hash, serialized_state);
    let payload = rmp_serde::to_vec_named(&cp).unwrap();
    let wal = CheckpointWal::new(tmp.path()).unwrap();
    wal.append("cp-wal-1", "q-wal", &payload).unwrap();

    let cm = CheckpointManager::with_policy(tmp.path(), policy(true)).unwrap();
    let recovered = cm.recover_pending().await.unwrap();
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0].replayed_from_wal);
    assert_eq!(recovered[0].checkpoint.checkpoint_id, "cp-wal-1");
    assert!(recovered[0].satellite.is_none());

    let latest = cm.load_latest("q-wal").await.unwrap().unwrap();
    assert_eq!(latest.checkpoint_id, "cp-wal-1");

    let second = cm.recover_pending().await.unwrap();
    assert!(second.is_empty(), "重复恢复必须幂等且不重复重放");
}

#[tokio::test]
async fn policy_derived_wal_limit_accepts_record_above_legacy_default() {
    let tmp = tempdir().unwrap();
    let mut p = policy(true);
    p.max_keep = 2;
    p.fsync = false;
    p.max_checkpoint_bytes = 20 * 1024 * 1024;
    let cm = CheckpointManager::with_policy(tmp.path(), p).unwrap();

    let mut quest = make_quest("q-wal-large", "large", 1);
    quest.tasks[0].description = "x".repeat(17 * 1024 * 1024);
    let cp = cm.save(Arc::new(quest)).await.unwrap();
    assert!(cp.checkpoint_id.starts_with("cp-"));

    let wal_len = std::fs::metadata(tmp.path().join("checkpoint.wal"))
        .unwrap()
        .len();
    assert!(
        wal_len > CheckpointWal::MAX_RECORD_BYTES as u64,
        "17MiB 检查点的 WAL 记录必须能超过旧 16MiB 常量，实际 {wal_len}"
    );
    assert!(
        cm.recover_pending().await.unwrap().is_empty(),
        "已提交大记录不应被重放"
    );
    assert!(cm.load_latest("q-wal-large").await.unwrap().is_some());
}

#[tokio::test]
async fn oversize_checkpoint_is_rejected_before_write() {
    let tmp = tempdir().unwrap();
    let mut p = policy(true);
    p.max_checkpoint_bytes = 64;
    let cm = CheckpointManager::with_policy(tmp.path(), p).unwrap();

    let err = cm
        .save(Arc::new(make_quest("q-big", "big", 10)))
        .await
        .unwrap_err();
    assert!(matches!(err, QuestError::CheckpointSaveFailed(_)));
    assert_eq!(err.kind(), QuestErrorKind::Persistence);
    assert!(!tmp.path().join("q-big").exists());
}

#[tokio::test]
async fn load_oversize_returns_checkpoint_load_failed() {
    let tmp = tempdir().unwrap();
    let big_policy = policy(false);
    let cm = CheckpointManager::with_policy(tmp.path(), big_policy).unwrap();
    let cp = cm
        .save(Arc::new(make_quest("q-load", "load", 2)))
        .await
        .unwrap();

    let mut small = policy(false);
    small.max_checkpoint_bytes = 64;
    let cm2 = CheckpointManager::with_policy(tmp.path(), small).unwrap();
    let err = cm2.load("q-load", &cp.checkpoint_id).await.unwrap_err();
    assert!(matches!(err, QuestError::CheckpointLoadFailed(_)));
    assert_eq!(err.kind(), QuestErrorKind::Persistence);
}

#[tokio::test]
async fn concurrent_same_quest_saves_leave_latest_complete_checkpoint() {
    let tmp = tempdir().unwrap();
    let cm = Arc::new(CheckpointManager::with_policy(tmp.path(), policy(true)).unwrap());

    let mut handles = Vec::new();
    for i in 0..4 {
        let cm = Arc::clone(&cm);
        handles.push(tokio::spawn(async move {
            cm.save(Arc::new(make_quest(
                "q-concurrent-save",
                &format!("title-{i}"),
                10,
            )))
            .await
            .unwrap()
        }));
    }
    let mut saved = Vec::new();
    for h in handles {
        saved.push(h.await.unwrap());
    }

    let expected = saved
        .iter()
        .max_by_key(|c| c.created_at)
        .unwrap()
        .checkpoint_id
        .clone();
    let latest = cm.load_latest("q-concurrent-save").await.unwrap().unwrap();
    assert_eq!(latest.checkpoint_id, expected);

    let dir = tmp.path().join("q-concurrent-save");
    assert!(!std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().ends_with(".tmp")));
}

#[tokio::test]
async fn legacy_constructor_keeps_wal_disabled() {
    let tmp = tempdir().unwrap();
    let cm = CheckpointManager::new(tmp.path().to_path_buf());
    cm.save(Arc::new(make_quest("q-legacy", "legacy", 1)))
        .await
        .unwrap();
    assert!(!tmp.path().join("checkpoint.wal").exists());
}
