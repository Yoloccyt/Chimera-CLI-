//! L5 领域 WorkflowTask handlers —— wiki 三面经共享 DAG 内核调度的真实执行体
//! （x-23 Task 10，兑现 Task 8 契约「Task 10 的七类 handler」中的 wiki 三席；
//! ADR-357 DEC-L5-18 补齐第四席 `WikiIndexRebuild`）
//!
//! 对应架构层: **L5 Knowledge**（repo-wiki）
//!
//! # 设计约束（x-23 歧义裁决 #1：编排不越权）
//! - 每个 handler 只包一个**领域既有入口**（`ingest_quest` / typed `search` /
//!   `ensure_hnsw_index` / 渐进加载器）——DAG 层只负责依赖/并发/取消/审计，
//!   业务语义零重实现;
//! - 契约 `WorkflowOutput` 只回 digest/artifact ref/metrics（x-23 计划
//!   Assumption 4），业务正文经 [`WorkflowSinks`] 回传给提交方（进程内通道）;
//! - 资源类别与 Task 8 契约语义对齐：`DbWrite`（ingest，端口信号量单写者）
//!   / `DbRead`（search，只读连接池）/ `Cpu`（索引重建，建图经计算桥）
//!   / `Io`（skill body on demand，未来外部 body 源不改路由）。
//!
//! # 幂等与取消
//! - ingest 节点幂等性由 `ingest_quest` 自证（UPSERT + 锚点存在性预检，
//!   重试安全）；取消 = 内核 drop future + 协作旗标，handler 长操作前回读。
//! - search / skill 节点只读或缓存写，天然幂等。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use nexus_contracts::knowledge::{KnowledgeHit, KnowledgeQuery, SearchLimit};
use nexus_contracts::workflow_contract::{
    BoxFuture, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowTask,
};
use nexus_contracts::Quest;
use nexus_core::CLV;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::skills::loader::{LoadedSkill, ProgressiveSkillLoader};
use crate::store::{IngestSummary, WikiStore};
use crate::WikiError;

/// SHA-256 hex digest（审计/产出的最小可观测载体）
///
/// pub:L10 组合根 `workflow_node_spec` 复用同一 digest 算法，
/// 保证 `NodeSpec.input_digest` 与 handler 侧产出 digest 同源。
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Wiki 错误 → 工作流错误信封（重试分类即错误分类，x-23 计划 §3.2）
///
/// # WHY 无 catch-all（ADR-359 D-15）
/// 旧实现的 `other => WorkflowError::Transient(...)` 把**确定性失败**
/// （`TemporalStateRegression` / `Json1Unavailable` / `CorruptEntry` /
/// `IdempotencyConflict`）判成可重试，重试策略于是反复重放必然失败的请求；
/// 同时「重建 fail-closed」与「写队列满（背压可重试）」共用同一 Transient 形态，
/// 调用方无法区分。本表是**全变体显式分类**——新增 `WikiError` 变体时编译器
/// 强制补齐对应分支，漏分类即编译失败。
///
/// # 分类口径
/// - 输入/契约类 → `InvalidInput`（同一请求重放必然同样被拒，fail-fast）
/// - 语义/数据类 → `Permanent`（确定性失败，重试无意义）
/// - 背压类 → `Transient`（写线程仍在消费，退避后可重试）
/// - 重建 fail-closed → `Permanent`（内部已耗尽 `MAX_REBUILD_ATTEMPTS` 有界重试，
///   外层再重试只是重放必然失败的重建；应等写入静默后重新提交运行）
/// - 存储/执行抖动 → `Transient`（SQLite busy、IO 抖动、事件发布失败等）
fn wiki_workflow_error(error: WikiError) -> WorkflowError {
    match error {
        // —— 输入/契约类：重放必然同样被拒 ——
        WikiError::InvalidInput(reason) => WorkflowError::InvalidInput(reason),
        WikiError::SearchInputTooLong { .. }
        | WikiError::SearchLimitExceeded { .. }
        | WikiError::EmbeddingDimensionMismatch { .. } => {
            // Display 已含实际值/上限，直接复用，不再逐变体重列字段
            WorkflowError::InvalidInput(error.to_string())
        }
        // —— 语义/数据类：确定性失败，重试无意义 ——
        WikiError::SensitiveContent(reason) | WikiError::InvalidEmbedding { reason, .. } => {
            WorkflowError::Permanent(reason)
        }
        WikiError::TemporalStateRegression { .. }
        | WikiError::IdempotencyConflict(_)
        | WikiError::CorruptEntry { .. }
        | WikiError::Json1Unavailable { .. }
        | WikiError::EntryNotFound(_)
        | WikiError::AnchorDangling(_)
        | WikiError::SerializationError(_)
        | WikiError::SchemaMigration(_)
        | WikiError::CountOverflow { .. }
        | WikiError::WriteChannelClosed => WorkflowError::Permanent(error.to_string()),
        // —— 背压类：写线程仍在消费，退避后可重试 ——
        WikiError::WriteQueueFull { .. } => WorkflowError::Transient(error.to_string()),
        // —— 重建 fail-closed：索引从未就绪，内部有界重试已耗尽 ——
        WikiError::HnswRebuildExhausted { .. } => WorkflowError::Permanent(error.to_string()),
        // —— 存储/执行抖动：SQLite busy、IO 抖动、事件发布失败等 ——
        WikiError::DatabaseError(_)
        | WikiError::VectorIndexError(_)
        | WikiError::IoError(_)
        | WikiError::BlockingJoinError(_)
        | WikiError::EventBusError(_)
        | WikiError::WorkflowStorage(_) => WorkflowError::Transient(error.to_string()),
    }
}
/// 共享结果汇 —— 提交方注入，handler 执行后回写业务正文
///
/// WHY 存在: 契约 `WorkflowOutput` 只回 digest/artifact ref/metrics，
/// 正文（IngestSummary / 命中 / 技能正文）不进契约也不进审计；
/// 提交方需要正文渲染输出，故经本结构（Arc 共享，随提交新建）回流。
#[derive(Debug, Default)]
pub struct WorkflowSinks {
    /// WikiIngest 的沉淀回执（单节点语义：恰一次写入）
    ingest: Mutex<Option<IngestSummary>>,
    /// WikiSearch 的融合命中列表
    search: Mutex<Vec<KnowledgeHit>>,
    /// SkillLoad 的已加载技能（Vec 无序，按 skill_id 取用）
    skills: Mutex<Vec<LoadedSkill>>,
}

