//! L5 端口契约测试(W-V7 P4 / SubTask 4.1)。
//!
//! 两类断言:
//! 1. **对象安全**:`Arc<dyn WikiWritePort>` / `&dyn WikiLifecyclePort` 可构造,
//!    端口才能进 L10 组合根(编译期断言)。
//! 2. **语义等价**:同一输入分别经**端口**与 **`WikiStore` 固有方法**执行,
//!    结果(含 `Err` 变体与文案)必须完全一致 —— 证明端口是零逻辑薄转发,
//!    而不是第二份实现。
//!
//! # WHY 用两个独立 store 对拍
//! 写面方法有副作用,同一 store 上先后调用两次会因状态变化而不可比
//! (第二次看到的是第一次的结果)。故每个用例开两个**同输入**的独立库:
//! `port.db` 走端口、`inherent.db` 走固有方法,再比对两者结果。
//!
//! # WHY 部分结果做投影比对
//! `IscmAnchor.anchor_id`(UUIDv7)/ `created_at` / `updated_at` 与
//! `EntryRelation.created_at` 由存储侧按调用时刻生成,两次调用必然不同;
//! 直接比对 `Debug` 会让等价断言恒假。投影只剔除这些**按设计不可复现**的字段,
//! 其余(层、实体、关系、证据、置信度、错误变体与文案)全量比对。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use event_bus::EventBus;
use nexus_contracts::domain::{Quest, Task, ThinkingMode};
use nexus_contracts::knowledge::{
    EmbeddingSpec, IdempotencyKey, KnowledgeQuery, QueryEmbedding, SearchLimit, WikiEntryId,
};
use nexus_contracts::task::TaskStatus;
use nexus_contracts::{TemporalMeta, TransitionType};
use nexus_events::NexusEvent;
use repo_wiki::ports::{IndexState, WikiLifecyclePort, WikiWritePort};
use repo_wiki::{
    ArchiveReason, ContradictionResult, IscmAnchor, Layer, WikiEntry, WikiError, WikiStore,
};
use uuid::Uuid;

/// 对象安全编译断言 — `&dyn` 可用即证明两个端口都不含泛型方法 / `Self` 返回。
fn assert_object_safe(write: &dyn WikiWritePort, lifecycle: &dyn WikiLifecyclePort) {
    let _ = (write, lifecycle);
}

/// 两个同输入的独立 store:左走端口,右走固有方法。
struct Pair {
    _dir: tempfile::TempDir,
    port_store: WikiStore,
    inherent_store: WikiStore,
}

fn open_pair() -> Pair {
    let dir = tempfile::tempdir().unwrap();
    let port_store = WikiStore::open(&dir.path().join("port.db")).unwrap();
    let inherent_store = WikiStore::open(&dir.path().join("inherent.db")).unwrap();
    Pair {
        _dir: dir,
        port_store,
        inherent_store,
    }
}

fn entry(id: &str) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("content-{id}"),
        vec!["l5-port".to_string()],
        vec![0.5; 512],
    )
}

/// 归档态条目 — `upsert_current` 必须拒绝(TemporalStateRegression)。
fn archived_entry(id: &str) -> WikiEntry {
    entry(id).with_temporal_meta(TemporalMeta {
        valid_from: 1,
        valid_until: Some(2),
        transition_type: TransitionType::Historical,
        confidence: 0.5,
    })
}

/// 含私钥 PEM 的条目 — 敏感扫描必须拦截(SensitiveContent)。
fn sensitive_entry(id: &str) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        "参考如下密钥 -----BEGIN PRIVATE KEY-----\nMIIEvQIBADAN\n结束".to_string(),
        vec!["l5-port".to_string()],
        vec![0.5; 512],
    )
}

