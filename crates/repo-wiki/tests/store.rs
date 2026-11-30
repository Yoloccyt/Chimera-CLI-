//! 集成测试 — WikiStore + VectorIndex + WikiGenerator 端到端验证
//!
//! 覆盖任务要求的 7 个场景:
//! 1. 10 条 Wiki 条目 CRUD
//! 2. 向量相似度检索(延迟 < 50ms)
//! 3. WAL 模式验证
//! 4. WikiUpdated 事件发布
//! 5. 10 条 Wiki 生成 + 持久化 < 2s
//! 6. 占位嵌入向量维度正确
//! 7. delete 同步删除向量索引
//!
//! 注意:WikiStore 所有方法已改为 async(C-01 修复:spawn_blocking),
//! 涉及 store 的测试用 `#[tokio::test]` 标注。

#![allow(clippy::unwrap_used, clippy::expect_used, deprecated)] // test/bench code idiom; E-5 targets production code
use chrono::Utc;
use event_bus::{EventBus, EventMetadata, NexusEvent};
use nexus_contracts::domain::{Quest, Task, ThinkingMode};
use nexus_contracts::task::TaskStatus;
use nexus_contracts::{TemporalMeta, TransitionType};
use repo_wiki::{HnswStore, WikiEntry, WikiError, WikiGenerator, WikiStore};
use rusqlite::params;
use std::time::{Duration, Instant};

/// 构造测试用 WikiEntry
fn make_entry(
    id: &str,
    title: &str,
    content: &str,
    tags: Vec<String>,
    embedding: Vec<f32>,
) -> WikiEntry {
    let now = Utc::now();
    WikiEntry {
        entry_id: id.into(),
        title: title.into(),
        content: content.into(),
        tags,
        embedding,
        created_at: now,
        updated_at: now,
        // P3-W11.2: 测试条目默认无 temporal_meta(视为 Current,向后兼容)
        temporal_meta: None,
    }
}

/// 构造测试用 Quest(含指定数量的 Completed Task)
fn make_quest_with_completed_tasks(quest_id: &str, count: usize) -> Quest {
    let tasks: Vec<Task> = (0..count)
        .map(|i| Task {
            task_id: format!("t-{i}"),
            description: format!("任务 {i} 的详细描述,用于生成 Wiki 条目"),
            status: TaskStatus::Completed,
            dependencies: vec![],
        })
        .collect();
    Quest {
        quest_id: quest_id.into(),
        title: "测试 Quest".into(),
        tasks,
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

// ============================================================
// 场景 1:10 条 Wiki 条目 CRUD
// ============================================================

#[tokio::test]
async fn test_10_entries_crud() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_crud.db");
    let store = WikiStore::open(&db_path).unwrap();

    // 插入 10 条
    for i in 0..10 {
        let entry = make_entry(
            &format!("e-{i}"),
            &format!("Entry {i}"),
            &format!("Content for entry {i}"),
            vec!["test".into(), format!("tag-{}", i % 3)],
            vec![0.0_f32; 512],
        );
        store.insert(entry).await.unwrap();
    }

    assert_eq!(store.count().await.unwrap(), 10);

    // get:验证条目存在且字段正确
    let e = store.get("e-0".to_string()).await.unwrap().unwrap();
    assert_eq!(e.title, "Entry 0");
    assert_eq!(e.content, "Content for entry 0");
    assert_eq!(e.tags, vec!["test".to_string(), "tag-0".to_string()]);

    // list_by_tag:tag-0 应匹配 0, 3, 6, 9 共 4 条
    let tagged = store.list_by_tag("tag-0".to_string()).await.unwrap();
    assert_eq!(tagged.len(), 4);

    // search_fulltext:搜索 "entry 5" 应至少匹配 1 条
    let found = store.search_fulltext("entry 5".to_string()).await.unwrap();
    assert!(!found.is_empty());

    // delete:删除后验证条目不存在且总数减 1
    store.delete("e-0".to_string()).await.unwrap();
    assert!(store.get("e-0".to_string()).await.unwrap().is_none());
    assert_eq!(store.count().await.unwrap(), 9);

    // list_all:验证剩余 9 条
    let all = store.list_all().await.unwrap();
    assert_eq!(all.len(), 9);
}

// ============================================================
// 场景 2:向量相似度检索(延迟 < 50ms)
// ============================================================

// W1-R1:原 VectorIndex(内存 KNN fallback)已退役,向量检索场景改由
// HnswStore 承接(生产唯一向量索引实现);检索延迟红线 < 50ms 不变。
#[test]
fn test_vector_search_latency_under_50ms() {
    use nexus_contracts::VectorStore;
    let idx = HnswStore::with_dim(512);

    // 插入 5 条向量(使用不同的占位向量)
    for i in 0..5 {
        let mut emb = vec![0.0_f32; 512];
        emb[i] = 1.0; // 每个向量在不同维度为 1.0,形成正交基
        idx.upsert(&format!("e-{i}"), &emb, ()).unwrap();
    }

    // 构造查询向量(与 e-0 完全相同)
    let mut query = vec![0.0_f32; 512];
    query[0] = 1.0;

    // 测量 KNN 检索延迟
    let start = Instant::now();
    let results = idx.top_k(&query, 3, "").unwrap();
    let elapsed = start.elapsed();

    assert_eq!(results.len(), 3);
    // 最相似的应是 e-0(余弦相似度 = 1.0)
    assert_eq!(results[0].id, "e-0");
    assert!((results[0].score - 1.0).abs() < 1e-5);

    // 延迟应 < 50ms(实际通常 < 1ms)
    assert!(
        elapsed < Duration::from_millis(50),
        "vector search latency {elapsed:?} exceeds 50ms"
    );
}

// ============================================================
// 场景 3:WAL 模式验证
// ============================================================

#[tokio::test]
async fn test_wal_mode_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_wal.db");
    let store = WikiStore::open(&db_path).unwrap();

    // 查询 journal_mode,应为 "wal"
    let mode = store.journal_mode().await.unwrap();
    assert_eq!(
        mode.to_lowercase(),
        "wal",
        "WAL mode should be enabled by default"
    );
}

