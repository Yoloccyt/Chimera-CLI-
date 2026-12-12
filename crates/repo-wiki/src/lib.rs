//! CRATE-CONTRACT BEGIN
//! LAYER:    L5
//! ROLE:     仓库知识沉淀 — 跨层共享索引的代码 Wiki 与知识图谱
//! BACKEND:  sqlite
//! PRODUCERS: 1 WikiUpdated
//! CONSUMERS: 1 chimera-cli
//! MATURITY: TRUE
//!
//! # 模块面状态(W1 波次登记,消除"可达≠被用"第三态)
//!
//! - LIVE: store / fts / search /
//!   vector::hnsw_store(仅 `HnswConfigSource` 适配实现;re-export 见 GATED) /
//!   knowledge_ports(`KnowledgeSearchPort for WikiStore`) /
//!   ports(`WikiWritePort` / `WikiLifecyclePort` / `IndexState`;W-V7 P4 新增,
//!   生产消费者 = chimera-cli `L5Ports`,详见下方「P4 端口面与依赖倒置」段) /
//!   agent_grep / metrics / types / error / generator / contradiction + relation /
//!   iscm(经 chimera wiki --ingest/--anchors 生产消费) /
//!   skills(graph/lifecycle/loader,经 chimera wiki --skills 生产消费) /
//!   workflow(port + handler,x-23 Task 10 起经组合根 WorkflowPlane 装配,
//!   chimera wiki --ingest/--skills/<query> 生产消费 DAG 流量) /
//!   schema_migration(entries 迁移集 + 工作流审计迁移集:每次 `WikiStore::open`
//!   与工作流审计落库经 `nexus_core::run_migrations` 执行)
//! - LIVE(2026-12-04 A1 修复落地后订正):`WikiUpdated` **投递面** —— 变体在
//!   `src/store/writer.rs::publish_wiki_updated`(写线程提交后路径,`effect.publish`
//!   门后)被真实构造,且生产装配面**已注入共享 EventBus**:注入入口
//!   `chimera-cli/src/db_open.rs::open_wiki_store_with_bus`(`:58-67`)在两条
//!   L10 生产构造点被调用 —— `chimera-cli/src/commands/wiki.rs:156`(search)
//!   与 `chimera-cli/src/composition.rs:762`(`WikiWorkflowPlane::get`,注释明写
//!   「写线程提交后路径据此投递 `WikiUpdated`」)。⇒ `ctx.bus` 为 `Some`,
//!   `publish_wiki_updated` 真实投递,消费方 `efficiency-monitor/src/auditor.rs`
//!   的 `count("WikiUpdated")` **进程内可观测**。
//!   WHY 本段由 GATED 改判 LIVE:A1 修复提交 `c9f33878` 晚于本契约头 GATED 声明
//!   的引入提交 `9bcc87d5`(已用 `git merge-base --is-ancestor` 验证祖先关系),
//!   原 GATED 段描述的「生产零投递 / `count("WikiUpdated")` 生产恒 0」在修复后
//!   已不成立,保留会误导读者以为观测断链未闭合(ADR-347 三态口径要求事实对齐)。
//!   WHY PRODUCERS 行不改:`PRODUCERS/CONSUMERS` 是 `scripts/crate_contract.py`
//!   从"src/ 内构造点"派生的机器字段(口径见 `event-bus/src/lib.rs` 的
//!   「装配态口径」段:它描述"本 crate 定义了哪些事件",**不是**"已在生产运行"),
//!   故 `PRODUCERS: 1 WikiUpdated` 表述属实;投递面事实以本 LIVE 行为准。
//!   **跨进程仍无通道**(本行不涉及):`event_counts` 是纯进程内 `DashMap`
//!   (`auditor.rs:248`),`WikiUpdated` 的 severity 是 Normal
//!   (`nexus-events/src/registry.rs:171`)故不进 `FileWalCriticalSink`,
//!   且 L5→L10 / L9→L10 向上依赖被 `AGENTS.md` §2.2 禁止 ⇒ 无合法跨进程计数桥。
//!   另:one-shot `chimera wiki --ingest` 进程内**不存在 auditor** ——
//!   `spawn_experience_loop`(唯一 `RuntimeAuditor` 生产构造点)全仓仅
//!   `chimera-cli/src/commands/tui.rs:237` 装配。缺口证据见
//!   `crates/chimera-cli/tests/auditor_cross_process_gap.rs`。
//! - GATED(生产零消费面,2026-12-03 对拍补登记):`config` 模块只承载
//!   `WikiConfig` 的便捷构造器(`with_path` / builder 链),全仓调用点仅本 crate
//!   测试面(`config.rs` 自测 + `store.rs` 自测),生产装配零命中 —— 类型本体
//!   `WikiConfig` 在 `types`(已列 LIVE),故本 crate 不因该模块而虚增能力面。
//! - GATED(A5 公开面,2026-12-03 全仓 Grep 对拍):
//!   `knowledge_ports::WikiTextEmbedder` —— 全仓构造/导入仅 `a5_typed_api`
//!   集成测试与 crate 自身重导出;L10 `KnowledgePorts` 只消费调用方注入的
//!   `dyn TextEmbeddingPort`,从未构造本类型。`TextEmbeddingPort` 是 L0 trait,
//!   且 L10 `KnowledgePorts` / L9 `WikiRetriever` 检索链自身已标 GATED,
//!   不属本 crate 三态面;此处只标 `WikiTextEmbedder`,不替上游改判。
//!   `vector::hnsw_store::HnswStore` 公开名 —— 实为 `nexus_compute::HnswStore`
//!   的兼容 re-export,本 crate 生产路径直接使用 nexus-compute 类型;该公开名
//!   全仓引用均在测试/bench(本 crate、quest-engine 等),零上游生产引用。
//!   模块内 `HnswConfigSource for HnswConfig` 被 store/hnsw 建图路径使用,
//!   属 LIVE,故只标 re-export 名,不把整个模块标 GATED。
//!   `FtsCapability` 重导出同理:类型被 `store::reads` 与 `WikiStore::fts_capability`
//!   生产路径使用,属 LIVE,不因上游零直接导入而标 GATED。
//!   复核后同样不标 GATED:`contradiction` 由 `store::writes` 的
//!   `insert_with_contradiction_check` 调用;`schema_migration` 由
//!   `WikiStore::open` 的 `init_schema` 执行;`generator` 由 `store::ingest`
//!   及 `chimera wiki` 查询嵌入使用 —— 上游直接导入数不等于内部生产调用。
//! - RETIRED(W1 已物理删除):vector 内存 KNN 三面 / rules_layer /
//!   procedural_blueprint / experience_bank / behavior_localization(BGPD 通道)
//!
//! # P4 端口面与依赖倒置(W-V7 / 2026-12-10 / ADR-362)
//!
//! - **依赖面变化(BREAKING)**:`nmc-encoder`(L2)自本波次起由 `[dependencies]`
//!   降级为 `[dev-dependencies]` —— 生产 `src/` 零引用,仅 `generator.rs` 的
//!   `#[cfg(test)]` 端口适配器用它验证端口语义路径的既有断言。
//!   **`WikiGenerator::with_text_encoder` 已移除**,取而代之
//!   `with_embedder(Arc<dyn TextEmbeddingPort>)`;倒置前该关联函数全仓零生产调用方
//!   ⇒ 生产行为不变。生产装配面因此少一条 L5→L2 边
//!   (`scripts/dep_edge_freeze.txt` 同批摘除 `repo-wiki|nmc-encoder`),
//!   `nmc-encoder` 自此在 `chimera-cli` 默认生产图中不再可达,已按 ADR-362
//!   登记为冻结孤岛(`scripts/crate_reachability_freeze.txt`)。
//! - **新增 `ports` 面**:`WikiWritePort`(写面 10 方法)/ `WikiLifecyclePort`
//!   (生命周期 + 运维 6 方法)/ `IndexState`(`epoch` / `built_epoch` / `built`
//!   三字段快照,不含内部 `Arc`,可自由跨层传递与比较);实现见
//!   `src/store/ports_impl.rs`,为**纯转发**(零业务逻辑),端口签名与 `WikiStore`
//!   固有方法**逐字一致**(4 处签名以真实签名为准,详见 ADR-362 决策 2)。
//!   生产消费者 = `chimera-cli` 的 `L5Ports{search,write,lifecycle}`
//!   (`composition.rs`,由**单个** `Arc<WikiStore>` 派生三面,同一实例)。
//!   **WHY 落 L5 内部而非上提 L0**:写面语义是 L5 领域概念(`ArchiveReason` /
//!   `WriteReceipt` / `IscmAnchor` / `Layer` / `IngestSummary` /
//!   `ContradictionResult` 全是 repo-wiki 自有领域类型),上提会把领域模型泄漏进
//!   契约层、违反 ADR-033「L0 = 纯类型 + 受控纯逻辑、零业务依赖」;而 L10→L5 属
//!   **向下依赖**,在 §2.2 依赖铁律内合法,无需 L0 中转。
//! - **`embed()` / `embed_async()` 双路径**:
//!   - `embed()`(同步):恒走 SHA-256 占位路径,输出**逐位不变**(倒置前生产恒为
//!     无编码器分支);**禁止 `block_on`** —— L0 `TextEmbeddingPort::embed` 是异步
//!     方法,而同步 `embed()` 被 `generate_from_quest` / `generate_ingest_entries` /
//!     `knowledge_ports::WikiTextEmbedder`(经 `spawn_blocking`)调用,在同步方法内
//!     用 `block_on` 驱动异步端口会阻塞当前 runtime 线程、而端口 future 恰恰需要
//!     该线程推进 ⇒ 在 async 上下文**死锁**。
//!   - `embed_async()`(异步):优先走注入的 L0 `TextEmbeddingPort`;**未注入端口时
//!     回退到与同步面逐位一致的 SHA-256 占位**;**端口失败以 `EmbeddingError`
//!     显式上抛,不 fail-open**(端口是调用方注入的实现,其失败是「注入物不可用」
//!     的确定信号,吞掉会让调用方误以为拿到语义向量、把故障藏进知识库);降级只保留
//!     在「端口可用但输出维度与 `with_vector_dim` 错配」这一情形(回退同维度占位 +
//!     `tracing::warn!`,避免静默破坏 `WikiConfig.vector_dim` 契约)。
//! - **`store::set_event_bus(&self, bus)` 新增**(`pub(crate)`,不消费 self):
//!   端口面 `WikiLifecyclePort::with_event_bus(&self, bus)` 的实现底座 —— L10 持有
//!   `Arc<dyn WikiLifecyclePort>` 时无法按值消费 self。**消费版
//!   `with_event_bus(self, bus) -> Self` 签名与语义完全不变**(既有调用点零改动),
//!   body 改为委托 `set_event_bus`;两者语义一致(覆盖插槽、锁中毒时保留旧值)。
//! - **已知缺口(不在三端口覆盖面内)**:L10 仍有 3 处读操作直连 `store` ——
//!   `commands/wiki.rs` 的 `list_by_tag` 与 `list_anchors_by_entity`,
//!   `commands/grep.rs` 的 `with_read_conn_sync`。前两者可经后续波次新增的 L5
//!   内部 `WikiReadPort` 覆盖;后者是**同步连接级逃生舱**(接收 `&Connection`
//!   闭包,ADR-351 只读边界),不适合异步端口面,刻意保留在端口之外。
//!
//! CRATE-CONTRACT END
//! 仓库知识沉淀 — 跨层共享索引的代码 Wiki 与知识图谱
//!
//! 对应架构层:L5 Knowledge
//! 对应创新点:ISCM(Inter-Shared Cross Module,跨层共享索引)
//!
//! # 核心职责
//! - 使用 SQLite 持久化 Wiki 条目(标题、内容、标签、嵌入向量)
//! - 通过 L0-B `nexus_compute::HnswStore` 提供向量相似度检索；本 crate 拥有索引生命周期
//! - 从任务结果生成 Wiki 条目的能力已由 `chimera wiki --ingest` 装配
//! - 通过 `event_bus::EventBus` 发布 `WikiUpdated` 事件通知上层
//!   (投递面生产 LIVE——共享 bus 已在 `db_open.rs::open_wiki_store_with_bus`
//!   注入,见契约头「模块面状态」;跨进程仍无通道)
//!
//! # 文档-代码偏差记录(《最新版》§10 对齐,P1-3 深度优化)
//! - **P1-1 嵌入接入**(2026-08):`WikiGenerator::with_text_encoder` 接入 L2
//!   nmc-encoder TextPerceptor,替换此前的 T8-3 Audit 延迟占位状态;
//!   默认路径(无编码器)保持 SHA-256 占位 512 维,向后兼容。
//! - **P1-2 检索收敛**(2026-08,A5 端口化):typed `WikiStore::search` 为融合
//!   检索入口(HNSW dense + FTS5 sparse + RRF),CLI 经 L0 `KnowledgeSearchPort`
//!   生产消费;MAS 端口已实现但当前无生产构造点,保持 GATED。旧 `hybrid_query`
//!   仅保留为 deprecated wrapper。
//! - **Task 5 双层经验库**(2026-08 登记,2026-11 W1-R3 退役):repo-wiki 版
//!   `DualExperienceBank` 已物理删除(零生产构造点;唯一实现归属 L2
//!   mlc-engine,见 ADR-L5-5);`distilled_insights` 表保留零写入。
//! - 文档 §20 规划的独立 crate(dual-experience-bank 等)经 ADR-049 决策 1
//!   否决,以模块形式落地于现有 crate。
//! - **测试外移**(2026-08):store.rs 公共 API 测试迁至
//!   `tests/store_public_api.rs`;search.rs RRF 公共 API 单元测试迁至
//!   `tests/search_public_api.rs`;vector/(hnsw/memory_knn)与 fts.rs 内嵌
//!   测试依赖私有字段/私有 sanitize 函数,逐例判定保留原地。
//! - **W0-F3 HNSW 失效信号**(本次):脏布尔标记改 epoch 版本计数
//!   (`hnsw_epoch`/`hnsw_built_epoch`)+ 重建单飞闸,修复重建收尾无条件
//!   清脏与并发写竞争的 lost-update(dense 召回静默漏条目)。
//! - **W0-F4 幽灵事件生产者摘除**(本次):`AffinityUnknownField` 的
//!   repo-wiki 生产者已删除——wiki 命中 doc_id(UUID/自定义串)与
//!   `provider/model` 形态判定永不匹配,每次检索逐命中发布该事件属
//!   语义错配;事件变体保留,mca-gateway 为合法生产者。
//!
//! # 架构红线
//! - 写操作通过专用写入线程(mpsc + oneshot)序列化,读操作通过只读连接池
//!   在 `spawn_blocking` 中并发执行;从而利用 SQLite WAL 的读写并发能力
//! - `#![forbid(unsafe_code)]` 禁止 unsafe；通用 HNSW 为内存索引，SQLite 仅持久化条目与关系
//! - 单函数 ≤ 200 行,所有可能失败的边界用 `?` 处理
//!
//! # 快速示例
//! ```
//! use repo_wiki::{WikiStore, WikiEntry};
//! use std::path::Path;
//!
//! # #[tokio::main] async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let tmp = tempfile::tempdir()?;
//! let store = WikiStore::open(&tmp.path().join("wiki.db"))?;
//!
//! let entry = WikiEntry::new(
//!     "e-1",
//!     "Rust 异步编程",
//!     "Tokio 是 Rust 生态最主流的异步运行时",
//!     vec!["rust".into(), "async".into()],
//!     vec![0.0; 512],
//! );
//! // 所有 SQLite 操作均为 async,通过 spawn_blocking 在阻塞线程池执行
//! store.insert(entry).await?;
//!
//! let fetched = store.get("e-1".to_string()).await?.unwrap();
//! assert_eq!(fetched.title, "Rust 异步编程");
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

