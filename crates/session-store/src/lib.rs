//! CRATE-CONTRACT BEGIN
//! LAYER:    L3
//! ROLE:     session-store — 会话事件流存储（append-only 段 + CBMR 微批写）
//! BACKEND:  sqlite
//! PRODUCERS: 0 -
//! CONSUMERS: 2 chimera-cli,nexus-app-server
//! MATURITY: TRUE
//! CRATE-CONTRACT END
//! session-store — 会话事件流存储（append-only 段 + CBMR 微批写）
//!
//! 对应架构层: **L3 Storage**（Phase 2 新增,ADR-141,workspace 第 40 个 crate）
//! 对应任务: **P2-T2 存储面 + P2-T3 归并回放/不变量 均已交付**（手册 W9 T-07 / ADR-108 CBMR 微批写 / ADR-109 k-way 归并 `replay` / v4.0 WI-18 model-visible `to_model_view`）
//!
//! > **文档-代码同步（2026-10-06 核验）**：本模块头此前标注「归并本身是 T3,本任务只做存储面 / 不变量打点属于 T3」为 **P2-T2 期陈旧文本**。现 `replay`（k-way BinaryHeap 归并 + from-offset 续读 + fork 前缀链 + 时间戳单调校验/`out_of_order_count` 打点）与 `to_model_view`（白名单投影 + 敏感剔除）**均已实现并测试**，且 replay 已接入 `nexus-app-server`（`with_session_store` 双写 + `replay_since` + 集成测试）。遗留开放项见文末。
//!
//! > **装配态再订正（2026-10-10 / v3.5 自查追加，只加注不改写上方历史）**：上句「replay 已接入」
//! > 与本文末尾的「装配态订正」段同文件共存而未被订正，容易被单独读成生产事实。现明写口径：
//! > 「已接入」仅指**代码层 + 测试层**（`replay_since` 是 `server.rs` 的 pub API，集成测试走它）。
//! > **生产装配未启用双写**：当时 `server.rs` 的 `#[cfg(test)]` 区起点在其调用点之前，
//! > 而 `AppServer::with_session_store` 的两个调用点均在测试区内；组合根
//! > `chimera-cli/src/composition.rs` 的 `build_app_server(ctx)` 走
//! > `AppServer::with_backend(ctx.server_config, backend)`
//! > （2026-10-26 R2 现取：改以函数名锁定以免再腐；该文件内无 `with_session_store` 调用），
//! > ⇒ `store` 字段为 `None`，`replay_since` 在仓内**无生产调用方**。
//! > 因此本 crate 在现行生产链上仍处于 **DORMANT**（声明装配但生产关闭），段文件与树索引
//! > 在生产路径上不产生数据；收口径选项与需 ADR 的部分见文末「装配态订正」段（不在此重复）。
//! >
//! > **行号锚点说明（ADR-328 W0-3，2026-11-20）**：本段（及下文各段）中的 `server.rs:NNN`
//! > 均为**当时的读数**，随 `crates/nexus-app-server/src/server.rs` 演进已漂移
//! > （例如 `#[cfg(test)]` 区起点当时记作 `:634`，2026-11-20 现取为 `:785`）。
//! > **改动手线后一律按符号名重定位**（`AppServer::with_session_store` /
//! > `AppServer::replay_since` / `AppServer::persist_turn`），不要沿用任何历史行号。
//! > 本段的**结论**也已是历史快照——后续「装配态三订正 / 四订正」两段才是现况：
//! > 写面与读面均已 PRODUCTION-WIRED。
//!
//! > **装配态三订正（2026-11-08，X2-U08/P4 深审 Z-3，工程工单 G）**：上段「DORMANT/生产
//! > 装配未启用双写」已漂移——**写面已生产装配**：chimera-cli 组合根 composition.rs 的
//! > `build_app_server(ctx)` 现走 `CbmrWriter::open` + `AppServer::with_session_store`
//! > （CBMR 会话双写，C-63/ADR-224 D1/ADR-225 D4；N-4 降级分支：打开失败仅 warn 退回
//! > with_backend 双写关闭，不单点失败）。读面 `replay_since` 维持无生产调用方（预留,
//! > 现无断线重连 CLI 面,为绿接线=虚构消费）。口径：**写面 PRODUCTION-WIRED / 读面预留**。
//!
//! > **✅ 装配态四订正（2026-11-13，ADR-292 P3 桥——读面从预留转生产）**：上段「读面
//! > 预留」**已被 ADR-292 修订**（修订 ADR-290 D4，追溯 ADR-259 D3/U-08 的预留前提）：
//! > HCW v3 蓝图 §二/§5.5 赋予读面真实消费场景——Anthropic Message threads `continue`
//! > 返回 404（服务端线程 best-effort 过期）时按 Thread 段回放重建对话。落地形态：
//! > ① 事件 schema append-only 扩展 `thread.started`/`item.append`（D1，旧 `turn.submit`
//! > 写入路径与 serde 形态不动）；② `thread_replay` 纯函数重构器 + Offset↔ItemId
//! > 游标映射（D2/D3）；③ `CbmrWriter::replay_session` 段文件权威源回放入口；
//! > ④ nexus-app-server `replay_thread_from_store` 线程级回放桥 + `replay_since`
//! > store 兜底分支（D4，生产调用点在 server.rs 生产段，ledger_parity_locks 锁 5
//! > 已按 D5 翻转为接生产行为锁）。口径：**写面 PRODUCTION-WIRED / 读面
//! > PRODUCTION-WIRED（threads 404 安全网）**。
//!
//! # 设计概览（Checkpoint 线性快照 → append-only 段 + 微批写）
//!
//! 会话持久化从「Checkpoint 线性快照」（L0 `nexus_contracts::Checkpoint`,
//! 低频全量落盘）升级为「事件流补充」:
//!
//! ```text
//!   写路径:  append(ev) ──► pending 攒批(≤64/2ms 自适应窗口)
//!                                │ flush(经 spawn_blocking)
//!                                ▼
//!                        JSONL 段文件(每 Thread 一段, 长度前缀 WAL 意向)
//!                                │
//!                        SQLite 树索引(segments/events, 单事务批量)
//!
//!   读路径:  read_events ──► SQLite 树索引(spawn_blocking, 与写并发 WAL)
//!
//!   fork:    fork(session, offset) ──► 前缀段元数据复制(零事件数据拷贝)
//! ```
//!
//! - **段文件**:`<session_id>.<segment_index>.jsonl`,长度前缀 + JSON 数据,
//!   崩溃时截断半条尾部,`append` 返回 Ok 前 fsync（不丢已确认事件）
//! - **Offset 双键**:`{ seq 全局单调, row 段内行号 }`——`replay` k-way 归并
//!   回放的排序键（seq 主序 + row 次序；ADR-109，已交付）
//! - **CBMR 微批写**:SQLite 写操作从 N 次（单条直写）降为 ceil(N/64) 次,
//!   基准输出 `syscall_reduction_pct`（T8/T9 模式固定 n 单次采样）
//! - **model-visible 不变量打点**:`to_model_view` 白名单投影（WI-18）+ 投影时映射表
//!   `MODEL_VISIBLE_MAPPING`（ADR-201 D1）;**生产消费者已接线**（`nexus-app-server::
//!   model_visible_context`,ADR-201 D2/WI-G11）,logged ≠ model-visible 语义已在 `model_view` 文档固化
//!
//! # 崩溃恢复（T3 已承接）
//!
//! 段 fsync 与索引 insert 非原子；崩溃后「已确认 = 段 fsync」语义下，回放走**纯段文件扫描**
//! （`replay` 只读路径不经 SQLite），索引缺失/陈旧不影响回放正确性——段文件为权威源。
//!
//! # 遗留开放项（需设计决策，非存储面缺陷）
//!
//! 原「`turn.submit` 不在白名单、接线须先对齐分类学」开放项已由 **ADR-201 裁决闭合**
//! （D1 投影时映射 `turn.submit→model.request`;D2 首个生产消费方
//! `AppServer::model_visible_context`）——追加映射行仍须评审（映射表为显式常量 + 测试锁）。
//! 存留项:`model_view` 对中文/混淆键名的敏感启发式边界（`model_view.rs` 文档注明,维持现状）。
//!
//! > **装配态订正（2026-10-08 / v3.5 W6-1 全栈取证）**：上方“D2 首个生产消费方
//! > `AppServer::model_visible_context`”仅在**代码层**成立，当时**生产链未启用双写**：
//! > `AppServer::with_session_store` 的唯一调用点在 `server.rs` 的 `#[cfg(test)]` 区之后，
//! > 而组合根 `chimera-cli/src/composition.rs::build_app_server` 走 `AppServer::with_backend(...)`
//! > ⇒ `store` 字段为 `None`，`persist_turn`/`model_visible_context` 均直接返回
//! > `ServerError::StoreNotConfigured`。后果：段文件与树索引在现行生产路径上不会产生数据，
//! > “崩溃恢复靠段文件”这条红线也尚未在生产态被检验过（而 `nexus-app-server` 对本 crate 是**硬依赖**）。
//! > 两条收口径已列为待裁决策（不得两值并存）：① 组合根接 `with_session_store` 使双写真生效
//! > （新增 `chimera-cli|session-store` 边 ⇒ 触 `dep_edge_freeze.txt` 登记，且必须先定义存储不可用时的
//! > N-4 降级姿态，现仅 Err 无降级）；② 降为 `optional` 并把对外表述从“生产后端”改为“诊断面”，
//! > 同步 CRATE-CONTRACT 的 CONSUMERS/MATURITY 语义（需 ADR：`MATURITY` 是由 crate 内自陈标签
//! > **机器派生**的字段，手写改值会被 G-59 拒）。本段只陈述装配态，不改机器字段。
//!
//! > **✅ 装配态再订正（2026-10-27 / R2 C-63，ADR-224 D1 + ADR-225 D4）**：上段的「生产链
//! > 未启用双写」**已不再成立**。选了收口径①：组合根
//! > `chimera-cli/src/composition.rs::build_app_server` 现在构造 `CbmrWriter` 并经
//! > `AppServer::with_session_store` 注入 ⇒ 装配态 **DORMANT → PRODUCTION-WIRED**，
//! > `store` 字段在 `serve`/`acp` 路径上非 `None`。
//! > - 构造入口是 `CbmrWriter::open()`（async，经阻塞池）而不是 `new()`（M51/C-62）。
//! > - N-4 降级姿态已定：**打开失败只 `warn!` 并退回 `with_backend`（双写关闭）**，
//! >   不让持久化成为服务启动的单点失败（best-effort 语义）。
//! > - `chimera-cli|session-store` 边已登记 `scripts/dep_edge_freeze.txt`；
//! >   CRATE-CONTRACT 的 CONSUMERS 已由 `--install` 派生为 `2 chimera-cli,nexus-app-server`。
//! > ⇒ 「崩溃恢复靠段文件」这条红线**自此进入生产可检验面**（此前只在测试里被检验）。
//! > 数据目录：`~/.chimera/sessions/`（与 `experience_cards.db` 同域）。
//! > 本段同样只陈述装配态；上段保留为历史快照（只加注不改写）。
//!
//! # 红线遵守
//!
//! - `#![forbid(unsafe_code)]`:rusqlite 内部 FFI unsafe 不传播
//! - SQLite **打开/DDL/写入**均经 `tokio::task::spawn_blocking`（无 runtime 降级同步）
//!   — M51/C-62 把红线从「写入」扩到「打开与 DDL」：`CbmrWriter::open()` 是 async 入口，
//!   `CbmrWriter::new()` 是同步路径（仅供测试/同步上下文，内部同属阻塞调用）
//! - 禁持锁跨 await（锁段内快照 → 释放 → await）
//! - `PRAGMA journal_mode=WAL` 经 `pragma_update`（项目红线）
//! - 库代码禁 unwrap/expect（thiserror 传播）

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

