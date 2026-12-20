//! L5 工作流 E2E —— Task 8/9 契约与共享 DAG 内核的真实生产消费者验证
//! （x-23 Task 10 完成标准：新 DAG 有真实生产流量，无 bench/测试空架）
//!
//! # 默认构建（wiki 流）
//! - `wiki --ingest`：单节点 DAG（WikiIngest/DbWrite）——沉淀计数、存储态、
//!   workflow 审计行（workflow_runs + workflow_node_audit）三方对拍;
//! - `wiki --skills`：每技能一节点并行 DAG（SkillLoad/Io）——正文逐技能回流、
//!   节点审计行数 == 加载集;
//! - `wiki <query>`：单节点 DAG（WikiSearch/DbRead）——命中与审计行;
//! - 敏感载荷失败：非零退出 + stderr 携带 run_id/失败节点/审计位置
//!   （x-23 歧义裁决 #3：不吞错）。
//!
//! # r2_unfreeze 构建（gsoe 流，`#[cfg(feature = "r2_unfreeze")]`）
//! - `chimera evolve`：评估编排 DAG（SpecValidate → FitnessEvaluate）真实
//!   提交并落审计；step 循环的严格 formal gate 仍然关闭（DAG 编排不绕门）;
//! - 门不越权断言（x-23 歧义裁决 #2）：mock collector 返回 Violated 时,
//!   经 DAG 编排路径的 step 仍拒绝提交且世代零推进。

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::Path;
use std::process::Command;

use nexus_contracts::task::TaskStatus;
use nexus_contracts::{Quest, Task, ThinkingMode};
use repo_wiki::{WikiEntry, WikiGenerator, WikiStore};
use serde_json::Value;

const QUEST_ID: &str = "quest-l5-workflow-e2e";

