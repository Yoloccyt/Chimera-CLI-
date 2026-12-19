//! 写通道数据模型 — `WriteOp` / `WriteEffect` / `WriteOutcome`
//!
//! 对应架构层:L5 Knowledge(L5 重构计划 Task 1;ADR-349 DEC-L5-09 决策 4)
//!
//! WHY 独立子模块:写命令、提交后派生效应与回执三元组是「提交边界同一性」
//! 契约的载体。从 `store.rs` 平铺代码中切出,使「调用方门面」与「写线程内核」
//! 的边界显式化——门面只负责校验、取指纹、入队、await 回执;
//! 派生状态的生死全部收敛到写线程的提交后路径(见 `writer.rs`)。

use nexus_contracts::knowledge::IdempotencyKey;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::error::WikiError;
use crate::iscm::IscmAnchor;
use crate::relation::EntryRelation;
use crate::store::ingest::IngestSummary;
use crate::store::{ArchiveReason, WriteReceipt};
use crate::types::WikiEntry;

/// 单次 SQLite 提交对应的派生状态增量 — 必须与该事务同生共死。
///
/// WHY 显式结构而非散点参数:D-01 取消窗口的根因是 `entry_count` 累加、
/// `hnsw_epoch` 前移、gauge 刷新与 `WikiUpdated` 发布散落在调用方 future 尾部
/// (await 回执之后),future 在拿到回执前被取消 ⇒ SQLite 已提交而派生状态
/// 静默丢失(dense 索引漏条目、gauge 失真、沉淀事件丢数)。
/// 现在 `run_writer` 在「同一提交后路径」内整体应用本结构,调用方 future
/// 不再触碰任何派生状态 ⇒ 取消最多导致「结果未知」,DB 与派生状态永不分叉。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteEffect {
    /// HNSW 惰性索引数据版本前移量(0 = 索引语义未变,如幂等重放)
    pub epoch_delta: usize,
    /// 条目计数净增量(可为负;delete 真实删除时为 -1)
    pub count_delta: i64,
    /// 本次变更 entry_id 集合的指纹(SHA-256 hex);`publish = false` 时为空串占位
    pub wiki_hash: String,
    /// 是否发布 `WikiUpdated`(幂等重放不重复发布;锚点类操作本就不发事件)
    pub publish: bool,
    /// `WikiUpdated.delta` = **真实新增**条目数(UPSERT 命中记 0,沉淀率口径)
    pub event_delta: u32,
}

impl WriteEffect {
    /// 无副作用占位 — 锚点类写操作与幂等重放的统一零效应。
    pub(crate) fn none() -> Self {
        Self {
            epoch_delta: 0,
            count_delta: 0,
            wiki_hash: String::new(),
            publish: false,
            event_delta: 0,
        }
    }
}

/// 写线程回执对 — 业务值与其提交后效应在写线程内成对产出:
/// `run_writer` 先应用 `effect`(提交后路径),再通过 oneshot 发送 `value`。
/// 调用方 future 只能拿到 `value`,永远不接触 `effect`。
#[derive(Debug)]
pub(crate) struct WriteOutcome<T> {
    /// 业务返回值(回执载荷)
    pub value: T,
    /// 与该次提交绑定的派生状态效应
    pub effect: WriteEffect,
}

impl<T> WriteOutcome<T> {
    /// 便捷构造:业务值 + 效应对。
    pub(crate) fn new(value: T, effect: WriteEffect) -> Self {
        Self { value, effect }
    }
}