impl WorkflowSinks {
    /// 取沉淀回执（未写入为 None）
    pub async fn ingest_summary(&self) -> Option<IngestSummary> {
        self.ingest.lock().await.clone()
    }

    /// 取检索命中快照
    pub async fn search_hits(&self) -> Vec<KnowledgeHit> {
        self.search.lock().await.clone()
    }

    /// 取已加载技能快照
    pub async fn loaded_skills(&self) -> Vec<LoadedSkill> {
        self.skills.lock().await.clone()
    }
}

/// Wiki 工作流 handler 三元组 —— 包 `WikiStore` / 渐进加载器的领域执行体
///
/// 一次 CLI 提交新建一组（携带本次 sinks）；`into_registry` 产出
/// `WorkflowSubmission.handlers` 的 wiki 分区。
pub struct WikiWorkflowHandlers {
    store: WikiStore,
    /// SkillLoad handler 的渐进加载器（Index First 索引 + body 缓存共享）
    loader: ProgressiveSkillLoader,
}

impl WikiWorkflowHandlers {
    /// 构造三元组（store/loader 均为 Arc 共享语义，Clone 廉价）
    pub fn new(store: WikiStore, loader: ProgressiveSkillLoader) -> Self {
        Self { store, loader }
    }

    /// 注册为提交表（WorkflowKind 键控；与 gsoe 分区合并后整表提交）
    pub fn into_registry(
        self,
        sinks: Arc<WorkflowSinks>,
    ) -> HashMap<WorkflowKind, Arc<dyn WorkflowTask>> {
        let mut map: HashMap<WorkflowKind, Arc<dyn WorkflowTask>> = HashMap::new();
        map.insert(
            WorkflowKind::WikiIngest,
            Arc::new(WikiIngestTask {
                store: self.store.clone(),
                sinks: Arc::clone(&sinks),
            }),
        );
        map.insert(
            WorkflowKind::WikiSearch,
            Arc::new(WikiSearchTask {
                store: self.store.clone(),
                sinks: Arc::clone(&sinks),
            }),
        );
        map.insert(
            WorkflowKind::SkillLoad,
            Arc::new(SkillLoadTask {
                loader: self.loader.clone(),
                sinks,
            }),
        );
        map.insert(
            WorkflowKind::WikiIndexRebuild,
            Arc::new(WikiIndexRebuildTask {
                store: self.store.clone(),
            }),
        );
        map
    }
}

