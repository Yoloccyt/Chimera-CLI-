//! WAL 恢复契约测试：有界读取、损坏归档/截断、并发追加与压缩。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Arc;

use quest_engine::error::QuestError;
use quest_engine::wal::CheckpointWal;
use tempfile::tempdir;

#[test]
fn oversized_length_is_rejected_without_allocation() {
    let tmp = tempdir().unwrap();
    let wal = CheckpointWal::new(tmp.path()).unwrap();
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(wal.path())
        .unwrap();
    let len = (CheckpointWal::MAX_RECORD_BYTES + 1) as u32;
    file.write_all(&len.to_le_bytes()).unwrap();
    file.sync_all().unwrap();

    let err = wal.recover().unwrap_err();
    assert!(matches!(err, QuestError::WalRecordTooLarge { size, max } if size > max));
}

#[test]
fn corrupt_first_record_is_backed_up_and_wal_is_reset() {
    let tmp = tempdir().unwrap();
    let wal = CheckpointWal::new(tmp.path()).unwrap();
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(wal.path())
        .unwrap();
    file.write_all(&1000u32.to_le_bytes()).unwrap();
    file.write_all(b"short").unwrap();
    file.sync_all().unwrap();

    let err = wal.recover().unwrap_err();
    assert!(matches!(err, QuestError::WalError(_)));
    assert_eq!(wal.path().metadata().unwrap().len(), 0);

    let has_backup = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("checkpoint.wal.corrupt-")
        });
    assert!(has_backup, "损坏的首条记录必须保留备份文件");
}

#[test]
fn corrupt_tail_is_truncated_after_backup() {
    let tmp = tempdir().unwrap();
    let wal = CheckpointWal::new(tmp.path()).unwrap();
    wal.append("cp-1", "q-1", b"payload-1").unwrap();
    let valid_len = wal.path().metadata().unwrap().len();

    let mut file = OpenOptions::new().append(true).open(wal.path()).unwrap();
    file.write_all(&4096u32.to_le_bytes()).unwrap();
    file.write_all(b"partial").unwrap();
    file.sync_all().unwrap();
    assert!(wal.path().metadata().unwrap().len() > valid_len);

    let recovered = wal.recover().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].entry_id, "cp-1");
    assert_eq!(wal.path().metadata().unwrap().len(), valid_len);
}

#[test]
fn concurrent_appends_do_not_interleave_or_corrupt() {
    let tmp = tempdir().unwrap();
    let wal = Arc::new(CheckpointWal::new(tmp.path()).unwrap());
    let mut handles = Vec::new();
    for t in 0..4 {
        let wal = Arc::clone(&wal);
        handles.push(std::thread::spawn(move || {
            for i in 0..10 {
                wal.append(&format!("cp-{t}-{i}"), "q-concurrent", b"payload")
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let recovered = wal.recover().unwrap();
    assert_eq!(recovered.len(), 40);
    for entry in recovered {
        assert_eq!(entry.payload, b"payload");
    }
}

#[test]
fn compact_retains_uncommitted_and_recent_committed_only() {
    let tmp = tempdir().unwrap();
    let wal = CheckpointWal::new(tmp.path()).unwrap();
    wal.append("cp-1", "q-1", b"old-1").unwrap();
    wal.commit("cp-1", "q-1").unwrap();
    wal.append("cp-2", "q-1", b"old-2").unwrap();
    wal.commit("cp-2", "q-1").unwrap();
    wal.append("cp-3", "q-1", b"pending").unwrap();

    let before = wal.path().metadata().unwrap().len();
    wal.compact(1).unwrap();
    let after = wal.path().metadata().unwrap().len();
    assert!(after < before, "compact 后 WAL 应缩小");

    let recovered = wal.recover().unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].entry_id, "cp-3");
    assert_eq!(recovered[0].payload, b"pending");

    wal.append("cp-4", "q-1", b"new-pending").unwrap();
    let recovered = wal.recover().unwrap();
    let ids: Vec<&str> = recovered.iter().map(|e| e.entry_id.as_str()).collect();
    assert_eq!(ids, vec!["cp-3", "cp-4"]);
}
