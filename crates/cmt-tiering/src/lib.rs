//! CRATE-CONTRACT BEGIN
//! LAYER:    L3
//! ROLE:     经验卡片持久化 — Ω₁₀-Card 经验卡片的 SQLite 持久化与检索
//! BACKEND:  sqlite
//! PRODUCERS: 0 -
//! CONSUMERS: 1 chimera-cli
//! MATURITY: TRUE
//! CRATE-CONTRACT END
//! 经验卡片持久化 — Ω₁₀-Card 经验卡片的 SQLite 持久化与检索
//!
//! 对应架构层:L3 Storage
//! 对应创新点:CMT(Capability Memory Tiering) 的**存活面**
//!
//! # 架构减法（ADR-328 D1 / DP-1 方案 C，2026-11-20）
//!
//! 本 crate 此前是「四级能力内存（Hot/Warm/Cold/Ice）」+「自动迁移」+「LSCT
//! 任务感知策略」+「分层回放池」+「金字塔存储映射」+「SQLite 连接池」的合体
//! （src 8,598 行 / 28 文件）。实测（ADR-328 附录 A）证明：
//!
//! - **四层机器已装配但生产链零生产者**：全仓 `cmt.insert(...)` 只出现在
//!   `crates/osa-coordinator/tests/e2e.rs`（测试文件）⇒ 协调器在组合根被构造、
//!   decay 循环默认开（周期 60s），但四层**永远收不到条目**，循环恒空转；
//! - `Arc<CmtCoordinator>` 是 `composition.rs::build()` 的**局部变量**
//!   （不进 `AppContext`）⇒ 装配即丢弃；
//! - `PyramidStorageMapper` / `TieredReplayPool` / `LsctPromoter` /
//!   `LsctDemoter` / `SqlitePool` 跨 crate 生产消费者**均为 0**；
//! - `warm.rs` 与 `cold.rs` 各 15 个公共方法**逐一平行**（≈1,372 行整套双实现）；
//! - `coordinator.rs` 与 `migrator.rs` 的 `promote_to_hot` **代码自陈重复**
//!   （`coordinator.rs:16`：「两者在 promote_to_hot 逻辑上重复,保留独立实现」）。
//!
//! ⇒ 按减法优先序（删除 > 合并 > 下沉 > 抽象 > 新增），四层机器与其全部派生面
//! **整体退场**，本 crate 收敛为**单一职责**：经验卡片持久化。
//!
//! # 存活面职责
//!
//! - `ExperienceCardStorage`：经验卡片的 SQLite 持久化（表 `experience_cards`
//!   + 五复合索引 + 热缓存 + 三因子检索 + 错误签名检索 + 训练证据落盘 +
//!   完整性审计）；
//! - `DecayCalculator`：条目优先级衰减计算（`priority = access_count ×
//!   exp(-Δt / τ)`）——**注意**：它的外部消费者是 `chimera-mas`（L9）的
//!   PDCA 归档面，与被删的四层**无关**，故保留；
//! - `CapabilityEntry` / `Tier`：能力条目数据模型（外部消费者：
//!   `crates/chimera-mas/benches/mas_benchmark.rs`）；
//! - `Tier` = L0 `nexus_contracts::ArchiveTier` 的别名（ADR-328 D7）——单一类型源。
//!
//! # 事件面
//!
//! 本 crate 此前发布 3 个 NexusEvent 变体（`CapabilityTiered` /
//! `CapabilityTierStatsReported` / `LsctTierSwitched`），其**唯一构造点**都在
//! 被删的四层/LSCT 面内 ⇒ 现 `PRODUCERS: 0`。**变体本身不删**（硬红线：
//! 禁删 NexusEvent 变体），而是按仓库既有「零消费者事件归属台账」纪律登记为
//! 无生产构造者（`scripts/event_ownership_baseline.txt` 同批登记）。
//!
//! # 经验卡片持久化的**生产接线在 L10**，不在本 crate
//!
//! `CmtCoordinator::with_card_persistence`（被删）曾是 crate 内的
//! 「L1 `ExperienceCardBus` → L3 存储」接线，但它只订阅 **broadcast 单流**；
//! 生产真正使用的是 `crates/chimera-cli/src/experience_loop.rs`
//! `spawn_card_persistence_subscriber`（**broadcast + Critical 双流**，
//! 是前者的**超集**）⇒ 删除不丢能力。守卫侧亦已存在：
//! `crates/chimera-cli/tests/experience_loop_closure_e2e.rs`
//! `experience_loop_closure_end_to_end` 断言「高分卡应经 Critical 通道持久化到 L3」。
//!
//! # 架构红线
//!
//! - 所有跨层通信走 EventBus(§2.2 依赖铁律)
//! - 禁持锁跨 await；SQLite 访问一律 `spawn_blocking`
//! - 单函数 ≤ 200 行,禁止 unwrap()/expect() 在非测试代码
//! - 所有 async fn 满足 Send + 'static 约束

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

// === 模块声明 ===
/// 衰减计算器（条目优先级衰减）——外部消费者为 chimera-mas(L9) 的 PDCA 归档面
pub mod decay;
pub mod error;
/// 经验卡片持久化(SQLite 五复合索引 + 热缓存,ADR-049 内嵌) —— 本 crate 的唯一主职责
pub mod experience_card_storage;
/// PRAGMA 能力 wrapper —— `PragmaCapable` 的本 crate 实现（orphan rule 迫使各 crate 各自 newtype）
pub mod storage_impl;
pub mod types;

// === 关键类型重导出,简化外部导入 ===
pub use decay::{DecayCalculator, DEMOTION_THRESHOLD};
pub use error::CmtError;
pub use storage_impl::PragmaConn;
pub use types::{CapabilityEntry, CapabilityId, Tier};

// === Phase 3 L3 存储层组件重导出(§8.2) ===
pub use experience_card_storage::{CardStorageIntegrityReport, ExperienceCardStorage};

/// v2.3 §(b.5) 落盘扫描策略(本 crate 单一口径)。
///
/// 只拦截硬载荷（私钥 PEM / 云凭证 / 服务令牌 = `Block`），高熵串与键名
/// 启发式降为 `Pass` 防误报（误报会让正常能力被无声丢弃）。
///
/// WHY 单源：ADR-328 退场前，本 crate 的 warm/cold/ice/experience_card_storage
/// 各自逐字复制同一匿名结构体（五份）。策略一旦分叉，“各层同口径”只能靠人记住，
/// 而 G-84 升入口级后需要逐入口插桩——插桩点数增加必然放大复制风险。
/// 四层退场后本函数**只剩 `experience_card_storage` 一个调用点**，单源性质更强。
pub(crate) fn hard_payload_scan_policy() -> nexus_contracts::sensitive::ScanPolicy {
    nexus_contracts::sensitive::ScanPolicy {
        on_high_entropy: nexus_contracts::sensitive::SensitiveDisposition::Pass,
        on_secret_kv: nexus_contracts::sensitive::SensitiveDisposition::Pass,
        ..Default::default()
    }
}

/// 预导入模块 — 提供最常用类型
pub mod prelude {
    pub use crate::decay::{DecayCalculator, DEMOTION_THRESHOLD};
    pub use crate::error::CmtError;
    pub use crate::experience_card_storage::{
        CardStorageIntegrityReport, ExperienceCardStorage,
    };
    pub use crate::types::{CapabilityEntry, CapabilityId, Tier};
}
