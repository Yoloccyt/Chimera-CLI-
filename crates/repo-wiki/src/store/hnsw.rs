//! HNSW 惰性 dense 索引 — 快照构建、取消安全发布与 epoch 单调版本写
//!
//! 对应架构层:L5 Knowledge(L5 重构计划 Task 4 从 `store.rs` 按职责迁入;
//! 关闭诊断 D-10)
//!
//! # 重建三段式(D-10 / 取消安全)
//! 1. **快照**:经读连接池把 Current 条目的 `(entry_id, embedding)` 一次性读入
//!    内存,随即释放读连接——图构建(全量 embedding 的 HNSW 插入,CPU 密集)
//!    不再长期占用读池连接,pool=1 下并发读也不被重建饿死。
//! 2. **建图**:`spawn_blocking` 闭包内构建独立 `HnswStore` 实例,与已发布
//!    索引零共享;构建全程不占任何 SQLite 连接,读路径继续服务。
//! 3. **发布**:建图完成后依次通过「取消哨兵 → 数据 epoch 校验 → 版本单调
//!    CAS」三重闸门才替换索引——被取消的孤儿闭包与过期快照都不得把旧图
//!    覆盖新状态。
//!
//! # 取消安全(WHY 需要取消哨兵)
//! `spawn_blocking` 任务不可中止:调用方 future 在建图中途被取消(drop)后,
//! 闭包仍会跑到完成。没有哨兵,这个「孤儿」重建会把构建期间已被并发写入
//! 超越的快照发布为最新索引(陈旧图覆盖新状态)。`RebuildCancel` 守卫在
//! async 侧离开作用域时置位共享标志,孤儿闭包在发布前读到标志即丢弃结果。
//!
//! # 失效信号(W0-F3 epoch 语义)
//! 写线程在提交后路径前移 `hnsw_epoch`;`hnsw_built_epoch` 以「只增不减」
//! 方式记录已构建对应的数据版本(不变量:`hnsw_built_epoch ≤ hnsw_epoch`,
//! `usize::MAX` 哨兵 = 从未构建)。检索前版本不一致即重建;构建期间到达的
//! 写入使 epoch 继续前移,本次结果在发布前的 epoch 校验处被丢弃,并由
//! `ensure_hnsw_index` 基于最新 epoch 有界重试——失效信号不可能丢失。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use nexus_compute::{bridge, DispatchPlan, HnswStore, TaskKind};
use nexus_contracts::VectorStore;
use tokio::task::spawn_blocking;

use crate::error::WikiError;
use crate::metrics::IndexRebuildReason;
use crate::store::{
    decode_embedding_blob, invalid_temporal_entry, observe_corrupt_read, WikiStore,
};

/// 发布结果被丢弃(构建期间有新写入/重建被取消)后的最大重建重试次数。
///
/// WHY 有界:每次丢弃都源于「构建期间又有写入」,重试基于最新 epoch 重新
/// 快照即可;连续写风暴下无界重试会活锁。耗尽后降级为「用现有索引返回」
/// (索引版本单调、下轮检索必然再重建),仅在从未构建成功过时显式报错。
const MAX_REBUILD_ATTEMPTS: usize = 4;

/// 重建取消哨兵 — async 侧 future 被 drop(调用方取消)时由 `RebuildCancel`
/// 置位;孤儿 `spawn_blocking` 闭包在发布前检查该标志并丢弃结果。
type CancelFlag = Arc<AtomicBool>;

/// async 侧取消守卫 — 离开作用域(函数返回或 future 被 drop)即置位哨兵。
///
/// WHY:正常返回路径的置位发生在发布完成之后,对结果无影响;被取消路径
/// 的置位发生在孤儿闭包发布之前,是「取消不发布陈旧图」的核心闸门。
struct RebuildCancel(CancelFlag);

