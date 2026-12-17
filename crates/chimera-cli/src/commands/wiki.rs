//! `chimera wiki <query>` — Wiki 语义检索,真实接入 L5 repo-wiki crate
//!
//! v2.9.0-omega Task 1.3:替换 NotImplemented 占位,真实调用 WikiStore。
//! A5 检索管道收敛:通过 L0 KnowledgeSearchPort 执行 typed 混合检索。
//! x-23 Task 10:ingest / skills / search 三面改经 L5 共享 DAG 内核提交
//! （`WorkflowPort` 单节点/并行 DAG）——业务仍走领域既有入口
//! （ingest_quest / typed search / 渐进加载器缓存路径）,DAG 层只负责
//! 依赖/并发/取消/审计;失败时输出 run_id + 失败节点 + 审计位置（不吞错）。
//! `--anchors` 维持直连（无对应 WorkflowKind,读路径无编排价值）。
//!
//! # 流程
//! 1. 从配置读取 `repo_wiki.db_path`,展开 `~` 为 home 目录
//! 2. 打开 WikiStore(SQLite 文件数据库,WAL 模式,自动建表)
//! 3. 调用 typed `search(KnowledgeQuery, None)` 执行混合检索
//!    (CLI 无编码器注入,dense 通道退化 sparse-only;条目嵌入接入 NMC 后
//!    可在此处注入 TextPerceptor 启用语义召回)
//! 4. 截取 Top-N 结果(默认 10,`--limit` 控制)
//! 5. 输出:标题 + 相似度分数 + 摘要(人类可读)或 JSON 数组
//!
//! # 设计决策(WHY)
//! - **KnowledgeSearchPort 而非旧 hybrid_query**:检索能力收敛到 L0 端口,
//!   CLI 只需传 query 文本;dense 通道依赖条目 embedding 与调用方编码器,
//!   CLI 进程未装配 NMC 模型时自然退化为 sparse-only(行为等价于旧版 FTS5)。
//! - **相似度分数用 RRF 融合分数**:typed search 返回 rrf_score(越高越相关),
//!   直接展示;sparse-only 模式下即由 sparse 排名决定。
//! - **摘要截取前 100 字符**:Wiki 条目内容可能很长,表格模式只显示摘要,
//!   完整内容用 `quest show` 或 TUI 查看。
//!
//! v2.9.0-omega Task 1.7:接受 `json` flag(JSON 数组 envelope 在本命令输出)

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use event_bus::EventBus;
use nexus_contracts::knowledge::{KnowledgeSearchPort, SearchLimit, WikiEntryId};
use nexus_contracts::workflow_contract::{DagId, DagSpec, WorkflowKind, WorkflowSubmission};
use nexus_contracts::{Quest, TaskPriority};
use nexus_core::CLV;
use repo_wiki::skills::graph::SkillGraph;
use repo_wiki::skills::loader::{skill_metadata_from_graph, ProgressiveSkillLoader, SkillBody};
use repo_wiki::workflow::handler::{
    SkillLoadInput, WikiSearchInput, WikiWorkflowHandlers, WorkflowSinks,
};
use repo_wiki::{SkillLifecycleManager, WikiGenerator};

use crate::composition::{run_workflow_to_completion, workflow_node_spec, WorkflowPlane};
use crate::config::ChimeraConfig;
use crate::error::ChimeraCliError;
use crate::output;

/// 摘要最大字符数(人类可读模式表格中 content 列的截断长度)
const SUMMARY_MAX_CHARS: usize = 100;

/// Wiki 命令模式:查询、沉淀与锚点审计共用同一数据库入口。
pub enum WikiMode {
    /// 自然语言查询。
    Search {
        /// 查询文本。
        query: String,
        /// Top-K 上限。
        limit: usize,
    },
    /// 从 Quest JSON 沉淀条目并建立锚点。
    Ingest(PathBuf),
    /// 查询知识实体的跨层锚点。
    Anchors(String),
    /// 渐进加载技能并可选记录生命周期结果。
    Skills {
        /// 任务描述。
        query: String,
        /// 本次执行结果。
        outcome: Option<crate::cli::SkillOutcome>,
        /// 索引返回上限。
        limit: usize,
        /// 正文加载上限。
        full_load: usize,
    },
}