fn quest(quest_id: &str) -> Quest {
    Quest {
        quest_id: quest_id.into(),
        title: "端口契约 Quest".into(),
        tasks: vec![
            Task {
                task_id: "t-0".into(),
                description: "已完成任务 0".into(),
                status: TaskStatus::Completed,
                dependencies: vec![],
            },
            Task {
                task_id: "t-1".into(),
                description: "已完成任务 1".into(),
                status: TaskStatus::Completed,
                dependencies: vec![],
            },
        ],
        thinking_mode: ThinkingMode::Standard,
        checkpoint_id: None,
        priority: 128,
    }
}

/// 错误面统一投影 — `Debug` 带变体名与内部载荷,`Display` 带文案,两者同时比对。
fn err_outcome(error: &WikiError) -> String {
    format!("Err(debug={error:?}; display={error})")
}

/// 结果投影 — `Ok` 比 `Debug`,`Err` 比「变体 + 文案」。
fn outcome<T: std::fmt::Debug>(result: Result<T, WikiError>) -> String {
    match result {
        Ok(value) => format!("Ok({value:?})"),
        Err(error) => err_outcome(&error),
    }
}

/// 锚点投影 — 剔除按调用时刻生成的 `anchor_id` 与时间戳。
fn anchor_projection(anchor: &IscmAnchor) -> String {
    format!(
        "layer={:?}, crate_name={}, entity_id={}, is_dangling={}",
        anchor.layer, anchor.crate_name, anchor.entity_id, anchor.is_dangling
    )
}

/// 矛盾检测结果投影 — 剔除 `EntryRelation.created_at`。
fn contradiction_outcome(result: Result<ContradictionResult, WikiError>) -> String {
    match result {
        Ok(value) => {
            let relations: Vec<String> = value
                .contradictions
                .iter()
                .map(|relation| {
                    format!(
                        "{}|{}|{}|{:?}|{}|{}",
                        relation.relation_id,
                        relation.source_id,
                        relation.target_id,
                        relation.kind,
                        relation.evidence,
                        relation.confidence
                    )
                })
                .collect();
            format!(
                "Ok(inserted={}, contradictions=[{}])",
                value.inserted,
                relations.join(";")
            )
        }
        Err(error) => err_outcome(&error),
    }
}

/// 等待总线上第一条 `WikiUpdated`(写线程在回执前已同步投递,正常立即命中)。
fn wait_wiki_updated(rx: &mut event_bus::EventReceiver) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if let Ok(Some(NexusEvent::WikiUpdated { .. })) =
            rx.try_recv_matching(|event| matches!(event, NexusEvent::WikiUpdated { .. }))
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[tokio::test]
async fn ports_are_object_safe_behind_arc_and_dyn_refs() {
    let dir = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&dir.path().join("object-safety.db")).unwrap();

    let write: Arc<dyn WikiWritePort> = Arc::new(store.clone());
    let lifecycle: Arc<dyn WikiLifecyclePort> = Arc::new(store.clone());
    assert_object_safe(write.as_ref(), lifecycle.as_ref());

    // Arc<dyn> 形态必须真的能跑通一次写面调用(证明 Send + Sync + 'static 齐备)
    write.insert(entry("e-arc")).await.unwrap();
    assert_eq!(lifecycle.index_state().epoch, 1);
}

#[tokio::test]
async fn insert_matches_inherent_method() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;

    assert_eq!(
        outcome(port.insert(entry("e-ok")).await),
        outcome(pair.inherent_store.insert(entry("e-ok")).await)
    );

    let bad_dim = WikiEntry::new("e-bad", "title", "content", vec![], vec![0.5; 3]);
    let via_port = outcome(port.insert(bad_dim.clone()).await);
    let via_inherent = outcome(pair.inherent_store.insert(bad_dim).await);
    assert_eq!(via_port, via_inherent);
    assert!(
        via_port.contains("InvalidEmbedding"),
        "维度不符必须落 InvalidEmbedding,实测 {via_port}"
    );
}

