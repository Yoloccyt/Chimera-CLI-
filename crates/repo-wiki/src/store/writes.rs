//! 写路径门面 — 校验、取指纹、入队、await 回执
//!
//! 对应架构层:L5 Knowledge(L5 重构计划 Task 4 从 `store.rs` 按职责迁入)
//!
//! # 职责边界(D-01 / ADR-349 DEC-L5-09 决策 4)
//! 本模块只做「入口校验 → 变更集指纹 → 有界队列入队 → await 回执」;
//! SQLite 事务执行与提交后派生效应(epoch/计数/gauge/事件)全部在写线程
//! 内核 `store::writer` 的同一提交后路径应用,调用方 future 不触碰任何
//! 派生状态——取消最多导致「结果未知」,DB 与派生状态永不分叉。
//!
//! # 有界队列(D-04)
//! `enqueue` 以 `try_send` 入队,队列满显式拒绝(`WikiError::WriteQueueFull`),
//! 绝不无界堆积;背压信号配套 `WikiMetrics::write_queue_full` 计数。

use std::sync::atomic::Ordering;

use nexus_contracts::knowledge::IdempotencyKey;
use tokio::sync::oneshot;

use crate::contradiction::ContradictionDetector;
use crate::error::WikiError;
use crate::iscm::{IscmAnchor, Layer};
use crate::store::model::WriteOp;
use crate::store::{
    validate_entry_for_write, validate_idempotency_key, ArchiveReason, WikiStore, WriteReceipt,
};
use crate::types::WikiEntry;
use nexus_contracts::knowledge::WikiEntryId;
use sha2::Digest;
use uuid::Uuid;

impl WikiStore {
    /// 异步插入或更新 Wiki 条目(UPSERT 语义)
    ///
    /// 若 `entry_id` 已存在,则更新所有字段(含 `created_at` 重置);
    /// 否则插入新记录。
    ///
    /// 派生状态(`hnsw_epoch`/条目计数 gauge/`WikiUpdated`)由写线程在
    /// 提交后路径统一应用(D-01,见 `store::writer`):调用方 future 不再
    /// 触碰派生状态,取消最多导致「结果未知」,DB 与派生状态永不分叉。
    pub async fn insert(&self, entry: WikiEntry) -> Result<(), WikiError> {
        self.insert_inner(entry).await.map(|_| ())
    }