/// 执行 wiki 查询、沉淀或锚点审计命令。
///
/// `workflow`：组合根惰性装配的 L5 工作流平面（ingest/skills/search 三面
/// 经其提交 DAG；anchors 直连不消费）。
/// `bus`：组合根共享事件总线 —— 命令面自行开出的 WikiStore 注入它，
/// 写路径的 `WikiUpdated` 才有真实投递（ADR-357 DEC-L5-17）。`EventBus::clone`
/// 共享同一 broadcast 通道，故与组合根实例同源（禁止新建第二个 bus）。
pub async fn execute(
    mode: WikiMode,
    config: &ChimeraConfig,
    json: bool,
    workflow: &WorkflowPlane,
    bus: EventBus,
) -> Result<()> {
    match mode {
        WikiMode::Search { query, limit } => {
            search(query, limit, config, json, workflow, bus).await
        }
        WikiMode::Ingest(path) => ingest(path, json, workflow).await,
        WikiMode::Anchors(entity) => anchors(entity, config, json).await,
        WikiMode::Skills {
            query,
            outcome,
            limit,
            full_load,
        } => skills(query, outcome, limit, full_load, config, json, workflow).await,
    }
}

/// 单节点 DAG 提交参数（clippy 七参上限的命名载体）
struct SingleNodeDag {
    /// DAG 模板标识
    dag_id: &'static str,
    /// 节点声明需求
    req: crate::composition::WorkflowNodeReq,
    /// 节点输入正文
    input: Vec<u8>,
    /// 执行体注册表（wiki 分区）
    handlers: HashMap<WorkflowKind, Arc<dyn nexus_contracts::workflow_contract::WorkflowTask>>,
}

/// DAG 单节点提交：受理 → 终态 → 审计 flush（失败诊断见 run_workflow_to_completion）
async fn submit_single_node(workflow: &WorkflowPlane, dag: SingleNodeDag) -> Result<()> {
    let spec = workflow_node_spec(&dag.req, &dag.input);
    let node_key = spec.id.clone();
    let submission = WorkflowSubmission {
        spec: DagSpec {
            id: DagId::new(dag.dag_id),
            nodes: vec![spec],
        },
        inputs: HashMap::from([(node_key, dag.input)]),
        handlers: dag.handlers,
    };
    run_workflow_to_completion(workflow, submission).await?;
    Ok(())
}

