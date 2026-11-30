//! 写线程命令与提交回执模型。

use nexus_contracts::{knowledge::IdempotencyKey, Quest};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::ingest::IngestSummary;
use crate::error::WikiError;
use crate::iscm::IscmAnchor;
use crate::types::WikiEntry;

/// 显式归档原因 — 仅描述本次操作意图，不改变 Historical 的存储语义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArchiveReason {
    /// 调用方显式归档。
    Explicit,
    /// 条目被后续条目取代。
    Superseded,
    /// 矛盾检测判定条目不再有效。
    Contradicted,
    /// 条目有效期结束。
    Expired,
    /// Current 条目写入或更新。
    Upsert,
}

/// 单次写入回执 — `changed=false` 表示幂等操作未改变存储状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteReceipt {
    /// 被写入的条目 ID。
    pub entry_id: String,
    /// 是否实际改变存储状态。
    pub changed: bool,
    /// 是否新建条目；更新已有条目时为 false。
    pub created: bool,
    /// 是否命中同一幂等键的历史回执；命中时不再次发布事件。
    pub replayed: bool,
    /// 本次操作原因。
    pub reason: ArchiveReason,
}

/// SQLite 已提交后的派生状态增量，只能由写线程按提交顺序应用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteEffect {
    /// HNSW 数据版本增量。
    pub epoch_delta: usize,
    /// 物理条目数增量（删除为负）。
    pub count_delta: i64,
    /// 需要发布的变更集指纹；删除与幂等重放不发布事件。
    pub wiki_hash: Option<String>,
}

/// 写函数返回值：只有事务成功提交后，调用方才能观察 effect。
pub(crate) struct WriteOutcome<T> {
    /// 返回给异步调用方的业务回执。
    pub receipt: T,
    /// 与本次提交绑定的派生状态增量。
    pub effect: WriteEffect,
}

/// 写入线程接收的操作；响应通道在提交效果应用后由写线程唤醒。
pub(super) enum WriteOp {
    /// 插入或替换 Wiki 条目；bool 表示是否真实新增。
    Insert(WikiEntry, String, oneshot::Sender<Result<bool, WikiError>>),
    /// 带幂等键的 Current UPSERT，条目与回执在同一事务提交。
    UpsertCurrent(
        WikiEntry,
        IdempotencyKey,
        String,
        oneshot::Sender<Result<WriteReceipt, WikiError>>,
    ),
    /// 删除条目并联动标记悬空锚点。
    Delete(String, oneshot::Sender<Result<bool, WikiError>>),
    /// 显式归档条目，保留物理行并返回写入回执。
    Archive(
        String,
        ArchiveReason,
        String,
        oneshot::Sender<Result<WriteReceipt, WikiError>>,
    ),
    /// 批量插入或替换 Wiki 条目；usize 表示真实新增数。
    InsertBatch(
        Vec<WikiEntry>,
        String,
        oneshot::Sender<Result<usize, WikiError>>,
    ),
    /// Quest 原子沉淀：条目、FTS、锚点与回执在同一事务提交。
    IngestQuest {
        /// 领域输入；写线程按配置维度生成摘要与 Completed Task 条目。
        quest: Quest,
        /// 与条目 ID 对齐的 Quest/Completed Task 锚点。
        anchors: Vec<IscmAnchor>,
        /// 提交后才送达的业务回执。
        respond: oneshot::Sender<Result<IngestSummary, WikiError>>,
    },
    /// 创建 ISCM 锚点。
    CreateAnchor {
        anchor: IscmAnchor,
        respond: oneshot::Sender<Result<(), WikiError>>,
    },
    /// 解析锚点并返回对应条目。
    ResolveAnchor(Uuid, oneshot::Sender<Result<WikiEntry, WikiError>>),
    /// 将锚点标记为悬空。
    MarkDangling(Uuid, oneshot::Sender<Result<(), WikiError>>),
    /// 带矛盾检测的插入，事务内标记旧条目并写入关系。
    InsertWithContradictionCheck {
        entry: WikiEntry,
        target_ids: Vec<String>,
        relations: Vec<crate::relation::EntryRelation>,
        wiki_hash: String,
        respond: oneshot::Sender<Result<bool, WikiError>>,
    },

    /// 真实写线程故障注入：等待测试释放后在命令处理路径上 panic。
    #[cfg(test)]
    Panic {
        started: std::sync::Arc<std::sync::atomic::AtomicBool>,
        release: std::sync::Arc<std::sync::atomic::AtomicBool>,
        respond: oneshot::Sender<Result<(), WikiError>>,
    },
    /// 真实提交后，在派生状态或事件应用阶段注入 panic。
    #[cfg(test)]
    PanicAfterCommit {
        entry: WikiEntry,
        wiki_hash: String,
        respond: oneshot::Sender<Result<bool, WikiError>>,
    },
}

impl WriteOp {
    /// 终态错误必须送达每个已接收命令；通道已关闭时由调用方记录取消。
    pub(super) fn send_error(self, error: WikiError) -> bool {
        macro_rules! send {
            ($respond:expr) => {
                $respond.send(Err(error)).is_ok()
            };
        }
        match self {
            Self::Insert(_, _, respond) => send!(respond),
            Self::UpsertCurrent(_, _, _, respond) => send!(respond),
            Self::Delete(_, respond) => send!(respond),
            Self::Archive(_, _, _, respond) => send!(respond),
            Self::InsertBatch(_, _, respond) => send!(respond),
            Self::IngestQuest { respond, .. } => send!(respond),
            Self::CreateAnchor { respond, .. } => send!(respond),
            Self::ResolveAnchor(_, respond) => send!(respond),
            Self::MarkDangling(_, respond) => send!(respond),
            Self::InsertWithContradictionCheck { respond, .. } => send!(respond),
            #[cfg(test)]
            Self::Panic { respond, .. } => send!(respond),
            #[cfg(test)]
            Self::PanicAfterCommit { respond, .. } => send!(respond),
        }
    }
}