impl Drop for RebuildCancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl WikiStore {
    /// 确保 dense 索引可用且未过期(单飞闸 + 双重校验,W0-F3)
    ///
    /// 快路径:无锁比对版本号(`hnsw_epoch == hnsw_built_epoch` 且索引已构建),
    /// 热路径零竞争成本。慢路径:获取单飞闸后重检(等待期间另一查询可能已
    /// 完成重建),仍过期才真正重建——并发 `hybrid_query` 不会双重全量重建。
    ///
    /// 重建结果在发布前被丢弃(epoch 被并发写超越)时,基于最新 epoch 有界
    /// 重试(`MAX_REBUILD_ATTEMPTS`),绝不把陈旧图顶替为新状态。
    pub(crate) async fn ensure_hnsw_index(&self) -> Result<(), WikiError> {
        self.ensure_hnsw_index_inner(None).await
    }

    /// `cpu_task_kind = Some` 时，建图闭包经计算桥路由（工作流 A2）；
    /// `None` 保持检索惰性重建的既有执行路径。
    async fn ensure_hnsw_index_inner(
        &self,
        cpu_task_kind: Option<nexus_compute::TaskKind>,
    ) -> Result<(), WikiError> {
        let is_fresh = self.hnsw_built_epoch.load(Ordering::Acquire)
            == self.hnsw_epoch.load(Ordering::Relaxed)
            && self.hnsw.read().map(|g| g.is_some()).unwrap_or(false);
        if is_fresh {
            return Ok(());
        }

        // 单飞:重建全程只允许一个执行者;tokio::sync::Mutex 允许跨 await 持有
        let _guard = self.hnsw_rebuild_lock.lock().await;
        for _attempt in 0..MAX_REBUILD_ATTEMPTS {
            let observed_epoch = self.hnsw_epoch.load(Ordering::Relaxed);
            let is_fresh_after_lock = self.hnsw_built_epoch.load(Ordering::Acquire)
                == observed_epoch
                && self.hnsw.read().map(|g| g.is_some()).unwrap_or(false);
            if is_fresh_after_lock {
                return Ok(());
            }
            let index_missing = self
                .hnsw
                .read()
                .map(|guard| guard.is_none())
                .unwrap_or(true);
            let reason =
                if self.hnsw_built_epoch.load(Ordering::Acquire) == usize::MAX || index_missing {
                    IndexRebuildReason::InitialBuild
                } else {
                    IndexRebuildReason::StaleIndex
                };
            match self.rebuild_hnsw_index(observed_epoch, cpu_task_kind).await {
                Ok(true) => {
                    self.metrics.record_rebuild(reason, true);
                    return Ok(());
                }
                // 发布前被丢弃:构建期间有新写入(epoch 已校验拒绝)或重建被
                // 取消——基于重检的最新 epoch 再来一轮,陈旧结果已就地丢弃。
                Ok(false) => {
                    self.metrics.record_rebuild(reason, false);
                    continue;
                }
                Err(error) => {
                    self.metrics.record_rebuild(reason, false);
                    return Err(error);
                }
            }
        }

        // 重试耗尽(连续写风暴):已有索引则本轮读降级用现有索引(版本单调,
        // 下轮检索必然检测到失配再重建),从未构建成功过才显式失败。
        if self.hnsw.read().map(|g| g.is_some()).unwrap_or(false) {
            Ok(())
        } else {
            Err(WikiError::VectorIndexError(
                "hnsw rebuild repeatedly raced with concurrent writes".to_string(),
            ))
        }
    }

    /// 工作流重建入口 — 与检索惰性重建共用单飞闸、重试和发布闸门，
    /// 仅将纯 CPU 建图阶段额外交由 [`nexus_compute::ComputeBridge`] 路由。
    ///
    /// WHY 单独入口:工作流节点需要 `TaskKind` 归因到计算桥;普通检索路径
    /// 保持原有 `spawn_blocking` 直建，不改变其性能特征。
    pub(crate) async fn ensure_hnsw_index_for_workflow(
        &self,
        cpu_task_kind: nexus_compute::TaskKind,
    ) -> Result<(), WikiError> {
        self.ensure_hnsw_index_inner(Some(cpu_task_kind)).await
    }

    /// 已发布 dense 索引对应的数据 epoch;`None` = 从未成功构建。
    pub(crate) fn hnsw_built_epoch(&self) -> Option<usize> {
        let epoch = self.hnsw_built_epoch.load(Ordering::Acquire);
        (epoch != usize::MAX).then_some(epoch)
    }

