//! W2 进程级崩溃测试：保存进程被强杀后，最新有效检查点仍可加载。

#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use quest_engine::CheckpointManager;
use tempfile::tempdir;

#[tokio::test]
async fn killed_writer_leaves_loadable_checkpoint() {
    let tmp = tempdir().unwrap();
    let marker = tmp.path().join("ready.marker");
    let checkpoint_dir = tmp.path().join("checkpoints");
    let mut child = Command::new(env!("CARGO_BIN_EXE_checkpoint_crash_helper"))
        .arg(&checkpoint_dir)
        .arg(&marker)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn crash helper");

    let deadline = Instant::now() + Duration::from_secs(5);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "helper 未在超时前写出首个检查点");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // 在 helper 继续写入期间直接强杀进程，模拟崩溃。
    child.kill().expect("kill crash helper");
    let _ = child.wait();

    let manager = CheckpointManager::new(checkpoint_dir);
    let loaded = manager
        .load_latest("q-process-crash")
        .await
        .expect("崩溃后加载不得报错")
        .expect("强杀前已至少落盘一个有效检查点");
    assert_eq!(loaded.quest_id, "q-process-crash");
    assert!(manager.verify_integrity(&loaded).is_ok());
}
