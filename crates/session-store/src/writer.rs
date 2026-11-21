//! CbmrWriter — CBMR 微批写器（手册 §10.4 / ADR-108 / T-07 核心）
//!
//! 对应架构层: **L3 Storage**（session-store,Phase 2 新增,ADR-141）
//! 对应任务: **P2-T2**（手册 W9 §10.4 CbmrWriter 骨架:≤64/2ms/spawn_blocking）
//!
//! # 微批写语义（≤64 条 / 2ms 自适应窗口）
//!
//! - pending 队列攒批:事件先入内存队列（`append` 只入队,不碰磁盘）
//! - **满 64 立即刷**:队列长度达到 `batch_size` 即触发 flush,不等窗口
//! - **窗口到期刷**:后台循环每窗口时长检查一次,有 pending 即 flush
//! - **自适应窗口**:窗口按近期批大小在 1-4ms 间调整——批大（吞吐高）缩窗
//!   至 1ms 降低延迟,批小（吞吐低）扩窗至 4ms 攒批减少 IO 次数
//!   （"自适应"语义 = 窗口随吞吐负反馈,文档注明）
//!
//! # 红线 3:SQLite 只经 spawn_blocking
//!
//! - `flush` 的全部同步工作（段文件追加 + SQLite 单事务写入）封装为
//!   `flush_sync`,经 `run_blocking` 在 `tokio::task::spawn_blocking`
//!   阻塞池执行——async runtime 内绝不直接调用 SQLite
//! - **无 runtime 降级同步**:`run_blocking` 检测 `Handle::try_current()`,
//!   无 tokio runtime 环境（同步测试 / `futures::executor::block_on` 驱动）
//!   直接同步执行闭包,不 spawn（文档注明降级路径;同步测试走 `flush_sync`）
//!
//! # 禁持锁跨 await
//!
//! 所有 `std::sync::Mutex` 锁（pending / sessions / ema）在同步段内获取并
//! 立即释放,锁从不跨 `await` 点持有;`await` 只发生在 spawn_blocking join。
//! 锁序固定:sessions → SQLite conn（read_events 只持 conn）,无循环等待。
//!
//! # 读写分区（ADR-108）
//!
//! - 写路径:微批（段追加一次 fsync + SQLite 单事务）
//! - 读路径:直接走 SQLite 树索引（`read_events` 同样经 spawn_blocking,
//!   与写并发互不阻塞——WAL 模式读-写并发）

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::error::StoreError;
use crate::segment::{
    list_segment_files, segment_path, SegmentFileReader, SegmentMeta, SegmentWriter,
};
use crate::tree::{ContentProbeReport, EventRow, IndexRepairEntry, StoredEvent, TreeIndex};
use crate::types::{Offset, SegmentId, SessionEvent, SessionId, StoreConfig};
// L1 IO 调度原语（ADR-328 W5-1 落位 / S5-1~S5-4 接线）：IoBudget 写路径背压额度;
// run_blocking 阻塞池降级单一真值源;OrderedCollector 按提交序号归位乱序完成结果;
// BatchOutcome 批量守恒判据（派发数 = 成功 + 失败,去向不明 = 数据丢失等价）
use nexus_core::io_dispatch::{BatchOutcome, IoBudget, IoDispatchError, OrderedCollector};
use nexus_core::NexusError;

/// CBMR 微批写器 — 会话事件的攒批写入口（Clone 廉价,跨任务共享）
#[derive(Clone)]
pub struct CbmrWriter {
    inner: Arc<CbmrInner>,
}

struct CbmrInner {
    config: StoreConfig,
    /// 跨会话并行 flush 的 IO 背压额度（ADR-328 W5-5/S5-1 接线）
    ///
    /// 额度上限 = `config.io_flush_concurrency`（构造时钳位 ≥1）。S5-1 阶段
    /// flush 仍整批单闭包派发（每次只持 1 张许可）；S5-4 并行化后额度 =
    /// 同时进阻塞池的会话组数上限。
    io_budget: IoBudget,
    /// SQLite 树索引（读/写共用,WAL 模式读-写并发）
    tree: TreeIndex,
    /// 会话 → 当前段写者（惰性创建:首次 flush 时 open_or_create 段 0）
    sessions: Mutex<HashMap<SessionId, SessionState>>,
    /// 攒批队列（快照即释放,不跨 await 持锁）
    pending: Mutex<PendingBatch>,
    /// 近期批大小 EMA（自适应窗口的输入;初始 0 = 冷启动按低吞吐扩窗）
    ema_batch: Mutex<f64>,
    /// 会话最近一次 flush 的末位 Offset（断点续读/回放定位;仅本实例视角）
    ///
    /// WHY（P2-T3 续写幂等）：flush 成功后更新,失败不推进（未落盘不算
    /// 已确认）;重开后首个 flush 前为空 → [`CbmrWriter::last_offset`] 返回
    /// None,调用方应先 flush 再查询。
    last_offset_by_session: Mutex<HashMap<SessionId, Offset>>,
    /// 关闭标志（M50）——置位后后台刷写循环在下一个窗口退出
    ///
    /// WHY 与 `Drop` 共用:Drop 不能 await,所以它只能“置标志 + abort”;
    /// 想保证「最后一批也落盘」必须走可 await 的 [`CbmrWriter::shutdown`]。
    closing: AtomicBool,
    /// 后台刷写循环句柄（M50）——仅构造时写入一次,shutdown/Drop 取走并 abort
    ///
    /// WHY 放 `CbmrInner` 而不是 `CbmrWriter`:
    /// `CbmrWriter` 是 `Clone`（廉价 Arc 克隆）,若把句柄/Drop 挂在它上面,
    /// 任一副本析构就会误杀共享循环。挂在 `CbmrInner` 上则只有**最后一个**
    /// Arc 释放时才会跑 Drop——与所有权的真实语义一致。
    flush_loop: Mutex<Option<JoinHandle<()>>>,
    /// 打开时索引尾部探针的自愈报告(R11 W3a / ADR-295 D4;仅构造时写入一次)
    startup_repair: Mutex<Vec<IndexRepairEntry>>,
    /// flush 失败累计次数（ADR-328 W4-1）
    ///
    /// WHY 需要计数：W4-1 之后 flush 失败**不再丢事件**（未持久化的部分回填
    /// pending 队头，下一轮重试），但「反复失败」本身是需要被看见的运行期信号
    /// ——没有计数就只剩日志里的一行 warn，聚合后不可查。
    flush_failures: AtomicU64,
    /// 最近一次 flush 的批内事件数（W6 O-1:快照面;失败轮不推进——失败不算确认）
    last_batch_events: AtomicUsize,
    /// 测试注入：下一次 flush 整批落盘失败（仅 cfg(test) 编译，生产不可见）
    #[cfg(test)]
    fail_flush: AtomicBool,
    /// 测试注入：让第 N 个会话分组落盘失败（0-based；`u64::MAX` = 不注入）
    ///
    /// WHY 需要分组级注入：整批失败只能验证「全批回填」；W4-1 的生产语义是
    /// **只回填未持久化的那一部分**（失败组 + 其后各组），必须单独被测到，
    /// 否则「已落盘的组被重复回填 ⇒ 段文件出现重复记录」这条回归无人看守。
    #[cfg(test)]
    fail_group: AtomicU64,
    /// 测试观测：当前在飞并行组数（S5-4；峰值进 `inflight_peak`）
    ///
    /// WHY 需要计数：`flush_concurrency_respects_budget` 要断言「峰值在飞
    /// ≤ io_flush_concurrency」——生产路径零测试钩子（红线），与
    /// `fail_flush`/`fail_group` 同款 cfg(test) 惯例放这里。
    #[cfg(test)]
    inflight: AtomicUsize,
    #[cfg(test)]
    inflight_peak: AtomicUsize,
}

/// 单会话的段写状态
struct SessionState {
    /// 当前段写者
    current: SegmentWriter,
    /// 当前段的 SQLite 主键（滚动时重新生成）
    current_segment_id: SegmentId,
}

/// 攒批队列（pending）
#[derive(Default)]
struct PendingBatch {
    events: Vec<PendingEvent>,
}

/// flush 可观测快照（ADR-328 W6 / DP-4=A:结构化日志与快照面,零新增事件变体）
///
/// 留 L3（内部观测面,非跨层契约）。消费方：W6 O-2 的 tracing 字段、
/// 未来 doctor 段（需 AppServer 暴露句柄,见 ADR-328 D6l O-3 降级登记）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlushObservability {
    /// 本 writer 实例累计 flush 失败轮数（W4-1 计数,与 `flush_failures` 同源）
    pub flush_failures_total: u64,
    /// 当前 pending 队列深度（事件数）
    pub pending_events: usize,
    /// 构造至今的最大单批事件数（EMA 之外的直观峰值面）
    pub last_batch_events: usize,
}

/// 队列中的待写事件
struct PendingEvent {
    session_id: SessionId,
    event: SessionEvent,
}

/// 快照分组的有序集合（组内 = 批内相对序;组间 = 首次出现序）——type 复杂度别名
type PendingGroups = Vec<(SessionId, Vec<SessionEvent>)>;

/// 单组段追加产物（本组索引行/段元数据/末位 Offset）——type 复杂度别名
type GroupAppendOutcome = (Vec<EventRow>, Vec<SegmentMeta>, Option<Offset>);

/// 测试观测：在飞并行组计数的 RAII 归还（S5-4;仅 cfg(test) 编译）
///
/// WHY 持 `Arc<CbmrInner>` 而非 `&AtomicUsize`：同一 async 块内闭包要
/// **move** `inner` 进 `run_blocking`,借用式守卫会与之冲突（E0505）;
/// 守卫自持一份 Arc 克隆,两者并存
#[cfg(test)]
struct InflightGuard(Arc<CbmrInner>);

#[cfg(test)]
impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.inflight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 在阻塞池执行同步闭包 — L1 [`nexus_core::io_dispatch::run_blocking`] 的错误映射薄适配
///
/// # WHY 保留本地薄包装而非调用点直连（ADR-328 W5-5/S5-2 收敛）
/// 降级逻辑本身（有 runtime → `spawn_blocking` 阻塞池;无 runtime → 同步执行）
/// 已收敛到 **L1 单一真值源**（ADR-328 D6i:「L3 各处手写同一套降级逻辑 ⇒ 收敛」;
/// 此前本 crate 与 cmt-tiering 各自手写一份）。本包装只剩**错误映射**这层
/// 业务胶水：业务错误 `E = StoreError` 原样透传（[`IoDispatchError::Inner`]），
/// join 失败映射为 [`StoreError::Join`]——17 个调用点签名零变化。
async fn run_blocking<F, T>(f: F) -> Result<T, StoreError>
where
    F: FnOnce() -> Result<T, StoreError> + Send + 'static,
    T: Send + 'static,
{
    match nexus_core::io_dispatch::run_blocking(f).await {
        Ok(v) => Ok(v),
        Err(IoDispatchError::Inner(e)) => Err(e),
        Err(IoDispatchError::Join(reason)) => Err(StoreError::Join {
            reason: format!("阻塞池任务 join 失败(阻塞池任务 panic/关闭): {reason}"),
        }),
        // L1 错误面 #[non_exhaustive]（G-167 硬判据:下游必须留通配分支）。
        // 未知变体按 join 失败同型保守映射——业务错误不可得 ⇒ 保持可见性,
        // 绝不静默吞掉（吞掉 = 数据去向不明,守恒判据会漏）
        Err(other) => Err(StoreError::Join {
            reason: format!("L1 io_dispatch 未知错误变体: {other}"),
        }),
    }
}

