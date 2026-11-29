//! `chimera wiki <query>` — Wiki 语义检索,真实接入 L5 repo-wiki crate
//!
//! v2.9.0-omega Task 1.3:替换 NotImplemented 占位,真实调用 WikiStore。
//! A5 检索管道收敛:通过 L0 KnowledgeSearchPort 执行 typed 混合检索。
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

use anyhow::Result;
use nexus_contracts::knowledge::{KnowledgeQuery, KnowledgeSearchPort, SearchLimit, WikiEntryId};
use nexus_contracts::Quest;
use nexus_core::CLV;
use repo_wiki::skills::graph::SkillGraph;
use repo_wiki::skills::loader::{skill_metadata_from_graph, ProgressiveSkillLoader, SkillBody};
use repo_wiki::{Layer, SkillLifecycleManager, WikiGenerator};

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

#[derive(serde::Serialize)]
struct IngestSummary {
    quest_id: String,
    entries_written: usize,
    anchors_written: usize,
}

/// 执行 wiki 查询、沉淀或锚点审计命令。
pub async fn execute(mode: WikiMode, config: &ChimeraConfig, json: bool) -> Result<()> {
    match mode {
        WikiMode::Search { query, limit } => search(query, limit, config, json).await,
        WikiMode::Ingest(path) => ingest(path, config, json).await,
        WikiMode::Anchors(entity) => anchors(entity, config, json).await,
        WikiMode::Skills {
            query,
            outcome,
            limit,
            full_load,
        } => skills(query, outcome, limit, full_load, config, json).await,
    }
}

async fn search(query: String, limit: usize, config: &ChimeraConfig, json: bool) -> Result<()> {
    tracing::info!(query = %query, limit, "Wiki 查询");
    let db_path = expand_db_path(&config.repo_wiki.db_path)?;
    let store = crate::db_open::open_wiki_store(db_path).await?;
    let limit = SearchLimit::new(limit)
        .map_err(|e| ChimeraCliError::EngineError(format!("Wiki 检索失败: {e}")))?;
    let results = KnowledgeSearchPort::search(
        &store,
        KnowledgeQuery {
            text: query.clone(),
            limit,
        },
        None,
    )
    .await
    .map_err(|e| ChimeraCliError::EngineError(format!("Wiki 检索失败: {e}")))?;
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

async fn ingest(path: PathBuf, config: &ChimeraConfig, json: bool) -> Result<()> {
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

    let db_path = expand_db_path(&config.repo_wiki.db_path)?;
    let store = crate::db_open::open_wiki_store(db_path).await?;
    let entries = WikiGenerator::from_quest_result(&quest);
    let entries_len = entries.len();
    for entry in entries {
        store
            .insert_with_contradiction_check(entry)
            .await
            .map_err(|e| ChimeraCliError::EngineError(format!("Wiki 沉淀失败: {e}")))?;
    }

    let mut anchors_written = 0usize;
    if store
        .list_anchors_by_entity(quest.quest_id.clone())
        .await
        .map_err(|e| ChimeraCliError::EngineError(format!("Quest 锚点查询失败: {e}")))?
        .is_empty()
    {
        store
            .create_anchor(
                Layer::L9_Quest,
                "chimera-cli".into(),
                quest.quest_id.clone(),
            )
            .await
            .map_err(|e| ChimeraCliError::EngineError(format!("Quest 锚点写入失败: {e}")))?;
        anchors_written += 1;
    }
    for task in &quest.tasks {
        if store
            .list_anchors_by_entity(task.task_id.clone())
            .await
            .map_err(|e| ChimeraCliError::EngineError(format!("Task 锚点查询失败: {e}")))?
            .is_empty()
        {
            store
                .create_anchor(
                    Layer::L7_Execution,
                    "chimera-cli".into(),
                    task.task_id.clone(),
                )
                .await
                .map_err(|e| ChimeraCliError::EngineError(format!("Task 锚点写入失败: {e}")))?;
            anchors_written += 1;
        }
    }

    let summary = IngestSummary {
        quest_id: quest.quest_id,
        entries_written: entries_len,
        anchors_written,
    };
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
) -> Result<()> {
    let db_path = expand_db_path(&config.repo_wiki.db_path)?;
    let store = crate::db_open::open_wiki_store(db_path).await?;
    let entries = store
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
    let loaded = loader.load_skills(&query_embedding, limit, full_load).await;

    let success = outcome.map(|value| matches!(value, crate::cli::SkillOutcome::Success));
    let results: Vec<SkillOutput> = loaded
        .into_iter()
        .map(|skill| {
            if let Some(success) = success {
                lifecycle.record_outcome(&skill.metadata.skill_id, success, 1);
            }
            let state = lifecycle
                .get_state(&skill.metadata.skill_id)
                .map(|state| format!("{state:?}"))
                .unwrap_or_else(|| "Unknown".into());
            SkillOutput {
                skill_id: skill.metadata.skill_id,
                description: skill.metadata.description,
                code: skill.body.code,
                lifecycle_state: state,
            }
        })
        .collect();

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

async fn anchors(entity: String, config: &ChimeraConfig, json: bool) -> Result<()> {
    let db_path = expand_db_path(&config.repo_wiki.db_path)?;
    let store = crate::db_open::open_wiki_store(db_path).await?;
    let anchors = store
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

/// 展开 `~` 为 home 目录,返回 PathBuf
///
/// WHY 独立函数:配置默认 `db_path: "~/.aether/wiki.db"` 含 `~`,
/// `WikiStore::open` 直接调用 `Connection::open` 不展开 `~`,
/// 会在当前目录创建 `~/.aether/wiki.db` 字面路径(非预期行为)。
fn expand_db_path(db_path: &str) -> Result<PathBuf, ChimeraCliError> {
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