/// 写入线程接收的操作 — 有界 `tokio::sync::mpsc` 的载荷(D-04)。
///
/// 每个需回执的变体携带 `oneshot::Sender`;写入线程执行完毕后发送
/// `Result<T, WikiError>`(派生效应不进回执——写线程已自行应用)。
///
/// `wiki_hash` 由调用方在 `entry` 移入 op 之前预计算(借用 `entry_id`,
/// 零克隆;发送后所有权转移,再取不到)。
pub(crate) enum WriteOp {
    /// 插入或替换 Wiki 条目
    Insert {
        /// 待写入条目
        entry: WikiEntry,
        /// 变更集指纹(调用方预计算)
        wiki_hash: String,
        /// bool 回执:是否真实新增(UPSERT 已存在条目时为 false)
        respond: oneshot::Sender<Result<bool, WikiError>>,
    },
    /// 带幂等键的 Current UPSERT,条目与回执在同一事务提交
    UpsertCurrent {
        /// 待写入条目
        entry: WikiEntry,
        /// 幂等键
        key: IdempotencyKey,
        /// 变更集指纹(调用方预计算)
        wiki_hash: String,
        /// 写入回执
        respond: oneshot::Sender<Result<WriteReceipt, WikiError>>,
    },
    /// 删除条目并联动标记悬空锚点
    Delete {
        /// 待删除条目 ID
        entry_id: String,
        /// bool 回执:是否真实删除(幂等删除不存在条目时为 false)
        respond: oneshot::Sender<Result<bool, WikiError>>,
    },
    /// 显式归档条目,保留物理行并返回写入回执
    Archive {
        /// 待归档条目 ID
        entry_id: String,
        /// 本次操作原因
        reason: ArchiveReason,
        /// 变更集指纹(调用方预计算)
        wiki_hash: String,
        /// 写入回执
        respond: oneshot::Sender<Result<WriteReceipt, WikiError>>,
    },
    /// 批量插入或替换 Wiki 条目
    InsertBatch {
        /// 待写入条目集合
        entries: Vec<WikiEntry>,
        /// 变更集指纹(调用方预计算)
        wiki_hash: String,
        /// usize 回执:本次真实新增的条目数
        respond: oneshot::Sender<Result<usize, WikiError>>,
    },
    /// 创建 ISCM 锚点
    CreateAnchor {
        /// 待创建锚点
        anchor: IscmAnchor,
        /// 空回执
        respond: oneshot::Sender<Result<(), WikiError>>,
    },
    /// 解析锚点并返回对应条目
    ResolveAnchor {
        /// 锚点 ID
        anchor_id: Uuid,
        /// 条目回执
        respond: oneshot::Sender<Result<WikiEntry, WikiError>>,
    },
    /// 将锚点标记为悬空
    MarkDangling {
        /// 锚点 ID
        anchor_id: Uuid,
        /// 空回执
        respond: oneshot::Sender<Result<(), WikiError>>,
    },
    /// 带矛盾检测的插入 — 事务内原子执行:
    /// 标记旧条目 Historical + 写入矛盾关系 + 写入新条目
    InsertWithContradictionCheck {
        /// 待插入的新条目(保持 Current 状态)
        entry: WikiEntry,
        /// 需标记 Historical 的旧条目 ID 列表(被矛盾的旧条目,不删除)
        target_ids: Vec<String>,
        /// 矛盾关系记录(写入 entry_relations 表)
        relations: Vec<EntryRelation>,
        /// 变更集指纹(调用方预计算)
        wiki_hash: String,
        /// bool 回执:新条目是否真实新增
        respond: oneshot::Sender<Result<bool, WikiError>>,
    },
    /// Quest 原子沉淀(L5 重构计划 Task 3 / §3.6;D-03 关闭点)—
    /// 单事务写入全部 ingest 条目(触发器同步 FTS5)与全部锚点,失败全回滚。
    ///
    /// 条目由调用方经 `WikiGenerator::generate_ingest_entries` 预生成
    /// (嵌入生成是纯 CPU,不占写线程);锚点载荷已按「entity 已存在锚点则
    /// 剔除」做门面预检,写线程在写锁内复验(消除预检到提交间的 TOCTOU)。
    IngestQuest {
        /// 被沉淀的 Quest ID(回执载荷)
        quest_id: String,
        /// ingest 计划条目(摘要条目 + Completed Task 条目)
        entries: Vec<WikiEntry>,
        /// 待创建锚点(Quest 锚点 entity_id = quest_id;Task 锚点
        /// entity_id = `{quest_id}::{task_id}`,解析到任务条目)
        anchors: Vec<IscmAnchor>,
        /// 变更集指纹(调用方预计算)
        wiki_hash: String,
        /// ingest 回执:本次真实写入的条目数与锚点数
        respond: oneshot::Sender<Result<IngestSummary, WikiError>>,
    },
}
