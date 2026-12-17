//! 核心类型 — SessionId / SegmentId / Offset / SessionEvent 与存储配置
//!
//! 对应架构层: **L3 Storage**（session-store,Phase 2 新增,ADR-141）
//! 对应任务: **P2-T2**（手册 W9 T-07 / ADR-108 CBMR 微批写 / v4.0 WI-18 存储面）
//!
//! # SessionEvent 与 Checkpoint 的关系（WHY）
//!
//! L0 `nexus_contracts::Checkpoint`（checkpoint.rs）是 Quest 状态的**线性快照**
//! （serialized_state = MessagePack 序列化状态,恢复时整体加载）。
//! 本 crate 的 `SessionEvent` 是**增量事件流**（append-only 段,逐条持久化）:
//!
//! - **store 是 Checkpoint 快照的「事件流补充」**:恢复路径 = 先加载 Checkpoint
//!   基线快照,再回放事件流补齐快照之后的增量（P2-T3 双写兼容设计）。
//! - 快照适合低频全量落盘,事件流适合高频增量追加;两者互补而非替代。
//! - `SessionEvent` 引用 L0 `EventMetadata`（event_id/timestamp/source,
//!   nexus-contracts/src/event_metadata.rs）:UUIDv7 时间有序,支持跨进程因果追踪;
//!   nexus-contracts **无现成会话事件类型**（已读 checkpoint.rs / app.rs 确认,
//!   app.rs 仅有 ThreadId/TurnId/ItemId 协议三原语),故在本 crate 定义。
//!
//! # Offset 双键语义（P2-T3 k-way 归并铺路,ADR-109）
//!
//! `Offset` 由两个字段构成:
//! - `seq`:全局单调序列号（会话内跨段连续,由调用方/上层维护单调性）
//! - `row`:段内行号（0-based,定位 JSONL 段文件内物理位置）
//!
//! WHY 双键:T3 的 k-way 归并回放按 `seq` 排序合并多段文件（ADR-109）,
//! 而单段内按 `row` 直接索引物理行;`Ord` 实现以 `seq` 为第一排序键,
//! 保证任意多段的 Offset 序列严格单调。

use std::path::PathBuf;

use nexus_contracts::app::ItemStatus;
use nexus_contracts::EventMetadata;
use serde::{Deserialize, Serialize};

// ============================================================
// 标识 newtype（对齐 nexus-contracts ThreadId 的 Box<str> 风格）
// ============================================================

/// 会话 ID — 一段对话/任务执行流的唯一标识
///
/// WHY `Box<str>`:与 L0 `ThreadId` 同构（nexus-contracts/src/app.rs）,
/// 字符串 ID 可编码 QuestSession 组合键（goal_id + run_id）;`Box<str>`
/// 相比 `String` 少 8 字节堆头,Hash 键场景内存更紧凑。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SessionId(pub Box<str>);

impl SessionId {
    /// 由任意字符串创建会话 ID
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(Box::from(id.into()))
    }

    /// 生成新会话 ID（UUIDv7,时间有序）
    ///
    /// WHY UUIDv7:与 `EventMetadata.event_id` 同源（时间有序,便于审计排序）
    #[must_use]
    pub fn generate() -> Self {
        Self(Box::from(uuid::Uuid::now_v7().to_string()))
    }

    /// 底层字符串引用
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 段 ID — SQLite `segments` 表主键（全局唯一）
///
/// WHY 独立于 SessionId + segment_index:fork 复制父段元数据行时需要为
/// 复制行分配新主键,若用「会话.索引」复合编码则复制行无法复用父段身份;
/// 全局 UUID 主键使段行可被多会话引用（零数据拷贝的引用链根基）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SegmentId(pub Box<str>);

impl SegmentId {
    /// 由任意字符串创建段 ID
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(Box::from(id.into()))
    }

    /// 生成新段 ID（UUIDv7）
    #[must_use]
    pub fn generate() -> Self {
        Self(Box::from(uuid::Uuid::now_v7().to_string()))
    }

    /// 底层字符串引用
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SegmentId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

// ============================================================
// Offset（双键,P2-T3 归并铺路）
// ============================================================

/// 事件 Offset — 段内行号 + 全局序列号双键（ADR-109 归并排序键）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Offset {
    /// 全局单调序列号（会话内跨段连续;T3 k-way 归并的第一排序键）
    pub seq: u64,
    /// 段内行号（0-based;定位 JSONL 段文件内物理行）
    pub row: u64,
}

impl Offset {
    /// 构造双键 Offset
    #[must_use]
    pub const fn new(seq: u64, row: u64) -> Self {
        Self { seq, row }
    }
}