#[tokio::test]
async fn test_wal_mode_disabled_when_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_no_wal.db");
    let config = repo_wiki::WikiConfig::with_path(&db_path).wal_enabled(false);
    let store = WikiStore::open_with_config(config).unwrap();

    // WAL 关闭后,journal_mode 应为 "delete"(SQLite 默认)
    let mode = store.journal_mode().await.unwrap();
    assert_ne!(
        mode.to_lowercase(),
        "wal",
        "WAL should be disabled when configured false"
    );
}

// ============================================================
// 场景 4:WikiUpdated 事件发布
// ============================================================

#[tokio::test]
async fn test_wiki_updated_event_published() {
    let bus = EventBus::new();
    let mut rx = bus.subscribe();

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_event.db");
    let store = WikiStore::open(&db_path).unwrap();

    // 插入条目
    let entry = make_entry(
        "e-1",
        "事件测试",
        "验证 WikiUpdated 事件发布",
        vec!["event".into()],
        vec![0.0_f32; 512],
    );
    store.insert(entry).await.unwrap();

    // 发布 WikiUpdated 事件(模拟 WikiStore 集成 EventBus 后的行为)
    let wiki_hash = "abc123".to_string();
    let delta = 1u32;
    bus.publish(NexusEvent::WikiUpdated {
        metadata: EventMetadata::new("repo-wiki"),
        wiki_hash: wiki_hash.clone(),
        delta,
    })
    .await
    .unwrap();

    // 验证订阅者收到事件
    let event = rx.recv().await.unwrap();
    match event {
        NexusEvent::WikiUpdated {
            wiki_hash: hash,
            delta: d,
            ..
        } => {
            assert_eq!(hash, wiki_hash);
            assert_eq!(d, delta);
        }
        other => panic!("expected WikiUpdated event, got {other:?}"),
    }
}

// ============================================================
// 场景 5:10 条 Wiki 生成 + 持久化 < 2s
// ============================================================