fn quest_fixture(task_id: &str, description: &str, status: TaskStatus) -> Quest {
    Quest {
        quest_id: QUEST_ID.into(),
        title: "l5 workflow e2e".into(),
        tasks: vec![Task {
            task_id: task_id.into(),
            description: description.into(),
            status,
            dependencies: Vec::new(),
        }],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

fn write_quest_json(tmp: &tempfile::TempDir, quest: &Quest) -> std::path::PathBuf {
    let path = tmp.path().join("quest.json");
    std::fs::write(&path, serde_json::to_vec(quest).expect("Quest 序列化失败"))
        .expect("写入 Quest JSON 失败");
    path
}

fn run_wiki(db_path: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_chimera"))
        .arg("wiki")
        .args(args)
        .env("CHIMERA_REPO_WIKI__DB_PATH", db_path)
        .output()
        .expect("执行 chimera wiki 失败")
}

/// workflow 审计表行数（表名为测试内常量，无注入面）
fn audit_row_count(db_path: &Path, table: &str) -> i64 {
    let connection = rusqlite::Connection::open(db_path).expect("打开审计库");
    connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .expect("审计表计数失败")
}

/// `--json` 回执的 data 载荷（stdout 为 `{ "status":"ok","data":... }` 信封）
fn ok_json(output: &std::process::Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let envelope: Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout 应为 JSON 信封: {e}; 实际: {stdout}"));
    assert_eq!(
        envelope["status"].as_str().unwrap_or_default(),
        "ok",
        "命令应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    envelope["data"].clone()
}

#[tokio::test]
async fn wiki_ingest_via_dag_persists_audits_and_reports() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let quest_path = write_quest_json(
        &tmp,
        &quest_fixture("t-1", "经 DAG 沉淀的已完成任务", TaskStatus::Completed),
    );

    let output = run_wiki(
        &db_path,
        &["--ingest", quest_path.to_str().unwrap(), "--json"],
    );
    let data = ok_json(&output);
    assert_eq!(data["quest_id"].as_str().unwrap_or_default(), QUEST_ID);
    assert_eq!(
        data["entries_written"].as_u64().unwrap_or_default(),
        2,
        "1 摘要 + 1 Completed 任务条目"
    );
    assert_eq!(
        data["anchors_written"].as_u64().unwrap_or_default(),
        2,
        "1 Quest 锚点 + 1 Task 锚点"
    );

    // 存储态：DAG handler 内 ingest_quest 真实落库（与直连路径同语义）
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    assert_eq!(store.count().await.expect("计数"), 2);

    // DAG 审计面：单次运行 = 1 run 行 + 1 node 行（审计落盘经 flush 确定性回执）
    assert_eq!(
        audit_row_count(&db_path, "workflow_runs"),
        1,
        "ingest 应产生恰好一次 workflow 运行审计"
    );
    assert_eq!(
        audit_row_count(&db_path, "workflow_node_audit"),
        1,
        "单节点 DAG 应产生恰好一条节点审计"
    );
}

#[tokio::test]
async fn wiki_skills_parallel_load_via_dag_with_per_skill_nodes() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    let generator = WikiGenerator::new();
    // 同一嵌入（embed(描述)）使三技能全部门控命中（cos=1.0 ≥ 0.5 阈值）;
    // 并列嵌入同时压测 handler 的并列正确性路径（load_skills 全集加载）
    let description = "Rust 异步取消模式";
    let embedding = generator.embed(description);
    for (skill_id, body) in [
        ("skill-alpha", "fn alpha() { /* α 技能正文 */ }"),
        ("skill-beta", "fn beta() { /* β 技能正文 */ }"),
        ("skill-gamma", "fn gamma() { /* γ 技能正文 */ }"),
    ] {
        store
            .insert(WikiEntry {
                entry_id: skill_id.into(),
                title: format!("技能 {skill_id}"),
                content: body.into(),
                tags: vec!["skill".into()],
                embedding: embedding.clone(),
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                temporal_meta: None,
            })
            .await
            .expect("写入技能条目失败");
    }
    drop(store);

    let output = run_wiki(
        &db_path,
        &[
            "--skills",
            description,
            "--limit",
            "3",
            "--full-load",
            "3",
            "--json",
        ],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "skills 应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for (skill_id, body) in [
        ("skill-alpha", "α 技能正文"),
        ("skill-beta", "β 技能正文"),
        ("skill-gamma", "γ 技能正文"),
    ] {
        assert!(stdout.contains(skill_id), "输出应含 {skill_id}: {stdout}");
        assert!(
            stdout.contains(body),
            "{skill_id} 正文应经 DAG 实体回流（非占位）: {stdout}"
        );
    }

    // 每技能一节点：3 节点审计行（并行加载 DAG 的真实流量证据）
    assert_eq!(audit_row_count(&db_path, "workflow_runs"), 1);
    assert_eq!(
        audit_row_count(&db_path, "workflow_node_audit"),
        3,
        "3 技能应产生 3 条节点审计（一节点一技能）"
    );
}

#[tokio::test]
async fn wiki_search_via_dag_returns_hits_and_audits() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    store
        .insert(WikiEntry {
            entry_id: "entry-tokio".into(),
            title: "Tokio 异步运行时".into(),
            content: "Tokio 是 Rust 生态最主流的异步运行时".into(),
            tags: vec!["rust".into()],
            embedding: vec![0.0; 512],
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            temporal_meta: None,
        })
        .await
        .expect("写入条目失败");
    drop(store);

    let output = run_wiki(&db_path, &["Tokio", "--limit", "10", "--json"]);
    assert!(
        output.status.success(),
        "search 应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Tokio 异步运行时"),
        "search 应命中条目: {stdout}"
    );
    assert_eq!(audit_row_count(&db_path, "workflow_runs"), 1);
    assert_eq!(audit_row_count(&db_path, "workflow_node_audit"), 1);
}

#[tokio::test]
async fn wiki_ingest_failure_reports_run_diagnostics_without_swallowing() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let quest_path = write_quest_json(
        &tmp,
        &quest_fixture(
            "t-1",
            "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCASswggEnAgEAAoIBAQC7\n-----END PRIVATE KEY-----",
            TaskStatus::Completed,
        ),
    );

    let output = run_wiki(
        &db_path,
        &["--ingest", quest_path.to_str().unwrap(), "--json"],
    );
    assert!(
        !output.status.success(),
        "敏感载荷注入后 ingest 必须非零退出"
    );
    // 失败可观测（x-23 歧义裁决 #3）：归因 + run_id + 审计位置齐全
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Wiki 沉淀失败"),
        "stderr 必须归因沉淀失败: {stderr}"
    );
    assert!(
        stderr.contains("run_id="),
        "stderr 必须携带 run_id 供排查: {stderr}"
    );
    assert!(
        stderr.contains("workflow_node_audit"),
        "stderr 必须指向审计位置: {stderr}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("entries_written"),
        "失败时不得打印成功计数: {stdout}"
    );
    let store = WikiStore::open(&db_path).expect("打开 WikiStore 失败");
    assert_eq!(store.count().await.expect("计数"), 0, "失败必须零写入");
    // 失败运行同样落审计（终态 failed 可查询）
    assert_eq!(audit_row_count(&db_path, "workflow_runs"), 1);
    assert_eq!(audit_row_count(&db_path, "workflow_node_audit"), 1);
}