async fn search(
    query: String,
    limit: usize,
    config: &ChimeraConfig,
    json: bool,
    workflow: &WorkflowPlane,
    bus: EventBus,
) -> Result<()> {
    tracing::info!(query = %query, limit, "Wiki 查询");
    // 早检保留:上限非法在提交 DAG 前即拒绝（与 DAG 内 handler 校验同口径,
    // 省一次无效提交;错误文案与 Task 10 前一致）。
    SearchLimit::new(limit)
        .map_err(|e| ChimeraCliError::EngineError(format!("Wiki 检索失败: {e}")))?;
    let db_path = expand_db_path(&config.repo_wiki.db_path)?;
    // 该 store 仅用于命中条目的 get_many 读取；注入共享 bus 是为了与命令面
    // 其他打开点保持同一装配口径，本身不会因只读查询产生 WikiUpdated。
    // P1 配置面收敛：与组合根 WorkflowPlane 走同一配置化入口（同一维度/读池/写队列）。
    let store =
        crate::db_open::open_wiki_store_with_bus_and_config(db_path, bus, &config.repo_wiki)
            .await?;
    // x-23 Task 10:检索经 DAG 单节点提交（DbRead 资源类）——typed search 仍由
    // handler 内领域入口执行，CLI 只经 sink 取回命中后走原有 get_many 渲染。
    let plane = workflow.get().await?;
    let sinks = Arc::new(WorkflowSinks::default());
    #[allow(deprecated)] // WHY: L5 handler 仍以具体 WikiStore 为签名（4.4 倒置）
    let handlers = WikiWorkflowHandlers::new(plane.store.clone(), ProgressiveSkillLoader::new(0.5))
        .into_registry(Arc::clone(&sinks));
    let input = serde_json::to_vec(&WikiSearchInput {
        text: query.clone(),
        limit,
    })
    .map_err(|e| ChimeraCliError::EngineError(format!("Wiki 检索输入编码失败: {e}")))?;
    submit_single_node(
        workflow,
        SingleNodeDag {
            dag_id: "wiki-search",
            req: crate::composition::WorkflowNodeReq {
                id: "search".into(),
                kind: WorkflowKind::WikiSearch,
                dependencies: Vec::new(),
                resource: nexus_contracts::workflow_contract::ResourceClass::DbRead,
                max_duration: Duration::from_secs(30),
                max_attempts: 1,
                priority: TaskPriority::Medium,
            },
            input,
            handlers,
        },
    )
    .await?;
    let results = sinks.search_hits().await;
    let ids: Vec<WikiEntryId> = results.into_iter().map(|hit| hit.entry_id).collect();
    let top_entries = KnowledgeSearchPort::get_many(&store, &ids)
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("Wiki 条目读取失败: {e}")))?;

    if json {
        output::print_json(&top_entries)?;
    } else if top_entries.is_empty() {
        output::print_info(&format!("未找到匹配「{query}」的 Wiki 条目"));
    } else {
        let rows: Vec<Vec<String>> = top_entries
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let similarity = 1.0 / (i as f32 + 1.0);
                vec![
                    (i + 1).to_string(),
                    entry.title.clone(),
                    format!("{similarity:.2}"),
                    truncate_summary(&entry.content, SUMMARY_MAX_CHARS),
                ]
            })
            .collect();
        output::print_table(&["#", "标题", "相似度", "摘要"], &rows);
    }
    Ok(())
}

async fn ingest(path: PathBuf, json: bool, workflow: &WorkflowPlane) -> Result<()> {
    let raw = tokio::task::spawn_blocking(move || std::fs::read_to_string(path))
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("读取 Quest 文件任务失败: {e}")))
        .and_then(|result| {
            result.map_err(|e| ChimeraCliError::EngineError(format!("读取 Quest 文件失败: {e}")))
        })?;
    let quest: Quest = serde_json::from_str(&raw)
        .map_err(|e| ChimeraCliError::EngineError(format!("Quest JSON 解析失败: {e}")))?;
    if quest.quest_id.trim().is_empty()
        || quest
            .tasks
            .iter()
            .any(|task| task.task_id.trim().is_empty())
    {
        return Err(ChimeraCliError::EngineError("Quest/Task ID 不能为空".into()).into());
    }

    // x-23 Task 10:沉淀改经单节点 DAG 提交（DbWrite 资源类,端口信号量单写者）。
    // 业务执行仍走 handler 内的 `ingest_quest` 原子单事务（Task 3 落地,
    // 安全兜底语义不变）;DAG 失败时诊断含 run_id/失败节点/审计位置,不吞错。
    // 错误前缀保留 "Wiki 沉淀失败"（既有失败归因与 e2e 断言兼容）。
    let plane = workflow.get().await?;
    let sinks = Arc::new(WorkflowSinks::default());
    #[allow(deprecated)] // WHY: L5 handler 仍以具体 WikiStore 为签名（4.4 倒置）
    let handlers = WikiWorkflowHandlers::new(plane.store.clone(), ProgressiveSkillLoader::new(0.5))
        .into_registry(Arc::clone(&sinks));
    let input = serde_json::to_vec(&quest)
        .map_err(|e| ChimeraCliError::EngineError(format!("Quest 输入编码失败: {e}")))?;
    submit_single_node(
        workflow,
        SingleNodeDag {
            dag_id: "wiki-ingest",
            req: crate::composition::WorkflowNodeReq {
                id: "ingest".into(),
                kind: WorkflowKind::WikiIngest,
                dependencies: Vec::new(),
                resource: nexus_contracts::workflow_contract::ResourceClass::DbWrite,
                max_duration: Duration::from_secs(60),
                max_attempts: 3,
                priority: TaskPriority::High,
            },
            input,
            handlers,
        },
    )
    .await
    .map_err(|e| ChimeraCliError::EngineError(format!("Wiki 沉淀失败: {e}")))?;
    let summary = sinks
        .ingest_summary()
        .await
        .ok_or_else(|| ChimeraCliError::EngineError("Wiki 沉淀回执未回流".into()))?;

    if json {
        output::print_json(&summary)?;
    } else {
        output::print_info(&format!(
            "已沉淀 {} 个 Wiki 条目,写入 {} 个 ISCM 锚点",
            summary.entries_written, summary.anchors_written
        ));
    }
    Ok(())
}