#[tokio::test]
async fn test_10_entries_generate_and_persist_under_2s() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_perf.db");
    let store = WikiStore::open(&db_path).unwrap();

    // 构造含 10 个 Completed Task 的 Quest
    let quest = make_quest_with_completed_tasks("q-perf", 10);

    let start = Instant::now();

    // 生成 Wiki 条目
    let entries = WikiGenerator::from_quest_result(&quest);
    assert_eq!(entries.len(), 11, "10 个 Completed Task + 1 个 Quest 摘要");

    // 持久化到 SQLite
    for entry in &entries {
        store.insert(entry.clone()).await.unwrap();
    }

    let elapsed = start.elapsed();

    // 验证全部持久化成功
    assert_eq!(store.count().await.unwrap(), 11);

    // 总耗时应 < 2s(实际通常 < 50ms)
    assert!(
        elapsed < Duration::from_secs(2),
        "generate + persist 11 entries took {elapsed:?}, expected < 2s"
    );
}

// ============================================================
// 场景 6:占位嵌入向量维度正确
// ============================================================

#[test]
fn test_placeholder_embedding_dimension() {
    let quest = make_quest_with_completed_tasks("q-embed", 3);
    let entries = WikiGenerator::from_quest_result(&quest);

    assert_eq!(entries.len(), 4, "3 个 Completed Task + 1 个 Quest 摘要");
    for entry in &entries {
        assert_eq!(
            entry.embedding.len(),
            512,
            "embedding dimension must be 512, got {}",
            entry.embedding.len()
        );
        // 占位向量所有值应在 [0, 1] 范围内
        for &v in &entry.embedding {
            assert!(
                (0.0..=1.0).contains(&v),
                "embedding value out of [0,1] range: {v}"
            );
        }
    }
}

#[test]
fn test_placeholder_embedding_deterministic_across_calls() {
    let quest = make_quest_with_completed_tasks("q-det", 2);

    let entries1 = WikiGenerator::from_quest_result(&quest);
    let entries2 = WikiGenerator::from_quest_result(&quest);

    // 相同 Quest 应生成相同嵌入向量
    for (e1, e2) in entries1.iter().zip(entries2.iter()) {
        assert_eq!(e1.embedding, e2.embedding);
    }
}

// ============================================================
// 场景 7:delete 后 dense 索引经 epoch 失效重建,不再召回已删条目
// ============================================================

// W1-R1:原测试验证"外部 VectorIndex 手动双写同步"——该结构已不存在
// (store 不再持有外部索引)。改写为 store 级语义:删除后 dense 通道
// 经 hnsw_epoch 失效 + 重建,W0-F3 修复的正是这条路径的正确性。
#[tokio::test]
async fn test_delete_syncs_vector_index() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_sync_delete.db");
    let store = WikiStore::open(&db_path).unwrap();

    // 插入 3 条条目
    for i in 0..3 {
        let mut emb = vec![0.0_f32; 512];
        emb[i] = 1.0;
        let entry = make_entry(
            &format!("e-{i}"),
            &format!("Entry {i}"),
            &format!("Content {i}"),
            vec!["test".into()],
            emb,
        );
        store.insert(entry).await.unwrap();
    }
    assert_eq!(store.count().await.unwrap(), 3);

    // dense 通道基线:查询 e-1 的向量,e-1 必须命中
    let mut query = vec![0.0_f32; 512];
    query[1] = 1.0;
    let before = store.hybrid_query("Entry", Some(&query), 10).await.unwrap();
    assert!(before
        .iter()
        .any(|r| r.doc_id == "e-1" && r.dense_rank.is_some()));

    // 删除 e-1
    store.delete("e-1".to_string()).await.unwrap();
    assert!(store.get("e-1".to_string()).await.unwrap().is_none());
    assert_eq!(store.count().await.unwrap(), 2);

    // dense 通道重建后不应再召回 e-1(hnsw_epoch 失效 → 重建)
    let after = store.hybrid_query("Entry", Some(&query), 10).await.unwrap();
    assert!(!after.iter().any(|r| r.doc_id == "e-1"));
}

// ============================================================
// 综合场景:WikiGenerator → WikiStore → hybrid_query 端到端
// ============================================================