/// 协作取消 + 绝对 deadline 的入口回读（x-23 计划 §3.4 节点自裁纪律）
fn check_entry(context: &WorkflowContext) -> Result<(), WorkflowError> {
    if context.cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(WorkflowError::Cancelled);
    }
    if Instant::now() > context.deadline {
        return Err(WorkflowError::DeadlineExceeded);
    }
    Ok(())
}

/// WikiIngest —— 单节点写路径（`chimera wiki --ingest`）
///
/// 输入 = Quest JSON 正文（提交方已做形状校验，此处解析失败按 InvalidInput
/// 归类——属提交方缺陷而非瞬态抖动）。写路径仍走 `ingest_quest` 原子单事务，
/// 端口 `DbWrite` 信号量保证单写者纪律（Task 1/2 契约）。
struct WikiIngestTask {
    store: WikiStore,
    sinks: Arc<WorkflowSinks>,
}

impl WorkflowTask for WikiIngestTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiIngest
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let quest: Quest = serde_json::from_slice(input).map_err(|error| {
                WorkflowError::InvalidInput(format!("Quest JSON 解析失败: {error}"))
            })?;
            let summary = self
                .store
                .ingest_quest(&quest)
                .await
                .map_err(wiki_workflow_error)?;
            let digest = sha256_hex(
                format!(
                    "{}:{}:{}",
                    summary.quest_id, summary.entries_written, summary.anchors_written
                )
                .as_bytes(),
            );
            let metrics = vec![
                (
                    "entries_written".to_string(),
                    summary.entries_written as f64,
                ),
                (
                    "anchors_written".to_string(),
                    summary.anchors_written as f64,
                ),
            ];
            *self.sinks.ingest.lock().await = Some(summary);
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: Vec::new(),
                metrics,
            })
        })
    }
}

/// WikiSearch 节点输入（JSON）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSearchInput {
    /// 关键词查询文本
    pub text: String,
    /// 结果上限（SearchLimit 校验，0 = 空结果）
    pub limit: usize,
}

/// WikiSearch —— 单节点读路径（`chimera wiki <query>`）
///
/// 经 typed `WikiStore::search`（HNSW dense + FTS5 sparse + RRF 融合），
/// 无编码器注入时 dense 通道自然退化 sparse-only（与 CLI 既有语义一致）。
struct WikiSearchTask {
    store: WikiStore,
    sinks: Arc<WorkflowSinks>,
}

impl WorkflowTask for WikiSearchTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let parsed: WikiSearchInput = serde_json::from_slice(input).map_err(|error| {
                WorkflowError::InvalidInput(format!("WikiSearch 输入解析失败: {error}"))
            })?;
            let limit = SearchLimit::new(parsed.limit)
                .map_err(|error| WorkflowError::InvalidInput(format!("检索上限非法: {error}")))?;
            let hits = self
                .store
                .search(
                    KnowledgeQuery {
                        text: parsed.text,
                        limit,
                    },
                    None,
                )
                .await
                .map_err(wiki_workflow_error)?;
            let digest = sha256_hex(
                hits.iter()
                    .map(|hit| hit.entry_id.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
                    .as_bytes(),
            );
            let hit_count = hits.len() as f64;
            *self.sinks.search.lock().await = hits;
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: Vec::new(),
                metrics: vec![("hits".to_string(), hit_count)],
            })
        })
    }
}

/// WikiIndexRebuild —— HNSW 全量重建的 DAG 执行体。
///
/// 异步入口是唯一可行的不阻塞 runtime 方案：快照是 SQLite 异步读，建图已由
/// `spawn_blocking` 承载；计算桥在 store 的建图阶段内部路由。因此端口对
/// `Cpu` 节点的外层 `run_cpu_via_bridge` 必须对本 kind 放行 async 入口。
struct WikiIndexRebuildTask {
    store: WikiStore,
}