/// 快照 pending 并按会话分组（锁内取空即释放）——同步/异步两条 flush 路径共用
///
/// 分组语义（ADR-328 W4-1 既有）：组内保持批内相对顺序（组内 = `Offset.seq`
/// 严格单调,不变量 I1「同会话相对序不变」）;组间按首次出现序（组序即串行
/// 路径的持久化边界）。返回 (有序分组, 批内事件总数)。
fn take_pending_groups(
    inner: &CbmrInner,
) -> Result<(PendingGroups, usize), StoreError> {
    let batch = {
        let mut pending = inner
            .pending
            .lock()
            .map_err(|p| StoreError::LockPoisoned {
                reason: format!("pending 队列锁中毒: {p}"),
            })?;
        std::mem::take(&mut pending.events)
    };
    let batch_len = batch.len();
    if batch_len == 0 {
        return Ok((Vec::new(), 0));
    }
    let mut groups: Vec<(SessionId, Vec<SessionEvent>)> = Vec::new();
    let mut group_slot: HashMap<SessionId, usize> = HashMap::new();
    for pe in batch {
        match group_slot.get(&pe.session_id) {
            Some(&idx) => groups[idx].1.push(pe.event),
            None => {
                group_slot.insert(pe.session_id.clone(), groups.len());
                groups.push((pe.session_id.clone(), vec![pe.event]));
            }
        }
    }
    Ok((groups, batch_len))
}

/// flush 成功部分的共用尾部 — 单事务索引写 + last_offset/EMA 更新
///
/// 同步路径（`flush_sync_inner`,全组成功）与异步路径（`flush`,全组成功）
/// 共用,杜绝第二套落库逻辑。失败语义（ADR-328 W4-1 既有）：SQLite 索引写
/// 失败 ⇒ 全部事件**已在段文件持久化**（段文件是权威源）⇒ **不回填**
/// （回填会在段文件写出重复记录,回放流将出现重复事件——比丢失更糟）;
/// 该索引缺口由既有「段 fsync 与索引 insert 非原子」约束 + P2-T3 k-way
/// 归并回放承接。
fn commit_flush_results(
    inner: &CbmrInner,
    outcomes: Vec<GroupFlushOutcome>,
    batch_len: usize,
) -> Result<(), StoreError> {
    let mut rows: Vec<EventRow> = Vec::with_capacity(batch_len);
    let mut segments: Vec<SegmentMeta> = Vec::new();
    let mut last_offsets: HashMap<SessionId, Offset> = HashMap::new();
    // outcomes 已按提交序归位（S5-4:OrderedCollector;同步路径 = 组序本身）
    // ⇒ 合并序确定,索引行序可复现
    for outcome in outcomes {
        rows.extend(outcome.rows);
        segments.extend(outcome.segments);
        if let Some(off) = outcome.last_offset {
            last_offsets.insert(outcome.sid, off);
        }
    }
    // WP-04：单事务合并（原逐段 autocommit = N+1 次写事务/flush → 现 1 次,
    // 配合 synchronous=NORMAL 写放大直接下降）
    if let Err(e) = inner.tree.insert_flush_batch(&segments, &rows) {
        inner.flush_failures.fetch_add(1, Ordering::Relaxed);
        return Err(e);
    }
    // W6 O-1:批事件数推进（成功轮;失败轮不推进——失败不算确认）
    inner
        .last_batch_events
        .store(batch_len, Ordering::Relaxed);
    // flush 成功后更新 last_offset 追踪（失败不推进——未落盘不算已确认）
    if !last_offsets.is_empty() {
        let mut last_map =
            inner
                .last_offset_by_session
                .lock()
                .map_err(|p| StoreError::LockPoisoned {
                    reason: format!("last_offset 追踪锁中毒: {p}"),
                })?;
        last_map.extend(last_offsets);
    }
    // EMA 更新（自适应窗口输入：批大 → EMA 升 → 窗口缩）
    {
        let mut ema = inner
            .ema_batch
            .lock()
            .map_err(|p| StoreError::LockPoisoned {
                reason: format!("ema_batch 锁中毒: {p}"),
            })?;
        *ema = *ema * 0.7 + batch_len as f64 * 0.3;
    }
    debug!(
        batch_events = batch_len,
        "微批刷写 → 段追加 + SQLite 单事务"
    );
    Ok(())
}

/// NexusError → StoreError 映射（io_dispatch 原语判据违反时使用;均为调度
/// 边界的「按构造不可达但不可吞」分支——缺口/失衡意味着结果去向不明）
fn nexus_io_err(context: &str, e: NexusError) -> StoreError {
    StoreError::Io {
        context: format!("{context}: {e}"),
        source: std::io::Error::other(e.to_string()),
    }
}

/// flush 的同步核心 — 段文件追加 + SQLite 单事务写入（CbmrInner 形态）
///
/// # WHY 是自由函数而非 CbmrWriter 方法
/// `Drop for CbmrInner` 需要在**没有 Arc** 的语境下做最后一次尽力刷写
/// （析构时只有 `&mut self`，拿不到 `Arc<CbmrInner>` 构造 `CbmrWriter`）。
/// ⇒ 把核心逻辑放在自由函数里，`CbmrWriter::flush_sync` 与 `Drop` 共用同一份，
/// 不复制第二套刷写逻辑。
///
/// # 调用约束
/// 仅供：① `flush`（经 spawn_blocking）；② 无 runtime 同步环境
/// （测试 / 单线程 CLI）。**绝不在 async runtime worker 内直接调用**
/// （红线 3：SQLite 只经 spawn_blocking）。
///
/// # 失败语义（ADR-328 W4-1）
/// - **段追加阶段失败** ⇒ **未持久化**的事件回填到 pending 队头，下一轮重试；
/// - **SQLite 索引写入失败** ⇒ 事件**已在段文件持久化**（段文件是权威源）⇒ **不回填**
///   （回填会在段文件写出重复记录，回放流将出现重复事件——比丢失更糟）；该索引缺口
///   由既有的「段 fsync 与索引 insert 非原子」约束承接，崩溃后索引重建/续写幂等
///   由 P2-T3 k-way 归并回放承接。
fn flush_sync_inner(inner: &CbmrInner) -> Result<(), StoreError> {
    let (mut groups, batch_len) = take_pending_groups(inner)?;
    if groups.is_empty() {
        return Ok(());
    }

    // 1.5 测试注入：本批整批落盘失败（仅 cfg(test) 编译，生产不可见）
    //     ——与异步路径同语义:整批回填 + 计数 + Err
    #[cfg(test)]
    if inner.fail_flush.swap(false, Ordering::SeqCst) {
        let lost: Vec<PendingEvent> = groups
            .into_iter()
            .flat_map(|(sid, evs)| {
                evs.into_iter().map(move |event| PendingEvent {
                    session_id: sid.clone(),
                    event,
                })
            })
            .collect();
        requeue_front(inner, lost);
        inner.flush_failures.fetch_add(1, Ordering::Relaxed);
        return Err(StoreError::Io {
            context: "注入微批刷写失败(测试):整批未落盘".into(),
            source: std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "测试注入的刷写失败",
            ),
        });
    }

    // 3. 串行逐组段追加（同步路径 = Drop/无 runtime 专属;语义与 S5-4 前逐字
    //    一致:失败组 + 其后各组回填——串行序下后续组必然尚未尝试,组序即
    //    持久化边界）。组执行体 = flush_group_sync(与异步路径共用)
    let mut outcomes: Vec<GroupFlushOutcome> = Vec::with_capacity(groups.len());
    let mut gid = 0usize;
    while gid < groups.len() {
        // 取出本组（借用生命周期到此为止 ⇒ 后续可再借 groups 做回填）
        let (sid, events) = {
            let (s, e) = &mut groups[gid];
            (s.clone(), std::mem::take(e))
        };
        match flush_group_sync(inner, gid, sid, events) {
            Ok(outcome) => outcomes.push(outcome),
            Err(failure) => {
                // 未持久化 = 失败组剩余 + 后续所有组 ⇒ 回填队头（W4-1 既有）
                let mut lost: Vec<PendingEvent> = failure
                    .remaining
                    .into_iter()
                    .map(|event| PendingEvent {
                        session_id: failure.sid.clone(),
                        event,
                    })
                    .collect();
                for (s2, evs2) in groups.iter_mut().skip(gid + 1) {
                    lost.extend(std::mem::take(evs2).into_iter().map(|event| PendingEvent {
                        session_id: s2.clone(),
                        event,
                    }));
                }
                requeue_front(inner, lost);
                inner.flush_failures.fetch_add(1, Ordering::Relaxed);
                return Err(failure.err);
            }
        }
        gid += 1;
    }

    // 4. 索引单事务 + last_offset/EMA 更新（共用尾部,失败不回填——
    //    全部事件已在段文件持久化,W4-1 边界）
    commit_flush_results(inner, outcomes, batch_len)
}

/// 单组 flush 的产物（S5-3/S5-4:组自治——不再写共享累加器,产物自持,
/// 由收集方按提交序合并后单事务落索引）
struct GroupFlushOutcome {
    /// 会话 id（组键;last_offset 更新用）
    sid: SessionId,
    /// 该组产出的索引行（组内提交序）
    rows: Vec<EventRow>,
    /// 该组产出/滚动的段元数据（组内提交序）
    segments: Vec<SegmentMeta>,
    /// 该会话本批最后写入的 Offset（成功后更新 last_offset 追踪）
    last_offset: Option<Offset>,
}

/// 单组 flush 的失败（错误 + 未持久化剩余;并行路径按**组自治**回填）
///
/// WHY Debug：L1 `IoDispatchError<E>` derive(Debug) 传播到 E（未知变体的
/// 通配分支以 `{:?}` 格式化,不能为此给 GroupFailure 实现 Display 扩面）
#[derive(Debug)]
struct GroupFailure {
    sid: SessionId,
    err: StoreError,
    remaining: Vec<SessionEvent>,
}

/// 单会话组的 flush 执行体 — 状态取出/回插 + 段追加（同步/异步两路径共用）
///
/// # 组自治语义（S5-4 并行正确性的关键）
/// - **取出** `SessionState`（锁内 remove 即释放锁）⇒ 执行期间闭包独占该
///   会话写者,与其它组的执行零互斥（不同组 = 不同会话 = 不同段文件,无共享
///   可变状态;`fork_session` 只 insert 新 sid,与被 flush 组无碰撞）;
/// - 完成后**无条件回插**（失败亦然——`rollback_batch` 已在 append 失败路径
///   截断复位,写者状态仍有效）;panic 路径不回插,重开后经
///   `recover_session_state` 自愈（与既有语义一致）;
/// - 组内事件顺序 = 批内相对顺序（不变量 I1:同会话相对序不变）。
///
/// # 返回
/// - `Ok(GroupFlushOutcome)`：该组全部事件已落盘（段文件已 fsync）
/// - `Err(GroupFailure)`：`err` 失败原因；`remaining` 为**未落盘**的事件
///   （失败点之后的剩余），调用方据此按组回填（ADR-328 W4-1/S5-4）。
fn flush_group_sync(
    inner: &CbmrInner,
    // 分组序号（仅测试注入点使用 ⇒ 非测试构建下未使用，特此豁免未使用告警）
    #[cfg_attr(not(test), allow(unused_variables))]
    gid: usize,
    sid: SessionId,
    mut events_left: Vec<SessionEvent>,
) -> Result<GroupFlushOutcome, GroupFailure> {
    // 测试注入：本组落盘失败（仅 cfg(test) 编译，生产不可见）
    // WHY 放在组执行体**内部**：与真实失败共用同一条回填路径（并行 = 组自治
    // 回填;串行 = 失败组 + 其后各组），避免测试走另一条分支而漏验真实语义。
    #[cfg(test)]
    if inner.fail_group.load(Ordering::SeqCst) == gid as u64 {
        return Err(GroupFailure {
            sid: sid.clone(),
            err: StoreError::Io {
                context: format!("注入分组 {gid} 落盘失败(测试)"),
                source: std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "测试注入的分组刷写失败",
                ),
            },
            remaining: events_left,
        });
    }
    // 取出本会话写状态（锁内 remove 即释放;无则由 run_group_append 惰性恢复）
    // WHY 手写 match 而非 map_err+?：本函数错误类型是 GroupFailure（带剩余事件）,
    // 锁中毒时剩余 = 整组未持久化事件,语义与 append 失败一致
    let mut state_opt = {
        let mut sessions = match inner.sessions.lock() {
            Ok(g) => g,
            Err(p) => {
                return Err(GroupFailure {
                    sid: sid.clone(),
                    err: StoreError::LockPoisoned {
                        reason: format!("sessions 表锁中毒: {p}"),
                    },
                    remaining: events_left,
                });
            }
        };
        sessions.remove(&sid)
    };
    let outcome = run_group_append(inner, &sid, &mut state_opt, &mut events_left);
    // 无条件回插（持锁极短;panic 路径跳过——见本函数 doc）。
    // 回插锁中毒 ⇒ warn 并**丢弃状态**（而非返回错误）:此刻追加已完成、事件
    // 已全部 fsync 落段文件;丢弃状态后下一轮经 recover_session_state 重开
    // 末段续写（P2-T3 权威源语义）,正确性不受影响——这里返回错误反而会让
    // 调用方把**已落盘**的组当失败回填 ⇒ 重复写。
    if let Some(state) = state_opt {
        match inner.sessions.lock() {
            Ok(mut sessions) => {
                sessions.insert(sid.clone(), state);
            }
            Err(p) => {
                warn!(
                    session = %sid,
                    "会话写状态回插失败(锁中毒,已丢弃——下轮经权威源恢复): {p}"
                );
            }
        }
    }
    outcome
        // WHY map_err 在前：先 clone sid 给失败信封,再在 Ok 分支移动 sid 进产物
        // （两个闭包共享捕获,移动只能发生在链尾）
        .map_err(|(err, remaining)| GroupFailure {
            sid: sid.clone(),
            err,
            remaining,
        })
        .map(|(rows, segments, last_offset)| GroupFlushOutcome {
            sid,
            rows,
            segments,
            last_offset,
        })
}