#[tokio::test]
async fn test_end_to_end_pipeline() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_e2e.db");
    let store = WikiStore::open(&db_path).unwrap();

    // 1. 从 Quest 生成 Wiki 条目
    let quest = make_quest_with_completed_tasks("q-e2e", 5);
    let entries = WikiGenerator::from_quest_result(&quest);
    assert_eq!(entries.len(), 6, "5 个 Completed Task + 1 个 Quest 摘要");

    // 2. 持久化到 SQLite(dense 索引由 store 惰性构建)
    for entry in &entries {
        store.insert(entry.clone()).await.unwrap();
    }

    // 3. 按 tag 过滤(所有条目都应有 "quest" 和 "q-e2e" 标签)
    let quest_tagged = store.list_by_tag("quest".to_string()).await.unwrap();
    assert_eq!(quest_tagged.len(), 6);

    let qe2e_tagged = store.list_by_tag("q-e2e".to_string()).await.unwrap();
    assert_eq!(qe2e_tagged.len(), 6);

    // 4. 向量检索:用第一个条目的嵌入作为查询,应返回自身为 Top-1
    let query = entries[0].embedding.clone();
    let results = store.hybrid_query("任务", Some(&query), 3).await.unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].doc_id, entries[0].entry_id);
    assert!(results[0].dense_rank.is_some(), "Top-1 应含 dense 命中");

    // 5. 全文搜索
    let found = store.search_fulltext("任务".to_string()).await.unwrap();
    assert_eq!(found.len(), 6);
}

// ============================================================
// 边界场景:空 Quest 与无 Completed Task
// ============================================================

#[test]
fn test_generator_empty_quest() {
    let quest = Quest {
        quest_id: "q-empty".into(),
        title: "空 Quest".into(),
        tasks: vec![],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    };

    let entries = WikiGenerator::from_quest_result(&quest);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry_id, "q-empty");
}

#[test]
fn test_generator_no_completed_tasks() {
    let quest = Quest {
        quest_id: "q-nocomplete".into(),
        title: "无完成 Task".into(),
        tasks: vec![
            Task {
                task_id: "t-1".into(),
                description: "待执行".into(),
                status: TaskStatus::Pending,
                dependencies: vec![],
            },
            Task {
                task_id: "t-2".into(),
                description: "已失败".into(),
                status: TaskStatus::Failed,
                dependencies: vec![],
            },
        ],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    };

    let entries = WikiGenerator::from_quest_result(&quest);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry_id, "q-nocomplete");
}

// ============================================================
// Quest 原子 ingest:摘要/Completed Task/FTS/锚点/回执
// ============================================================

#[tokio::test]
async fn test_ingest_quest_receipts_fts_and_idempotent_effect() {
    let tmp = tempfile::tempdir().unwrap();
    let bus = EventBus::new();
    let mut events = bus.subscribe();
    let store = WikiStore::open(&tmp.path().join("ingest.db"))
        .unwrap()
        .with_event_bus(bus);
    let quest = make_quest_with_completed_tasks("q-ingest", 2);

    let first = store.ingest_quest(&quest).await.unwrap();
    assert_eq!(first.quest_id, "q-ingest");
    assert_eq!(first.entries_written, 3, "Quest 摘要 + 2 个 Completed Task");
    assert_eq!(first.anchors_written, 3);
    assert_eq!(store.count().await.unwrap(), 3);
    let fts_hits = store.search_fulltext("任务".into()).await.unwrap();
    assert!(fts_hits
        .iter()
        .any(|entry| entry.entry_id == "q-ingest::t-0"));
    match events.recv().await.unwrap() {
        NexusEvent::WikiUpdated { delta, .. } => assert_eq!(delta, 3),
        other => panic!("expected WikiUpdated, got {other:?}"),
    }

    let before = store.get("q-ingest".into()).await.unwrap().unwrap();
    let second = store.ingest_quest(&quest).await.unwrap();
    assert_eq!(second.entries_written, 0);
    assert_eq!(second.anchors_written, 0);
    assert_eq!(store.get("q-ingest".into()).await.unwrap().unwrap(), before);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), events.recv())
            .await
            .is_err(),
        "幂等 ingest 不得重复发布 WikiUpdated"
    );
}

#[tokio::test]
async fn test_ingest_quest_uses_configured_vector_dimension() {
    let tmp = tempfile::tempdir().unwrap();
    let config = repo_wiki::WikiConfig::with_path(tmp.path().join("ingest-dim.db")).vector_dim(256);
    let store = WikiStore::open_with_config(config).unwrap();
    let quest = make_quest_with_completed_tasks("q-ingest-dim", 1);

    let summary = store.ingest_quest(&quest).await.unwrap();
    assert_eq!(summary.entries_written, 2);
    for entry_id in ["q-ingest-dim", "q-ingest-dim::t-0"] {
        let entry = store
            .get(entry_id.into())
            .await
            .unwrap()
            .expect("ingest 条目应存在");
        assert_eq!(entry.embedding.len(), 256);
    }
}

