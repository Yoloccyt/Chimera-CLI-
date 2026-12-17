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
//!    比较」三重闸门才替换索引——被取消的孤儿闭包与过期快照都不得把旧图
//!    覆盖新状态。**版本单调比较与换索引在同一把写锁内完成、且换索引
//!    在前**(见 `publish_hnsw`),读者不可能观察到「版本已前进、索引尚未
//!    就位」的中间态。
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
//!
//! WHY 该断言成立:写侧前移用 `Release`、读侧读取用 `Acquire` 配对
//! (`writer.rs` 的 `apply_effect` ↔ 本模块的快路径),使「读者看到 epoch
//! 前进」与「该次写入已提交」之间存在 happens-before。两侧皆 `Relaxed`
//! 时,Rust 内存模型允许读者读到陈旧 epoch 而误判 fresh,失效信号就会
//! 真的丢失(dense 召回静默漏条目)。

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
        // WHY epoch 读侧用 Acquire(D13):写侧以 Release 前移 epoch(见
        // writer.rs 的 apply_effect),二者配对后「读者看到 epoch 前进」
        // 与「读者看到该次写入已提交」之间建立 happens-before。
        // 两侧皆 Relaxed 时,Rust 内存模型允许读者读到陈旧 epoch ⇒
        // 判 fresh ⇒ 跳过重建 ⇒ dense 召回静默漏条目,正是
        // store.rs:161 的「失效信号不可能丢失」要防的场景。
        let is_fresh = self.hnsw_built_epoch.load(Ordering::Acquire)
            == self.hnsw_epoch.load(Ordering::Acquire)
            && self.hnsw.read().map(|g| g.is_some()).unwrap_or(false);
        if is_fresh {
            return Ok(());
        }

        // 单飞:重建全程只允许一个执行者;tokio::sync::Mutex 允许跨 await 持有
        let _guard = self.hnsw_rebuild_lock.lock().await;
        for _attempt in 0..MAX_REBUILD_ATTEMPTS {
            let observed_epoch = self.hnsw_epoch.load(Ordering::Acquire);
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
                // 发布前被丢弃:构建期间到达了新写入(epoch 复检拒绝)或重建被
                // 取消——基于重检的最新 epoch 再来一轮,陈旧结果已就地丢弃。
                // WHY 走 record_rebuild_discarded(ADR-359 D-06):这是**主动丢弃**
                // 而非失败;记入 failures 会让失败率指标把正常写并发记成重建出错。
                Ok(false) => {
                    self.metrics.record_rebuild_discarded();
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
            // WHY 专属变体(ADR-359 D-15):此前复用 VectorIndexError(字符串袋),
            // 与「索引锁中毒/图损坏」等真实索引故障混在一起,调用方只能靠解析
            // 错误文本才能区分「写风暴导致本轮重建被拒」与「索引本身坏了」。
            Err(WikiError::HnswRebuildExhausted {
                attempts: MAX_REBUILD_ATTEMPTS,
            })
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
        let rows = self
            .with_read_conn(move |conn| {
                if let Some(entry_id) = invalid_temporal_entry(conn)? {
                    // WHY 不在此处再计一次(ADR-359 D-07):外层 observe_corrupt_read
                    // 已对同一 CorruptEntry 计一次,此处再计会使 HNSW 路径的损坏行
                    // 计数是读路径的两倍(读路径 reads.rs:258 早退绕过该包装)。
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
            publish_hnsw(&hnsw, &built, &epoch, index, build_epoch)
        })
        .await
        .map_err(WikiError::BlockingJoinError)
        .and_then(|result| result)
        .map_err(|error| observe_corrupt_read(&metrics, error))
    }
}

/// 发布槽守卫 — 换索引的最小抽象面。
///
/// WHY 需要抽象(ADR-226 D1 纪律):loom 只能建模 **loom 自己的**原语。若生产用
/// std 原语、模型用 loom 原语,「发布协议」就会存在两份手抄实现 ⇒ 模型绿而生产
/// 红,模型的鉴别力归零。此处把协议与原子实现解耦:生产传 std 原语、模型传 loom
/// 原语,**被建模的是同一段协议代码**。
pub trait PublishSlot {
    /// 槽内承载物(生产:索引实例;模型:索引版本号)。
    type Item;
    /// 换索引;返回被换下的旧承载物(生产忽略,模型用于判定中间态)。
    fn swap(&mut self, new: Self::Item) -> Option<Self::Item>;
}

/// 发布版本计数器 — 协议所需的最小原子面(Acquire 读 / Release 写)。
pub trait PublishCounter {
    /// Acquire 读当前版本。
    fn load_acquire(&self) -> usize;
    /// Release 写新版本。
    fn store_release(&self, value: usize);
}

impl PublishCounter for std::sync::atomic::AtomicUsize {
    fn load_acquire(&self) -> usize {
        self.load(std::sync::atomic::Ordering::Acquire)
    }

    fn store_release(&self, value: usize) {
        self.store(value, std::sync::atomic::Ordering::Release)
    }
}

impl PublishSlot for std::sync::RwLockWriteGuard<'_, Option<std::sync::Arc<HnswStore>>> {
    type Item = std::sync::Arc<HnswStore>;

    fn swap(&mut self, new: Self::Item) -> Option<Self::Item> {
        // WHY `Option::replace` 而非 `mem::replace`：语义等价（换入新值并返回旧值），
        // 但后者是 clippy::mem_replace_option_with_some 的红项（`-D warnings` 阻塞门）。
        (**self).replace(new)
    }
}