#[derive(serde::Serialize)]
struct SkillOutput {
    skill_id: String,
    description: String,
    code: String,
    lifecycle_state: String,
}

async fn skills(
    query: String,
    outcome: Option<crate::cli::SkillOutcome>,
    limit: usize,
    full_load: usize,
    config: &ChimeraConfig,
    json: bool,
    workflow: &WorkflowPlane,
) -> Result<()> {
    let db_path = expand_db_path(&config.repo_wiki.db_path)?;
    // 此处仅 list_by_tag 读取技能索引；outcome 只更新内存生命周期管理器，
    // 不落 WikiStore，故无需为只读打开注入 bus；P1 起仍走配置化入口（同一维度/读池）。
    let store = crate::db_open::open_wiki_store_with_config(db_path, &config.repo_wiki).await?;
    // W-V8 P2 / ADR-369：读路径改走 L5 读面端口，消除 L10 直读 `WikiStore` 具体类型。
    // WHY 由本命令自开的 store 派生端口、而不走组合根 `WorkflowPlane`：`--skills` 是
    // 只读命令，刻意不触发惰性 `WorkflowPlane::get()`（那会连带装配 DAG handler 与审计
    // 写线程）；端口与 store 指向**同一个**实例（`Arc::new(store)` 直接收编句柄），故
    // 读到的连接池 / 维度与直读逐字相同。
    let read: Arc<dyn repo_wiki::ports::WikiReadPort> = Arc::new(store);
    let entries = read
        .list_by_tag("skill".into())
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("技能索引读取失败: {e}")))?;

    let mut graph = SkillGraph::new();
    let mut lifecycle = SkillLifecycleManager::new(0, 1, 1);
    let mut bodies = HashMap::new();
    for entry in entries {
        let embedding = CLV::from_vec(entry.embedding.clone())
            .map_err(|e| ChimeraCliError::EngineError(format!("技能向量无效: {e}")))?;
        graph.register_catalog_skill(entry.entry_id.clone(), embedding, 0.5, Vec::new());
        lifecycle.register_skill(&entry.entry_id, 0);
        bodies.insert(entry.entry_id.clone(), entry);
    }

    let loader = ProgressiveSkillLoader::new(0.5).with_body_provider(move |skill_id| {
        bodies.get(skill_id).map_or_else(
            || SkillBody {
                skill_id: skill_id.to_string(),
                code: "// Body unavailable".into(),
                examples: Vec::new(),
                tests: Vec::new(),
                documentation: "技能正文不存在".into(),
            },
            |entry| SkillBody {
                skill_id: entry.entry_id.clone(),
                code: entry.content.clone(),
                examples: Vec::new(),
                tests: Vec::new(),
                documentation: entry.title.clone(),
            },
        )
    });
    let mut loader = loader;
    loader.register_index(skill_metadata_from_graph(&graph));
    let query_embedding = CLV::from_vec(WikiGenerator::new().embed(&query))
        .map_err(|e| ChimeraCliError::EngineError(format!("查询向量无效: {e}")))?;

    // x-23 Task 10:body on demand 改经并行 DAG（每技能一节点, Io 资源类）；门控排序与渐进加载器
    // 同数学（阈值 + 降序 Top-limit,select_nth 部分排序——红线 R8 同款）,保证 DAG 加载集 == load_skills 集。
    let threshold = loader.similarity_threshold();
    let mut scored: Vec<(String, f32)> = graph
        .iter()
        .map(|node| {
            (
                node.skill_id.clone(),
                node.embedding.cosine_similarity(&query_embedding),
            )
        })
        .filter(|(_, similarity)| *similarity >= threshold)
        .collect();
    if limit < scored.len() {
        scored.select_nth_unstable_by(limit, |a, b| {
            b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
        });
        scored.truncate(limit);
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    // 仅前 full_load 个需要真实正文（其余保持懒加载占位）——单技能时 DAG
    // 退化为单节点,零并行开销（x-23 歧义裁决 #4）;空加载集不提交 DAG。
    let mut loaded_bodies: HashMap<String, SkillBody> = HashMap::new();
    let load_set: Vec<(String, Vec<f32>)> = scored
        .iter()
        .take(full_load)
        .map(|(skill_id, _)| {
            let embedding = graph
                .get(skill_id)
                .map(|node| node.embedding.as_slice().to_vec())
                .ok_or_else(|| {
                    ChimeraCliError::EngineError(format!("技能 '{skill_id}' 不在图中"))
                })?;
            Ok((skill_id.clone(), embedding))
        })
        .collect::<Result<Vec<_>>>()?;
    if !load_set.is_empty() {
        let plane = workflow.get().await?;
        let sinks = Arc::new(WorkflowSinks::default());
        #[allow(deprecated)] // WHY: L5 handler 仍以具体 WikiStore 为签名（4.4 倒置）
        let handlers = WikiWorkflowHandlers::new(plane.store.clone(), loader.clone())
            .into_registry(Arc::clone(&sinks));
        let mut nodes = Vec::with_capacity(load_set.len());
        let mut inputs = HashMap::with_capacity(load_set.len());
        for (index, (skill_id, embedding)) in load_set.iter().enumerate() {
            let input = serde_json::to_vec(&SkillLoadInput {
                skill_id: skill_id.clone(),
                embedding: embedding.clone(),
            })
            .map_err(|e| ChimeraCliError::EngineError(format!("技能输入编码失败: {e}")))?;
            let spec = workflow_node_spec(
                &crate::composition::WorkflowNodeReq {
                    id: format!("skill-{index}"),
                    kind: WorkflowKind::SkillLoad,
                    dependencies: Vec::new(),
                    resource: nexus_contracts::workflow_contract::ResourceClass::Io,
                    max_duration: Duration::from_secs(30),
                    max_attempts: 1,
                    priority: TaskPriority::Medium,
                },
                &input,
            );
            inputs.insert(spec.id.clone(), input);
            nodes.push(spec);
        }
        let submission = WorkflowSubmission {
            spec: DagSpec {
                id: DagId::new("wiki-skills-load"),
                nodes,
            },
            inputs,
            handlers,
        };
        run_workflow_to_completion(workflow, submission)
            .await
            .map_err(|e| ChimeraCliError::EngineError(format!("技能加载失败: {e}")))?;
        for skill in sinks.loaded_skills().await {
            loaded_bodies.insert(skill.metadata.skill_id.clone(), skill.body);
        }
    }

    // 组装输出:与 `load_skills` 语义逐字段对齐（描述 = 复用率索引串,
    // 正文 = DAG 回流实体 / 懒加载占位 `// Not loaded (sim: X.XX)`）。
    let success = outcome.map(|value| matches!(value, crate::cli::SkillOutcome::Success));
    let results = assemble_skill_outputs(
        &scored,
        &graph,
        full_load,
        &mut loaded_bodies,
        &mut lifecycle,
        success,
    )?;

    if json {
        output::print_json(&results)?;
    } else if results.is_empty() {
        output::print_info(&format!("未找到与「{query}」匹配的技能"));
    } else {
        let rows: Vec<Vec<String>> = results
            .iter()
            .map(|skill| {
                vec![
                    skill.skill_id.clone(),
                    skill.lifecycle_state.clone(),
                    skill.code.clone(),
                ]
            })
            .collect();
        output::print_table(&["技能", "生命周期", "正文"], &rows);
    }
    Ok(())
}