impl PartialOrd for Offset {
    /// 以 `seq` 为第一排序键,`row` 为第二排序键
    ///
    /// WHY:跨段归并时不同段的 row 独立编号不可比,必须按全局 seq 排序;
    /// 同段内 seq 与 row 同步递增,row 兜底保证严格全序（测试断言严格单调）。
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Offset {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.seq
            .cmp(&other.seq)
            .then_with(|| self.row.cmp(&other.row))
    }
}

impl std::fmt::Display for Offset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Offset(seq={}, row={})", self.seq, self.row)
    }
}

// ============================================================
// SessionEvent（会话事件流载荷）
// ============================================================

/// 会话事件 — append-only 段的最小持久化单元
///
/// # 与 Checkpoint 的关系（见模块文档）
///
/// - `metadata`:L0 `EventMetadata`（event_id UUIDv7 时间有序 / timestamp /
///   source / correlation_id / payload_version）——引用 L0 契约类型,
///   保证跨层审计一致性（依赖铁律 §2.2:L3 → L0 恒允许）
/// - `event_type`:开放字符串事件类型名（如 `"message.turn"` / `"tool.result"`）
/// - `payload`:可选业务负载字节（调用方按自身格式编码,存储层不透传解析）
///
/// WHY event_type 用 String 而非封闭枚举:存储层对事件类型保持开放
/// （封闭语义枚举留给上层转译层,对齐 app.rs 枚举密封精神但存储面需版本演进）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEvent {
    /// 事件元数据（L0 契约:event_id/timestamp/source/correlation_id）
    pub metadata: EventMetadata,
    /// 事件类型名（开放字符串,如 "message.turn"）
    pub event_type: String,
    /// 可选业务负载字节（存储层不解析）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<Vec<u8>>,
}

impl SessionEvent {
    /// 创建事件（metadata 自动生成 event_id + timestamp）
    #[must_use]
    pub fn new(event_type: impl Into<String>) -> Self {
        Self {
            metadata: EventMetadata::new("session-store"),
            event_type: event_type.into(),
            payload: None,
        }
    }

    /// 创建带业务负载的事件
    #[must_use]
    pub fn with_payload(event_type: impl Into<String>, payload: Vec<u8>) -> Self {
        Self {
            metadata: EventMetadata::new("session-store"),
            event_type: event_type.into(),
            payload: Some(payload),
        }
    }

    /// 以显式元数据创建事件（测试与外部转译层用）
    #[must_use]
    pub fn from_metadata(event_type: impl Into<String>, metadata: EventMetadata) -> Self {
        Self {
            metadata,
            event_type: event_type.into(),
            payload: None,
        }
    }
}

// ============================================================
// 持久化事件 schema 扩展（ADR-292 D1:thread.started / item.append）
// ============================================================

/// `thread.started` — 线程元数据事件类型（ADR-292 D1）
///
/// WHY 常量而非裸字符串：写入侧（nexus-app-server 落盘路径）与重构侧
/// （`thread_replay`）共用单一命名源，防两处字面量漂移。
pub const EVENT_TYPE_THREAD_STARTED: &str = "thread.started";

/// `item.append` — Item 级内容追加事件类型（ADR-292 D1）
pub const EVENT_TYPE_ITEM_APPEND: &str = "item.append";

/// `thread.started` 事件载荷 — 线程元数据（ADR-292 D1）
///
/// append-only：不改既有 `turn.submit` 写入路径与 serde 形态；
/// 本类型只被新增写入路径产出，旧数据流中不存在（重构端按缺省容忍）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadStartedPayload {
    /// 线程 ID（协议面 ThreadId 字符串形态）
    pub thread_id: String,
    /// 创建时刻（Unix 毫秒;协议面 Thread.created_at_ms 同源）
    pub created_at: u64,
}

/// `item.append` 事件载荷 — Item 级内容追加（ADR-292 D1）
///
/// # WHY 字段是任务清单三字段（item_id / item_kind / payload）的超集
/// ADR-292 验收线要求「回放重建的 `Vec<Item>` 与原始逐条一致（零丢失）」，
/// 而 Item 的协议面字段除上述三项外还有 turn_id / status / extras——缺任一
/// 重构即丢字段。本载荷是 Item 协议字段的**完整镜像**；thread_id 不入载荷：
/// 流内 `thread.started` 已携带线程身份，重构器从流上下文解析（写入侧契约
/// 保证其为会话流首事件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemAppendPayload {
    /// Item ID（协议面断点恢复游标）
    pub item_id: String,
    /// Item 类型标签（"message" / "tool_call" 等）
    pub item_kind: String,
    /// Item 载荷（JSON 形态字符串,协议面原样存储不解析）
    pub payload: String,
    /// 所属回合（Item.turn_id）
    pub turn_id: String,
    /// Item 状态（复用协议枚举;serde snake_case 形态稳定："in_progress" 等）
    pub status: ItemStatus,
    /// 实验字段逃逸舱（Item.extras 原样;缺省 = 未附加）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extras: Option<String>,
}

