//! 检查点写前日志(WAL)— 外环持久状态强一致(P2-W7.2.4, §9.1)
//!
//! 对应架构层:L9 Quest(quest-engine 持久化深化)
//! 对应设计源:spec.md L255 "外环持久状态强一致（Checkpoint/Quest 走 WAL + MessagePack）"
//!             ADR-004(MessagePack 序列化协议,不变)
//!
//! # 核心职责
//! 在 Checkpoint 写入磁盘**前**,先将完整数据追加到 WAL 日志文件。
//! 崩溃后启动时通过 `recover()` 扫描未提交条目并重放,保证持久状态强一致。
//!
//! # WAL 协议
//! 1. **append**(写前):序列化 Checkpoint 为 MessagePack,追加到 WAL,fsync
//! 2. **写数据文件**:写 `<quest_id>/<checkpoint_id>.bin`,fsync
//! 3. **commit**:追加 commit 记录到 WAL,fsync
//!
//! 崩溃恢复:
//! - 崩溃在步骤 1 后/2 前:WAL 有未提交条目,`recover()` 返回它,重放写文件
//! - 崩溃在步骤 2 后/3 前:数据文件已写完,WAL 仍有未提交条目,重放幂等(覆盖同数据)
//! - 崩溃在步骤 3 后:WAL 有 commit 记录,`recover()` 不返回它(已完成)
//!
//! # 文件格式
//! 长度前缀 + MessagePack 记录(二进制安全,容错):
//! ```text
//! [u32 LE 长度][MessagePack 字节][u32 LE 长度][MessagePack 字节]...
//! ```
//! 记录长度读取后先与 `MAX_RECORD_BYTES` 比较再分配；损坏尾部在备份后截断，
//! 首条记录损坏会先归档再拒绝静默丢数据。
//!
//! # 设计原则
//! - **追加写**:append-only,不修改已有记录,崩溃不破坏历史
//! - **进程内串行**:`Mutex<()>` 串行化同一 WAL 句柄上的读改写/追加操作
//! - **fsync 保证**:每次 append/commit 后 `sync_all()`,确保落盘
//! - **幂等重放**:重放同一 Checkpoint 多次结果相同(覆盖写)
//! - **MessagePack**(ADR-004):WAL 条目用 rmp-serde 序列化,与检查点格式一致

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::QuestError;

/// 单条 WAL 记录默认最大字节数（直接使用 `CheckpointWal::new` 时的上限）。
const MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;

/// WAL 日志条目 — 一条完整的写前日志记录
///
/// 每条记录包含完整的 Checkpoint 负载(MessagePack 序列化后的字节),
/// 崩溃后可通过 `recover()` 重放,无需访问原始 Quest 数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WalEntry {
    /// 条目 ID(与 checkpoint_id 一同,便于匹配 commit 记录)
    pub entry_id: String,
    /// 所属 Quest ID(用于构造恢复时的文件路径)
    pub quest_id: String,
    /// MessagePack 序列化的 Checkpoint 完整字节(含 serialized_state + hash + metadata)
    pub payload: Vec<u8>,
    /// 追加时间戳(审计与排序)
    pub timestamp: chrono::DateTime<Utc>,
    /// 是否已提交(false=append 阶段,true=commit 阶段)
    pub committed: bool,
    /// 可选卫星态载荷（与主检查点同 checkpoint_id 配对；旧记录缺省为 None）
    #[serde(default)]
    pub satellite_payload: Option<Vec<u8>>,
}

/// 检查点写前日志管理器 — 追加式 WAL,崩溃后可恢复
///
/// # 文件布局
/// - WAL 文件:`<checkpoint_dir>/checkpoint.wal`(全局单文件,所有 Quest 共享)
/// - 数据文件:`<checkpoint_dir>/<quest_id>/<checkpoint_id>.bin`(由 CheckpointManager 写入)
///
/// # 线程安全
/// `CheckpointWal` 使用进程内 `Mutex<()>` 串行化 append/commit/recover/compact，
/// 避免并发追加交错；每次操作按需打开文件，不在句柄上持有跨操作状态。
/// 跨进程互斥需由上层确保单写者（CheckpointManager 的同 Quest 锁负责进程内串行）。
pub struct CheckpointWal {
    /// WAL 文件路径
    wal_path: PathBuf,
    /// 单条记录允许的最大编码字节数（由构造方注入，<= u32::MAX）
    max_record_bytes: usize,
    /// 串行化 WAL 文件级读改写（进程内）
    lock: Mutex<()>,
}

impl CheckpointWal {
    /// `new` 默认单条记录最大编码字节数
    pub const MAX_RECORD_BYTES: usize = MAX_RECORD_BYTES;