/// 组装 `--skills` 的输出行(W-V8 8.2:自 `skills()` 拆出,守「单函数 ≤200 行」红线)。
///
/// # WHY 拆出
/// `skills()` 在 W-V8 P2 读面端口化后达 206 行、越过红线(nuxus规则 §0 决策表 / §6.1)。
/// 输出组装与其余三段(读技能索引 / 渐进加载器 / DAG 正文加载)之间没有共享可变状态,
/// 拆出后 `skills()` 只保留编排,行为逐字不变:描述仍取复用率索引串,正文仍为 DAG
/// 回流实体或懒加载占位 `// Not loaded (sim: X.XX)`。
///
/// # 副作用
/// 调用会按 `success` 记录技能生命周期结果,并以 `remove` 取走 `loaded_bodies` 中已
/// 回流的正文 —— 调用方不得在调用后复用这两个入参。
fn assemble_skill_outputs(
    scored: &[(String, f32)],
    graph: &SkillGraph,
    full_load: usize,
    loaded_bodies: &mut HashMap<String, SkillBody>,
    lifecycle: &mut SkillLifecycleManager,
    success: Option<bool>,
) -> Result<Vec<SkillOutput>> {
    scored
        .iter()
        .enumerate()
        .map(|(index, (skill_id, similarity))| {
            let description = graph
                .get(skill_id)
                .map(|node| {
                    format!(
                        "success_rate={:.3}, reuse_count={}",
                        node.success_rate, node.reuse_count
                    )
                })
                .unwrap_or_default();
            let body = if index < full_load {
                loaded_bodies.remove(skill_id).ok_or_else(|| {
                    ChimeraCliError::EngineError(format!(
                        "技能 '{skill_id}' 正文未经 DAG 回流（运行成功但 sink 缺失）"
                    ))
                })?
            } else {
                SkillBody {
                    skill_id: skill_id.clone(),
                    code: format!("// Not loaded (sim: {similarity:.2})"),
                    examples: Vec::new(),
                    tests: Vec::new(),
                    documentation: description.clone(),
                }
            };
            if let Some(success) = success {
                lifecycle.record_outcome(skill_id, success, 1);
            }
            let state = lifecycle
                .get_state(skill_id)
                .map(|state| format!("{state:?}"))
                .unwrap_or_else(|| "Unknown".into());
            Ok(SkillOutput {
                skill_id: skill_id.clone(),
                description,
                code: body.code,
                lifecycle_state: state,
            })
        })
        .collect::<Result<Vec<_>>>()
}