/// 错误类型 — StoreError（Io / WalCorrupt / OffsetMismatch / ForkViolation 等）
pub mod error;

/// 核心类型 — SessionId / SegmentId / Offset 双键 / SessionEvent / StoreConfig
pub mod types;

/// append-only 段 — SegmentWriter（WAL 意向 + 崩溃恢复截断）
///
/// ADR-328 W3-1：`SegmentWriter` **不再从 crate 根重导出**——它是本 crate 的段写
/// 实现细节（唯一调用方是 crate 内的 `CbmrWriter`），仓外零消费者 ⇒ 下沉后
/// 「它有公开写入口却无生产消费者」这条死债（G-172 记为
/// `SegmentWriter::{append, append_batch}`）自然消解，G-172 可翻绿。
/// WHY 模块保持 `pub`（而非私有）：段文件格式与 `SegmentMeta` 是跨 crate 的公开契约面，
/// 模块路径 `session_store::segment::*` 仍可达；本项只把 `SegmentWriter` 从
/// **crate 根**的 advertised 面上摘掉（G-172 的判据口径正是 crate 根重导出）。
pub mod segment;

/// SQLite 树索引 — TreeIndex（segments/events + fork 零拷贝）
pub mod tree;

/// SQLite schema 迁移适配器与版本表。
pub mod schema_migration;