    async fn insert_inner(&self, entry: WikiEntry) -> Result<bool, WikiError> {
        validate_entry_for_write(&entry, self.config.vector_dim)?;
        // WHY 在 `entry` 移入写线程前取指纹:此处借用 entry_id(零克隆),过了 send 就再也拿不到
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::Insert {
            entry,
            wiki_hash,
            respond: tx,
        })?;
        // WHY ??:rx.await 返回 Result<Result<bool, WikiError>, RecvError>。
        // 第一个 ? 展开 RecvError,第二个 ? 展开写入线程返回的 WikiError。
        // bool 表示是否真实新增(UPSERT 已存在条目时返回 false)。
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 只接受 Current 条目的幂等 UPSERT；归档态及其复活意图显式拒绝。
    ///
    /// 同一键与同一规范请求重复提交返回历史回执并标记 `replayed=true`；
    /// 同键不同内容返回 `IdempotencyConflict`，不会覆盖已提交条目。
    pub async fn upsert_current(
        &self,
        entry: WikiEntry,
        idempotency_key: IdempotencyKey,
    ) -> Result<WriteReceipt, WikiError> {
        if !entry.is_current() {
            return Err(WikiError::TemporalStateRegression {
                entry_id: entry.entry_id,
            });
        }
        validate_entry_for_write(&entry, self.config.vector_dim)?;
        validate_idempotency_key(&idempotency_key)?;
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::UpsertCurrent {
            entry,
            key: idempotency_key,
            wiki_hash,
            respond: tx,
        })?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 异步批量插入或更新 Wiki 条目(UPSERT 语义)
    ///
    /// 将多个条目打包为单次写线程任务,在 SQLite 事务中串行写入,
    /// 只刷新一次 Prometheus 指标。适用于需要一次性沉淀多条 Wiki 条目的场景,
    /// 可显著降低每次 insert 的事务提交与指标刷新开销。
    ///
    /// 注意:FTS5 同步由数据库触发器在同一写事务内完成,触发器失败会
    /// 导致整个批次回滚,不会以 warning 方式继续提交不完整索引。
    pub async fn insert_batch(&self, entries: Vec<WikiEntry>) -> Result<(), WikiError> {
        if entries.is_empty() {
            return Ok(());
        }
        for entry in &entries {
            crate::store::validate_embedding(entry, self.config.vector_dim)?;
        }
        // v2.3 §(b.5): 批量插入同走敏感扫描(否则绕过单条 insert 的守卫)。
        // Block-only;高熵/键名设 Pass 防误报;任一条目命中硬敏感载荷则整批拒绝(与事务原子性一致)。
        let scan_policy = crate::store::wiki_scan_policy();
        if let Some(bad) = entries.iter().find(|e| {
            nexus_contracts::sensitive::scan(&format!("{}\n{}", e.title, e.content), &scan_policy)
                .is_blocked()
        }) {
            return Err(WikiError::SensitiveContent(bad.entry_id.clone()));
        }
        // WHY 空批已在上面早退：那是一次"什么都没变"的调用,发事件会凭空抬高沉淀计数
        let wiki_hash = Self::wiki_update_hash(entries.iter().map(|e| e.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::InsertBatch {
            entries,
            wiki_hash,
            respond: tx,
        })?;
        // 双 ?? :展开 RecvError 与写入线程返回的 WikiError;usize 丢弃
        // (派生状态由写线程按真实新增数在提交后路径应用)
        rx.await.map_err(|_| WikiError::WriteChannelClosed)??;
        Ok(())
    }

    /// 带矛盾检测的插入(P3-W11.2 D12 修复)
    ///
    /// 写入路径检测 `Contradicts` 关系:
    /// 1. 用读连接池查所有 Current 状态条目的 embedding
    /// 2. 用 `ContradictionDetector` 检测矛盾(向量相似度 > 阈值 0.9)
    /// 3. 检测到的矛盾关系 + 旧条目标记 Historical,在写入线程事务内原子执行
    ///
    /// WHY(P3-W11.2 D12):spec.md:298 "写入路径检测 Contradicts 关系 → 标记过渡期不删旧记录"
    /// - 旧条目标记 Historical(归档,不删除),保留谱系完整性
    /// - 新条目保持 Current
    /// - 矛盾关系记录到 `entry_relations` 表
    ///
    /// # 与 `insert` 的区别
    /// - `insert`:普通 UPSERT,无矛盾检测开销(向后兼容,现有调用方不受影响)
    /// - `insert_with_contradiction_check`:多一次 O(n) 相似度扫描,用于需要矛盾检测的场景
    ///
    /// # 返回
    /// `ContradictionResult` 包含:
    /// - `inserted`:新条目是否真实新增
    /// - `contradictions`:检测到的矛盾关系列表(可能为空)
    pub async fn insert_with_contradiction_check(
        &self,
        entry: WikiEntry,
    ) -> Result<crate::contradiction::ContradictionResult, WikiError> {
        crate::store::validate_embedding(&entry, self.config.vector_dim)?;
        // v2.3 §(b.5) 入口级补齐:本入口与 `insert` 写同一 `WikiEntry`
        // (title + content 为自由文本),缺扫描则形成“同文件已插桩但本入口可无声
        // 绕过”的盲区(G-84 现为文件级存在性判定,拦不住)。口径与 `insert` 一致。
        let scan_policy = crate::store::wiki_scan_policy();
        if nexus_contracts::sensitive::scan(
            &format!("{}\n{}", entry.title, entry.content),
            &scan_policy,
        )
        .is_blocked()
        {
            return Err(WikiError::SensitiveContent(entry.entry_id.clone()));
        }

        // 1. 查找相似候选(用读连接池,仅 Current 状态条目)
        let candidates = self.find_contradiction_candidates().await?;

        // 2. 检测矛盾(向量相似度 > 阈值)
        let detector = ContradictionDetector::new();
        let contradictions = detector.detect(&entry, &candidates);

        // 3. 提取需标记 Historical 的旧条目 ID(被矛盾的旧条目,不删除)
        let target_ids: Vec<String> = contradictions.iter().map(|r| r.target_id.clone()).collect();

        // 4. 发送写入命令 — 事务内原子执行:标记旧条目 + 写入关系 + 写入新条目
        //    变更集指纹须在 `entry` 移入 op 前取(借用 entry_id,零克隆)
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry.entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::InsertWithContradictionCheck {
            entry,
            target_ids,
            relations: contradictions.clone(),
            wiki_hash,
            respond: tx,
        })?;
        let is_new = rx.await.map_err(|_| WikiError::WriteChannelClosed)??;

        Ok(crate::contradiction::ContradictionResult {
            inserted: is_new,
            contradictions,
        })
    }