    /// 创建 WAL 管理器(不立即创建文件,首次 append 时创建)
    ///
    /// WAL 文件路径为 `<checkpoint_dir>/checkpoint.wal`。
    pub fn new(checkpoint_dir: impl AsRef<Path>) -> Result<Self, QuestError> {
        Self::with_max_record_bytes(checkpoint_dir, MAX_RECORD_BYTES)
    }

    /// 创建带显式记录上限的 WAL 管理器。
    ///
    /// `max_record_bytes` 会被钳制到 `[1, u32::MAX]`，保证长度前缀不会溢出。
    pub fn with_max_record_bytes(
        checkpoint_dir: impl AsRef<Path>,
        max_record_bytes: usize,
    ) -> Result<Self, QuestError> {
        let dir = checkpoint_dir.as_ref();
        // 确保目录存在(与 CheckpointManager.save_blocking 一致)
        fs::create_dir_all(dir)
            .map_err(|e| QuestError::WalError(format!("mkdir {}: {e}", dir.display())))?;
        let wal_path = dir.join("checkpoint.wal");
        let max_record_bytes = max_record_bytes.clamp(1, u32::MAX as usize);
        Ok(Self {
            wal_path,
            max_record_bytes,
            lock: Mutex::new(()),
        })
    }

    /// 当前单条记录上限（诊断/测试）
    #[must_use]
    pub fn max_record_bytes(&self) -> usize {
        self.max_record_bytes
    }

    /// 追加 WAL 条目(write-ahead)— 在写检查点文件**之前**调用
    ///
    /// 序列化 `WalEntry`(committed=false)为 MessagePack,以长度前缀格式
    /// 追加到 WAL 文件,然后 `fsync` 确保落盘。
    pub fn append(&self, entry_id: &str, quest_id: &str, payload: &[u8]) -> Result<(), QuestError> {
        self.append_with_satellite(entry_id, quest_id, payload, None)
    }

    /// 追加含卫星态载荷的 WAL 条目（CheckpointManager 使用）。
    pub(crate) fn append_with_satellite(
        &self,
        entry_id: &str,
        quest_id: &str,
        payload: &[u8],
        satellite_payload: Option<&[u8]>,
    ) -> Result<(), QuestError> {
        let entry = WalEntry {
            entry_id: entry_id.to_string(),
            quest_id: quest_id.to_string(),
            payload: payload.to_vec(),
            timestamp: Utc::now(),
            committed: false,
            satellite_payload: satellite_payload.map(<[u8]>::to_vec),
        };
        self.append_entry(&entry)
    }

    /// 标记条目已提交 — 在检查点文件成功写入**之后**调用
    ///
    /// 追加一条 `committed=true` 的 WAL 记录,后续 `recover()` 会跳过此条目。
    pub fn commit(&self, entry_id: &str, quest_id: &str) -> Result<(), QuestError> {
        let entry = WalEntry {
            entry_id: entry_id.to_string(),
            quest_id: quest_id.to_string(),
            payload: Vec::new(), // commit 记录不含 payload(已写入数据文件)
            timestamp: Utc::now(),
            committed: true,
            satellite_payload: None,
        };
        self.append_entry(&entry)
    }

    /// 内部:追加一条 WAL 记录(append 与 commit 共用)
    fn append_entry(&self, entry: &WalEntry) -> Result<(), QuestError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        // WHY to_vec_named:WAL 是长生命周期持久 envelope(ADR-213 R8.1 Class A),
        // 具名 map 对字段追加/重排免疫,且旧读端容忍新 key;磁盘上既有的
        // array 形态记录仍可被 from_slice 读回(derived Deserialize 双形态)。
        let bytes = rmp_serde::to_vec_named(entry)
            .map_err(|e| QuestError::WalError(format!("msgpack encode wal entry: {e}")))?;
        if bytes.len() > self.max_record_bytes {
            return Err(QuestError::WalRecordTooLarge {
                size: bytes.len(),
                max: self.max_record_bytes,
            });
        }