async fn anchors(entity: String, config: &ChimeraConfig, json: bool) -> Result<()> {
    let db_path = expand_db_path(&config.repo_wiki.db_path)?;
    // 锚点查询是纯只读路径，不写 entries，故无需事件投递。
    // P1 配置面收敛：仍必须走配置化入口，否则同一 DB 会被两套维度/读池打开。
    let store = crate::db_open::open_wiki_store_with_config(db_path, &config.repo_wiki).await?;
    // W-V8 P2 / ADR-369：改走 L5 读面端口（理由同 `skills()`：只读命令不触发惰性
    // `WorkflowPlane::get()`；端口与本命令自开的 store 是同一个实例）。
    let read: Arc<dyn repo_wiki::ports::WikiReadPort> = Arc::new(store);
    let anchors = read
        .list_anchors_by_entity(entity.clone())
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("ISCM 锚点查询失败: {e}")))?;
    if json {
        output::print_json(&anchors)?;
    } else if anchors.is_empty() {
        output::print_info(&format!("实体「{entity}」暂无 ISCM 锚点"));
    } else {
        let rows: Vec<Vec<String>> = anchors
            .iter()
            .map(|anchor| {
                vec![
                    anchor.anchor_id.to_string(),
                    anchor.layer.as_str().to_string(),
                    anchor.crate_name.clone(),
                    anchor.is_dangling.to_string(),
                ]
            })
            .collect();
        output::print_table(&["锚点", "层", "来源 crate", "悬空"], &rows);
    }
    Ok(())
}