#[tokio::test]
async fn upsert_current_matches_inherent_method() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;
    let key = IdempotencyKey::new("k-1");

    let input = entry("e-up");
    assert_eq!(
        outcome(port.upsert_current(input.clone(), key.clone()).await),
        outcome(pair.inherent_store.upsert_current(input, key).await)
    );

    // 归档态条目:必须 TemporalStateRegression(类型 + entry_id 文案一致)
    let archived = archived_entry("e-up-archived");
    let via_port = outcome(
        port.upsert_current(archived.clone(), IdempotencyKey::new("k-2"))
            .await,
    );
    let via_inherent = outcome(
        pair.inherent_store
            .upsert_current(archived, IdempotencyKey::new("k-2"))
            .await,
    );
    assert_eq!(via_port, via_inherent);
    assert!(
        via_port.contains("TemporalStateRegression"),
        "归档态必须被拒,实测 {via_port}"
    );

    // 空幂等键:必须 InvalidInput
    let empty_key = IdempotencyKey::new("   ");
    let via_port = outcome(
        port.upsert_current(entry("e-up-empty"), empty_key.clone())
            .await,
    );
    let via_inherent = outcome(
        pair.inherent_store
            .upsert_current(entry("e-up-empty"), empty_key)
            .await,
    );
    assert_eq!(via_port, via_inherent);
    assert!(
        via_port.contains("InvalidInput"),
        "空幂等键必须被拒,实测 {via_port}"
    );
}

#[tokio::test]
async fn insert_batch_matches_inherent_method() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;

    let batch = vec![entry("b-0"), entry("b-1")];
    assert_eq!(
        outcome(port.insert_batch(batch.clone()).await),
        outcome(pair.inherent_store.insert_batch(batch).await)
    );

    // 空批:早退 Ok(())
    assert_eq!(
        outcome(port.insert_batch(Vec::new()).await),
        outcome(pair.inherent_store.insert_batch(Vec::new()).await)
    );

    // 批内含敏感条目:整批拒绝
    let dirty = vec![entry("b-ok"), sensitive_entry("b-secret")];
    let via_port = outcome(port.insert_batch(dirty.clone()).await);
    let via_inherent = outcome(pair.inherent_store.insert_batch(dirty).await);
    assert_eq!(via_port, via_inherent);
    assert!(
        via_port.contains("SensitiveContent"),
        "敏感载荷必须被拦,实测 {via_port}"
    );
}

#[tokio::test]
async fn insert_with_contradiction_check_matches_inherent_method() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;

    // 两侧预置同一旧条目,再写入同向量新条目 ⇒ 必检出矛盾关系
    pair.port_store.insert(entry("c-old")).await.unwrap();
    pair.inherent_store.insert(entry("c-old")).await.unwrap();

    let new_entry = entry("c-new");
    let via_port = contradiction_outcome(
        port.insert_with_contradiction_check(new_entry.clone())
            .await,
    );
    let via_inherent = contradiction_outcome(
        pair.inherent_store
            .insert_with_contradiction_check(new_entry)
            .await,
    );
    assert_eq!(via_port, via_inherent);
    assert!(
        via_port.contains("c-old"),
        "同向量旧条目必须进入矛盾关系,实测 {via_port}"
    );

    let bad_dim = WikiEntry::new("c-bad", "title", "content", vec![], vec![0.5; 3]);
    let via_port =
        contradiction_outcome(port.insert_with_contradiction_check(bad_dim.clone()).await);
    let via_inherent = contradiction_outcome(
        pair.inherent_store
            .insert_with_contradiction_check(bad_dim)
            .await,
    );
    assert_eq!(via_port, via_inherent);
}

#[tokio::test]
async fn delete_matches_inherent_method() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;

    pair.port_store.insert(entry("d-1")).await.unwrap();
    pair.inherent_store.insert(entry("d-1")).await.unwrap();

    assert_eq!(
        outcome(port.delete("d-1".to_string()).await),
        outcome(pair.inherent_store.delete("d-1".to_string()).await)
    );

    // 幂等删除:条目不存在仍 Ok(())
    assert_eq!(
        outcome(port.delete("d-missing".to_string()).await),
        outcome(pair.inherent_store.delete("d-missing".to_string()).await)
    );
}