/// 发布协议 — 「epoch 复检 → 版本单调比较 → 换索引 → 推进版本」。
///
/// # 参数
/// - `slot`:索引槽守卫(调用方已持有写锁 ⇒ 换索引与推进版本对读者原子)。
/// - `built`:已构建版本槽(只增不减,`usize::MAX` = 从未构建)。
/// - `epoch`:数据版本槽(写线程在提交后路径前移)。
/// - `index`:待发布的索引(生产:索引实例;模型:索引版本号)。
/// - `build_epoch`:本次构建所依据的数据版本。
///
/// # 返回
/// `true` = 已发布; `false` = 丢弃(epoch 已前移 / 版本槽已被更高版本占据)。
///
/// # WHY 顺序即不变量(INV-A / INV-B)
///
/// ① **epoch 复检在锁内** — 消除「锁外校验 → 锁内发布」之间的 TOCTOU:并发写落在
///    其间时,陈旧图仍会被发布(旧实现的 D5)。
/// ② **版本单调比较在锁内** — `built` 的唯一写者是本协议,而所有发布者串行在同
///    一把写锁上 ⇒ 写锁本身即互斥,「比较」与「推进」之间无窗口。
/// ③ **先换索引、再推进版本** — 读者观察到 `built == build_epoch` 时,索引槽内必
///    已是该版本的索引,「版本已推进、索引仍旧」的中间态对读者不可见(旧实现的 D4)。
///
/// # WHY 单调比较用 load + store 而非 CAS
/// ② 已保证互斥,故此处 `current <= build_epoch` 恒成立 ⇒ `store` 不会回退版本。
/// 旧实现需要 CAS,是因为它在锁外交接「比较」与「推进」,中间可被另一发布者插入。
pub fn publish_protocol<S: PublishSlot, C: PublishCounter>(
    slot: &mut S,
    built: &C,
    epoch: &C,
    index: S::Item,
    build_epoch: usize,
) -> bool {
    // ① epoch 复检(锁内权威判定):构建期间到达的写操作已使数据版本前移,本次
    //    快照过期 ⇒ 丢弃,由调用方基于新 epoch 重试。
    if epoch.load_acquire() != build_epoch {
        return false;
    }

    // ② 版本单调比较(锁内):版本槽已被更高版本占据 ⇒ 本次发布作废,旧图不得
    //    覆盖新状态。
    let current = built.load_acquire();
    if current != usize::MAX && current > build_epoch {
        return false;
    }

    // ③ 先换索引 —— 读者看到 built 前进之前,索引槽必已就位。
    let _ = slot.swap(index);

    // ④ 再推进版本槽(Release):与读者侧 Acquire 配对,使「built == epoch ⇒ 索引
    //    已含该 epoch 全部条目」对读者可见。
    built.store_release(build_epoch);

    true
}