/// 旧直读路径（**保留一个发布周期**；W-V8 P2 / ADR-369）。
///
/// # WHY 保留
/// 端口化是 additive 变更：旧直读表达式逐字留在此处，供下一周期核对「端口路径与旧路径
/// 行为等价」后整体移除。**当前无生产调用点** —— `skills()` 已改走
/// `Arc<dyn repo_wiki::ports::WikiReadPort>::list_by_tag`。
#[deprecated(note = "use Arc<dyn repo_wiki::ports::WikiReadPort>::list_by_tag")]
pub async fn legacy_list_skill_index(
    store: &repo_wiki::WikiStore,
) -> Result<Vec<repo_wiki::WikiEntry>> {
    let entries = store
        .list_by_tag("skill".into())
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("技能索引读取失败: {e}")))?;
    Ok(entries)
}

/// 旧直读路径（**保留一个发布周期**；W-V8 P2 / ADR-369）。
///
/// # WHY 保留
/// 同 [`legacy_list_skill_index`]：**当前无生产调用点** —— `anchors()` 已改走
/// `Arc<dyn repo_wiki::ports::WikiReadPort>::list_anchors_by_entity`。
#[deprecated(note = "use Arc<dyn repo_wiki::ports::WikiReadPort>::list_anchors_by_entity")]
pub async fn legacy_list_anchors_by_entity(
    store: &repo_wiki::WikiStore,
    entity: String,
) -> Result<Vec<repo_wiki::IscmAnchor>> {
    let anchors = store
        .list_anchors_by_entity(entity)
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("ISCM 锚点查询失败: {e}")))?;
    Ok(anchors)
}

/// 展开 `~` 为 home 目录,返回 PathBuf
///
/// WHY 独立函数:配置默认 `db_path: "~/.aether/wiki.db"` 含 `~`,
/// `WikiStore::open` 直接调用 `Connection::open` 不展开 `~`,
/// 会在当前目录创建 `~/.aether/wiki.db` 字面路径(非预期行为)。
///
/// pub(crate):x-23 Task 10 组合根 `WorkflowPlane` 复用同一展开逻辑
/// （组合根与 wiki 命令必须解析到同一物理库，否则 DAG 审计落点与用户数据分叉）。
pub(crate) fn expand_db_path(db_path: &str) -> Result<PathBuf, ChimeraCliError> {
    // WHY strip_prefix 而非 starts_with + 手动切片:clippy::manual_strip 建议,
    // strip_prefix 语义更清晰且编译器能保证切片安全。
    if let Some(rest) = db_path.strip_prefix('~') {
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .map_err(|_| {
                ChimeraCliError::ConfigError(format!(
                    "无法解析 home 目录(HOME/USERPROFILE 均未设置),db_path: {db_path}"
                ))
            })?;
        // 替换首个 `~` 为 home,保留后续路径
        let expanded = format!("{home}{rest}");
        Ok(PathBuf::from(expanded))
    } else {
        Ok(PathBuf::from(db_path))
    }
}

/// 截取摘要到指定字符数(按 Unicode 标量值计数,不截断多字节字符中间)
///
/// 超长时追加 `...` 表示截断,否则原样返回。
fn truncate_summary(content: &str, max_chars: usize) -> String {
    if content.chars().count() <= max_chars {
        return content.to_string();
    }
    let truncated: String = content.chars().take(max_chars).collect();
    format!("{truncated}...")
}
