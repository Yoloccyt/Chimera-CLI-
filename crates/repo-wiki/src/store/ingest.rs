//! Quest 原子沉淀门面 — `WikiStore::ingest_quest` 与 `IngestSummary`
//!
//! 对应架构层:L5 Knowledge(L5 重构计划 Task 3;ADR-349 DEC-L5-09 决策 4;
//! 关闭诊断 D-03:ingest 条目 ID 与锚点 entity_id 错配且非原子)
//!
//! # 职责划分(WHY 独立子模块)
//! 门面只做「校验 → 生成计划 → 幂等预检 → 入队 → await 回执」;
//! 单事务原子写(条目 + FTS5 + 锚点)由写线程内核 `writer::writer_ingest_quest`
//! 持有写锁执行——调用方 future 全程不触碰 SQLite 连接与派生状态,
//! 取消最多导致「结果未知」,DB 与派生状态永不分叉(D-01 同款纪律)。
//!
//! # 锚点对齐(§3.6)
//! - Quest 锚点:`entity_id = quest_id` → 解析到摘要条目(`entry_id = quest_id`)
//! - Task 锚点:`entity_id = {quest_id}::{task_id}` → 解析到任务条目
//!
//! 旧实现的根因:条目只以 `{quest_id}::{task_id}` 落库,锚点却以
//! `quest_id` / `task_id` 为 entity_id,`resolve_anchor` 按 entry_id 精确
//! 查找必然 miss 并懒标记悬空;且逐条写条目、再逐条写锚点,中途失败留下
//! 半提交。本模块把「生成什么(计划)」与「怎么落(单事务)」合到一条
//! `WriteOp::IngestQuest` 上,两个缺口同闭。

use std::collections::HashSet;

use nexus_contracts::{Quest, TaskStatus};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::error::WikiError;
use crate::generator::WikiGenerator;
use crate::iscm::{IscmAnchor, Layer};
use crate::store::model::WriteOp;
use crate::store::{validate_entry_for_write, WikiStore};
use crate::types::WikiEntry;

/// Quest ingest 回执 — 本次**真实写入**的条目数与锚点数
///
/// 语义锚定 §3.6 与既有 UPSERT 幂等口径:重复 ingest 同一 Quest,
/// 条目 UPSERT 命中、锚点已存在 ⇒ 两个计数均为 0(存储状态不变,
/// 也不重复发布 `WikiUpdated` / 重复前移 HNSW epoch——派生效应由写线程
/// 按真实写入数在提交后路径应用,见 `store::writer`)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestSummary {
    /// 被沉淀的 Quest ID
    pub quest_id: String,
    /// 本次真实新增的条目数(摘要 + Completed Task;UPSERT 命中不计)
    pub entries_written: usize,
    /// 本次真实新增的锚点数(entity 已存在锚点则跳过,不计)
    pub anchors_written: usize,
}

/// ingest 计划 — 一次 `ingest_quest` 欲写入的条目与锚点载荷
pub(crate) struct IngestPlan {
    /// ingest 条目(摘要条目 + Completed Task 条目)
    pub(crate) entries: Vec<WikiEntry>,
    /// 待创建锚点(已在门面按存在性预检剔除的不会进入此载荷)
    pub(crate) anchors: Vec<IscmAnchor>,
}

/// 构造 ingest 计划(§3.6):条目由 generator 产出,锚点按对齐规则构造
///
/// - 摘要条目(`entry_id = quest_id`)→ Quest 锚点(`entity_id = quest_id`,L9)
/// - 每个 Completed Task 条目(`entry_id = {quest_id}::{task_id}`)
///   → Task 锚点(`entity_id = {quest_id}::{task_id}`,L7)
/// - **非 Completed Task 不建锚点**(与条目的 Completed 过滤同口径)
///
/// `crate_name` 记 `"repo-wiki"`:锚点自此由 repo-wiki 写线程内核创建
/// (chimera-cli 只是调用方),审计归属以真实生产者为准。
pub(crate) fn build_ingest_plan(generator: &WikiGenerator, quest: &Quest) -> IngestPlan {
    let entries = generator.generate_ingest_entries(quest);

    let mut anchors = Vec::with_capacity(1 + quest.tasks.len());
    anchors.push(IscmAnchor::new(
        Layer::L9_Quest,
        "repo-wiki",
        quest.quest_id.clone(),
    ));
    for task in &quest.tasks {
        if task.status == TaskStatus::Completed {
            anchors.push(IscmAnchor::new(
                Layer::L7_Execution,
                "repo-wiki",
                format!("{}::{}", quest.quest_id, task.task_id),
            ));
        }
    }

    IngestPlan { entries, anchors }
}