impl WorkflowTask for WikiIndexRebuildTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiIndexRebuild
    }

    fn run_async<'a>(
        &'a self,
        _input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let started = Instant::now();
            let rebuilds_before = self.store.metrics().rebuilds.snapshot().total;
            let entries = self.store.count().await.map_err(wiki_workflow_error)?;
            let rebuild = self
                .store
                .ensure_hnsw_index_for_workflow(super::current_cpu_task_kind());
            tokio::time::timeout_at(tokio::time::Instant::from_std(context.deadline), rebuild)
                .await
                .map_err(|_| WorkflowError::DeadlineExceeded)?
                .map_err(wiki_workflow_error)?;
            if Instant::now() > context.deadline {
                return Err(WorkflowError::DeadlineExceeded);
            }
            let epoch = self
                .store
                .hnsw_built_epoch()
                .map(|value| value.to_string())
                .unwrap_or_else(|| "unchanged".to_string());
            let rebuilds = self
                .store
                .metrics()
                .rebuilds
                .snapshot()
                .total
                .saturating_sub(rebuilds_before);
            let digest = sha256_hex(format!("hnsw:{epoch}:{entries}").as_bytes());
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: Vec::new(),
                metrics: vec![
                    ("total_entries".to_string(), f64::from(entries)),
                    ("rebuild_attempts".to_string(), rebuilds as f64),
                    (
                        "duration_ms".to_string(),
                        started.elapsed().as_millis() as f64,
                    ),
                ],
            })
        })
    }
}

/// SkillLoad 节点输入（JSON）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillLoadInput {
    /// 目标技能 ID（加载器索引键）
    pub skill_id: String,
    /// 技能自身嵌入（CLV 分量，自相似度 = 1.0 恒过门控）
    pub embedding: Vec<f32>,
}

/// SkillLoad —— 每技能一节点并行 body on demand（`chimera wiki --skills`）
///
/// 经渐进加载器缓存路径加载单技能正文：`load_skills(self_embedding, 全集, 全集)`
/// ——自相似度 1.0 ≥ 阈值（钳制 ≤0.95）保证目标技能必然门控命中；`full_load`
/// 取全集而非 1，是同嵌入并列（多技能共享 embedding）下的正确性选择：
/// 并列时 `full_load=1` 只给排序第一者实体正文，其余节点会拿到
/// `// Not loaded` 占位（排序键并列序不保证），破坏逐技能加载语义。
/// 全集加载下 find-by-id 恒得实体正文；body 缓存使并列节点的重复加载
/// 退化为缓存命中（provider 为纯查询，无 IO 放大）。
struct SkillLoadTask {
    loader: ProgressiveSkillLoader,
    sinks: Arc<WorkflowSinks>,
}