// =====================================================================
// r2_unfreeze 构建：gsoe 评估编排 DAG（SpecValidate/CiEvaluate/FitnessEvaluate）
// =====================================================================

#[cfg(feature = "r2_unfreeze")]
fn evolve_descriptor() -> gsoe_evolution::ExternalHarnessDescriptor {
    gsoe_evolution::ExternalHarnessDescriptor {
        source: "l5-workflow-e2e".into(),
        name: "l5-evolve-e2e".into(),
        version: 1,
        steps: vec![gsoe_evolution::ExternalStep {
            name: "execute".into(),
            actors: vec!["worker".into()],
            guard: None,
        }],
        invariants: Vec::new(),
    }
}

#[cfg(feature = "r2_unfreeze")]
fn run_evolve(db_path: &Path, state_db: &Path, request_path: &Path) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_chimera"))
        .arg("evolve")
        .arg("--request")
        .arg(request_path)
        .arg("--json")
        .env("CHIMERA_REPO_WIKI__DB_PATH", db_path)
        .env("CHIMERA_GSOE_STATE_DB", state_db)
        .output()
        .expect("执行 chimera evolve 失败")
}

/// 评估编排 DAG 真实提交（spec-validate + fitness 两节点），
/// 同时证明 step 循环的严格 formal gate 未被编排绕过（仍 fail-closed）。
#[cfg(feature = "r2_unfreeze")]
#[tokio::test]
async fn evolve_dag_evaluation_runs_and_strict_gate_stays_closed() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let state_db = tmp.path().join("gsoe-state.db");
    let request_path = tmp.path().join("evolve.json");
    let request = serde_json::json!({
        "descriptor": evolve_descriptor(),
        "trajectories": [gsoe_evolution::TrajectoryOutcome::succeeded("t-1", 120)],
        "steps": 1
    });
    std::fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();

    let output = run_evolve(&db_path, &state_db, &request_path);
    assert!(
        !output.status.success(),
        "严格门 fail-closed:步骤必须拒绝(真实观测不足),实际 stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("形式化门禁否决"),
        "拒绝必须归因 formal gate(DAG 编排未绕门): {stderr}"
    );
    // DAG 评估确实发生且成功(spec/fitness 合法):两节点审计行落盘——
    // 证明编排先行、门仍拦截(检查次数与位置不变)。
    assert_eq!(
        audit_row_count(&db_path, "workflow_node_audit"),
        2,
        "spec-validate + fitness-evaluate 两节点审计: {}",
        audit_sqlite_dump(&db_path)
    );
    assert_eq!(audit_row_count(&db_path, "workflow_runs"), 1);
}