    /// 异步删除条目并联动标记悬空锚点
    ///
    /// 若条目不存在,返回 `Ok(())`(幂等)。
    /// dense 索引一致性:删除后 `hnsw_epoch` 由写线程在提交后路径前移,
    /// 下次 dense 检索前自动重建惰性 HNSW 索引(`ensure_hnsw_index`),
    /// 无需调用方手动同步。
    ///
    /// WHY 不再调用 `refresh_metrics`:真实删除结果由写线程返回并据此在
    /// 提交后路径原子更新计数缓存与 gauge(D-01),避免 delete 热路径上的
    /// SELECT COUNT(*)。
    pub async fn delete(&self, entry_id: String) -> Result<(), WikiError> {
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::Delete {
            entry_id,
            respond: tx,
        })?;
        // WHY 双 ??:展开 oneshot 的 RecvError + 写入线程的 WikiError。
        // 是否真实删除的 bool 已计入写线程的派生效应(计数/epoch),此处丢弃。
        rx.await.map_err(|_| WikiError::WriteChannelClosed)??;
        Ok(())
    }

    /// 显式归档条目 — 保留物理行，将 Current/Transition 转为 Historical。
    ///
    /// 已归档条目返回 `changed=false`；不存在条目返回 `EntryNotFound`。
    /// 旧库 `temporal_meta=NULL` 视为 Current，可归档并写入 Historical 元数据。
    /// 归档不改变条目总数，但会使 dense 索引失效，下次检索仅从 Current 重建。
    pub async fn archive(
        &self,
        entry_id: WikiEntryId,
        reason: ArchiveReason,
    ) -> Result<WriteReceipt, WikiError> {
        let entry_id = entry_id.to_string();
        let wiki_hash = Self::wiki_update_hash(std::iter::once(entry_id.as_str()));
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::Archive {
            entry_id,
            reason,
            wiki_hash,
            respond: tx,
        })?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 异步创建跨层共享锚点
    ///
    /// 锚点 ID 自动生成 UUIDv7(时间有序),`created_at`/`updated_at` 自动设为当前 UTC。
    /// 同一 (layer, crate_name, entity_id) 组合可创建多个锚点(不同层引用同一实体)。
    pub async fn create_anchor(
        &self,
        layer: Layer,
        crate_name: String,
        entity_id: String,
    ) -> Result<IscmAnchor, WikiError> {
        let anchor = IscmAnchor::new(layer, crate_name, entity_id);
        let anchor_for_writer = anchor.clone();
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::CreateAnchor {
            anchor: anchor_for_writer,
            respond: tx,
        })?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)??;
        Ok(anchor)
    }

    /// 异步解析锚点 — 返回指向的 Wiki 条目
    ///
    /// 解析流程:
    /// 1. 查询 anchors 表,若锚点不存在返回 `EntryNotFound`
    /// 2. 若 `is_dangling=true`,返回 `AnchorDangling`(实体已被删除)
    /// 3. 根据 `entity_id` 查询 entries 表
    /// 4. 若条目不存在,自动标记锚点为悬空并返回 `AnchorDangling`
    ///    (懒清理:发现悬空时才更新状态,避免删除时全表扫描)
    pub async fn resolve_anchor(&self, anchor_id: Uuid) -> Result<WikiEntry, WikiError> {
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::ResolveAnchor {
            anchor_id,
            respond: tx,
        })?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 异步标记锚点为悬空(实体被删除或失效时调用)
    ///
    /// 幂等操作:对已悬空的锚点再次标记不会报错。
    pub async fn mark_dangling(&self, anchor_id: Uuid) -> Result<(), WikiError> {
        let (tx, rx) = oneshot::channel();
        self.enqueue(WriteOp::MarkDangling {
            anchor_id,
            respond: tx,
        })?;
        rx.await.map_err(|_| WikiError::WriteChannelClosed)?
    }

    /// 计算一次 Wiki 写入的 `wiki_hash` — 变更 entry_id **集合**的 SHA-256 hex。
    ///
    /// 两条语义约束(均由消费方需求决定,见 `store::writer` 提交后路径):
    /// - **与写入顺序无关**:先排序再哈希 ⇒ 同一变更集在不同调用顺序下同一读数;
    /// - **逐 id 追加 `0x00` 分隔符**:否则 `["ab","c"]` 与 `["a","bc"]` 会同哈希,
    ///   两个不同变更集在消费方看起来完全相同(假同一)。
    ///
    /// WHY 哈希 entry_id 而非 content:content 单条可达数 KB,批量写入逐条哈希会把
    /// 写热路径开销抬到 O(总字节);entry_id 定长,且"哪些条目变了"才是沉淀度量
    /// 需要的信息。成本 = O(条数 × ~36 B),相对一次 SQLite 事务可忽略。
    pub(crate) fn wiki_update_hash<'a>(ids: impl Iterator<Item = &'a str>) -> String {
        use std::fmt::Write as _;

        let mut sorted: Vec<&str> = ids.collect();
        sorted.sort_unstable();
        let mut hasher = sha2::Sha256::new();
        for id in sorted {
            hasher.update(id.as_bytes());
            hasher.update([0u8]);
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest.iter() {
            // 写进 String 不会失败(无 IO),故丢弃 Result 而非 expect
            let _ = write!(&mut hex, "{byte:02x}");
        }
        hex
    }

    /// 将写操作送入有界写队列(D-04)。
    ///
    /// 背压语义:队列满时显式拒绝(`WikiError::WriteQueueFull`,配套计数
    /// `write_queue_full`),通道关闭报 `WriteChannelClosed`;绝不无界堆积。
    /// `try_send` 同步完成 —— 调用方 future 首次 poll 即已入队,随后挂起在
    /// oneshot 回执上(契约测试确定性窗口的前提:send 已发生、写线程尚未调度)。
    pub(crate) fn enqueue(&self, op: WriteOp) -> Result<(), WikiError> {
        let _timer = self.metrics.write_enqueue.timer();
        match self.write_tx.try_send(op) {
            Ok(()) => {
                let depth = self.write_tx.max_capacity() - self.write_tx.capacity();
                self.metrics.write_queue_depth.set(depth as i64);
                Ok(())
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                self.metrics
                    .write_queue_full
                    .fetch_add(1, Ordering::Relaxed);
                self.metrics
                    .write_queue_depth
                    .set(self.write_tx.max_capacity() as i64);
                Err(WikiError::WriteQueueFull {
                    capacity: self.write_tx.max_capacity(),
                })
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                Err(WikiError::WriteChannelClosed)
            }
        }
    }
}

// 注:`publish_wiki_updated` 已迁 `store::writer` — 事件在写线程提交后
// 路径发布(D-01),门面不再触碰派生状态。