impl WikiStore {
    /// 原子沉淀一个 Quest 的全部知识(条目 + FTS5 + ISCM 锚点,单事务)
    ///
    /// # 流程
    /// 1. 参数校验:Quest/Task ID 非空(与 CLI 入口校验同口径,库层自足)
    /// 2. 生成计划:摘要条目 + Completed Task 条目 + 对齐锚点(见上)
    /// 3. 整批守卫:逐条 `validate_entry_for_write`(embedding 维度 +
    ///    敏感扫描,与 `insert` 同口径)——**任一条拒绝则整批不入队**,
    ///    存储侧零触碰(契约测试的确定性失败注入点)
    /// 4. 幂等预检:读池查询已存在锚点的 entity,从载荷剔除
    ///    (写线程持写锁后复验,消除预检到提交间的 TOCTOU)
    /// 5. 入队 `WriteOp::IngestQuest`,由写线程单事务落库并回执计数
    ///
    /// # 幂等语义
    /// 重复 ingest 同一 Quest 是安全空操作:条目按 entry_id UPSERT,
    /// 锚点按 entity 存在性跳过,计数回执全零,派生状态零扰动。
    ///
    /// # 错误
    /// - `InvalidInput`:Quest/Task ID 为空
    /// - `SensitiveContent` / `InvalidEmbedding`:整批守卫拒绝(零写入)
    /// - 写线程内任一步失败:单事务整体回滚,零条目零锚点(半提交不可达)
    /// - `WriteQueueFull` / `WriteChannelClosed`:有界队列背压与终态
    pub async fn ingest_quest(&self, quest: &Quest) -> Result<IngestSummary, WikiError> {
        if quest.quest_id.trim().is_empty() {
            return Err(WikiError::InvalidInput("quest_id must not be empty".into()));
        }
        if quest
            .tasks
            .iter()
            .any(|task| task.task_id.trim().is_empty())
        {
            return Err(WikiError::InvalidInput("task_id must not be empty".into()));
        }

        // WHY 占位路径 + 显式维度:ingest 不依赖 NMC 模型可用性;
        // with_vector_dim 保证生成维度与 config.vector_dim 一致,
        // 下一步的 validate_entry_for_write 维度检查成为形式复核。
        let generator = WikiGenerator::new().with_vector_dim(self.config.vector_dim);
        let mut plan = build_ingest_plan(&generator, quest);

        // 整批守卫:与 insert 同口径(embedding 维度 + 敏感扫描)。
        // 任一条拒绝在入队前返回 ⇒ 存储侧天然零残留,无需回滚。
        for entry in &plan.entries {
            validate_entry_for_write(entry, self.config.vector_dim)?;
        }

        // 幂等预检(读池快照):已存在锚点的 entity 从载荷剔除。
        // WHY 不在写线程全量查:预检命中时调用方零写线程占用;
        // 未命中(常见路径)只多一次只读查询,代价可忽略。
        let wanted: Vec<String> = plan
            .anchors
            .iter()
            .map(|anchor| anchor.entity_id.clone())
            .collect();
        let existing: HashSet<String> = self
            .with_read_conn(move |conn| {
                let wanted_json = serde_json::to_string(&wanted)?;
                let mut stmt = conn.prepare(
                    "SELECT a.entity_id
                     FROM json_each(?1) wanted
                     JOIN anchors a ON a.entity_id = wanted.value;",
                )?;
                let mut found = Vec::new();
                for row in stmt.query_map(rusqlite::params![wanted_json], |row| {
                    row.get::<_, String>(0)
                })? {
                    found.push(row?);
                }
                Ok(found)
            })
            .await?
            .into_iter()
            .collect();
        plan.anchors
            .retain(|anchor| !existing.contains(&anchor.entity_id));

        // WHY 在 entries 移入 op 之前取指纹:借用 entry_id(零克隆),
        // 过了 send 就再也拿不到(与 insert/insert_batch 同款纪律)。
        let wiki_hash = Self::wiki_update_hash(plan.entries.iter().map(|e| e.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::IngestQuest {
            quest_id: quest.quest_id.clone(),
            entries: plan.entries,
            anchors: plan.anchors,
            wiki_hash,
            respond: tx,
        })?;
        // 双 ??:展开 RecvError 与写线程返回的 WikiError;计数随回执返回。
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }
}