    /// 读连接取 Current 行快照并**立即释放读连接**(D-10 第一阶段)。
    ///
    /// 非法 temporal JSON 显式拒绝(fail-closed);归档行不得进入重建输入。
    /// 快照物化后连接即归还读池,图构建不再持有任何 SQLite 连接。
    async fn snapshot_current_embeddings(&self) -> Result<Vec<(String, Vec<f32>)>, WikiError> {
        let dim = self.config.vector_dim;
        let metrics = Arc::clone(&self.metrics);
        let rows = self
            .with_read_conn(move |conn| {
                if let Some(entry_id) = invalid_temporal_entry(conn)? {
                    metrics.record_corrupt_row();
                    return Err(WikiError::CorruptEntry {
                        entry_id,
                        reason: "temporal_meta JSON is invalid".into(),
                    });
                }
                let mut stmt = conn.prepare(
                    "SELECT entry_id, embedding FROM entries
                     WHERE temporal_meta IS NULL
                        OR (json_valid(temporal_meta)
                            AND json_extract(temporal_meta, '$.transition_type') = 'Current');",
                )?;
                let rows = stmt.query_map([], |row| {
                    let id: String = row.get(0)?;
                    let blob: Vec<u8> = row.get(1)?;
                    Ok((id, blob))
                })?;
                let mut entries: Vec<(String, Vec<f32>)> = Vec::new();
                for row in rows {
                    let (id, blob) = row?;
                    let embedding = decode_embedding_blob(&id, &blob, dim)?;
                    entries.push((id, embedding));
                }
                Ok(entries)
            })
            .await
            .map_err(|error| observe_corrupt_read(&self.metrics, error))?;
        Ok(rows)
    }

    /// 重建惰性 HNSW 索引 — 三段式:行快照(释放读连接)→ 阻塞线程建图 →
    /// 三重闸门发布(取消哨兵 / epoch 校验 / 版本单调 CAS)。
    ///
    /// `build_epoch`:构建启动时观测到的数据版本,发布成功后写入
    /// `hnsw_built_epoch`。构建期间到达的写操作使 `hnsw_epoch` 继续前移,
    /// 发布前的 epoch 校验拒绝过期结果并返回 `Ok(false)`,由
    /// `ensure_hnsw_index` 基于最新 epoch 重试——失效信号不可能丢失
    /// (旧布尔脏标记实现的「无条件清脏」与并发写竞争会静默丢信号)。
    ///
    /// WHY spawn_blocking:全量扫描 + HNSW 图构建是 CPU 密集操作,
    /// 不得阻塞 async runtime 工作线程(与所有 SQLite 读操作同款理由);
    /// 且快照与建图分两阶段后,建图闭包完全不持有 SQLite 连接(D-10)。
    ///
    /// # 返回
    /// - `Ok(true)`:索引已发布,`hnsw_built_epoch` 推进到 `build_epoch`
    /// - `Ok(false)`:发布前被丢弃(取消 / epoch 已变化 / 版本槽被更高版本占据)
    /// - `Err`:快照或建图失败(含损坏行观测)
    async fn rebuild_hnsw_index(
        &self,
        build_epoch: usize,
        cpu_task_kind: Option<TaskKind>,
    ) -> Result<bool, WikiError> {
        // 阶段 1:读连接取行快照并释放读连接(D-10)。
        let rows = self.snapshot_current_embeddings().await?;

        // 阶段 2:阻塞线程建图 + 发布前三重闸门。
        let cancelled: CancelFlag = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&cancelled);
        // 取消守卫:本 future 被取消(drop)时置位哨兵,孤儿闭包据此放弃发布。
        // 正常返回路径的置位发生在发布完成之后,对结果无影响。
        let _cancel_guard = RebuildCancel(Arc::clone(&cancelled));
        let hnsw = Arc::clone(&self.hnsw);
        let built = Arc::clone(&self.hnsw_built_epoch);
        let epoch = Arc::clone(&self.hnsw_epoch);
        let metrics = Arc::clone(&self.metrics);
        let hnsw_config = self.config.hnsw.clone();
        let dim = self.config.vector_dim;
        let row_count = rows.len();