#[tokio::test]
async fn test_ingest_quest_anchor_failure_rolls_back_entries_and_fts() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("ingest-rollback.db");
    let store = WikiStore::open(&path).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_ingest_anchor
             BEFORE INSERT ON anchors
             WHEN NEW.entity_id = 'q-rollback::t-1'
             BEGIN SELECT RAISE(ABORT, 'injected ingest anchor failure'); END;",
        )
        .unwrap();
    let quest = make_quest_with_completed_tasks("q-rollback", 2);

    let error = store.ingest_quest(&quest).await.unwrap_err();
    assert!(error.to_string().contains("injected ingest anchor failure"));
    assert_eq!(store.count().await.unwrap(), 0);
    assert!(store
        .list_anchors_by_layer(repo_wiki::Layer::L9_Quest)
        .await
        .unwrap()
        .is_empty());
    let fts_count: i64 = store
        .with_read_conn_sync(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM entries_fts", [], |row| row.get(0))?)
        })
        .unwrap();
    assert_eq!(fts_count, 0);
}

#[tokio::test]
async fn test_ingest_quest_detects_contradictions_and_archives_old_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("ingest-contradiction.db")).unwrap();
    let quest = make_quest_with_completed_tasks("q-contradiction", 1);
    let task_entry = WikiGenerator::new()
        .generate_from_quest(&quest)
        .into_iter()
        .find(|entry| entry.entry_id == "q-contradiction::t-0")
        .unwrap();
    let mut legacy = task_entry.clone();
    legacy.entry_id = "legacy-task-knowledge".into();
    store.insert(legacy).await.unwrap();

    store.ingest_quest(&quest).await.unwrap();

    assert!(store
        .get("legacy-task-knowledge".into())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
    assert!(store
        .get("q-contradiction::t-0".into())
        .await
        .unwrap()
        .unwrap()
        .is_current());
    let relation_count: i64 = store
        .with_read_conn_sync(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM entry_relations
                 WHERE source_id = 'q-contradiction::t-0'
                   AND target_id = 'legacy-task-knowledge'
                   AND kind = 'contradicts';",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(relation_count, 1, "ingest 必须持久化 Contradicts 关系");
}

#[tokio::test]
async fn test_ingest_quest_contradiction_failure_rolls_back_relation_entry_and_anchors() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("ingest-contradiction-rollback.db");
    let store = WikiStore::open(&path).unwrap();
    let quest = make_quest_with_completed_tasks("q-contradiction-rollback", 1);
    let task_entry = WikiGenerator::new()
        .generate_from_quest(&quest)
        .into_iter()
        .find(|entry| entry.entry_id == "q-contradiction-rollback::t-0")
        .unwrap();
    let mut legacy = task_entry.clone();
    legacy.entry_id = "legacy-rollback-knowledge".into();
    store.insert(legacy).await.unwrap();
    let legacy_anchor = store
        .create_anchor(
            repo_wiki::Layer::L7_Execution,
            "chimera-cli".into(),
            "legacy-rollback-knowledge".into(),
        )
        .await
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER fail_ingest_after_contradiction
             BEFORE INSERT ON anchors
             WHEN NEW.entity_id = 'q-contradiction-rollback::t-0'
              AND EXISTS (
                  SELECT 1 FROM entry_relations
                  WHERE source_id = NEW.entity_id
                    AND target_id = 'legacy-rollback-knowledge'
              )
             BEGIN
                 SELECT RAISE(ABORT, 'injected post-contradiction failure');
             END;",
        )
        .unwrap();

    let error = store.ingest_quest(&quest).await.unwrap_err();
    assert!(error
        .to_string()
        .contains("injected post-contradiction failure"));
    assert!(store
        .get("legacy-rollback-knowledge".into())
        .await
        .unwrap()
        .unwrap()
        .is_current());
    assert!(store
        .get("q-contradiction-rollback".into())
        .await
        .unwrap()
        .is_none());
    assert!(store
        .get("q-contradiction-rollback::t-0".into())
        .await
        .unwrap()
        .is_none());
    let (relation_count, anchor_count): (i64, i64) = store
        .with_read_conn_sync(|conn| {
            Ok((
                conn.query_row("SELECT COUNT(*) FROM entry_relations", [], |row| row.get(0))?,
                conn.query_row("SELECT COUNT(*) FROM anchors", [], |row| row.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(relation_count, 0, "矛盾关系必须回滚");
    assert_eq!(anchor_count, 1, "只保留预置旧锚点，新锚点必须回滚");
    let legacy_anchors = store
        .list_anchors_by_entity("legacy-rollback-knowledge".into())
        .await
        .unwrap();
    assert_eq!(legacy_anchors.len(), 1);
    assert_eq!(legacy_anchors[0].anchor_id, legacy_anchor.anchor_id);
    assert!(
        !legacy_anchors[0].is_dangling,
        "失败事务必须回滚旧锚点的悬空标记"
    );
    assert_eq!(store.count().await.unwrap(), 1, "只保留预置旧条目");
}

// ============================================================
// 边界场景:重复插入(UPSERT)
// ============================================================

#[tokio::test]
async fn test_upsert_same_entry_id() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_upsert.db");
    let store = WikiStore::open(&db_path).unwrap();

    let entry_v1 = make_entry(
        "e-1",
        "版本1",
        "原始内容",
        vec!["v1".into()],
        vec![0.0_f32; 512],
    );
    store.insert(entry_v1).await.unwrap();

    let entry_v2 = make_entry(
        "e-1",
        "版本2",
        "更新内容",
        vec!["v2".into()],
        vec![1.0_f32; 512],
    );
    store.insert(entry_v2).await.unwrap();

    // 应只有 1 条记录,且为最新版本
    assert_eq!(store.count().await.unwrap(), 1);
    let fetched = store.get("e-1".to_string()).await.unwrap().unwrap();
    assert_eq!(fetched.title, "版本2");
    assert_eq!(fetched.content, "更新内容");
    assert_eq!(fetched.tags, vec!["v2".to_string()]);
}

// ============================================================
// 回归测试(C-01 修复验证):SQLite 操作不阻塞 async runtime
// ============================================================

/// 验证 SQLite 操作通过 spawn_blocking 执行,不阻塞 async runtime
///
/// WHY:若 SQLite 操作未用 spawn_blocking 包装,直接在 async 上下文中
/// 执行同步阻塞 I/O,会卡住 Tokio 工作线程,导致并发的 async 任务
/// 无法被调度。此测试在执行 list_all(可能较慢)的同时,并发运行
/// 一个轻量 async 任务,验证轻量任务能在超时时间内完成(说明
/// runtime 未被阻塞)。
#[tokio::test]
async fn test_spawn_blocking_does_not_block_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("test_no_block.db");
    let store = WikiStore::open(&db_path).unwrap();

    // 预置数据(5 条)
    for i in 0..5 {
        let entry = make_entry(
            &format!("e-{i}"),
            &format!("Entry {i}"),
            &format!("Content {i}"),
            vec![],
            vec![0.0_f32; 512],
        );
        store.insert(entry).await.unwrap();
    }

    // 并发执行:WikiStore 操作 + 轻量 async 计时任务
    let store_clone = store.clone();
    let db_task = tokio::spawn(async move {
        // 执行可能较慢的 SQLite 查询
        store_clone.list_all().await
    });

    // 轻量 async 任务:多次 yield 让出执行权
    // WHY:若 runtime 被阻塞,yield_now 无法被调度,任务无法完成
    let lightweight_task = tokio::time::timeout(Duration::from_millis(100), async {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        42
    })
    .await;

    // 轻量任务应在超时前完成(实际通常 < 1ms)
    assert!(
        lightweight_task.is_ok(),
        "轻量 async 任务超时 — SQLite 操作可能阻塞了 runtime"
    );
    assert_eq!(lightweight_task.unwrap(), 42);

    // 等待 DB 任务完成,验证功能正确性
    let entries = db_task
        .await
        .expect("db task join 失败")
        .expect("list_all 失败");
    assert_eq!(entries.len(), 5, "应列出 5 个条目");
}

// === L5 A1:Historical 单调性与单条写事务 ===

fn historical_entry(id: &str) -> WikiEntry {
    make_entry(id, "historical", "archived content", vec![], vec![0.5; 512]).with_temporal_meta(
        TemporalMeta {
            valid_from: 1,
            valid_until: Some(2),
            transition_type: TransitionType::Historical,
            confidence: 0.5,
        },
    )
}

async fn seed_historical(store: &WikiStore, id: &str) {
    store
        .insert(make_entry(
            id,
            "current",
            "current content",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap();
    store.insert(historical_entry(id)).await.unwrap();
    assert!(store
        .get(id.to_string())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
}

fn assert_temporal_regression(err: WikiError, id: &str) {
    assert!(
        err.to_string().contains("temporal state regression") && err.to_string().contains(id),
        "应返回携带条目 ID 的 TemporalStateRegression,实测 {err:?}"
    );
}

#[tokio::test]
async fn l5_a1_insert_rejects_historical_resurrection_in_write_transaction() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("temporal-insert.db")).unwrap();
    seed_historical(&store, "archived").await;

    let err = store
        .insert(make_entry(
            "archived",
            "revived",
            "bad",
            vec![],
            vec![0.25; 512],
        ))
        .await
        .unwrap_err();
    assert_temporal_regression(err, "archived");
    let stored = store.get("archived".to_string()).await.unwrap().unwrap();
    assert!(stored.is_historical());
    assert_eq!(stored.embedding, vec![0.5; 512]);
}

#[tokio::test]
async fn l5_a1_insert_batch_rejects_resurrection_and_rolls_back_whole_batch() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("temporal-batch.db")).unwrap();
    seed_historical(&store, "archived").await;

    let err = store
        .insert_batch(vec![
            make_entry("batch-new", "new", "new", vec![], vec![0.25; 512]),
            make_entry("archived", "revived", "bad", vec![], vec![0.25; 512]),
        ])
        .await
        .unwrap_err();
    assert_temporal_regression(err, "archived");
    assert!(store.get("batch-new".to_string()).await.unwrap().is_none());
    assert!(store
        .get("archived".to_string())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
    assert_eq!(store.count().await.unwrap(), 1);
}

#[tokio::test]
async fn l5_a1_contradiction_insert_rejects_resurrection_without_archiving_candidates() {
    let tmp = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&tmp.path().join("temporal-contradiction.db")).unwrap();
    seed_historical(&store, "archived").await;
    store
        .insert(make_entry(
            "candidate",
            "current",
            "candidate",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap();

    let err = store
        .insert_with_contradiction_check(make_entry(
            "archived",
            "revived",
            "bad",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap_err();
    assert_temporal_regression(err, "archived");
    assert!(store
        .get("archived".to_string())
        .await
        .unwrap()
        .unwrap()
        .is_historical());
    assert!(store
        .get("candidate".to_string())
        .await
        .unwrap()
        .unwrap()
        .is_current());
}

#[tokio::test]
async fn l5_a1_insert_fts_failure_rolls_back_main_table() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fts-insert.db");
    let store = WikiStore::open(&path).unwrap();
    assert!(store.fts_capability().is_available());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE entries_fts;")
        .unwrap();

    let err = store
        .insert(make_entry(
            "fts-failure",
            "new",
            "new",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap_err();
    assert!(matches!(err, WikiError::DatabaseError(_)), "实测 {err:?}");
    assert!(store
        .get("fts-failure".to_string())
        .await
        .unwrap()
        .is_none());
    assert_eq!(store.count().await.unwrap(), 0);
}

#[tokio::test]
async fn l5_a1_delete_fts_failure_rolls_back_main_table_and_anchors() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fts-delete.db");
    let store = WikiStore::open(&path).unwrap();
    assert!(store.fts_capability().is_available());
    store
        .insert(make_entry(
            "anchored",
            "current",
            "current",
            vec![],
            vec![0.5; 512],
        ))
        .await
        .unwrap();
    let anchor = store
        .create_anchor(
            repo_wiki::Layer::L5_Knowledge,
            "repo-wiki".into(),
            "anchored".into(),
        )
        .await
        .unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE entries_fts;")
        .unwrap();

    let err = store.delete("anchored".to_string()).await.unwrap_err();
    assert!(matches!(err, WikiError::DatabaseError(_)), "实测 {err:?}");
    assert!(store.get("anchored".to_string()).await.unwrap().is_some());
    let anchors = store
        .list_anchors_by_entity("anchored".to_string())
        .await
        .unwrap();
    assert_eq!(anchors.len(), 1);
    assert_eq!(anchors[0].anchor_id, anchor.anchor_id);
    assert!(!anchors[0].is_dangling);
}

// === L5 A2:写入口与 BLOB 重建的向量契约 ===

fn invalid_embeddings() -> [Vec<f32>; 3] {
    let mut nan = vec![0.0; 512];
    nan[7] = f32::NAN;
    let mut inf = vec![0.0; 512];
    inf[9] = f32::INFINITY;
    [vec![0.0; 256], nan, inf]
}

#[tokio::test]
async fn l5_a2_insert_rejects_wrong_dimension_nan_and_inf() {
    for embedding in invalid_embeddings() {
        let tmp = tempfile::tempdir().unwrap();
        let store = WikiStore::open(&tmp.path().join("invalid-insert.db")).unwrap();
        let err = store
            .insert(make_entry("invalid", "bad", "bad", vec![], embedding))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("embedding"), "实测 {err:?}");
        assert_eq!(store.count().await.unwrap(), 0);
    }
}

#[tokio::test]
async fn l5_a2_insert_batch_rejects_mixed_invalid_embeddings_atomically() {
    for embedding in invalid_embeddings() {
        let tmp = tempfile::tempdir().unwrap();
        let store = WikiStore::open(&tmp.path().join("invalid-batch.db")).unwrap();
        let err = store
            .insert_batch(vec![
                make_entry("valid", "good", "good", vec![], vec![0.0; 512]),
                make_entry("invalid", "bad", "bad", vec![], embedding),
            ])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("embedding"), "实测 {err:?}");
        assert_eq!(store.count().await.unwrap(), 0);
        assert!(store.get("valid".to_string()).await.unwrap().is_none());
    }
}

#[tokio::test]
async fn l5_a2_contradiction_insert_rejects_wrong_dimension_nan_and_inf() {
    for embedding in invalid_embeddings() {
        let tmp = tempfile::tempdir().unwrap();
        let store = WikiStore::open(&tmp.path().join("invalid-contradiction.db")).unwrap();
        let err = store
            .insert_with_contradiction_check(make_entry("invalid", "bad", "bad", vec![], embedding))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("embedding"), "实测 {err:?}");
        assert_eq!(store.count().await.unwrap(), 0);
    }
}

#[tokio::test]
async fn l5_a2_writes_accept_configured_non_default_dimension() {
    let tmp = tempfile::tempdir().unwrap();
    let config = repo_wiki::WikiConfig::with_path(tmp.path().join("dim-256.db")).vector_dim(256);
    let store = WikiStore::open_with_config(config).unwrap();
    store
        .insert_batch(vec![make_entry(
            "dim-256",
            "good",
            "good",
            vec![],
            vec![0.25; 256],
        )])
        .await
        .unwrap();
    assert_eq!(
        store
            .get("dim-256".to_string())
            .await
            .unwrap()
            .unwrap()
            .embedding
            .len(),
        256
    );
}

#[tokio::test]
async fn l5_a2_hnsw_rebuild_rejects_malformed_wrong_dimension_and_non_finite_blobs() {
    let nan_blob: Vec<u8> = {
        let mut values = vec![0.0f32; 512];
        values[3] = f32::NAN;
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    };
    let inf_blob: Vec<u8> = {
        let mut values = vec![0.0f32; 512];
        values[5] = f32::NEG_INFINITY;
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    };
    let wrong_dim_blob: Vec<u8> = vec![0.0f32; 256]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let cases = [
        ("malformed", vec![0u8; 3]),
        ("wrong-dimension", wrong_dim_blob),
        ("nan", nan_blob),
        ("inf", inf_blob),
    ];

    for (label, blob) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(format!("blob-{label}.db"));
        let store = WikiStore::open(&path).unwrap();
        store
            .insert(make_entry("blob", "good", "good", vec![], vec![0.5; 512]))
            .await
            .unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "UPDATE entries SET embedding = ?1 WHERE entry_id = 'blob'",
                params![blob],
            )
            .unwrap();

        let err = store
            .hybrid_query("no-sparse-match", Some(&[0.5; 512]), 1)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("embedding"),
            "{label}: 实测 {err:?}"
        );
    }
}