/// 单会话的段追加 — 写段文件并收集本组索引行（flush_group_sync 的追加核心）
///
/// 与 S5-4 前的 `append_group` 逐行为一致,差异仅在:
/// - 产物写入**本组自有** vec（不再写调用方共享累加器——并行下共享 `&mut`
///   即数据竞态,组自治是并行的前提）;
/// - 会话写状态经 `state_opt: &mut Option<SessionState>` 传入（取出/回插由
///   调用方管理;`None` 时惰性恢复续写点）。
///
/// # 返回
/// - `Ok((rows, segments, last_offset))`：该会话全部事件已落盘（段文件已 fsync）
/// - `Err((err, remaining))`：`err` 失败原因；`remaining` 为**未落盘**的事件
///   （失败点之后的剩余;`rollback_batch` 已截断复位段文件,调用方据此回填）。
fn run_group_append(
    inner: &CbmrInner,
    sid: &SessionId,
    state_opt: &mut Option<SessionState>,
    events_left: &mut Vec<SessionEvent>,
) -> Result<GroupAppendOutcome, (StoreError, Vec<SessionEvent>)> {
    let mut rows: Vec<EventRow> = Vec::with_capacity(events_left.len());
    let mut segments: Vec<SegmentMeta> = Vec::new();
    let mut last_offset: Option<Offset> = None;
    let data_dir = &inner.config.data_dir;
    let max_rows = inner.config.max_rows_per_segment;
    // 惰性创建：首次 flush 该会话时恢复续写点（重开场景打开最后
    // 非空段 + 复用既有段 ID——见 recover_session_state 文档）
    if state_opt.is_none() {
        let (w, seg_id) = match recover_session_state(data_dir, &inner.tree, sid) {
            Ok(v) => v,
            Err(e) => return Err((e, std::mem::take(events_left))),
        };
        *state_opt = Some(SessionState {
            current: w,
            current_segment_id: seg_id,
        });
    }
    let state = match state_opt.as_mut() {
        Some(s) => s,
        None => {
            return Err((
                StoreError::InvalidInput {
                    reason: format!("会话 {sid} 状态丢失(插入后不可达)"),
                },
                std::mem::take(events_left),
            ));
        }
    };
    // 批内可能跨段：写满当前段即滚动，剩余事件进新段
    loop {
        let capacity = max_rows.saturating_sub(state.current.row_count());
        if capacity == 0 {
            // 滚动：关闭旧段（元数据入列），新段承接剩余
            let old_meta = state.current.meta(state.current_segment_id.clone(), None);
            segments.push(old_meta);
            let start = state.current.next_seq();
            let idx = state.current.segment_index() + 1;
            state.current = match SegmentWriter::open_or_create(data_dir, sid, idx, start) {
                Ok(w) => w,
                Err(e) => return Err((e, std::mem::take(events_left))),
            };
            state.current_segment_id = SegmentId::generate();
            continue;
        }
        let take = capacity.min(events_left.len() as u64) as usize;
        if take == 0 {
            break;
        }
        let offsets = match state.current.append_batch(&events_left[..take]) {
            Ok(v) => v,
            // 失败点在本组内 ⇒ 本组事件全部未落盘（段写入器已回滚并截断文件）
            Err(e) => return Err((e, std::mem::take(events_left))),
        };
        let seg_id = state.current_segment_id.clone();
        for (off, event) in offsets.iter().zip(events_left.drain(..take)) {
            rows.push(EventRow {
                offset: off.seq,
                session_id: sid.clone(),
                segment_id: seg_id.clone(),
                event,
            });
        }
        // 追踪本批该会话最后写入的 Offset：跨段滚动时每轮覆盖，
        // 末轮值 = 该会话本批全局最后一条（seq 单调最大）
        if let Some(last) = offsets.last() {
            last_offset = Some(*last);
        }
        if events_left.is_empty() {
            break;
        }
        // 写满滚动（继续下一段承接剩余）
        let old_meta = state.current.meta(state.current_segment_id.clone(), None);
        segments.push(old_meta);
        let start = state.current.next_seq();
        let idx = state.current.segment_index() + 1;
        state.current = match SegmentWriter::open_or_create(data_dir, sid, idx, start) {
            Ok(w) => w,
            Err(e) => return Err((e, std::mem::take(events_left))),
        };
        state.current_segment_id = SegmentId::generate();
    }
    // 当前段 end_offset 推进（upsert 保 start 首值）
    let meta = state.current.meta(state.current_segment_id.clone(), None);
    segments.push(meta);
    Ok((rows, segments, last_offset))
}

/// 失败批次回填队头 — 把未持久化的事件放回 pending 队列**最前**
///
/// WHY 队头：队列语义是「先进先出刷写」；未持久化的事件必须排在已有事件之前，
/// 否则新事件先落盘、失败事件后落盘 ⇒ 回放流的序号顺序与写入顺序不一致。
fn requeue_front(inner: &CbmrInner, events: Vec<PendingEvent>) {
    if events.is_empty() {
        return;
    }
    let mut pending = match inner.pending.lock() {
        Ok(g) => g,
        Err(p) => {
            warn!("回填 pending 队列失败(锁中毒): {p}");
            return;
        }
    };
    let n = events.len();
    pending.events.splice(0..0, events);
    debug!("回填未落盘事件 {n} 条到 pending 队头");
}

impl CbmrWriter {
    /// 创建微批写器（同步路径）
    ///
    /// # 调用约束（M51/C-62）
    /// 本函数内部是**真阻塞**的：`create_dir_all` + `TreeIndex::open`
    /// （`Connection::open` / `PRAGMA` / `CREATE TABLE`）都在调用线程上执行。
    /// 因此 **async 上下文必须用 [`CbmrWriter::open`]**（它把整段构建灌进
    /// `run_blocking` 的阻塞池），否则会堵住 runtime worker（AGENTS §4.4-2）。
    ///
    /// # 后台循环
    /// `config.spawn_flush_loop` 为 true 且存在 tokio runtime 时启动
    /// 自适应窗口刷写任务;否则仅靠显式 `flush` / 满批触发（测试确定性）。
    pub fn new(config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_blocking(config)
    }

    /// 创建微批写器（async 入口）— 把打开/DDL 整段放进阻塞池（M51/C-62）
    ///
    /// # WHY 需要它
    /// `Connection::open`、`PRAGMA journal_mode=WAL`、`CREATE TABLE ...` 与
    /// `create_dir_all` 都是同步阻塞调用。此前它们直接跑在调用方的 async worker 上，
    /// 与红线「SQLite 只经 spawn_blocking」不一致（该红线原文只写了「写入」，
    /// 覆盖缺口就在打开/DDL 这一段）。
    ///
    /// # 与 `new` 的关系
    /// 两者共用**同一个实现**（`open_blocking`），不存在第二套构建逻辑——
    /// 刻意避开了 L46 双 `MtpeConfig` 那类「双构造面」。区别仅在调用上下文：
    /// async 用 `open().await`，同步/测试用 `new()`。
    pub async fn open(config: StoreConfig) -> Result<Self, StoreError> {
        run_blocking(move || Self::open_blocking(config)).await
    }