        // 以追加模式打开,写长度前缀 + 字节
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.wal_path)
            .map_err(|e| {
                QuestError::WalError(format!("open wal {}: {e}", self.wal_path.display()))
            })?;

        // 写长度前缀(u32 LE)+ 消息体
        let len = bytes.len() as u32;
        file.write_all(&len.to_le_bytes())
            .map_err(|e| QuestError::WalError(format!("write len: {e}")))?;
        file.write_all(&bytes)
            .map_err(|e| QuestError::WalError(format!("write payload: {e}")))?;
        // fsync 确保落盘(WAL 的核心保证)
        file.sync_all()
            .map_err(|e| QuestError::WalError(format!("fsync wal: {e}")))?;
        Ok(())
    }

    /// 恢复未提交的条目 — 崩溃后启动时调用
    ///
    /// 扫描 WAL 文件,返回所有"有 append 记录但无匹配 commit 记录"的条目。
    /// 调用方应对这些条目重放(写检查点文件)以恢复强一致状态。
    ///
    /// # 容错
    /// - 长度前缀超过 `MAX_RECORD_BYTES`：返回 `WalRecordTooLarge`，不分配 claimed 长度；
    /// - 尾部损坏：备份原文件后截断到最后有效记录，并返回已解析条目；
    /// - 首条记录损坏：备份原文件、清空 WAL 并返回错误，避免静默丢数据。
    pub fn recover(&self) -> Result<Vec<WalEntry>, QuestError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if !self.wal_path.exists() {
            return Ok(Vec::new());
        }

        let scan = scan_wal_file(&self.wal_path, self.max_record_bytes)?;
        let file_len = self
            .wal_path
            .metadata()
            .map_err(|e| QuestError::WalError(format!("wal metadata: {e}")))?
            .len();

        if scan.corruption || file_len > scan.valid_bytes {
            let backup = self.backup_corrupt_wal()?;
            if scan.valid_bytes == 0 {
                self.truncate_to(0)?;
                return Err(QuestError::WalError(format!(
                    "WAL 首条记录损坏，已备份到 {} 并清空 WAL",
                    backup.display()
                )));
            }
            self.truncate_to(scan.valid_bytes)?;
            tracing::warn!(
                wal_path = %self.wal_path.display(),
                truncated_to = scan.valid_bytes,
                original = file_len,
                backup = %backup.display(),
                "WAL 尾部损坏，已备份并截断到最后有效记录"
            );
        }

        // 过滤:返回未提交且有 append 记录但无 commit 的条目
        let committed_ids: HashSet<String> = scan
            .entries
            .iter()
            .filter(|e| e.committed)
            .map(|e| e.entry_id.clone())
            .collect();
        Ok(scan
            .entries
            .into_iter()
            .filter(|e| !e.committed && !committed_ids.contains(e.entry_id.as_str()))
            .collect())
    }

    /// 压缩 WAL：保留全部未提交条目与最近 `keep_committed` 个已提交条目。
    ///
    /// 通过临时文件 + rename 原子替换；不会在存在损坏尾部时继续压缩。
    pub fn compact(&self, keep_committed: usize) -> Result<(), QuestError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if !self.wal_path.exists() {
            return Ok(());
        }
        let scan = scan_wal_file(&self.wal_path, self.max_record_bytes)?;
        if scan.corruption {
            return Err(QuestError::WalError(
                "WAL 存在损坏尾部，拒绝 compact；请先 recover()".to_string(),
            ));
        }

        let committed_ids: HashSet<String> = scan
            .entries
            .iter()
            .filter(|e| e.committed)
            .map(|e| e.entry_id.clone())
            .collect();
        let uncommitted: Vec<&WalEntry> = scan
            .entries
            .iter()
            .filter(|e| !e.committed && !committed_ids.contains(e.entry_id.as_str()))
            .collect();
        let committed_appends: Vec<&WalEntry> = scan
            .entries
            .iter()
            .filter(|e| !e.committed && committed_ids.contains(e.entry_id.as_str()))
            .collect();
        let keep_start = committed_appends.len().saturating_sub(keep_committed);
        let kept_committed = &committed_appends[keep_start..];

        let tmp_path = self.wal_path.with_extension("wal.tmp");
        let result = (|| -> Result<(), QuestError> {
            let file = File::create(&tmp_path).map_err(|e| {
                QuestError::WalError(format!("create compact wal {}: {e}", tmp_path.display()))
            })?;
            let mut writer = BufWriter::new(file);
            for entry in uncommitted.iter().chain(kept_committed.iter()) {
                write_wal_record_to(&mut writer, entry, self.max_record_bytes)?;
                if entry.committed {
                    continue;
                }
                let is_committed = committed_ids.contains(entry.entry_id.as_str());
                if is_committed {
                    let commit_marker = WalEntry {
                        entry_id: entry.entry_id.clone(),
                        quest_id: entry.quest_id.clone(),
                        payload: Vec::new(),
                        timestamp: entry.timestamp,
                        committed: true,
                        satellite_payload: None,
                    };
                    write_wal_record_to(&mut writer, &commit_marker, self.max_record_bytes)?;
                }
            }
            writer
                .flush()
                .map_err(|e| QuestError::WalError(format!("flush compact wal: {e}")))?;
            writer
                .get_ref()
                .sync_all()
                .map_err(|e| QuestError::WalError(format!("fsync compact wal: {e}")))?;
            drop(writer);
            fs::rename(&tmp_path, &self.wal_path).map_err(|e| {
                QuestError::WalError(format!(
                    "replace wal {} with compacted: {e}",
                    self.wal_path.display()
                ))
            })?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        result
    }

    /// 清空 WAL(所有条目已提交后调用)— 压缩空间
    ///
    /// WHY:append-only WAL 会持续增长,定期 `clear()` 回收空间。
    /// 仅在确认所有条目已 commit 后调用(否则丢失未提交数据)。
    pub fn clear(&self) -> Result<(), QuestError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if !self.wal_path.exists() {
            return Ok(());
        }
        self.truncate_to(0)
    }

    /// WAL 文件路径(诊断与测试)
    pub fn path(&self) -> &Path {
        &self.wal_path
    }

    fn truncate_to(&self, len: u64) -> Result<(), QuestError> {
        let f = OpenOptions::new()
            .write(true)
            .open(&self.wal_path)
            .map_err(|e| QuestError::WalError(format!("open wal for truncate: {e}")))?;
        f.set_len(len)
            .map_err(|e| QuestError::WalError(format!("truncate wal: {e}")))?;
        f.sync_all()
            .map_err(|e| QuestError::WalError(format!("fsync truncated wal: {e}")))?;
        Ok(())
    }

    fn backup_corrupt_wal(&self) -> Result<PathBuf, QuestError> {
        let backup = self
            .wal_path
            .with_file_name(format!("checkpoint.wal.corrupt-{}", Uuid::now_v7()));
        fs::copy(&self.wal_path, &backup)
            .map_err(|e| QuestError::WalError(format!("backup corrupt wal: {e}")))?;
        Ok(backup)
    }
}