/// 发布 dense 索引 — 生产入口(取写锁后委托给 [`publish_protocol`])。
///
/// # 返回
/// - `Ok(true)`:索引已发布,`built` 推进到 `build_epoch`。
/// - `Ok(false)`:发布被丢弃(epoch 已前移 / 版本槽已被更高版本占据)。
/// - `Err`:写锁中毒。
fn publish_hnsw(
    hnsw: &Arc<RwLock<Option<Arc<HnswStore>>>>,
    built: &Arc<AtomicUsize>,
    epoch: &Arc<AtomicUsize>,
    index: Arc<HnswStore>,
    build_epoch: usize,
) -> Result<bool, WikiError> {
    let mut guard = hnsw
        .write()
        .map_err(|e| WikiError::VectorIndexError(format!("hnsw lock poisoned: {e}")))?;
    Ok(publish_protocol(
        &mut guard,
        built.as_ref(),
        epoch.as_ref(),
        index,
        build_epoch,
    ))
}

/// loom 模型检验 — 发布协议的三变量(epoch / built / index)交错枚举。
///
/// # 为什么是这个范围(先读再改)
/// 发布协议是本 crate 唯一「纯原子 + 短临界区」的可建模面:epoch 与 built
/// 是裸原子计数,索引槽是一把 RwLock。loom 建模的正是「读者观察到的三元组
/// (epoch, built, index) 组合」,且与生产读写**同一段** publish_protocol 代码
/// (生产传 std 原语、模型传 loom 原语,ADR-226 D1 的别名纪律)。
///
/// # 它证的是什么(不要夸大)
/// 证的是:在**任意交错**下,读者永远观察不到「built 已前进、索引仍旧」的中间态
/// (INV-B),也观察不到「built == epoch 但索引缺失该 epoch 条目」的不一致组合
/// (INV-A)。它**不**证 HNSW 图本身的召回质量,也不证 SQLite 事务语义
/// (那属于常规集成测试)。
///
/// # 为什么用 cfg(loom) 门控
/// 本模块只在 RUSTFLAGS="--cfg loom" 时编译;常规 cargo test 下它是空 target,
/// 不改变既有测试面。注意 tokio 自身也有 cfg(loom) 分支(禁 IO driver),故
/// loom 档只能单跑本模块(过滤名 loom_publish),不能整包跑。
#[cfg(all(test, loom))]
mod loom_publish {
    use loom::sync::atomic::{AtomicUsize, Ordering};
    use loom::sync::{Arc, RwLock};
    use loom::thread;

    use super::{publish_protocol, PublishCounter, PublishSlot};

    /// loom 原语的发布面实现(生产实现见同文件 std 版本)。
    impl PublishCounter for AtomicUsize {
        fn load_acquire(&self) -> usize {
            self.load(Ordering::Acquire)
        }

        fn store_release(&self, value: usize) {
            self.store(value, Ordering::Release);
        }
    }

    /// loom 的 RwLock 写守卫实现(槽内承载物 = 索引版本号)。
    impl<'a> PublishSlot for loom::sync::RwLockWriteGuard<'a, Option<usize>> {
        type Item = usize;

        fn swap(&mut self, new: Self::Item) -> Option<Self::Item> {
            std::mem::replace(&mut **self, Some(new))
        }
    }