/// polish-v2.7 closure Stage B-9:Agent Grep 结构化知识搜索(jcode,ADR-049;
/// W1-R6 起单通道,原 BGPD 代码通道已随 behavior_localization 模块退役)
///
/// 知识通道(FTS5→LIKE 降级),零新增索引。
pub mod agent_grep;
pub mod config;
pub mod contradiction;
pub mod error;
pub mod fts;
pub mod generator;
pub mod iscm;
pub mod knowledge_ports;
pub mod metrics;
/// W-V7 P4:L5 自有写面 / 生命周期面端口(与 `knowledge_ports` 的 L0 适配并存)
pub mod ports;
pub mod relation;
mod row;
/// SQLite schema 迁移适配器与版本表。
pub mod schema_migration;
pub mod search;
/// W1-R4 合并:Skills 能力面(graph/lifecycle/loader),GATED(见模块头)
pub mod skills;
pub mod store;
pub mod types;
pub mod vector;
// x-23 Task 9/10:L5 工作流适配 — WorkflowPort 的共享 DAG 内核消费方
// (graph/runner/resource 三面经 nexus-compute::workflow;handler 三面
//  经 Task 10 装配,wiki --ingest/--skills/<query> 生产消费)
pub mod workflow;

// === 关键类型重导出,简化外部导入 ===
pub use contradiction::{
    ContradictionDetector, ContradictionResult, DEFAULT_CONTRADICTION_THRESHOLD,
};
pub use error::WikiError;
pub use fts::FtsCapability;
pub use generator::WikiGenerator;
pub use iscm::{IscmAnchor, Layer};
pub use knowledge_ports::WikiTextEmbedder;
pub use metrics::{
    IndexRebuildReason, LatencyMetrics, LatencySnapshot, RebuildMetrics, RebuildSnapshot,
    WikiMetrics,
};
pub use relation::{EntryRelation, RelationKind};
/// RAG 混合检索融合 — RRF 算法融合 HNSW dense 与 FTS5 sparse 结果(Task 3)
pub use search::{hybrid_search, rrf_fuse, HybridSearchConfig, HybridSearchResult};
/// Phase 5 §10.5: Skill 生命周期管理器公开 API 重导出
pub use skills::lifecycle::SkillLifecycleManager;
/// Phase 6 §11.1: Skills 渐进加载器公开 API 重导出
pub use skills::loader::{
    skill_metadata_from_graph, BodyProvider, LoadedSkill, LoaderStats, ProgressiveSkillLoader,
    SkillBody, SkillMetadata,
};
pub use store::{ArchiveReason, IngestSummary, WikiStore, WriteReceipt};
pub use types::{HnswConfig, WikiConfig, WikiEntry};
/// HNSW 向量存储生产路径实现(P2-W8.1;W1-R1 后为唯一向量索引实现)
pub use vector::hnsw_store::HnswStore;

/// 预导入模块 — 提供最常用类型
pub mod prelude {
    pub use crate::contradiction::{
        ContradictionDetector, ContradictionResult, DEFAULT_CONTRADICTION_THRESHOLD,
    };
    pub use crate::error::WikiError;
    pub use crate::fts::FtsCapability;
    pub use crate::generator::WikiGenerator;
    pub use crate::iscm::{IscmAnchor, Layer};
    pub use crate::knowledge_ports::WikiTextEmbedder;
    pub use crate::metrics::WikiMetrics;
    pub use crate::relation::{EntryRelation, RelationKind};
    /// RAG 混合检索融合 — RRF 算法融合 HNSW dense 与 FTS5 sparse 结果(Task 3)
    pub use crate::search::{hybrid_search, rrf_fuse, HybridSearchConfig, HybridSearchResult};
    pub use crate::store::{ArchiveReason, IngestSummary, WikiStore, WriteReceipt};
    pub use crate::types::{HnswConfig, WikiConfig, WikiEntry};
    /// HNSW 向量存储生产路径实现(P2-W8.1;W1-R1 后为唯一向量索引实现)
    pub use crate::vector::hnsw_store::HnswStore;
}