struct WalScan {
    entries: Vec<WalEntry>,
    valid_bytes: u64,
    corruption: bool,
}

fn scan_wal_file(path: &Path, max_record_bytes: usize) -> Result<WalScan, QuestError> {
    let file =
        File::open(path).map_err(|e| QuestError::WalError(format!("open wal for recover: {e}")))?;
    let file_len = file
        .metadata()
        .map_err(|e| QuestError::WalError(format!("wal metadata: {e}")))?
        .len();
    let mut reader = BufReader::new(file);
    let mut entries = Vec::new();
    let mut valid_bytes: u64 = 0;

    loop {
        let mut len_buf = [0u8; 4];
        match reader.read_exact(&mut len_buf) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(QuestError::WalError(format!("read wal: {e}"))),
        }
        let len = u32::from_le_bytes(len_buf) as usize;
        if len > max_record_bytes {
            return Err(QuestError::WalRecordTooLarge {
                size: len,
                max: max_record_bytes,
            });
        }
        let mut payload = vec![0u8; len];
        if reader.read_exact(&mut payload).is_err() {
            break;
        }
        match rmp_serde::from_slice::<WalEntry>(&payload) {
            Ok(entry) => {
                entries.push(entry);
                valid_bytes = valid_bytes.saturating_add(4 + len as u64);
            }
            Err(_) => break,
        }
    }

    Ok(WalScan {
        entries,
        valid_bytes,
        corruption: valid_bytes < file_len,
    })
}