#[tokio::test]
async fn archive_matches_inherent_method() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;

    pair.port_store.insert(entry("a-1")).await.unwrap();
    pair.inherent_store.insert(entry("a-1")).await.unwrap();

    let id = WikiEntryId::new("a-1");
    assert_eq!(
        outcome(port.archive(id.clone(), ArchiveReason::Explicit).await),
        outcome(
            pair.inherent_store
                .archive(id.clone(), ArchiveReason::Explicit)
                .await
        )
    );

    // 二次归档:changed=false 的回执必须一致
    assert_eq!(
        outcome(port.archive(id.clone(), ArchiveReason::Superseded).await),
        outcome(
            pair.inherent_store
                .archive(id, ArchiveReason::Superseded)
                .await
        )
    );

    // 不存在条目:EntryNotFound
    let missing = WikiEntryId::new("a-missing");
    let via_port = outcome(port.archive(missing.clone(), ArchiveReason::Expired).await);
    let via_inherent = outcome(
        pair.inherent_store
            .archive(missing, ArchiveReason::Expired)
            .await,
    );
    assert_eq!(via_port, via_inherent);
    assert!(
        via_port.contains("EntryNotFound"),
        "归档不存在条目必须 EntryNotFound,实测 {via_port}"
    );
}

#[tokio::test]
async fn anchor_methods_match_inherent_methods() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;

    let seeded = entry("anchor-entity");
    pair.port_store.insert(seeded.clone()).await.unwrap();
    pair.inherent_store.insert(seeded).await.unwrap();

    let port_anchor = port
        .create_anchor(
            Layer::L9_Quest,
            "repo-wiki".to_string(),
            "anchor-entity".to_string(),
        )
        .await
        .unwrap();
    let inherent_anchor = pair
        .inherent_store
        .create_anchor(
            Layer::L9_Quest,
            "repo-wiki".to_string(),
            "anchor-entity".to_string(),
        )
        .await
        .unwrap();
    assert_eq!(
        anchor_projection(&port_anchor),
        anchor_projection(&inherent_anchor)
    );

    // 解析:两 store 的 anchor_id 不同,但解析出的条目必须逐字一致
    assert_eq!(
        outcome(port.resolve_anchor(port_anchor.anchor_id).await),
        outcome(
            pair.inherent_store
                .resolve_anchor(inherent_anchor.anchor_id)
                .await
        )
    );

    // 标记悬空:Ok(())
    assert_eq!(
        outcome(port.mark_dangling(port_anchor.anchor_id).await),
        outcome(
            pair.inherent_store
                .mark_dangling(inherent_anchor.anchor_id)
                .await
        )
    );

    // 未知锚点:同一 UUID 两侧比对 ⇒ 错误文案(含 anchor_id)必须一致
    let unknown = Uuid::now_v7();
    let via_port = outcome(port.resolve_anchor(unknown).await);
    let via_inherent = outcome(pair.inherent_store.resolve_anchor(unknown).await);
    assert_eq!(via_port, via_inherent);
    assert!(
        via_port.contains("EntryNotFound"),
        "未知锚点必须 EntryNotFound,实测 {via_port}"
    );

    let via_port = outcome(port.mark_dangling(unknown).await);
    let via_inherent = outcome(pair.inherent_store.mark_dangling(unknown).await);
    assert_eq!(via_port, via_inherent);
}

#[tokio::test]
async fn ingest_quest_matches_inherent_method() {
    let pair = open_pair();
    let port: &dyn WikiWritePort = &pair.port_store;

    let input = quest("q-port");
    assert_eq!(
        outcome(port.ingest_quest(&input).await),
        outcome(pair.inherent_store.ingest_quest(&input).await)
    );

    // 空 quest_id:InvalidInput
    let invalid = quest("   ");
    let via_port = outcome(port.ingest_quest(&invalid).await);
    let via_inherent = outcome(pair.inherent_store.ingest_quest(&invalid).await);
    assert_eq!(via_port, via_inherent);
    assert!(
        via_port.contains("InvalidInput"),
        "空 quest_id 必须 InvalidInput,实测 {via_port}"
    );
}

