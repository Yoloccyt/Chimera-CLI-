//! A5 typed API 与 L0 端口适配契约。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use nexus_contracts::knowledge::{
    EmbeddingError, EmbeddingSpec, IdempotencyKey, KnowledgeError, KnowledgeQuery,
    KnowledgeSearchPort, QueryEmbedding, SearchLimit, TextEmbeddingPort, WikiEntryId,
};
use nexus_contracts::{TemporalMeta, TransitionType};
use repo_wiki::{
    ArchiveReason, WikiConfig, WikiEntry, WikiError, WikiGenerator, WikiStore, WikiTextEmbedder,
};

fn entry(id: &str) -> WikiEntry {
    WikiEntry::new(
        id,
        format!("title-{id}"),
        format!("typed-needle-{id}"),
        vec!["typed".into()],
        vec![0.25; 4],
    )
}

fn open_store(path: &std::path::Path) -> WikiStore {
    WikiStore::open_with_config(
        WikiConfig::with_path(path.to_path_buf())
            .vector_dim(4)
            .fts_enabled(true),
    )
    .unwrap()
}

fn query(text: &str, limit: usize) -> KnowledgeQuery {
    KnowledgeQuery {
        text: text.to_string(),
        limit: SearchLimit::new(limit).unwrap(),
    }
}

#[tokio::test]
async fn a5_typed_search_get_many_upsert_and_archive_are_current_only() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("typed.db"));
    let first = entry("first");
    let key = IdempotencyKey::new("typed-first-v1");
    let created = store
        .upsert_current(first.clone(), key.clone())
        .await
        .unwrap();
    assert!(created.created && created.changed && !created.replayed);
    let replayed = store
        .upsert_current(first.clone(), key.clone())
        .await
        .unwrap();
    assert!(replayed.created && replayed.changed && replayed.replayed);
    let unchanged = store
        .upsert_current(first, IdempotencyKey::new("typed-first-v2"))
        .await
        .unwrap();
    assert!(!unchanged.created && !unchanged.changed && !unchanged.replayed);

    let hits = store.search(query("typed-needle", 10), None).await.unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].entry_id.as_str(), "first");
    assert_eq!(hits[0].sparse_rank, Some(1));

    let ids = vec![
        WikiEntryId::new("first"),
        WikiEntryId::new("missing"),
        WikiEntryId::new("first"),
    ];
    let entries = store.get_many(ids).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].entry_id, "first");
    assert_eq!(entries[1].entry_id, "first");

    let historical = entry("first").with_temporal_meta(TemporalMeta {
        valid_from: 1,
        valid_until: Some(2),
        transition_type: TransitionType::Historical,
        confidence: 0.5,
    });
    assert!(matches!(
        store
            .upsert_current(historical, IdempotencyKey::new("typed-historical"))
            .await,
        Err(WikiError::TemporalStateRegression { .. })
    ));

    let receipt = store
        .archive(WikiEntryId::new("first"), ArchiveReason::Explicit)
        .await
        .unwrap();
    assert!(receipt.changed);
    assert!(store
        .search(query("typed-needle", 10), None)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a5_idempotency_key_conflict_and_empty_key_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("idempotency.db"));
    let key = IdempotencyKey::new("same-key");
    let original = entry("first");
    store
        .upsert_current(original.clone(), key.clone())
        .await
        .unwrap();
    let mut changed = original.clone();
    changed.content = "different request".into();
    assert!(matches!(
        store.upsert_current(changed, key).await,
        Err(WikiError::IdempotencyConflict(_))
    ));
    assert!(matches!(
        store
            .upsert_current(entry("empty"), IdempotencyKey::new(" "))
            .await,
        Err(WikiError::InvalidInput(_))
    ));
    assert_eq!(store.get("first".into()).await.unwrap().unwrap(), original);

    drop(store);
    let reopened = open_store(&tmp.path().join("idempotency.db"));
    let replayed = reopened
        .upsert_current(original, IdempotencyKey::new("same-key"))
        .await
        .unwrap();
    assert!(replayed.replayed, "重启后幂等回执仍可命中");
}

#[tokio::test]
async fn a5_typed_search_handles_empty_limits_and_rejects_non_finite_embeddings() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("bounds.db"));
    store.insert(entry("first")).await.unwrap();

    assert!(store.search(query("", 10), None).await.unwrap().is_empty());
    assert!(store
        .search(query("typed-needle", 0), None)
        .await
        .unwrap()
        .is_empty());
    assert!(matches!(
        store.search(query(&"x".repeat(1025), 10), None).await,
        Err(WikiError::SearchInputTooLong { .. })
    ));

    let bad = QueryEmbedding {
        spec: EmbeddingSpec::new(4, "test").unwrap(),
        values: vec![0.25, f32::NAN, 0.25, 0.25],
    };
    assert!(matches!(
        store.search(query("typed-needle", 10), Some(bad)).await,
        Err(WikiError::InvalidEmbedding { .. })
    ));
}

#[tokio::test]
async fn a5_wiki_store_implements_knowledge_search_port() {
    let tmp = tempfile::tempdir().unwrap();
    let store = open_store(&tmp.path().join("port.db"));
    store.insert(entry("first")).await.unwrap();
    let port: Arc<dyn KnowledgeSearchPort> = Arc::new(store.clone());

    let hits = port.search(query("typed-needle", 10), None).await.unwrap();
    assert_eq!(hits.len(), 1);
    let entries = port.get_many(&[hits[0].entry_id.clone()]).await.unwrap();
    assert_eq!(entries[0].entry_id, "first");
    assert_eq!(port.count().await.unwrap(), 1);

    let bad = QueryEmbedding {
        spec: EmbeddingSpec::new(4, "test").unwrap(),
        values: vec![0.25, f32::INFINITY, 0.25, 0.25],
    };
    assert!(matches!(
        port.search(query("typed-needle", 10), Some(bad)).await,
        Err(KnowledgeError::InvalidEmbedding { .. })
    ));
}

#[tokio::test]
async fn a5_wiki_text_embedder_implements_port_with_finite_dimension_contract() {
    let embedder = WikiTextEmbedder::new(4);
    let port: Arc<dyn TextEmbeddingPort> = Arc::new(embedder);
    let embedded = port.embed("typed embedding").await.unwrap();
    assert_eq!(embedded.spec.dim, 4);
    assert_eq!(embedded.values.len(), 4);
    assert!(embedded.values.iter().all(|value| value.is_finite()));

    let error: EmbeddingError = EmbeddingError::Failed("probe".into());
    assert!(error.to_string().contains("probe"));
}

#[tokio::test]
async fn a5_wiki_text_embedder_rejects_zero_dimension_contracts() {
    let placeholder = WikiTextEmbedder::new(0);
    assert!(matches!(
        placeholder.embed("zero").await,
        Err(EmbeddingError::Failed(_))
    ));

    let generator = Arc::new(WikiGenerator::new().with_vector_dim(0));
    let configured = WikiTextEmbedder::with_generator(generator, 0, "zero-dim");
    assert!(matches!(
        configured.embed("zero").await,
        Err(EmbeddingError::Failed(_))
    ));
}