fn write_wal_record_to<W: Write>(
    writer: &mut W,
    entry: &WalEntry,
    max_record_bytes: usize,
) -> Result<(), QuestError> {
    let bytes = rmp_serde::to_vec_named(entry)
        .map_err(|e| QuestError::WalError(format!("msgpack encode wal entry: {e}")))?;
    if bytes.len() > max_record_bytes {
        return Err(QuestError::WalRecordTooLarge {
            size: bytes.len(),
            max: max_record_bytes,
        });
    }
    writer
        .write_all(&(bytes.len() as u32).to_le_bytes())
        .map_err(|e| QuestError::WalError(format!("write len: {e}")))?;
    writer
        .write_all(&bytes)
        .map_err(|e| QuestError::WalError(format!("write payload: {e}")))?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// 构造测试用 payload(模拟 MessagePack 序列化的 Checkpoint 字节)
    fn make_payload(id: &str) -> Vec<u8> {
        format!("checkpoint-payload-{id}").into_bytes()
    }

    #[test]
    fn test_append_and_recover_uncommitted() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();

        wal.append("cp-1", "q-1", &make_payload("1"))
            .expect("append 失败");

        let recovered = wal.recover().expect("recover 失败");
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].entry_id, "cp-1");
        assert_eq!(recovered[0].quest_id, "q-1");
        assert_eq!(recovered[0].payload, make_payload("1"));
        assert!(!recovered[0].committed);
    }

    #[test]
    fn test_commit_excludes_from_recovery() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();

        wal.append("cp-1", "q-1", &make_payload("1")).unwrap();
        wal.commit("cp-1", "q-1").unwrap();

        let recovered = wal.recover().expect("recover 失败");
        assert!(recovered.is_empty(), "已提交条目不应出现在恢复列表");
    }

    #[test]
    fn test_multiple_entries_mixed_committed() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();

        wal.append("cp-1", "q-1", &make_payload("1")).unwrap();
        wal.commit("cp-1", "q-1").unwrap();

        wal.append("cp-2", "q-1", &make_payload("2")).unwrap();
        wal.commit("cp-2", "q-1").unwrap();

        wal.append("cp-3", "q-1", &make_payload("3")).unwrap();

        let recovered = wal.recover().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].entry_id, "cp-3");
    }

    #[test]
    fn test_recover_empty_wal() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();
        let recovered = wal.recover().unwrap();
        assert!(recovered.is_empty());
    }

    #[test]
    fn test_clear_empties_wal() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();

        wal.append("cp-1", "q-1", &make_payload("1")).unwrap();
        wal.commit("cp-1", "q-1").unwrap();

        wal.clear().unwrap();
        let recovered = wal.recover().unwrap();
        assert!(recovered.is_empty(), "clear 后应无记录");

        let size = wal.path().metadata().unwrap().len();
        assert_eq!(size, 0);
    }

    #[test]
    fn test_clear_when_no_file() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();
        assert!(wal.clear().is_ok());
    }

    #[test]
    fn test_truncated_tail_recovery() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();

        wal.append("cp-1", "q-1", &make_payload("1")).unwrap();

        let mut file = OpenOptions::new().append(true).open(wal.path()).unwrap();
        file.write_all(&1000u32.to_le_bytes()).unwrap();
        file.sync_all().unwrap();

        let recovered = wal.recover().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].entry_id, "cp-1");

        let size = wal.path().metadata().unwrap().len();
        assert!(size > 0, "截断后文件应保留有效记录");
    }

    #[test]
    fn test_multiple_quests_isolated() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();

        wal.append("cp-a", "q-1", &make_payload("a")).unwrap();
        wal.append("cp-b", "q-2", &make_payload("b")).unwrap();
        wal.commit("cp-a", "q-1").unwrap();

        let recovered = wal.recover().unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].entry_id, "cp-b");
        assert_eq!(recovered[0].quest_id, "q-2");
    }

    #[test]
    fn test_replay_idempotent() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::new(tmp.path()).unwrap();

        wal.append("cp-1", "q-1", &make_payload("v1")).unwrap();
        wal.append("cp-1", "q-1", &make_payload("v2")).unwrap();

        let recovered = wal.recover().unwrap();
        assert_eq!(recovered.len(), 2);
    }

    #[test]
    fn test_wal_entry_serde_roundtrip() {
        let entry = WalEntry {
            entry_id: "cp-test".into(),
            quest_id: "q-test".into(),
            payload: vec![1, 2, 3, 4, 5],
            timestamp: Utc::now(),
            committed: false,
            satellite_payload: Some(vec![9, 8, 7]),
        };
        let bytes = rmp_serde::to_vec_named(&entry).unwrap();
        let de: WalEntry = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(de.entry_id, entry.entry_id);
        assert_eq!(de.quest_id, entry.quest_id);
        assert_eq!(de.payload, entry.payload);
        assert_eq!(de.committed, entry.committed);
        assert_eq!(de.satellite_payload, entry.satellite_payload);
    }

    #[test]
    fn test_custom_record_limit_is_enforced_and_clamped() {
        let tmp = tempdir().unwrap();
        let wal = CheckpointWal::with_max_record_bytes(tmp.path(), 64).unwrap();
        assert_eq!(wal.max_record_bytes(), 64);
        let err = wal.append("cp-big", "q-1", &vec![0u8; 256]).unwrap_err();
        assert!(matches!(err, QuestError::WalRecordTooLarge { max: 64, .. }));

        let clamped = CheckpointWal::with_max_record_bytes(tmp.path(), usize::MAX).unwrap();
        assert_eq!(clamped.max_record_bytes(), u32::MAX as usize);
        let minimum = CheckpointWal::with_max_record_bytes(tmp.path(), 0).unwrap();
        assert_eq!(minimum.max_record_bytes(), 1);
    }
}