/// CBMR 微批写 — CbmrWriter（≤64/2ms 自适应窗口 + spawn_blocking）
pub mod writer;

/// k-way 归并回放 — 多段时间线全局单调序列（ADR-109,纯段文件读取）
pub mod replay;

/// model-visible 白名单投影 — 「model-visible means logged」不变量（WI-18）
pub mod model_view;

/// 线程回放重构器 — 事件流 → Item 序列 + Offset↔ItemId 游标映射（ADR-292 D2/D3）
pub mod thread_replay;

pub use error::StoreError;
pub use model_view::{to_model_view, ModelVisibleEvent};
pub use replay::{replay, ReplayItem, ReplayStream};
pub use segment::{
    list_segment_files, segment_path, SegmentFileReader, SegmentMeta, SegmentRecord,
};
pub use thread_replay::{
    item_append_event, rebuild_items, thread_started_event, CursorEntry, RebuildResult,
};
pub use tree::{
    compose_content_fingerprint, content_probe_enabled, content_probe_verdict, ContentProbeEntry,
    ContentProbeOutcome, ContentProbeReport, ContentProbeVerdict, EventRow,
    IndexContentFingerprint, IndexRepairEntry, RebuildStats, SegmentNode, SegmentSource,
    SessionTree, StoredEvent, TreeIndex, INDEX_PROBE_ENV,
};
pub use types::{
    ItemAppendPayload, Offset, SegmentId, SessionEvent, SessionId, StoreConfig,
    ThreadStartedPayload, EVENT_TYPE_ITEM_APPEND, EVENT_TYPE_THREAD_STARTED,
};
pub use writer::{CbmrWriter, FlushObservability};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;
    // ADR-328 W3-1：SegmentWriter 已从 crate 根摘除 ⇒ 测试面改走模块路径
    use crate::segment::SegmentWriter;
    use proptest::prelude::*;

    /// proptest 的事件生成策略:event_type 序号化 + 可选随机负载
    fn event_strategy() -> impl Strategy<Value = SessionEvent> {
        // WHY any::<Option<Vec<u8>>>:proptest 为 Option<T> 提供 Arbitrary(T: Arbitrary),
        // 比 proptest::option::any 组合器更简洁
        (
            0u64..1024,
            proptest::option::of(proptest::collection::vec(any::<u8>(), 0..64)),
        )
            .prop_map(|(i, payload)| SessionEvent {
                metadata: nexus_contracts::EventMetadata::new("session-store"),
                event_type: format!("ev-{i}"),
                payload,
            })
    }

    /// 从段文件读回全部事件（测试专用 reader:剥长度前缀 + 解析 JSON）
    fn read_segment_file(path: &std::path::Path) -> Result<Vec<SessionEvent>, StoreError> {
        let bytes = std::fs::read(path).map_err(|e| StoreError::Io {
            context: format!("读取段文件 {} 失败", path.display()),
            source: e,
        })?;
        let mut pos = 0usize;
        let mut out = Vec::new();
        while pos < bytes.len() {
            if bytes.len() - pos < 4 {
                return Err(StoreError::WalCorrupt {
                    path: path.display().to_string(),
                    reason: "尾部残留不足 4 字节长度前缀".into(),
                });
            }
            let len = u32::from_le_bytes(bytes[pos..pos + 4].try_into().expect("len")) as usize;
            pos += 4;
            if bytes.len() - pos < len {
                return Err(StoreError::WalCorrupt {
                    path: path.display().to_string(),
                    reason: "数据不足长度前缀指示".into(),
                });
            }
            // JSON 行 = SegmentRecord(内嵌 seq/row),仅取事件本体
            let record: SegmentRecord =
                serde_json::from_slice(&bytes[pos..pos + len]).map_err(|e| {
                    StoreError::Serialization {
                        reason: format!("段文件 JSON 解析失败: {e}"),
                    }
                })?;
            out.push(record.event);
            pos += len;
            if pos >= bytes.len() {
                break;
            }
            if bytes[pos] != b'\n' {
                return Err(StoreError::WalCorrupt {
                    path: path.display().to_string(),
                    reason: "记录未以换行结尾".into(),
                });
            }
            pos += 1;
        }
        Ok(out)
    }

    proptest! {
        /// 任意事件序列 append 后顺序完整（属性测试）
        ///
        /// 不变量:① Offset.seq 严格单调(+1);② Offset.row 严格单调(+1);
        /// ③ 段文件读回的事件顺序 == append 顺序;④ 事件内容保真(event_type/payload)。
        #[test]
        fn append_sequence_preserves_order_and_content(events in proptest::collection::vec(event_strategy(), 0..64)) {
            let dir = tempfile::tempdir().expect("tempdir");
            let sid = SessionId::new("prop-seq");
            let mut writer = SegmentWriter::open_or_create(dir.path(), &sid, 0, 0)
                .expect("open_or_create");

            let mut last_seq: Option<u64> = None;
            let mut last_row: Option<u64> = None;
            for ev in &events {
                let off = writer.append(ev).expect("append");
                if let Some(ls) = last_seq {
                    prop_assert_eq!(off.seq, ls + 1, "全局 seq 必须逐 +1 单调");
                } else {
                    prop_assert_eq!(off.seq, 0, "首事件 seq 从 0 起");
                }
                if let Some(lr) = last_row {
                    prop_assert_eq!(off.row, lr + 1, "段内 row 必须逐 +1 单调");
                }
                last_seq = Some(off.seq);
                last_row = Some(off.row);
            }
            prop_assert_eq!(writer.row_count(), events.len() as u64);

            // 段文件读回顺序与内容保真
            let read_back = read_segment_file(writer.path()).expect("read segment");
            prop_assert_eq!(read_back.len(), events.len());
            for (a, b) in read_back.iter().zip(&events) {
                prop_assert_eq!(a, b, "事件内容必须逐条保真");
            }
        }
    }

    /// Ch11.3 SessionStore 契约不变式:跨多段 append 后 replay 输出全局单调且与
    /// 写入顺序一致(k-way 归并 100% 顺序一致性),from-offset 断点续读不重不漏
    /// (WAL 已确认事件不丢失的读面锚点)。
    #[test]
    fn session_contract_invariant_append_then_replay_order() {
        use crate::replay::replay;
        use crate::segment::SegmentWriter;
        use crate::tree::{EventRow, TreeIndex};
        use crate::types::SegmentId;

        let tree = TreeIndex::open_in_memory().expect("open_in_memory");
        let dir = tempfile::tempdir().expect("tempdir");
        let sid = SessionId::new("contract-seq");
        let per_seg: u64 = 2; // 多段滚动归并
        let segs: u64 = 6;
        let n = per_seg * segs; // 12
        let mut start_seq = 0u64;
        for idx in 0..segs as u32 {
            let mut w = SegmentWriter::open_or_create(dir.path(), &sid, idx, start_seq)
                .expect("open_or_create");
            let events: Vec<SessionEvent> = (start_seq..start_seq + per_seg)
                .map(|i| SessionEvent::with_payload(format!("ev-{i}"), vec![i as u8]))
                .collect();
            let offsets = w.append_batch(&events).expect("append_batch");
            let seg_id = SegmentId::generate();
            tree.insert_segment(&w.meta(seg_id.clone(), None))
                .expect("insert_segment");
            let rows: Vec<EventRow> = offsets
                .iter()
                .zip(events)
                .map(|(off, event)| EventRow {
                    offset: off.seq,
                    session_id: sid.clone(),
                    segment_id: seg_id.clone(),
                    event,
                })
                .collect();
            tree.insert_events(&rows).expect("insert_events");
            start_seq += per_seg;
        }

        // 不变量 1:回放 seq 严格全局单调(第 i 条 seq == i)+ 内容与写入顺序逐项一致
        let stream = replay(&tree, dir.path(), &sid, Offset::new(0, 0)).expect("replay");
        assert_eq!(stream.merge_degree(), segs as usize, "k-way 归并 k = 段数");
        let items = stream.collect().expect("collect");
        assert_eq!(items.len(), n as usize, "回放必须完整(已确认事件不丢失)");
        for (i, item) in items.iter().enumerate() {
            assert_eq!(item.offset.seq, i as u64, "回放 seq 必须全局单调 +1");
            assert_eq!(
                item.event.event_type,
                format!("ev-{i}"),
                "回放顺序必须与写入一致"
            );
        }
        // 不变量 2:from-offset 断点续读(不重不漏)
        let resumed = replay(&tree, dir.path(), &sid, Offset::new(5, 0))
            .expect("replay")
            .collect()
            .expect("collect");
        assert_eq!(resumed.len(), (n - 5) as usize, "from=5 续读条数正确");
        assert_eq!(resumed[0].offset.seq, 5, "续读首条 seq 必须为 5");
    }
}