/// 负控:同一请求 steps=0(不触发提交门)时命令成功——
/// 与 steps=1 的失败对照,证明失败唯一来源是门而非编排层。
#[cfg(feature = "r2_unfreeze")]
#[tokio::test]
async fn evolve_dag_evaluation_succeeds_when_step_loop_not_entered() {
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let state_db = tmp.path().join("gsoe-state.db");
    let request_path = tmp.path().join("evolve.json");
    let request = serde_json::json!({
        "descriptor": evolve_descriptor(),
        "trajectories": [gsoe_evolution::TrajectoryOutcome::succeeded("t-1", 120)],
        "steps": 0
    });
    std::fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();

    let output = run_evolve(&db_path, &state_db, &request_path);
    assert!(
        output.status.success(),
        "steps=0 不触发提交门,应成功: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("registered_version"));
    assert_eq!(audit_row_count(&db_path, "workflow_node_audit"), 2);
}

/// 安全门不越权（x-23 歧义裁决 #2）:mock collector 返回 Violated 时,
/// 经 DAG 编排路径的 step 同样拒绝提交——且世代零推进(零状态变更)。
#[cfg(feature = "r2_unfreeze")]
#[tokio::test]
async fn evolve_dag_does_not_bypass_gate_with_violated_collector() {
    use chimera_cli::composition::{
        EvolutionFeedbackPlane, EvolutionOrchestrator, WorkflowPlane, WorkflowPlaneEnv,
    };
    use decay_engine::ShadowModeCircuitBreaker;
    use event_bus::EventBus;
    use gsoe_evolution::formal_gate::FormalEvidenceCollector;
    use nexus_contracts::formal_props::{
        EvidenceBinding, FormalEvidence, FormalPropertyId, VerificationResult,
    };

    /// 全属性 Violated 的 mock 采集器(裁决 #2 的注入点)
    #[derive(Debug, Default, Clone, Copy)]
    struct ViolatedCollector;

    impl FormalEvidenceCollector for ViolatedCollector {
        fn collect(
            &self,
            binding: &EvidenceBinding,
            _candidate: &gsoe_evolution::types::EvolutionPolicy,
        ) -> Result<FormalEvidence, gsoe_evolution::error::GsoeError> {
            let violated = || VerificationResult::Violated {
                counterexample: "mock collector: 属性被违反(l5_workflow_e2e)".into(),
                samples_tested: 1,
            };
            Ok(FormalEvidence::from_results(
                binding.clone(),
                [
                    (FormalPropertyId::LineageDag, violated()),
                    (FormalPropertyId::CriticMonotonicity, violated()),
                    (FormalPropertyId::PreferenceConsistency, violated()),
                    (FormalPropertyId::CausalConsistency, violated()),
                    (FormalPropertyId::LearningMonotonicity, violated()),
                    (FormalPropertyId::DecayConsistency, violated()),
                    (FormalPropertyId::InvariantClosure, violated()),
                ],
            ))
        }
    }

    let bus = EventBus::new();
    let mut orchestrator = EvolutionOrchestrator::new(
        gsoe_evolution::GsoeEvolutionEngine::with_event_bus(
            gsoe_evolution::GsoeConfig::default(),
            bus.clone(),
        ),
        ShadowModeCircuitBreaker::with_event_bus(bus.clone()),
        bus.clone(),
        std::sync::Arc::new(ViolatedCollector),
        EvolutionFeedbackPlane::for_test().router,
    );
    let tmp = tempfile::tempdir().expect("创建临时目录失败");
    let db_path = tmp.path().join("wiki.db");
    let workflow = WorkflowPlane::new(
        db_path.clone(),
        WorkflowPlaneEnv::from_config(&chimera_cli::config::ChimeraConfig::default(), bus),
    );
    let request_path = tmp.path().join("evolve.json");
    let request = serde_json::json!({
        "descriptor": evolve_descriptor(),
        "trajectories": [gsoe_evolution::TrajectoryOutcome::succeeded("t-1", 120)],
        "steps": 1
    });
    std::fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();

    let result =
        chimera_cli::commands::evolve::execute(&mut orchestrator, &workflow, &request_path, true)
            .await;
    let error = result.expect_err("Violated 证据经 DAG 编排路径仍必须拒绝提交");
    let message = format!("{error:#}");
    assert!(
        message.contains("形式化门禁否决"),
        "拒绝必须归因 formal gate(非编排失败): {message}"
    );
    assert_eq!(
        orchestrator.generation(),
        0,
        "门拒绝后世代不得推进(DAG 编排零状态变更): {message}"
    );
    // 编排本身先行且成功(合法候选):审计行证明 DAG 运行,门仍拦截提交
    assert_eq!(
        audit_row_count(&db_path, "workflow_node_audit"),
        2,
        "spec-validate + fitness-evaluate 应先于 step 完成"
    );
}

/// 审计表诊断 dump（断言失败时排障用）
#[cfg(feature = "r2_unfreeze")]
fn audit_sqlite_dump(db_path: &Path) -> String {
    let connection = rusqlite::Connection::open(db_path).expect("打开审计库");
    let mut rows = Vec::new();
    let mut statement = connection
        .prepare("SELECT run_id, node_id, kind, state, error FROM workflow_node_audit")
        .expect("预查询失败");
    let cursor = statement
        .query_map([], |row| {
            Ok(format!(
                "{}|{}|{}|{}|{:?}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?
            ))
        })
        .expect("查询失败");
    for row in cursor.flatten() {
        rows.push(row);
    }
    rows.join("; ")
}