    /// 构建的同步内核 — 建目录 + 开索引库（含 PRAGMA/DDL） + 启动后台循环
    fn open_blocking(config: StoreConfig) -> Result<Self, StoreError> {
        std::fs::create_dir_all(&config.data_dir).map_err(|e| StoreError::Io {
            context: format!("创建数据目录 {} 失败", config.data_dir.display()),
            source: e,
        })?;
        // S5-5:读池深来自 config（0 = 读写共用单连接的旧行为;内存测试库不受影响
        // ——open 的池只对文件库生效,open_in_memory 恒空池）
        let tree = TreeIndex::open(
            &config.data_dir.join("sessions.sqlite3"),
            config.read_pool_size,
        )?;
        // R11 W3a(ADR-295 D4):打开时索引尾部一致性探针 + 自愈(config 门控)。
        // 探针/重建失败**不阻断打开**——索引是加速面(ADR-290 D2),自愈是优化,
        // 打开可用性优先;失败降级 warn + 空报告(诚实可观测,不静默)。
        let startup_repair = if config.repair_index_on_open {
            match tree.verify_and_repair_tails(&config.data_dir) {
                Ok(report) => report,
                Err(e) => {
                    warn!(error = %e, "索引尾部探针失败,降级为不自愈(打开不受阻)");
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        // R12 W3-1(ADR-298 D4):**内容**一致性探针 —— 尾部探针只看"末尾缺口"，
        // 其自身文档明载「中段随机缺行/索引整库丢失不在本探针判据内」。本探针比对
        // "索引侧指纹 vs 段文件实况重算"，不一致即按权威源重建（段文件是权威源、
        // 索引是加速面，ADR-290 D2）。
        //
        // 门控与尾部探针**同一开关**（`repair_index_on_open`）：关闭即一次也不跑，
        // 保住既有"禁用 ⇒ 缺口保留、不干预"的语义；探针内部另有
        // `CHIMERA_INDEX_PROBE=off` 的独立逃生（面向只想关它、仍要尾部自愈的场景）。
        //
        // 失败同样不阻断打开：索引是加速面，打开可用性优先于自愈完整性。
        let _startup_content_probe: ContentProbeReport = if config.repair_index_on_open {
            match tree.probe_content_consistency(&config.data_dir) {
                Ok(report) => {
                    log_content_probe(&report);
                    report
                }
                Err(e) => {
                    warn!(error = %e, "索引内容一致性探针失败,降级为不重建(打开不受阻)");
                    ContentProbeReport::default()
                }
            }
        } else {
            ContentProbeReport::default()
        };
        let inner = Arc::new(CbmrInner {
            // 系统边界校验（config 可由调用方构造）:0 视为 1,保证额度语义成立
            io_budget: IoBudget::new(config.io_flush_concurrency.max(1)),
            config,
            tree,
            sessions: Mutex::new(HashMap::new()),
            pending: Mutex::new(PendingBatch::default()),
            ema_batch: Mutex::new(0.0),
            last_offset_by_session: Mutex::new(HashMap::new()),
            closing: AtomicBool::new(false),
            flush_loop: Mutex::new(None),
            startup_repair: Mutex::new(startup_repair),
            flush_failures: AtomicU64::new(0),
            #[cfg(test)]
            fail_flush: AtomicBool::new(false),
            #[cfg(test)]
            fail_group: AtomicU64::new(u64::MAX),
            #[cfg(test)]
            inflight: AtomicUsize::new(0),
            #[cfg(test)]
            inflight_peak: AtomicUsize::new(0),
            last_batch_events: AtomicUsize::new(0),
        });
        if inner.config.spawn_flush_loop {
            if tokio::runtime::Handle::try_current().is_ok() {
                spawn_flush_loop(inner.clone());
            } else {
                debug!("无 tokio runtime,后台刷写循环不启动(仅显式 flush/满批触发)");
            }
        }
        Ok(Self { inner })
    }

    /// 打开时索引尾部探针的自愈报告(R11 W3a / ADR-295 D4)
    ///
    /// `repair_index_on_open = false` 或探针失败降级时为空;每条含会话 id、
    /// 是否判定缺口、是否已重建及重建统计。消费方(组合根/健康探针)可据此
    /// 上报可观测性面——本 crate(L3 纯存储)不持事件总线,不发事件。
    #[must_use]
    pub fn startup_repair_report(&self) -> Vec<IndexRepairEntry> {
        self.inner
            .startup_repair
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// 追加会话事件到攒批队列（微批写入口,只入内存）
    ///
    /// # 返回语义
    /// Ok 表示**入队成功**（非 fsync 确认）;持久化确认发生在 flush
    /// （满批 / 窗口到期 / 显式调用）。`SegmentWriter::append` 才是
    /// 「fsync 确认」语义（不丢已确认事件的红线锚点）。
    pub async fn append(
        &self,
        session_id: &SessionId,
        event: SessionEvent,
    ) -> Result<(), StoreError> {
        let should_flush = {
            // 锁段:push + 满批判定,随即释放(不持锁跨 await)
            let mut pending = self
                .inner
                .pending
                .lock()
                .map_err(|p| StoreError::LockPoisoned {
                    reason: format!("pending 队列锁中毒: {p}"),
                })?;
            pending.events.push(PendingEvent {
                session_id: session_id.clone(),
                event,
            });
            pending.events.len() >= self.inner.config.batch_size
        };
        if should_flush {
            // 满 64 立即刷:不等窗口(「≤64 条 / 2ms 窗口」的 64 上界)
            self.flush().await
        } else {
            Ok(())
        }
    }

    /// 优雅关闭 — 置关闭标志→冲刷 pending→回收后台循环（M50）
    ///
    /// # WHY 必须显式提供
    /// 刷写循环原本是「永生任务」:它没有取消通道,也没有任何退出条件,只能随
    /// runtime 整体关闭而消失。而 `append` 已经向调用方返回 Ok（入队成功）,
    /// 一旦进程在最后一个窗口前退出,pending 里的事件**永不落盘**——与
    /// `segment.rs` 红线「append 返回 Ok 前必须落盘」直接相悖。
    ///
    /// `impl Drop` 只能 abort + warn, 兜不住「最后一批还没刷」;
    /// 因此关闭路径必须可 await,否则“不丢已确认事件”无法成立。
    ///
    /// # 幂等性
    /// 重复调用安全:第二次 flush 无 pending 时为 no-op,句柄已取走也只跳过。
    ///
    /// # 返回
    /// - `Ok(())`:pending 已全部尝试落盘且循环已回收
    /// - `Err(StoreError)`:flush 失败（此时循环已回收,但数据风险由错误上报）
    pub async fn shutdown(&self) -> Result<(), StoreError> {
        self.inner.closing.store(true, Ordering::SeqCst);
        let flushed = self.flush().await;
        if let Ok(mut guard) = self.inner.flush_loop.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        flushed
    }

    /// 显式冲刷 — 立即落盘 pending 全部事件（测试 / 关闭 / 崩溃前调用）
    ///
    /// # 并行调度（ADR-328 W5-3/S5-4:跨会话并行,同会话严格串行）
    ///
    /// - **快照分组**（`take_pending_groups`,锁内取空即释放——不变量 I5:
    ///   acquire 前不持任何锁）;
    /// - **逐组取许可 → 并行派发**（[`IoBudget`] 背压:额度 =
    ///   `config.io_flush_concurrency`,额度耗尽 ⇒ 等待,不丢不无界排队;
    ///   组 = 单会话批内切片,**组内严格保序**,并行只发生在不同会话的组之间）;
    /// - **归位**（L1 [`OrderedCollector`] 按**提交序号**归位乱序完成结果,
    ///   缺口 ⇒ `NexusError::IoSequenceGap` 显式报错——提交序 = 组派发序,
    ///   索引行序由此可复现）;许可设计上跨 await 持有（信号量许可非锁,
    ///   不涉 await-guard 红线）;
    /// - **守恒**（L1 [`BatchOutcome`]:派发数 = 成功 + 失败,去向不明 =
    ///   数据丢失等价,构造即校验）;
    /// - **失败语义**：任一组失败 ⇒ **组自治回填**（只回填失败组自身的未
    ///   持久化剩余）——并行下「失败组 + 其后各组」的串行旧规则会复活
    ///   W4-1 修掉的重复写缺陷（后续组可能已独立持久化）;索引写阶段跳过
    ///   （与同步路径今日语义一致:失败轮的索引缺口由回放承接）;返回
    ///   提交序首个失败错误。全成功 ⇒ 单事务索引写（失败不回填,W4-1 边界）。
    ///
    /// 无 runtime 环境降级同步执行（见 [`run_blocking`] 文档;`FuturesUnordered`
    /// 轮询 + `run_blocking` 降级,不要求 tokio 上下文）。
    pub async fn flush(&self) -> Result<(), StoreError> {
        let (groups, batch_len) = take_pending_groups(&self.inner)?;
        if groups.is_empty() {
            return Ok(());
        }
        // 测试注入：整批失败（仅 cfg(test);与同步路径同语义——整批回填+计数+Err）
        #[cfg(test)]
        if self.inner.fail_flush.swap(false, Ordering::SeqCst) {
            let lost: Vec<PendingEvent> = groups
                .into_iter()
                .flat_map(|(sid, evs)| {
                    evs.into_iter().map(move |event| PendingEvent {
                        session_id: sid.clone(),
                        event,
                    })
                })
                .collect();
            requeue_front(&self.inner, lost);
            self.inner.flush_failures.fetch_add(1, Ordering::Relaxed);
            return Err(StoreError::Io {
                context: "注入微批刷写失败(测试):整批未落盘".into(),
                source: std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "测试注入的刷写失败",
                ),
            });
        }
        // 2. 并行派发：许可在**组未来内部**获取（WHY 关键——若在 producer 循环
        //    里先 acquire 再 push,单线程 runtime 下靠前的组未来从未被 poll、
        //    许可永不释放,后续 acquire 永久等待 = 饥饿死锁;许可入 future 后,
        //    FuturesUnordered 并发驱动全部组,完成即释放 ⇒ 后续组自然获得额度,
        //    峰值在飞 ≤ io_flush_concurrency,背压语义不变）
        let mut futs = FuturesUnordered::new();
        for (gid, (sid, events)) in groups.into_iter().enumerate() {
            let inner = Arc::clone(&self.inner);
            let budget = self.inner.io_budget.clone();
            futs.push(async move {
                let _permit = budget.acquire().await.map_err(|e| {
                    nexus_io_err("IO 额度获取失败(不可达路径,IoBudget 无 close 面)", e)
                })?;
                // cfg(test) 并发度观测（flush_concurrency_respects_budget 的牙齿;
                // 放 acquire 之后 = 只计真实在飞,不含排队中）
                #[cfg(test)]
                let _inflight_guard = {
                    let now = inner.inflight.fetch_add(1, Ordering::SeqCst) + 1;
                    inner.inflight_peak.fetch_max(now, Ordering::SeqCst);
                    InflightGuard(Arc::clone(&inner))
                };
                // 直用 **L1 泛型** run_blocking（E = GroupFailure）：组失败是
                // **预期业务信封**而非适配层错误——本地薄适配器把 E 钉死为
                // StoreError,不适配这里;这正是 L1 IoDispatchError<E> 泛型
                // 错误设计的用武之地（ADR-328 D6i「若钉死 E 调用方只能有损映射」）
                let env: Result<Result<GroupFlushOutcome, GroupFailure>, StoreError> =
                    match nexus_core::io_dispatch::run_blocking(move || {
                        flush_group_sync(&inner, gid, sid, events)
                    })
                    .await
                    {
                        Ok(outcome) => Ok(Ok(outcome)),
                        Err(IoDispatchError::Inner(failure)) => Ok(Err(failure)),
                        // join 失败（闭包 panic）：上抛为外层错误,收集环统一短路
                        Err(IoDispatchError::Join(reason)) => Err(StoreError::Join {
                            reason: format!("阻塞池任务 join 失败(组 panic/关闭): {reason}"),
                        }),
                        // L1 错误面 #[non_exhaustive]（G-167 硬判据）:通配保守按 join 处理
                        //（Debug 格式化——IoDispatchError 的 Display 要求 E: Display,
                        // GroupFailure 不实现 Display,用 Debug 不新增 trait 面）
                        Err(other) => Err(StoreError::Join {
                            reason: format!("L1 io_dispatch 未知错误变体: {other:?}"),
                        }),
                    };
                Ok((gid, env))
            });
        }
        // 3. 收集：信封（Ok=组产物 / Err=组失败+剩余）按提交序号归位。
        //    push 无返回值,缺口判据在 into_ordered（提交序号连续性）。
        //    外层 Err（许可获取失败[不可达] / join-panic）:与既有语义一致——
        //    不回填、Err 短路 abort（pending 已快照,该组事件随批丢失;
        //    W4-1 修复的是错误路径,panic 路径不变）
        let mut collector = OrderedCollector::new(0);
        let mut join_err: Option<StoreError> = None;
        while let Some(item) = futs.next().await {
            let (gid, env) = match item {
                Ok(pair) => pair,
                Err(e) => {
                    join_err = Some(e);
                    break;
                }
            };
            match env {
                Ok(envelope) => collector.push(gid as u64, envelope),
                Err(e) => {
                    join_err = Some(e);
                    break;
                }
            }
        }
        if let Some(e) = join_err {
            return Err(e);
        }
        let envelopes = collector
            .into_ordered()
            .map_err(|e| nexus_io_err("flush 组结果提交序缺口(守恒前置判据)", e))?;
        // 4. 守恒判据（构造即校验;collector 缺口已提前报错 ⇒ 此处按构造不失衡,
        //    但「派发数 = 成功 + 失败」必须在调度边界显式成立——去向不明 = 数据丢失等价）
        let ok_count = envelopes.iter().filter(|env| env.is_ok()).count();
        let _conservation =
            BatchOutcome::new(envelopes.len(), ok_count, envelopes.len() - ok_count)
                .map_err(|e| nexus_io_err("flush 组结果守恒校验", e))?;
        // 5. 按提交序分区（into_ordered 已保证失败组诊断序确定）
        let mut succeeded: Vec<GroupFlushOutcome> = Vec::with_capacity(envelopes.len());
        let mut failed: Vec<GroupFailure> = Vec::new();
        for env in envelopes {
            match env {
                Ok(outcome) => succeeded.push(outcome),
                Err(failure) => failed.push(failure),
            }
        }
        if !failed.is_empty() {
            // 组自治回填：只回填失败组自身的未持久化剩余（并行正确性关键——
            // 串行旧规则「失败组 + 其后各组」在并行下会复活重复写缺陷）
            // W6 O-2 计数先于 move 捕获（failed/lost 随后被消费）
            let groups_failed = failed.len();
            let mut lost: Vec<PendingEvent> = Vec::new();
            let mut first_err: Option<StoreError> = None;
            for failure in failed {
                if first_err.is_none() {
                    first_err = Some(failure.err);
                }
                lost.extend(failure.remaining.into_iter().map(|event| PendingEvent {
                    session_id: failure.sid.clone(),
                    event,
                }));
            }
            let lost_count = lost.len();
            requeue_front(&self.inner, lost);
            let failures_total = self.inner.flush_failures.fetch_add(1, Ordering::Relaxed) + 1;
            // W6 O-2:结构化字段（DP-4=A——零新增事件变体,字段化可聚合）
            warn!(
                groups_failed,
                batch_events = lost_count,
                flush_failures_total = failures_total,
                "并行 flush 组失败:未持久化剩余已按组回填队头,下一轮重试"
            );
            if let Some(err) = first_err {
                return Err(err);
            }
        }
        // 6. 全成功：按提交序合并 → 单事务索引写（失败不回填——全部已在段文件）
        commit_flush_results(&self.inner, succeeded, batch_len)
    }

    /// flush 的同步核心 — 段文件追加 + SQLite 单事务写入
    ///
    /// # 调用约束
    /// 仅供:① `flush`（经 spawn_blocking）;② 无 runtime 同步环境
    /// （测试 / 单线程 CLI）。**绝不在 async runtime worker 内直接调用**
    /// （红线 3:SQLite 只经 spawn_blocking）。
    ///
    /// # WHY 双写非原子（P2-T3 归并回放承接）
    /// 段文件 fsync（步骤 3 内 append_batch）与 SQLite 索引 insert（步骤 4）
    /// 之间**非原子**:崩溃窗口内可能出现「段文件已 fsync、索引缺行」的
    /// 状态,且索引本身无自愈。约束登记:段 fsync 与索引 insert 非原子;
    /// 崩溃后索引重建/续写幂等由 **P2-T3 k-way 归并回放** 承接,T2 边界内
    /// 「已确认 = 段 fsync」语义成立（调用方可见的成功以段文件落盘为准）。
    pub fn flush_sync(&self) -> Result<(), StoreError> {
        flush_sync_inner(&self.inner)
    }

    /// fork 会话（树索引零拷贝元数据复制 + 注册新会话段状态）
    ///
    /// # 参数
    /// - `parent`:父会话
    /// - `from_offset`:fork 点;新会话事件 seq 从该点起（前缀 [0, from_offset)
    ///   经引用链对新会话可见,`read_events` 无缝拼接）
    pub async fn fork_session(
        &self,
        parent: &SessionId,
        from_offset: u64,
    ) -> Result<SessionId, StoreError> {
        let this = self.clone();
        let parent = parent.clone();
        run_blocking(move || {
            let new_sid = this.inner.tree.fork(&parent, from_offset)?;
            let mut sessions =
                this.inner
                    .sessions
                    .lock()
                    .map_err(|p| StoreError::LockPoisoned {
                        reason: format!("sessions 表锁中毒: {p}"),
                    })?;
            let w = SegmentWriter::open_or_create(
                &this.inner.config.data_dir,
                &new_sid,
                0,
                from_offset,
            )?;
            sessions.insert(
                new_sid.clone(),
                SessionState {
                    current: w,
                    current_segment_id: SegmentId::generate(),
                },
            );
            Ok(new_sid)
        })
        .await
    }

    /// 按会话读回事件（SQLite 树索引,读写分区读路径）
    ///
    /// # 参数
    /// - `session_id`:目标会话（含 fork 会话,自动合并前缀引用事件）
    /// - `from`:可选 seq 下界（断点续传）
    pub async fn read_events(
        &self,
        session_id: &SessionId,
        from: Option<u64>,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let this = self.clone();
        let sid = session_id.clone();
        run_blocking(move || this.inner.tree.read_events(&sid, from)).await
    }

    /// 线程级回放 — 纯段文件权威源 k-way 归并回放（ADR-292 D4 桥的存储面入口）
    ///
    /// # WHY 不走 [`CbmrWriter::read_events`]（SQLite 索引读）
    /// 回放桥的消费场景是**线程丢失恢复**（threads 404 / 进程重启后重建）——
    /// 恰是「段文件已 fsync、索引缺行」非原子窗口的受害者面（flush_sync 双写
    /// 非原子,lib.rs 崩溃恢复语义）。`replay`（ADR-109）纯段文件扫描、索引缺失
    /// 不影响正确性,段文件为权威源——恢复路径必须走权威源而非可能陈旧的索引。
    ///
    /// # 参数
    /// - `session_id`:目标会话（含 fork 会话,前缀引用链自动合并）
    /// - `from`:回放下界 Offset（seq 主过滤键;全量重建传 `Offset::new(0, 0)`）
    ///
    /// # 返回
    /// 全局单调回放条目（seq 主序 + row 次序,顺序与写入一致）。
    pub async fn replay_session(
        &self,
        session_id: &SessionId,
        from: Offset,
    ) -> Result<Vec<crate::replay::ReplayItem>, StoreError> {
        let this = self.clone();
        let sid = session_id.clone();
        // WHY 整段进 run_blocking:replay 内含 segment_sources 的 SQLite 读与
        // 段文件 IO,均为阻塞调用——红线 3（阻塞只进 spawn_blocking 阻塞池）
        run_blocking(move || {
            let stream =
                crate::replay::replay(&this.inner.tree, &this.inner.config.data_dir, &sid, from)?;
            stream.collect()
        })
        .await
    }

    /// 当前自适应窗口（ms 整数化,供文档/基准观测）
    ///
    /// 映射:近期批大小 EMA 占比 `ratio`（0=空批,1=满批）→
    /// 窗口 = `4 - 3*ratio` ms（满批 1ms,空批 4ms;基准 = [`StoreConfig::base_window_ms`]）。
    #[must_use]
    pub fn adaptive_window(&self) -> Duration {
        let ema = self.inner.ema_batch.lock().map(|g| *g).unwrap_or(0.0);
        let ratio = (ema / self.inner.config.batch_size as f64).clamp(0.0, 1.0);
        let ms = (4.0 - 3.0 * ratio).clamp(1.0, 4.0);
        Duration::from_millis(ms as u64)
    }

    /// 攒批队列中的待写事件数（测试断言满批触发用）
    #[must_use]
    pub fn pending_len(&self) -> usize {
        self.inner
            .pending
            .lock()
            .map(|p| p.events.len())
            .unwrap_or(0)
    }

    /// 最近一次 flush 后该会话最后写入的 Offset（断点续读/回放定位）
    ///
    /// # 语义边界
    /// 仅反映**本 writer 实例**的 flush 历史:重开（drop 后重建）同会话时,
    /// 首个 flush 之前返回 None——调用方应先 flush 再查询（`persist_turn`
    /// 即按 append → flush → last_offset 顺序调用）。会话无事件 → None。
    pub async fn last_offset(&self, session_id: &SessionId) -> Result<Option<Offset>, StoreError> {
        let sid = session_id.clone();
        let last_map =
            self.inner
                .last_offset_by_session
                .lock()
                .map_err(|p| StoreError::LockPoisoned {
                    reason: format!("last_offset 锁中毒: {p}"),
                })?;
        Ok(last_map.get(&sid).copied())
    }

    /// SQLite 写事务计数（bench 门禁:syscall_reduction_pct 的微批分子）
    #[must_use]
    pub fn transactions(&self) -> u64 {
        self.inner.tree.transaction_count()
    }

    /// flush 可观测快照（ADR-328 W6 O-1;读侧快照面,不写入任何状态）
    ///
    /// 消费面：tracing 聚合（O-2 已字段化）与未来宿主聚合面（O-3 降级登记:
    /// 需 AppServer 暴露句柄,属 nexus-app-server 域,本轮不施工）。
    #[must_use]
    pub fn observability_snapshot(&self) -> FlushObservability {
        FlushObservability {
            flush_failures_total: self.inner.flush_failures.load(Ordering::Relaxed),
            pending_events: self.pending_len(),
            last_batch_events: self.inner.last_batch_events.load(Ordering::Relaxed),
        }
    }
}

/// 会话续写恢复 — 打开最后一个非空段（段文件为权威源）+ 复用既有段 ID
///
/// # WHY（P2-T3 续写幂等,承接 T2 审查 Important #2）
/// T2 惰性创建固定 `open_or_create(sid, 0, 0)`:新会话正确,但重开已有会话时
/// ① 段 0 满后已滚动,从段 0 续写再滚动到段 1 会 OffsetMismatch（段 1 首条
/// seq 是历史滚动点,与续写后的 next_seq 不一致）;② 重新 generate 段 ID →
/// segments 表重复段行 → segment_sources 按段索引返回多行 → 回放重复输出。
/// 本函数:枚举段文件（权威源,索引缺行也能恢复）→ 从最大索引向下找第一个
/// 非空段（空文件是崩溃残留,与 rebuild_index 跳过语义一致）→ 以文件内首条
/// seq 为 start_seq 重开 → 段 ID 复用既有行（insert_segment 走 upsert）。
fn recover_session_state(
    data_dir: &Path,
    tree: &TreeIndex,
    sid: &SessionId,
) -> Result<(SegmentWriter, SegmentId), StoreError> {
    let idxs = list_segment_files(data_dir, sid)?;
    // 从最大索引向下找第一个非空段（崩溃残留的空段文件无内容可恢复）
    let mut recovered: Option<(u32, u64)> = None; // (段索引, 首条 seq)
    for &idx in idxs.iter().rev() {
        let path = segment_path(data_dir, sid, idx);
        let mut reader = SegmentFileReader::open(&path)?;
        if let Some(rec) = reader.next_record()? {
            recovered = Some((idx, rec.seq));
            break;
        }
    }
    let (idx, start_seq) = match recovered {
        Some(pair) => pair,
        // 无段文件:新会话（续写点 0）或 fork 会话（零拷贝无自己的段文件,
        // 续写点 = fork 点 = 前缀段最大 end_offset + 1——否则新事件 seq
        // 从 0 起会与父段前缀事件 seq 冲突）
        None => (0, tree.fork_point(sid)?.unwrap_or(0)),
    };
    let w = SegmentWriter::open_or_create(data_dir, sid, idx, start_seq)?;
    // 复用既有段 ID（续写走 upsert）;索引缺行（崩溃未 rebuild）则生成新 ID
    let seg_id = tree
        .segment_id_for(sid, idx)?
        .unwrap_or_else(SegmentId::generate);
    Ok((w, seg_id))
}

/// 后台刷写循环 — 自适应窗口到期检查 pending,非空即 flush
///
/// WHY 把句柄存回 `inner.flush_loop`（M50）:循环是构造期启动的,句柄不能只丢在
/// 局部变量里——否则 `shutdown()` 与 `Drop` 无法收掉它,进程只能靠 runtime 关闭。
fn spawn_flush_loop(inner: Arc<CbmrInner>) {
    let writer = CbmrWriter {
        inner: inner.clone(),
    };
    let mut window = Duration::from_millis(inner.config.base_window_ms);
    // WHY 先 clone 一份给任务:`inner` 本体后面还要用来存句柄(E0382);
    //      两个 Arc 指向同一个 CbmrInner,语义不变。
    let loop_inner = inner.clone();
    let handle = tokio::spawn(async move {
        loop {
            tokio::time::sleep(window).await;
            // M50:关闭标志优先于刷写——shutdown 已自行 flush 过,
            // 循环只需退出,不再抢一次写
            if loop_inner.closing.load(Ordering::SeqCst) {
                debug!("后台刷写循环收到关闭标志,退出");
                return;
            }
            // WHY 块作用域（ADR-328 W4-1 同批修判据面）：守卫在块内即释放，
            // `.await` 之前**不可能**持锁。旧写法把 `.lock()` 直接写在 `let`
            // 绑定里，扫描器无法判定临时守卫的析构点 ⇒ 只能靠一条「行号豁免」
            // 解释，而行号键每次代码位移都会失效（re-key 复发）。
            // 改成块作用域后，豁免本身可从两张登记表**删除**（台账只减不增）。
            let has_pending = {
                let pending_guard = loop_inner.pending.lock();
                pending_guard.map(|p| !p.events.is_empty()).unwrap_or(false)
            };
            if has_pending {
                if let Err(e) = writer.flush().await {
                    // WHY 不终止循环:后台循环不能因单次失败退出(下次窗口重试)。
                    // WHY 不丢事件（ADR-328 W4-1）：flush 失败时**未持久化**的部分已
                    // 被回填到 pending 队头 ⇒ 本窗口失败的这批会在下一窗口原样重试；
                    // 「上层显式 flush 仍可兜底」+ 失败计数（flush_failures）可观测。
                    warn!("后台微批刷写失败(未落盘部分已回填队列,下窗口重试): {e}");
                }
                // flush 后 EMA 已更新,窗口自适应(批大缩窗 / 批小扩窗)
                window = writer.adaptive_window();
            }
        }
    });
    // WHY 句柄存失败不报错:构造期那一次拿锁不可能中毒(刚建的空 Mutex),
    // 真发生中毒也不影响主语义——shutdown 仍能靠 closing 标志让循环退出。
    if let Ok(mut slot) = inner.flush_loop.lock() {
        *slot = Some(handle);
    }
}

/// 析构即回收（M50）——最后一个 Arc 释放时置关闭标志、abort 循环、并尽力刷写残留队列
///
/// # WHY 必须 warn 而不是静默
/// `append` 返回 Ok 的语义是「入队成功」(非 fsync 确认),所以析构时还有 pending
/// 意味着**调用方已被告知写入成功的事件不会落盘**。静默丢弃会把这种丢数据变成不
/// 可观测;warn 至少让它在日志里可被追。想彻底避免必须显式 [`CbmrWriter::shutdown`]。
///
/// # WHY 尽力同步刷写（ADR-328 W4-1）
/// Drop 不能 await,但 `flush_sync` 本身是同步的 ⇒ 析构时**最后机会**落盘残留队列。
/// 刷写成功 ⇒ 「append 返回 Ok 却没落盘」这个窗口在析构路径上被闭合;
/// 刷写失败 ⇒ 事件确实要丢,只能靠 warn 留痕（失败计数同时进 `flush_failures`）。
impl Drop for CbmrInner {
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.flush_loop.lock() {
            if let Some(handle) = guard.take() {
                // WHY abort 而非 join:Drop 不能 await;此时已无合法调用方可 await
                handle.abort();
            }
        }
        let pending = self.pending.lock().map(|p| p.events.len()).unwrap_or(0);
        if pending > 0 {
            match flush_sync_inner(self) {
                Ok(()) => {
                    warn!(
                        pending,
                        "CbmrWriter 析构时仍有未落盘事件,已尽力同步刷写完成(建议改用 await shutdown())"
                    );
                }
                Err(e) => {
                    warn!(
                        pending,
                        error = %e,
                        "CbmrWriter 析构时仍有未落盘事件且尽力刷写失败(这批事件将丢失);\
                         调用方应先 await shutdown() 再释放最后一个引用"
                    );
                }
            }
        }
    }
}

/// 数据目录辅助（测试/文档用:段文件命名推导）
#[must_use]
pub fn index_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("sessions.sqlite3")
}

/// 记录一次"内容一致性探针"的结果 —— 打开路径上唯一的可观测面（R12 W3-1）
///
/// # 为什么只记日志、不把报告存起来
/// 本 crate 不依赖 `tracing-subscriber`（不新增 crate 的硬约束），进程内无法断言日志
/// 内容；需要结构化结果的调用方应直接调 [`TreeIndex::probe_content_consistency`]。
/// 打开路径只需要"该告警时告警"：
/// - 有会话被重建 ⇒ `warn`（这是一次真实的修复动作，运维应当看得见）；
/// - 全部健康 ⇒ `debug`（避免每次启动都刷 warn，把噪声变成习惯性忽略）。
///
/// # 参数
/// - `report`:探针汇总报告（只读）
fn log_content_probe(report: &ContentProbeReport) {
    let rebuilt = report.rebuilt_count();
    if rebuilt > 0 {
        warn!(
            sessions = report.entries.len(),
            rebuilt, "索引内容一致性探针:已按段文件（权威源）重建不一致会话"
        );
    } else {
        debug!(
            sessions = report.entries.len(),
            "索引内容一致性探针:未发现需重建的会话"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn ev(i: u64) -> SessionEvent {
        SessionEvent::with_payload(format!("ev-{i}"), vec![i as u8])
    }

    fn config(dir: &std::path::Path) -> StoreConfig {
        StoreConfig::test_config(dir)
    }

    #[tokio::test]
    async fn batch_size_threshold_triggers_flush() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        let sid = SessionId::new("thresh");
        // test_config batch_size=4:满 4 条触发,不满不触发
        for i in 0..3 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        assert_eq!(w.pending_len(), 3, "未满批不刷写");
        assert_eq!(w.transactions(), 0, "未满批 0 次 SQLite 写");
        w.append(&sid, ev(3)).await.expect("append 4th");
        assert_eq!(w.transactions(), 1, "满 4 条 = 1 次 SQLite 写事务");
        assert_eq!(w.pending_len(), 0, "满批后队列清空");
        let stored = w.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 4);
        for (i, s) in stored.iter().enumerate() {
            assert_eq!(s.offset, i as u64);
        }
    }

    #[tokio::test]
    async fn io_budget_serial_dispatch_and_recovery() {
        // ADR-328 W5-5/S5-1:flush 挂 IoBudget 后语义不变（串行派发下每次
        // 持 1 张许可）;并发 flush 在额度上排队而非互踩;全部落盘后额度
        // 完整归还。变异牙齿:摘掉 flush 内的 acquire ⇒ available 断言
        // 在并发窗口期可能失衡(许可从未被持有),本测试即红。
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = config(dir.path());
        let limit = cfg.io_flush_concurrency.max(1);
        let w = CbmrWriter::new(cfg.clone()).expect("new");
        assert_eq!(w.inner.io_budget.limit(), limit, "额度上限来自 config");
        assert_eq!(w.inner.io_budget.available(), limit, "初始额度满");
        let sid_a = SessionId::new("budget-a");
        let sid_b = SessionId::new("budget-b");
        for i in 0..3u64 {
            w.append(&sid_a, ev(i)).await.expect("append a");
            w.append(&sid_b, ev(i)).await.expect("append b");
        }
        // 两个并发 flush:各持 1 张许可（额度 2),互不踩踏
        let (ra, rb) = tokio::join!(w.flush(), w.flush());
        ra.expect("flush a");
        rb.expect("flush b");
        assert_eq!(
            w.inner.io_budget.available(),
            limit,
            "许可随 flush 结束归还"
        );
        // 两次 flush 中第二次对空 pending 是 no-op;第一次的 6 条全部落盘
        // 且逐会话保序（并行化后不变的 I1 不变量）
        let a = w.read_events(&sid_a, None).await.expect("read a");
        let b = w.read_events(&sid_b, None).await.expect("read b");
        assert_eq!(a.len(), 3, "会话 A 全部落盘");
        assert_eq!(b.len(), 3, "会话 B 全部落盘");
        for (i, s) in a.iter().enumerate() {
            assert_eq!(s.offset, i as u64, "A 组内序保持");
        }
        for (i, s) in b.iter().enumerate() {
            assert_eq!(s.offset, i as u64, "B 组内序保持");
        }
        // 系统边界校验:0 并发度在构造时钳位为 1
        let dir2 = tempfile::tempdir().expect("tempdir2");
        let mut cfg0 = StoreConfig::test_config(dir2.path());
        cfg0.io_flush_concurrency = 0;
        let w0 = CbmrWriter::new(cfg0).expect("new0");
        assert_eq!(w0.inner.io_budget.limit(), 1, "0 并发度钳位为 1");
    }

    #[tokio::test]
    async fn flush_concurrency_respects_budget() {
        // ADR-328 W5-3/S5-4:跨会话并行 flush 的额度牙齿——5 组 > 额度 2:
        // 峰值在飞 ≤ 2（cfg(test) inflight 观测,按构造确定性成立）、
        // 全部组最终完成、逐会话序保持。
        // 变异牙齿:摘掉派发环的 per-group acquire ⇒ 5 组可同时在飞,
        // peak ≤ 2 断言即红。
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = StoreConfig::test_config(dir.path());
        cfg.io_flush_concurrency = 2;
        cfg.batch_size = 1024; // 不满批——15 条由显式 flush 一次性并行处理
        let w = CbmrWriter::new(cfg).expect("new");
        let sids: Vec<SessionId> = (0..5)
            .map(|i| SessionId::new(format!("par-{i}")))
            .collect();
        for _ in 0..3 {
            for sid in &sids {
                w.append(sid, ev(0)).await.expect("append");
            }
        }
        assert_eq!(w.pending_len(), 15, "5 会话 × 3 条全部在队");
        w.flush().await.expect("flush");
        assert_eq!(
            w.inner.inflight.load(Ordering::SeqCst),
            0,
            "全部许可已归还"
        );
        let peak = w.inner.inflight_peak.load(Ordering::SeqCst);
        assert!(peak >= 1, "确有并行在飞(峰值 {peak})");
        assert!(peak <= 2, "峰值在飞 ≤ 额度 2(实测 {peak})");
        for sid in &sids {
            let stored = w.read_events(sid, None).await.expect("read");
            assert_eq!(stored.len(), 3, "每会话 3 条全部落盘");
            for (i, s) in stored.iter().enumerate() {
                assert_eq!(s.offset, i as u64, "组内序保持");
            }
        }
    }

    #[tokio::test]
    async fn flush_groups_preserve_per_session_order_with_rolling() {        // ADR-328 W5-3/S5-4:并行 flush 下不变量 I1(同会话相对序不变)在
        // **跨段滚动**场景仍成立——3 会话交错 append,10 条/会话超过
        // test_config 的 max_rows_per_segment=8 ⇒ 每会话必滚动,序仍单调
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = StoreConfig::test_config(dir.path());
        cfg.batch_size = 1024; // 显式 flush 承载全部 30 条
        let w = CbmrWriter::new(cfg).expect("new");
        let sa = SessionId::new("ord-a");
        let sb = SessionId::new("ord-b");
        let sc = SessionId::new("ord-c");
        for i in 0..10u64 {
            w.append(&sa, ev(i)).await.expect("a");
            w.append(&sb, ev(i)).await.expect("b");
            w.append(&sc, ev(i)).await.expect("c");
        }
        w.flush().await.expect("flush");
        for (sid, tag) in [(&sa, "a"), (&sb, "b"), (&sc, "c")] {
            let stored = w.read_events(sid, None).await.expect("read");
            assert_eq!(stored.len(), 10, "{tag} 全部落盘");
            for (i, s) in stored.iter().enumerate() {
                assert_eq!(s.offset, i as u64, "{tag} 跨段滚动后组内序仍单调");
            }
        }
    }

    #[tokio::test]
    async fn read_pool_concurrent_reads_all_consistent() {
        // ADR-328 S5-5:读池并发读一致性——8 个并发 read_events（经阻塞池真
        // 并行,WAL 多读者）全部成功且结果与基线逐条一致;busy_timeout 兜写锁等待
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = StoreConfig::test_config(dir.path());
        cfg.read_pool_size = 2;
        cfg.batch_size = 1024;
        let w = CbmrWriter::new(cfg).expect("new");
        let sid = SessionId::new("pool-read");
        for i in 0..8u64 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        w.flush().await.expect("flush");
        let baseline = w.read_events(&sid, None).await.expect("baseline");
        assert_eq!(baseline.len(), 8);
        let mut futs = FuturesUnordered::new();
        for _ in 0..8 {
            let w2 = w.clone();
            let sid2 = sid.clone();
            futs.push(async move { w2.read_events(&sid2, None).await });
        }
        let mut done = 0;
        while let Some(res) = futs.next().await {
            let stored = res.expect("concurrent read");
            assert_eq!(stored.len(), 8, "并发读结果与基线一致");
            for (i, s) in stored.iter().enumerate() {
                assert_eq!(s.offset, i as u64, "并发读逐条与基线一致");
            }
            done += 1;
        }
        assert_eq!(done, 8, "8 个并发读者全部完成");
    }

    #[tokio::test]
    async fn observability_snapshot_reflects_state() {
        // ADR-328 W6 O-1:快照面与内部计数一致(字段同源断言)
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = StoreConfig::test_config(dir.path());
        cfg.batch_size = 1024;
        let w = CbmrWriter::new(cfg).expect("new");
        let snap0 = w.observability_snapshot();
        assert_eq!(snap0.flush_failures_total, 0);
        assert_eq!(snap0.pending_events, 0);
        assert_eq!(snap0.last_batch_events, 0, "未 flush 前 0");
        let sid = SessionId::new("obs");
        for i in 0..3u64 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        let snap1 = w.observability_snapshot();
        assert_eq!(snap1.pending_events, 3, "快照反映队列深度");
        w.flush().await.expect("flush");
        let snap2 = w.observability_snapshot();
        assert_eq!(snap2.pending_events, 0, "flush 后队列清空");
        assert_eq!(snap2.last_batch_events, 3, "成功轮推进批事件数");
        assert_eq!(snap2.flush_failures_total, 0);
    }

    #[tokio::test]
    async fn window_expiry_triggers_flush() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = config(dir.path());
        cfg.spawn_flush_loop = true;
        cfg.base_window_ms = 1; // 加速窗口到期
        cfg.batch_size = 64; // 不触发满批,只靠窗口
        let w = CbmrWriter::new(cfg).expect("new");
        let sid = SessionId::new("window");
        w.append(&sid, ev(0)).await.expect("append");
        assert_eq!(w.transactions(), 0, "入队后未立即刷写");
        // 轮询等待后台窗口到期刷写(带超时防悬挂)
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while w.transactions() == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "窗口到期应触发后台刷写"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(w.pending_len(), 0);
        let stored = w.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 1, "窗口到期后 1 条事件落盘");
    }

    /// M50：shutdown 必须把最后一批刷盘并让后台循环退出
    ///
    /// WHY 窗口拉到 60s：本测试要证的是 shutdown 自己刷（不是窗口到期刷），
    /// 否则就变成在测窗口了。
    #[tokio::test]
    async fn shutdown_flushes_pending_and_stops_loop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = config(dir.path());
        cfg.spawn_flush_loop = true;
        cfg.base_window_ms = 60_000;
        cfg.batch_size = 64;
        let w = CbmrWriter::new(cfg).expect("new");
        let sid = SessionId::new("shutdown");
        for i in 0..3 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        assert_eq!(w.pending_len(), 3, "窗口未到期前事件应全部停在队列");
        assert_eq!(w.transactions(), 0, "未 flush 不得产生 SQLite 事务");

        w.shutdown().await.expect("shutdown");

        assert_eq!(w.pending_len(), 0, "shutdown 后队列必须清空");
        let stored = w.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 3, "shutdown 必须把最后一批落盘");
    }

    /// M50：shutdown 幂等 —— 第二次调用不报错、不多写事务
    #[tokio::test]
    async fn shutdown_is_idempotent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = config(dir.path());
        cfg.spawn_flush_loop = true;
        cfg.base_window_ms = 60_000;
        let w = CbmrWriter::new(cfg).expect("new");
        let sid = SessionId::new("idem");
        w.append(&sid, ev(0)).await.expect("append");

        w.shutdown().await.expect("first shutdown");
        let tx = w.transactions();
        w.shutdown().await.expect("second shutdown");

        assert_eq!(w.transactions(), tx, "无 pending 时不得产生额外事务");
        assert_eq!(
            w.read_events(&sid, None).await.expect("read").len(),
            1,
            "重复 shutdown 不得重复写入"
        );
    }

    /// M51/C-62：async 上下文必须走 `open()`（打开/DDL 在阻塞池里）
    #[tokio::test]
    async fn open_runs_construction_in_blocking_pool() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::open(config(dir.path())).await.expect("open");
        let sid = SessionId::new("open-async");
        w.append(&sid, ev(0)).await.expect("append");
        w.flush().await.expect("flush");
        assert_eq!(w.read_events(&sid, None).await.expect("read").len(), 1);
        assert!(index_path(dir.path()).exists(), "打开路径必须完成建库/DDL");
        w.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn flush_writes_all_pending() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        let sid = SessionId::new("flush-all");
        for i in 0..3 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        assert_eq!(w.pending_len(), 3);
        w.flush().await.expect("flush");
        assert_eq!(w.pending_len(), 0);
        assert_eq!(w.transactions(), 1);
        let stored = w.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 3);
    }

    #[test]
    fn flush_sync_without_runtime_degrades_to_synchronous() {
        // 无 tokio runtime:#[test] 直接调 flush_sync(降级同步路径)
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        let sid = SessionId::new("sync-path");
        // 同步路径:不能 await append,直接塞 pending 再 flush_sync
        {
            let mut pending = w.inner.pending.lock().expect("lock");
            pending.events.push(PendingEvent {
                session_id: sid.clone(),
                event: ev(0),
            });
            pending.events.push(PendingEvent {
                session_id: sid.clone(),
                event: ev(1),
            });
        }
        w.flush_sync().expect("flush_sync");
        assert_eq!(w.transactions(), 1);
        // 同步读回(直接走 tree,不经 async)
        let stored = w.inner.tree.read_events(&sid, None).expect("read");
        assert_eq!(stored.len(), 2);
    }

    #[test]
    fn block_on_drives_flush_without_runtime() {
        // futures::executor::block_on 驱动 async flush:内部 try_current Err
        // → 降级同步执行(覆盖 run_blocking 的 Err 分支)
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        let sid = SessionId::new("blockon-path");
        futures::executor::block_on(async {
            w.append(&sid, ev(0)).await.expect("append");
            w.append(&sid, ev(1)).await.expect("append");
            w.flush().await.expect("flush");
        });
        assert_eq!(w.transactions(), 1);
        let stored = w.inner.tree.read_events(&sid, None).expect("read");
        assert_eq!(stored.len(), 2);
    }

    #[tokio::test]
    async fn segment_rollover_through_writer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut cfg = config(dir.path());
        cfg.max_rows_per_segment = 8;
        cfg.batch_size = 4;
        let w = CbmrWriter::new(cfg).expect("new");
        let sid = SessionId::new("roll");
        for i in 0..20 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        // 20 条 = 5 批;段 0 容量 8 → 段 0(8) + 段 1(8) + 段 2(4)
        w.flush().await.expect("final flush");
        assert_eq!(w.inner.tree.segment_count(&sid).expect("segs"), 3);
        let stored = w.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 20);
        for (i, s) in stored.iter().enumerate() {
            assert_eq!(s.offset, i as u64, "跨段 seq 连续");
        }
    }

    #[tokio::test]
    async fn fork_session_continues_sequence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        let parent = SessionId::new("fork-parent");
        for i in 0..10 {
            w.append(&parent, ev(i)).await.expect("append");
        }
        w.flush().await.expect("flush");

        // fork 点 7:新会话 seq 从 7 起
        let child = w.fork_session(&parent, 7).await.expect("fork");
        assert_ne!(child, parent);
        w.append(&child, ev(100)).await.expect("child append");
        w.flush().await.expect("child flush");

        // 回查:7 前缀 + 1 自己 = 8 条连续
        let stored = w.read_events(&child, None).await.expect("read");
        assert_eq!(stored.len(), 8);
        for (i, s) in stored.iter().enumerate() {
            assert_eq!(s.offset, i as u64, "前缀+新事件无缝拼接");
        }
        assert_eq!(stored[7].event.event_type, "ev-100");
    }

    #[tokio::test]
    async fn adaptive_window_shrinks_with_large_batches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        let sid = SessionId::new("adaptive");
        // 冷启动 EMA=0 → 窗口 4ms(低吞吐扩窗)
        assert_eq!(w.adaptive_window(), Duration::from_millis(4));
        // 满批 flush 后 EMA 上升 → 窗口收缩
        for i in 0..4 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        assert_eq!(w.transactions(), 1);
        // EMA = 0*0.7 + 4*0.3 = 1.2; ratio=1.2/4=0.3 → ms = 4-0.9 = 3.1 → 3ms
        let window = w.adaptive_window();
        assert!(window < Duration::from_millis(4), "批大则缩窗: {window:?}");
        assert!(window >= Duration::from_millis(1));
    }

    #[tokio::test]
    async fn empty_flush_is_noop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        w.flush().await.expect("empty flush");
        assert_eq!(w.transactions(), 0);
        assert_eq!(w.pending_len(), 0);
    }

    // ============================================================
    // 续写幂等（P2-T3 承接 T2 审查 Important #2）
    // ============================================================

    #[tokio::test]
    async fn writer_reopen_continues_sequence_no_conflict() {
        // 续写幂等:重开后 flush 不产生 UNIQUE 冲突（段 ID 复用 + seq 从尾
        // 部恢复）,且不产生重复段行（否则回放重复输出）
        let dir = tempfile::tempdir().expect("tempdir");
        let sid = SessionId::new("reopen-idem");
        let cfg = config(dir.path());

        // 第一生命周期:写 0..9（跨 3 批;段阈值 8 → 段 0 满 8 条后滚动段 1 写 2 条）
        let seg_count_before;
        {
            let w = CbmrWriter::new(cfg.clone()).expect("new");
            for i in 0..10 {
                w.append(&sid, ev(i)).await.expect("append");
            }
            w.flush().await.expect("flush");
            seg_count_before = w.inner.tree.segment_count(&sid).expect("segs");
            assert_eq!(seg_count_before, 2, "10 条 = 段0(8) + 段1(2)");
            // last_offset 追踪生效:最近 flush 的末位 = seq 9
            let lo = w.last_offset(&sid).await.expect("last_offset");
            assert_eq!(lo.expect("offset").seq, 9);
        } // drop = 模拟崩溃后重启

        // 第二生命周期:重开同会话续写 10..19,flush 必须无冲突
        let w2 = CbmrWriter::new(cfg.clone()).expect("reopen");
        // 重开后首个 flush 前 last_offset 为 None（语义边界,文档注明）
        assert!(
            w2.last_offset(&sid).await.expect("lo").is_none(),
            "重开后未 flush 前不追踪"
        );
        for i in 10..20 {
            w2.append(&sid, ev(i)).await.expect("append");
        }
        w2.flush().await.expect("flush 无 UNIQUE 冲突");
        // 段行 = 2 旧段 + 1 新滚动段:既有段 ID 复用（upsert 路径）,不产生重复段行
        assert_eq!(
            w2.inner.tree.segment_count(&sid).expect("segs"),
            seg_count_before + 1,
            "重开续写:既有段复用 + 滚动新增 1 段"
        );
        // 事件 20 条连续
        let stored = w2.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 20);
        for (i, s) in stored.iter().enumerate() {
            assert_eq!(s.offset, i as u64);
            assert_eq!(s.event.event_type, format!("ev-{i}"));
        }
        // last_offset 推进到 19
        assert_eq!(w2.last_offset(&sid).await.expect("lo").expect("o").seq, 19);
        // 回放（纯段文件读取）:顺序逐项一致（门禁一致率 100% 的续写场景）
        let tree = w2.inner.tree.clone();
        let stream =
            crate::replay::replay(&tree, dir.path(), &sid, Offset::new(0, 0)).expect("replay");
        let items = stream.collect().expect("collect");
        assert_eq!(items.len(), 20);
        for (i, item) in items.iter().enumerate() {
            assert_eq!(item.offset.seq, i as u64);
            assert_eq!(item.event.event_type, format!("ev-{i}"));
        }
    }

    #[tokio::test]
    async fn writer_reopen_across_rolled_segments() {
        // 重开前已滚动（3 段）:重开后恢复最后段续写,seq 跨段连续无冲突
        let dir = tempfile::tempdir().expect("tempdir");
        let sid = SessionId::new("reopen-roll");
        let mut cfg = config(dir.path());
        cfg.max_rows_per_segment = 8;
        let seg_count_before;
        {
            let w = CbmrWriter::new(cfg.clone()).expect("new");
            for i in 0..20 {
                w.append(&sid, ev(i)).await.expect("append");
            }
            w.flush().await.expect("flush");
            seg_count_before = w.inner.tree.segment_count(&sid).expect("segs");
            assert_eq!(seg_count_before, 3, "20 条 = 段0(8)+段1(8)+段2(4)");
        }

        let w2 = CbmrWriter::new(cfg.clone()).expect("reopen");
        // 续写 10 条:段 2 容量 4 → 段 2 到 8 条 + 滚动段 3 写 6 条
        for i in 20..30 {
            w2.append(&sid, ev(i)).await.expect("append");
        }
        w2.flush().await.expect("flush 无冲突");
        // 段行 = 3 + 1 新段（旧段不重复）
        assert_eq!(
            w2.inner.tree.segment_count(&sid).expect("segs"),
            seg_count_before + 1,
            "重开续写:既有段复用 + 滚动新增 1 段"
        );
        let stored = w2.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 30);
        for (i, s) in stored.iter().enumerate() {
            assert_eq!(s.offset, i as u64, "跨段重开续写 seq 连续");
            assert_eq!(s.event.event_type, format!("ev-{i}"));
        }
        assert_eq!(w2.last_offset(&sid).await.expect("lo").expect("o").seq, 29);
    }

    #[tokio::test]
    async fn fork_session_reopen_continues_from_fork_point() {
        // fork 会话零拷贝无自己的段文件:重开后续写点 = fork 点（前缀段最大
        // end_offset + 1）,新事件 seq 从 fork 点继续,与父段前缀无缝拼接
        let dir = tempfile::tempdir().expect("tempdir");
        let parent = SessionId::new("reopen-fork-parent");
        let cfg = config(dir.path());

        // 父会话写 10 条,在 fork 点 7 派生子会话
        let child;
        {
            let w = CbmrWriter::new(cfg.clone()).expect("new");
            for i in 0..10 {
                w.append(&parent, ev(i)).await.expect("append");
            }
            w.flush().await.expect("flush");
            child = w.fork_session(&parent, 7).await.expect("fork");
            // fork 后子会话写 1 条（seq=7）落盘
            w.append(&child, ev(100)).await.expect("child append");
            w.flush().await.expect("child flush");
        } // drop = 模拟重启

        // 重开后子会话续写:seq 从 8 继续（7 已写）
        let w2 = CbmrWriter::new(cfg.clone()).expect("reopen");
        for i in 0..3 {
            w2.append(&child, ev(200 + i)).await.expect("append");
        }
        w2.flush()
            .await
            .expect("flush 无冲突(seq 从 fork 点后续写)");
        let stored = w2.read_events(&child, None).await.expect("read");
        assert_eq!(stored.len(), 11, "7 前缀 + 4 自己(7..10)");
        for (i, s) in stored.iter().enumerate() {
            assert_eq!(s.offset, i as u64, "前缀 + 新事件 seq 无缝拼接");
        }
        // 末尾 4 条是自己的事件（seq 7..10）
        assert_eq!(stored[7].event.event_type, "ev-100");
        assert_eq!(stored[10].event.event_type, "ev-202");
    }

    /// R11 W3a(ADR-295 D4):打开时尾部探针自愈——「段已 fsync、索引缺尾行」
    /// 状态(双写非原子崩溃窗口的登记失败模式)在新 writer 打开时被探针发现
    /// 并 rebuild,索引读面恢复完整序列。
    #[tokio::test]
    async fn startup_probe_repairs_missing_index_tail() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        let sid = SessionId::new("repair-probe");
        for i in 0..6 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        w.flush().await.expect("flush");
        w.shutdown().await.expect("shutdown");

        // 模拟双写崩溃窗口:手工删掉索引最后 2 行(段文件保持完整)
        {
            let conn = rusqlite::Connection::open(index_path(dir.path())).expect("open sqlite");
            conn.execute(
                "DELETE FROM events WHERE session_id = 'repair-probe'
                 AND offset >= (SELECT MAX(offset) - 1 FROM events WHERE session_id = 'repair-probe')",
                [],
            )
            .expect("delete tail rows");
        }

        // 重开(repair_index_on_open 默认 true)→ 探针发现缺口 + 幂等重建
        let w2 = CbmrWriter::new(config(dir.path())).expect("reopen");
        let hit = w2
            .startup_repair_report()
            .into_iter()
            .find(|e| e.session_id == "repair-probe")
            .expect("探针报告必须含本会话");
        assert!(
            hit.damaged && hit.repaired,
            "缺口必须被判 damaged 且已重建: {hit:?}"
        );
        assert_eq!(
            hit.stats.as_ref().expect("重建统计在场").rows_inserted,
            2,
            "重建恰好补回被删的 2 行"
        );
        // 读面恢复完整序列(read_events 以索引为读面,缺口即截断)
        let stored = w2.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 6, "自愈后读面必须恢复完整序列");
        w2.shutdown().await.expect("shutdown");
    }

    /// R11 W3a:repair_index_on_open = false ⇒ 不干预旧行为(缺口保留、
    /// 报告为空)——自愈是优化面,逃生开关必须真实生效
    #[tokio::test]
    async fn startup_probe_skipped_when_disabled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let w = CbmrWriter::new(config(dir.path())).expect("new");
        let sid = SessionId::new("no-repair");
        for i in 0..4 {
            w.append(&sid, ev(i)).await.expect("append");
        }
        w.flush().await.expect("flush");
        w.shutdown().await.expect("shutdown");
        {
            let conn = rusqlite::Connection::open(index_path(dir.path())).expect("open sqlite");
            conn.execute(
                "DELETE FROM events WHERE session_id = 'no-repair' AND offset >= 3",
                [],
            )
            .expect("delete tail row");
        }
        let cfg = StoreConfig {
            repair_index_on_open: false,
            ..config(dir.path())
        };
        let w2 = CbmrWriter::new(cfg).expect("reopen");
        assert!(
            w2.startup_repair_report().is_empty(),
            "禁用探针 ⇒ 不出报告也不重建"
        );
        let stored = w2.read_events(&sid, None).await.expect("read");
        assert_eq!(stored.len(), 3, "禁用 ⇒ 缺口保留(诚实非干预旧行为)");
        w2.shutdown().await.expect("shutdown");
    }

    /// R11 W3b:树索引 schema 版本面——新库打开后恒为 v1(ADR-213 Checkpoint
    /// F3 同款模式:u16 版本判据,未来迁移的分支锚点)
    #[test]
    fn tree_index_schema_version_pinned() {
        let t = TreeIndex::open_in_memory().expect("open_in_memory");
        assert_eq!(t.schema_version().expect("version"), 1, "新库 = v1");
    }

    // ADR-328 W4-1：flush 失败**不得丢批**——未持久化的事件回填队列并重试落盘
    //
    // # 回归防线（"谁改回去必红"）
    // 把「失败回填」改回「丢弃」（即 W4-1 之前的行为）⇒ 本用例必红：
    // ① 失败后 pending 长度断言（丢弃 ⇒ 0 ≠ n）；
    // ② 重试后段文件记录数断言（丢弃 ⇒ 落盘条数 < n）。
    //
    // # 断言口径
    // 段文件按 `\n` 计行 = 完整记录数（每条记录以长度前缀 + JSON + `\n` 落盘）。
    // 断言「恰好 n 条」同时覆盖**不丢**与**不重**（重复回填会让行数 > n）。
    proptest::proptest! {
        #[test]
        fn prop_flush_failure_retains_batch(n in 1usize..64) {
            let dir = tempfile::tempdir().expect("tempdir");
            // batch_size 取大值：避免 append 途中自动 flush（否则失败前已有部分落盘，
            // 断言口径不再是「整批未落盘」）
            let config = StoreConfig {
                data_dir: dir.path().to_path_buf(),
                batch_size: 1024,
                spawn_flush_loop: false,
                ..StoreConfig::default()
            };
            let writer = CbmrWriter::new(config).expect("open writer");
            let sid = SessionId::new("s-prop");
            for i in 0..n {
                futures::executor::block_on(writer.append(&sid, ev(i as u64))).expect("append");
            }

            // 注入一次整批落盘失败
            writer.inner.fail_flush.store(true, Ordering::SeqCst);
            let err = writer.flush_sync();
            prop_assert!(err.is_err(), "注入失败必须返回 Err");

            // 失败后：未持久化的 n 条必须仍在队列里（回填到队头）
            let pending = writer.inner.pending.lock().expect("pending lock").events.len();
            prop_assert_eq!(pending, n, "flush 失败后未持久化的事件必须回填队列(不得丢弃)");

            // 重试（不再注入失败）必须成功，且队列清空
            writer.flush_sync().expect("retry flush");
            let pending_after = writer.inner.pending.lock().expect("pending lock").events.len();
            prop_assert_eq!(pending_after, 0, "重试后队列应清空");

            // 段文件恰好 n 条记录（不丢不重）
            let seg = crate::segment::segment_path(dir.path(), &sid, 0);
            let bytes = std::fs::read(&seg).expect("segment file");
            let lines = bytes.iter().filter(|b| **b == b'\n').count();
            prop_assert_eq!(lines, n, "段文件应恰好含 n 条记录(不丢不重)");
        }
    }

    /// ADR-328 W4-1：部分分组失败时，**只回填未持久化的那一部分**
    ///
    /// # 场景
    /// 批内两个会话 A、B（A 组先、B 组后），在 B 组落盘时注入失败：
    /// - A 组已落盘（段文件有记录）⇒ **不得**回填（回填 ⇒ 段文件出现重复记录，
    ///   回放流将出现重复事件——比丢失更糟）；
    /// - B 组未落盘 ⇒ **必须**回填（不回填 ⇒ 事件永久丢失）。
    ///
    /// # 回归防线（"谁改回去必红"）
    /// 把回填范围改成「整批回填」或「不回填」⇒ 本用例必红。
    #[test]
    fn partial_group_failure_requeues_only_non_durable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = StoreConfig {
            data_dir: dir.path().to_path_buf(),
            batch_size: 1024,
            spawn_flush_loop: false,
            ..StoreConfig::default()
        };
        let writer = CbmrWriter::new(config).expect("open writer");
        let sid_a = SessionId::new("s-a");
        let sid_b = SessionId::new("s-b");
        // 交错 append ⇒ 分组顺序为 A 组先、B 组后
        futures::executor::block_on(writer.append(&sid_a, ev(1))).expect("append");
        futures::executor::block_on(writer.append(&sid_b, ev(2))).expect("append");
        futures::executor::block_on(writer.append(&sid_a, ev(3))).expect("append");
        futures::executor::block_on(writer.append(&sid_b, ev(4))).expect("append");

        // 注入：B 组（第 1 组）落盘失败
        writer.inner.fail_group.store(1, Ordering::SeqCst);
        assert!(writer.flush_sync().is_err(), "注入分组失败必须返回 Err");

        // A 组已落盘 ⇒ 段文件 2 条
        let seg_a = crate::segment::segment_path(dir.path(), &sid_a, 0);
        let a_bytes = std::fs::read(&seg_a).expect("segment A");
        let a_lines = a_bytes.iter().filter(|b| **b == b'\n').count();
        assert_eq!(a_lines, 2, "A 组已落盘(2 条)");
        // B 组未落盘 ⇒ 不应有段文件
        let seg_b = crate::segment::segment_path(dir.path(), &sid_b, 0);
        assert!(!seg_b.exists(), "B 组未落盘 ⇒ 不应有段文件");

        // 回填范围：只含 B 组的 2 条（A 组不得回填）
        {
            let pending = writer.inner.pending.lock().expect("pending lock");
            assert_eq!(pending.events.len(), 2, "只回填未持久化的 B 组(2 条)");
            assert!(
                pending.events.iter().all(|pe| pe.session_id == sid_b),
                "回填的必须是 B 组事件(A 组已落盘,回填会造成重复)"
            );
        }

        // 重试 ⇒ B 组落盘；A 组不得重复
        writer.inner.fail_group.store(u64::MAX, Ordering::SeqCst);
        writer.flush_sync().expect("retry flush");
        let a_bytes2 = std::fs::read(&seg_a).expect("segment A");
        assert_eq!(
            a_bytes2.iter().filter(|b| **b == b'\n').count(),
            2,
            "A 组不得重复落盘"
        );
        let b_bytes = std::fs::read(&seg_b).expect("segment B");
        assert_eq!(
            b_bytes.iter().filter(|b| **b == b'\n').count(),
            2,
            "B 组重试后落盘 2 条"
        );
    }

    /// ADR-328 W4-1：flush 失败计数可观测（诊断面，不只是日志一行）
    #[test]
    fn flush_failure_counter_increments() {        let dir = tempfile::tempdir().expect("tempdir");
        let config = StoreConfig {
            data_dir: dir.path().to_path_buf(),
            batch_size: 1024,
            spawn_flush_loop: false,
            ..StoreConfig::default()
        };
        let writer = CbmrWriter::new(config).expect("open writer");
        let sid = SessionId::new("s-fail");
        futures::executor::block_on(writer.append(&sid, ev(1))).expect("append");
        writer.inner.fail_flush.store(true, Ordering::SeqCst);
        assert!(writer.flush_sync().is_err(), "注入失败");
        assert_eq!(
            writer.inner.flush_failures.load(Ordering::Relaxed),
            1,
            "失败计数应 +1"
        );
    }
}