        spawn_blocking(move || -> Result<bool, WikiError> {
            // None = 构建已被取消；不得发布任何（包括空的）索引。
            let build_index = move || -> Result<Option<Arc<HnswStore>>, WikiError> {
                if cancel_flag.load(Ordering::Acquire) {
                    return Ok(None);
                }
                // 构建新索引(独立实例,构建完成后经 CAS 原子替换)
                let index = HnswStore::with_config(dim, &hnsw_config);
                for (id, embedding) in &rows {
                    // 长构建中点检查:尽早响应取消,避免无意义 CPU 消耗
                    if cancel_flag.load(Ordering::Acquire) {
                        return Ok(None);
                    }
                    index.upsert(id, embedding, ()).map_err(|e| {
                        WikiError::VectorIndexError(format!("hnsw upsert {id}: {e}"))
                    })?;
                }
                Ok(Some(Arc::new(index)))
            };

            // 工作流路径经计算桥唯一入口；检索惰性重建保持直接建图。
            // Rayon 分支仅把纯 CPU 建图送入桥专用池，当前线程是 blocking
            // 池线程，等待期间不占 async worker，也不存在运行时嵌套。
            let index = match cpu_task_kind {
                Some(kind) => match bridge().route(kind, row_count) {
                    DispatchPlan::Inline | DispatchPlan::Async => build_index(),
                    DispatchPlan::Rayon => {
                        let mut results = bridge().spawn_compute_batch(kind, vec![build_index]);
                        match results.pop() {
                            Some(Ok(result)) => result,
                            Some(Err(error)) => Err(WikiError::VectorIndexError(format!(
                                "compute bridge hnsw rebuild: {error}"
                            ))),
                            None => Err(WikiError::VectorIndexError(
                                "compute bridge returned no hnsw rebuild result".into(),
                            )),
                        }
                    }
                },
                None => build_index(),
            };
            let Some(index) = index? else {
                return Ok(false);
            };
            // 发布前 epoch 校验:构建期间到达的写操作已使数据版本前移,
            // 本次快照过期——丢弃,由调用方基于新 epoch 重试。
            if epoch.load(Ordering::Acquire) != build_epoch {
                return Ok(false);
            }
            publish_hnsw(&hnsw, &built, index, build_epoch)
        })
        .await
        .map_err(WikiError::BlockingJoinError)
        .and_then(|result| result)
        .map_err(|error| observe_corrupt_read(&metrics, error))
    }
}

/// epoch CAS + 单调版本发布 — 「已构建版本」未被推进到更高版本时才替换索引。
///
/// WHY CAS 而非「先写索引后记版本」:`spawn_blocking` 不可中止,被取消的
/// 孤儿闭包仍可能运行到发布点;先抢占版本槽(CAS 到 `build_epoch`),版本
/// 已被更高值占据(另一重建已发布更新图)即丢弃,从根上杜绝旧图覆盖新状态。
/// 到达本函数时 epoch 校验已保证 `build_epoch == 当前数据版本`,不变量
/// `hnsw_built_epoch ≤ hnsw_epoch` 随之给出:`built` 只可能是 `usize::MAX`
/// 哨兵或 `≤ build_epoch`,CAS 只败于 `compare_exchange_weak` 的偶发失败。
///
/// 索引替换在 CAS 成功之后进行:读者经 `hnsw_built_epoch`(Acquire)判鲜,
/// 看到新版本而索引尚未就位时只会落入慢路径单飞闸重检(多一次重建),
/// 不会读到不一致组合。
fn publish_hnsw(
    hnsw: &Arc<RwLock<Option<Arc<HnswStore>>>>,
    built: &Arc<AtomicUsize>,
    index: Arc<HnswStore>,
    build_epoch: usize,
) -> Result<bool, WikiError> {
    let mut current = built.load(Ordering::Acquire);
    loop {
        // usize::MAX = 从未构建哨兵,视为可发布
        if current != usize::MAX && current > build_epoch {
            return Ok(false);
        }
        match built.compare_exchange_weak(current, build_epoch, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                *hnsw.write().map_err(|e| {
                    WikiError::VectorIndexError(format!("hnsw lock poisoned: {e}"))
                })? = Some(index);
                return Ok(true);
            }
            Err(actual) => current = actual,
        }
    }
}