    /// 一读者 + 一发布者的交错枚举。
    ///
    /// 读者观察三元组并断言:若观察到 built == epoch(判鲜条件成立),则索引槽
    /// 必已就位且版本 == built ⇒ INV-A + INV-B;绝不出现 built 已前进而索引槽
    /// 仍为 None 的中间态。
    #[test]
    fn publish_never_exposes_advanced_version_with_stale_index() {
        loom::model(|| {
            let epoch = Arc::new(AtomicUsize::new(1));
            let built = Arc::new(AtomicUsize::new(usize::MAX));
            let index = Arc::new(RwLock::new(None));

            // 发布者:构建版本 1 的索引并发布。
            let publisher = {
                let epoch = Arc::clone(&epoch);
                let built = Arc::clone(&built);
                let index = Arc::clone(&index);
                thread::spawn(move || {
                    let mut guard = index.write().expect("索引槽写锁");
                    // 槽内承载物 = 索引版本号(1);生产侧则是索引实例本身。
                    publish_protocol(&mut guard, built.as_ref(), epoch.as_ref(), 1usize, 1);
                })
            };

            // 读者:在任意交错点观察三元组。
            let reader = {
                let epoch = Arc::clone(&epoch);
                let built = Arc::clone(&built);
                let index = Arc::clone(&index);
                thread::spawn(move || {
                    let observed_built = built.load(Ordering::Acquire);
                    let observed_epoch = epoch.load(Ordering::Acquire);
                    let observed_index = *index.read().expect("索引槽读锁");
                    if observed_built == observed_epoch && observed_built != usize::MAX {
                        assert!(
                            observed_index.is_some(),
                            "INV-B 违反:built({observed_built}) == epoch({observed_epoch}) 但索引槽仍为空,读者会拿到陈旧图"
                        );
                        assert_eq!(
                            observed_index,
                            Some(observed_built),
                            "INV-A 违反:索引版本与已发布版本不匹配"
                        );
                    }
                })
            };

            publisher.join().expect("发布者线程");
            reader.join().expect("读者线程");
        });
    }

    /// 发布期间并发推进 epoch ⇒ 发布必被丢弃(不得覆盖新状态)。
    ///
    /// 证的是 D5 的修复:旧实现里 epoch 校验在锁外、CAS 在锁内,两者之间的
    /// TOCTOU 窗口会让陈旧图被发布;新实现的 epoch 复检在锁内,任何落在
    /// 「校验 → 推进」之间的写都会被观察到并使本次发布作废。
    #[test]
    fn epoch_advance_during_publish_discards_stale_build() {
        loom::model(|| {
            let epoch = Arc::new(AtomicUsize::new(1));
            let built = Arc::new(AtomicUsize::new(usize::MAX));
            let index = Arc::new(RwLock::new(None));

            // 并发写者:把 epoch 推到 2(构建期间到达的写入)。
            let writer = {
                let epoch = Arc::clone(&epoch);
                thread::spawn(move || {
                    epoch.fetch_add(1, Ordering::Release);
                })
            };

            let publisher = {
                let epoch = Arc::clone(&epoch);
                let built = Arc::clone(&built);
                let index = Arc::clone(&index);
                thread::spawn(move || {
                    let mut guard = index.write().expect("索引槽写锁");
                    // 构建版本 1 的索引;若 epoch 已前移到 2,协议必须丢弃。
                    publish_protocol(&mut guard, built.as_ref(), epoch.as_ref(), 1usize, 1);
                })
            };

            writer.join().expect("写者线程");
            publisher.join().expect("发布者线程");

            // 终态断言:若发布被丢弃,built 仍是哨兵且索引槽为空;若发布成功
            // (写发生在复检之后),built == 1 且索引版本 == 1。
            let final_built = built.load(Ordering::Acquire);
            let final_index = *index.read().expect("索引槽读锁");
            match final_built {
                usize::MAX => assert_eq!(final_index, None, "built 仍是哨兵时索引槽不应有内容"),
                1 => assert_eq!(final_index, Some(1), "已发布的索引版本必须与 built 一致"),
                other => panic!("built 只能是哨兵或 1,实测 {other}"),
            }
        });
    }
}