// ============================================================
// StoreConfig（存储配置）
// ============================================================

/// 会话存储配置 — 段滚动阈值 / 微批参数 / 自适应窗口 / 数据目录
///
/// # 微批参数语义（手册 §10.4,ADR-108）
///
/// - `batch_size`:微批最大事件数（默认 64）——pending 队列满该数立即刷写,
///   不等窗口到期（「≤64 条 / 2ms 自适应窗口」的上界）
/// - `base_window_ms`:自适应窗口基准（默认 2ms）——实际窗口在 1-4ms 间
///   按近期批大小反向调整:批大（吞吐高）缩窗至 1ms 降低延迟,
///   批小（吞吐低）扩窗至 4ms 攒批减少 IO 次数（文档注明"自适应"语义:
///   窗口 = 期望攒到足够事件的时间上限,随吞吐负反馈）
/// - `spawn_flush_loop`:是否自动启动后台定时刷写任务（默认 true;测试
///   关闭以获得确定性批触发;无 tokio runtime 环境自动不启动）
#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// 段文件最大行数,超过则滚动新段（默认 4096）
    pub max_rows_per_segment: u64,
    /// 微批最大事件数（默认 64）
    pub batch_size: usize,
    /// 自适应窗口基准毫秒数（默认 2;实际 1-4ms 负反馈调整）
    pub base_window_ms: u64,
    /// 是否自动启动后台定时刷写任务（默认 true）
    pub spawn_flush_loop: bool,
    /// 打开时执行索引尾部一致性探针,缺口即自愈重建（默认 true）
    ///
    /// WHY(R11 W3 / ADR-295 D4):段文件 fsync 与索引 insert 之间的崩溃窗口
    /// 会留下「段已落盘、索引缺尾行」状态(writer.rs 双写非原子登记),而
    /// `read_events` 读面以索引为准 ⇒ 缺口直接表现为回放截断。探针只读
    /// 每会话最后一个段文件的尾部记录 vs 索引 `MAX(offset)`(廉价,不整扫);
    /// 缺口即调用既有 `rebuild_index`(段文件权威源,INSERT OR IGNORE 幂等)。
    /// 权威源语义不动(ADR-290 D2):索引是加速面,探针只是把「加速面自愈」
    /// 从人肉触发升级为打开时自动触发。置 false 回到「永不干预」旧行为。
    pub repair_index_on_open: bool,
    /// 数据目录（JSONL 段文件 + SQLite 树索引）
    pub data_dir: PathBuf,
    /// 跨会话并行 flush 的 IO 额度（ADR-328 W5-5/S5-1）
    ///
    /// 语义：同时进阻塞池执行段追加的**会话组数上限**（`IoBudget` 背压——
    /// 额度耗尽时等待而非丢弃/无界排队）。组 = 单会话的批内事件切片，
    /// 组内严格保序（`Offset.seq` 单调），并行只发生在**不同会话的组之间**。
    /// `1` = 跨会话串行（与 S5-4 之前的行为逐字一致，作逃生门语义保留）。
    /// 默认 4【待验证，W5-7 基准同轮配对后可调】。
    pub io_flush_concurrency: usize,
    /// TreeIndex 读连接池深（ADR-328 S5-5；WAL 多读单写）
    ///
    /// 语义：**独立只读连接数**（默认 4【待验证】）。读路径经池轮询并发化,
    /// 写路径恒走唯一写连接。`0` = 不建池 ⇒ 读写共用单连接（与读池化之前
    /// 的行为逐字一致）。内存库恒为空池（独立内存库互不可见,见 tree.rs）。
    pub read_pool_size: usize,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            max_rows_per_segment: 4096,
            batch_size: 64,
            base_window_ms: 2,
            spawn_flush_loop: true,
            repair_index_on_open: true,
            data_dir: PathBuf::from("data/sessions"),
            io_flush_concurrency: 4,
            read_pool_size: 4,
        }
    }
}

impl StoreConfig {
    /// 以指定数据目录构建默认配置
    #[must_use]
    pub fn with_dir(dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: dir.into(),
            ..Self::default()
        }
    }

    /// 供测试用的紧凑配置（小段阈值 + 关闭后台任务,确定性批触发）
    #[must_use]
    pub fn test_config(dir: impl Into<PathBuf>) -> Self {
        Self {
            max_rows_per_segment: 8,
            batch_size: 4,
            base_window_ms: 2,
            spawn_flush_loop: false,
            repair_index_on_open: true,
            data_dir: dir.into(),
            // 测试面：并行度 2 / 读池 2——既 exerc 新路径又不放大时序噪声；
            // 需要严格串行/单读语义的测试显式置 1
            io_flush_concurrency: 2,
            read_pool_size: 2,
        }
    }
}