#[tokio::test]
async fn lifecycle_refresh_metrics_matches_inherent_method() {
    let pair = open_pair();
    let port: &dyn WikiLifecyclePort = &pair.port_store;

    pair.port_store.insert(entry("m-1")).await.unwrap();
    pair.inherent_store.insert(entry("m-1")).await.unwrap();

    assert_eq!(
        outcome(port.refresh_metrics().await),
        outcome(pair.inherent_store.refresh_metrics().await)
    );
}

#[tokio::test]
async fn lifecycle_index_state_and_ensure_index_match_inherent_lazy_rebuild() {
    let pair = open_pair();
    let port: &dyn WikiLifecyclePort = &pair.port_store;
    let inherent_port: &dyn WikiLifecyclePort = &pair.inherent_store;

    let initial = IndexState {
        epoch: 0,
        built_epoch: None,
        built: false,
    };
    assert_eq!(port.index_state(), initial, "初始必须是从未构建");
    assert_eq!(inherent_port.index_state(), initial);

    pair.port_store.insert(entry("i-1")).await.unwrap();
    pair.inherent_store.insert(entry("i-1")).await.unwrap();

    // 端口面:显式 ensure_index
    let via_port = port.ensure_index().await.unwrap();
    // 固有面:生产检索入口(typed `search` 的 dense 通道)触发同一 `ensure_hnsw_index`
    // (该方法为 pub(crate),集成测试不可直连,故走检索入口触发同一重建路径)
    pair.inherent_store
        .search(
            KnowledgeQuery {
                text: "i-1".to_string(),
                limit: SearchLimit::new(1).unwrap(),
            },
            Some(QueryEmbedding {
                spec: EmbeddingSpec::new(512, "l5-port").unwrap(),
                values: vec![0.5; 512],
            }),
        )
        .await
        .unwrap();
    let via_inherent = inherent_port.index_state();

    assert_eq!(via_port, via_inherent);
    assert!(via_port.built, "ensure_index 后索引必须就位");
    assert_eq!(via_port.built_epoch, Some(via_port.epoch));
    assert_eq!(port.ensure_index().await.unwrap(), via_port, "幂等");
}

#[test]
fn lifecycle_config_and_fts_capability_match_inherent_methods() {
    let dir = tempfile::tempdir().unwrap();
    let store = WikiStore::open(&dir.path().join("lifecycle.db")).unwrap();
    let port: &dyn WikiLifecyclePort = &store;

    assert_eq!(port.config().db_path, store.config().db_path);
    assert_eq!(port.config().vector_dim, store.config().vector_dim);
    assert_eq!(port.fts_capability(), store.fts_capability());
}

#[tokio::test]
async fn lifecycle_with_event_bus_matches_consuming_inherent_method() {
    let dir = tempfile::tempdir().unwrap();
    let port_store = WikiStore::open(&dir.path().join("port-bus.db")).unwrap();
    let inherent_store = WikiStore::open(&dir.path().join("inherent-bus.db")).unwrap();

    let port_bus = EventBus::new();
    let mut port_rx = port_bus.subscribe();
    let write: &dyn WikiWritePort = &port_store;
    let lifecycle: &dyn WikiLifecyclePort = &port_store;
    lifecycle.with_event_bus(port_bus);

    let inherent_bus = EventBus::new();
    let mut inherent_rx = inherent_bus.subscribe();
    let inherent_store = inherent_store.with_event_bus(inherent_bus);

    write.insert(entry("e-bus")).await.unwrap();
    inherent_store.insert(entry("e-bus")).await.unwrap();

    assert!(
        wait_wiki_updated(&mut port_rx),
        "端口注入(&self)后写线程必须投递 WikiUpdated"
    );
    assert!(
        wait_wiki_updated(&mut inherent_rx),
        "消费版注入后写线程必须投递 WikiUpdated"
    );
}