impl WorkflowTask for SkillLoadTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::SkillLoad
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let parsed: SkillLoadInput = serde_json::from_slice(input).map_err(|error| {
                WorkflowError::InvalidInput(format!("SkillLoad 输入解析失败: {error}"))
            })?;
            let clv = CLV::from_vec(parsed.embedding)
                .map_err(|error| WorkflowError::InvalidInput(format!("技能嵌入非法: {error}")))?;
            let window = self.loader.index_count().max(1);
            // 见模块级 doc：full_load 取全集（并列嵌入正确性），缓存去重
            let loaded = self.loader.load_skills(&clv, window, window).await;
            let skill = loaded
                .iter()
                .find(|item| item.metadata.skill_id == parsed.skill_id)
                .ok_or_else(|| {
                    WorkflowError::Permanent(format!(
                        "技能 '{}' 未在加载窗内命中(索引数 {window})",
                        parsed.skill_id
                    ))
                })?;
            let body_bytes = skill.body.code.len() as f64;
            let digest = sha256_hex(skill.body.code.as_bytes());
            self.sinks.skills.lock().await.push(skill.clone());
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: vec![parsed.skill_id],
                metrics: vec![("body_bytes".to_string(), body_bytes)],
            })
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::skills::graph::SkillGraph;
    use crate::skills::loader::skill_metadata_from_graph;
    use crate::workflow::{WikiWorkflowPort, WorkflowPortConfig};

    fn temp_store() -> (tempfile::TempDir, WikiStore) {
        let tmp = tempfile::tempdir().expect("临时目录");
        let store = WikiStore::open(&tmp.path().join("wiki.db")).expect("打开 store");
        (tmp, store)
    }

    fn unit_clv(dim: usize) -> CLV {
        CLV::basis(dim).expect("夹具维度须合法")
    }

    fn loader_with_skills(ids: &[(&str, usize)]) -> ProgressiveSkillLoader {
        let mut graph = SkillGraph::new();
        for (id, dim) in ids {
            graph.register_catalog_skill(*id, unit_clv(*dim), 0.5, Vec::new());
        }
        let mut loader = ProgressiveSkillLoader::new(0.5).with_body_provider(|id| {
            crate::skills::loader::SkillBody {
                skill_id: id.to_string(),
                code: format!("real-body-{id}"),
                examples: Vec::new(),
                tests: Vec::new(),
                documentation: "fixture".into(),
            }
        });
        loader.register_index(skill_metadata_from_graph(&graph));
        loader
    }

    #[tokio::test]
    async fn ingest_task_writes_and_reports_summary() {
        let (_tmp, store) = temp_store();
        let loader = ProgressiveSkillLoader::new(0.5);
        let sinks = Arc::new(WorkflowSinks::default());
        let mut registry =
            WikiWorkflowHandlers::new(store.clone(), loader).into_registry(Arc::clone(&sinks));
        let task = registry
            .remove(&WorkflowKind::WikiIngest)
            .expect("ingest handler");

        let quest = Quest {
            quest_id: "wf-q1".into(),
            title: "workflow ingest".into(),
            tasks: vec![],
            thinking_mode: nexus_contracts::ThinkingMode::Standard,
            checkpoint_id: None,
            priority: 128,
        };
        let input = serde_json::to_vec(&quest).expect("序列化 Quest");
        let context = WorkflowContext {
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            deadline: Instant::now() + std::time::Duration::from_secs(30),
            attempt: 1,
        };
        let output = task
            .run_async(&input, &context)
            .await
            .expect("ingest 节点应成功");
        let summary = sinks.ingest_summary().await.expect("回执应经 sink 回流");
        assert_eq!(summary.quest_id, "wf-q1");
        assert_eq!(summary.entries_written, 1, "空 Quest 只写摘要条目");
        assert!(!output.output_digest.is_empty());
        assert_eq!(store.count().await.expect("计数"), 1);
    }

    #[tokio::test]
    async fn search_task_returns_hits_via_sink() {
        let (_tmp, store) = temp_store();
        let loader = ProgressiveSkillLoader::new(0.5);
        let sinks = Arc::new(WorkflowSinks::default());
        let mut registry =
            WikiWorkflowHandlers::new(store.clone(), loader).into_registry(Arc::clone(&sinks));
        let task = registry
            .remove(&WorkflowKind::WikiSearch)
            .expect("search handler");

        store
            .insert(crate::types::WikiEntry::new(
                "e-1",
                "Rust 异步",
                "Tokio 异步运行时",
                vec!["rust".into()],
                vec![0.0; 512],
            ))
            .await
            .expect("插入条目");

        let input = serde_json::to_vec(&WikiSearchInput {
            text: "Tokio".into(),
            limit: 10,
        })
        .expect("序列化输入");
        let context = WorkflowContext {
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            deadline: Instant::now() + std::time::Duration::from_secs(30),
            attempt: 1,
        };
        task.run_async(&input, &context)
            .await
            .expect("search 节点应成功");
        let hits = sinks.search_hits().await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry_id.as_str(), "e-1");
    }

    #[tokio::test]
    async fn index_rebuild_task_builds_and_reports_digest() {
        let (_tmp, store) = temp_store();
        store
            .insert(crate::types::WikiEntry::new(
                "e-rebuild",
                "重建条目",
                "HNSW rebuild",
                vec!["index".into()],
                vec![0.0; 512],
            ))
            .await
            .expect("插入条目");
        let loader = ProgressiveSkillLoader::new(0.5);
        let sinks = Arc::new(WorkflowSinks::default());
        let mut registry = WikiWorkflowHandlers::new(store.clone(), loader).into_registry(sinks);
        let task = registry
            .remove(&WorkflowKind::WikiIndexRebuild)
            .expect("rebuild handler");
        let context = WorkflowContext {
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            deadline: Instant::now() + std::time::Duration::from_secs(30),
            attempt: 1,
        };

        let output = task
            .run_async(&[], &context)
            .await
            .expect("rebuild 节点应成功");
        assert!(!output.output_digest.is_empty());
        assert!(output.artifacts.is_empty());
        assert_eq!(
            output
                .metrics
                .iter()
                .find(|(key, _)| key == "total_entries")
                .map(|(_, value)| *value),
            Some(1.0)
        );
        assert!(store.hnsw_built_epoch().is_some());
    }

    #[tokio::test]
    async fn index_rebuild_dag_succeeds_through_cpu_dispatch() {
        let (_tmp, store) = temp_store();
        let loader = ProgressiveSkillLoader::new(0.5);
        let sinks = Arc::new(WorkflowSinks::default());
        let handlers = WikiWorkflowHandlers::new(store, loader).into_registry(sinks);
        let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
        let node_id = nexus_contracts::workflow_contract::NodeId::new("rebuild-cpu");
        let submission = nexus_contracts::workflow_contract::WorkflowSubmission {
            spec: nexus_contracts::workflow_contract::DagSpec {
                id: nexus_contracts::workflow_contract::DagId::new("wiki-rebuild-cpu"),
                nodes: vec![nexus_contracts::workflow_contract::NodeSpec {
                    id: node_id.clone(),
                    kind: WorkflowKind::WikiIndexRebuild,
                    dependencies: Vec::new(),
                    priority: nexus_contracts::TaskPriority::Medium,
                    resource: nexus_contracts::workflow_contract::ResourceClass::Cpu,
                    budget: nexus_contracts::workflow_contract::ResourceBudget {
                        max_items: 1_000,
                        max_bytes: 1,
                        max_duration: std::time::Duration::from_secs(30),
                    },
                    retry: nexus_contracts::workflow_contract::RetryPolicy {
                        max_attempts: 1,
                        initial_backoff: std::time::Duration::from_millis(1),
                        max_backoff: std::time::Duration::from_millis(4),
                    },
                    input_digest: "rebuild".into(),
                }],
            },
            inputs: HashMap::from([(node_id, Vec::new())]),
            handlers,
        };
        use nexus_contracts::workflow_contract::WorkflowPort as _;
        let run_id = port.submit(submission).await.expect("提交应受理");
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let snapshot = loop {
            let snap = port.snapshot(run_id.clone()).await.expect("快照可读");
            if snap.state != nexus_contracts::workflow_contract::WorkflowRunState::Running
                || Instant::now() > deadline
            {
                break snap;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        assert_eq!(
            snapshot.state,
            nexus_contracts::workflow_contract::WorkflowRunState::Succeeded,
            "Cpu 重建节点必须经 async 例外路径成功: {snapshot:?}"
        );
    }

    #[tokio::test]
    async fn skill_load_task_loads_single_skill_via_cache_path() {
        let (_tmp, store) = temp_store();
        let loader = loader_with_skills(&[("skill-a", 0), ("skill-b", 5)]);
        let sinks = Arc::new(WorkflowSinks::default());
        let mut registry =
            WikiWorkflowHandlers::new(store, loader).into_registry(Arc::clone(&sinks));
        let task = registry
            .remove(&WorkflowKind::SkillLoad)
            .expect("skill handler");

        let input = serde_json::to_vec(&SkillLoadInput {
            skill_id: "skill-a".into(),
            embedding: unit_clv(0).as_slice().to_vec(),
        })
        .expect("序列化输入");
        let context = WorkflowContext {
            cancelled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            deadline: Instant::now() + std::time::Duration::from_secs(30),
            attempt: 1,
        };
        task.run_async(&input, &context)
            .await
            .expect("skill 节点应成功");
        let loaded = sinks.loaded_skills().await;
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].metadata.skill_id, "skill-a");
        assert_eq!(loaded[0].body.code, "real-body-skill-a");
    }

    #[tokio::test]
    async fn handlers_drive_real_port_submission() {
        // 端到端:handler 注册表 → 真实 WikiWorkflowPort 提交 → 终态 Succeeded
        let (_tmp, store) = temp_store();
        let port = WikiWorkflowPort::in_memory(WorkflowPortConfig::default());
        let sinks = Arc::new(WorkflowSinks::default());
        let handlers = WikiWorkflowHandlers::new(store, ProgressiveSkillLoader::new(0.5))
            .into_registry(Arc::clone(&sinks));

        let quest = Quest {
            quest_id: "wf-port-1".into(),
            title: "port submission".into(),
            tasks: vec![],
            thinking_mode: nexus_contracts::ThinkingMode::Standard,
            checkpoint_id: None,
            priority: 128,
        };
        let input = serde_json::to_vec(&quest).expect("序列化 Quest");
        let node_id = nexus_contracts::workflow_contract::NodeId::new("ingest-1");
        let submission = nexus_contracts::workflow_contract::WorkflowSubmission {
            spec: nexus_contracts::workflow_contract::DagSpec {
                id: nexus_contracts::workflow_contract::DagId::new("wiki-ingest-single"),
                nodes: vec![nexus_contracts::workflow_contract::NodeSpec {
                    id: node_id.clone(),
                    kind: WorkflowKind::WikiIngest,
                    dependencies: Vec::new(),
                    priority: nexus_contracts::TaskPriority::Medium,
                    resource: nexus_contracts::workflow_contract::ResourceClass::DbWrite,
                    budget: nexus_contracts::workflow_contract::ResourceBudget {
                        max_items: 1,
                        max_bytes: input.len().max(1),
                        max_duration: std::time::Duration::from_secs(30),
                    },
                    retry: nexus_contracts::workflow_contract::RetryPolicy {
                        max_attempts: 3,
                        initial_backoff: std::time::Duration::from_millis(50),
                        max_backoff: std::time::Duration::from_secs(1),
                    },
                    input_digest: sha256_hex(&input),
                }],
            },
            inputs: HashMap::from([(node_id, input)]),
            handlers,
        };
        let port: Arc<dyn nexus_contracts::workflow_contract::WorkflowPort> = Arc::new(port);
        let run_id = port.submit(submission).await.expect("提交应受理");
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let snapshot = loop {
            let snap = port.snapshot(run_id.clone()).await.expect("快照可读");
            if !matches!(
                snap.state,
                nexus_contracts::workflow_contract::WorkflowRunState::Running
            ) || Instant::now() > deadline
            {
                break snap;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        assert_eq!(
            snapshot.state,
            nexus_contracts::workflow_contract::WorkflowRunState::Succeeded,
            "单节点 ingest DAG 应成功: {snapshot:?}"
        );
        let summary = sinks.ingest_summary().await.expect("sink 应回流回执");
        assert_eq!(summary.quest_id, "wf-port-1");
    }
    /// D-15:错误分类必须覆盖**全部** `WikiError` 变体,且确定性失败不得判为可重试
    ///
    /// WHY:旧实现用 `other => WorkflowError::Transient(...)` 兜底,把
    /// `TemporalStateRegression` / `Json1Unavailable` / `CorruptEntry` /
    /// `IdempotencyConflict` 判成可重试,重试策略于是反复重放必然失败的请求。
    /// 本用例逐类钉住关键变体的分类,并钉住「重建 fail-closed(闸门拒绝,终态)」
    /// 与「写队列满(背压,可退避重试)」的可区分性。
    #[test]
    fn wiki_workflow_error_classifies_deterministic_failures_as_non_retryable() {
        // 输入/契约类:同一请求重放必然同样被拒
        assert!(matches!(
            wiki_workflow_error(WikiError::InvalidInput("bad".into())),
            WorkflowError::InvalidInput(_)
        ));
        assert!(matches!(
            wiki_workflow_error(WikiError::EmbeddingDimensionMismatch {
                expected: 512,
                actual: 256,
            }),
            WorkflowError::InvalidInput(_)
        ));

        // 语义/数据类:确定性失败 ⇒ Permanent(重试无意义)
        for error in [
            WikiError::TemporalStateRegression {
                entry_id: "e".into(),
            },
            WikiError::Json1Unavailable {
                reason: "no json1".into(),
            },
            WikiError::CorruptEntry {
                entry_id: "e".into(),
                reason: "bad".into(),
            },
            WikiError::IdempotencyConflict("key".into()),
            WikiError::EntryNotFound("e".into()),
            WikiError::WriteChannelClosed,
        ] {
            assert!(
                matches!(wiki_workflow_error(error), WorkflowError::Permanent(_)),
                "确定性失败必须判为 Permanent(重试无意义)"
            );
        }

        // 背压类:写线程仍在消费 ⇒ Transient(可退避重试)
        assert!(matches!(
            wiki_workflow_error(WikiError::WriteQueueFull { capacity: 8 }),
            WorkflowError::Transient(_)
        ));

        // 重建 fail-closed:内部有界重试已耗尽 ⇒ Permanent,且与背压类可区分
        let exhausted = wiki_workflow_error(WikiError::HnswRebuildExhausted { attempts: 4 });
        assert!(
            matches!(exhausted, WorkflowError::Permanent(_)),
            "重建 fail-closed 是闸门拒绝,不是背压"
        );
    }
}
