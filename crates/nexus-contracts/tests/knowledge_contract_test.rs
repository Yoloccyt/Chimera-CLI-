#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use nexus_contracts::knowledge::{
    EmbeddingSpec, IdempotencyKey, KnowledgeHit, KnowledgeQuery, KnowledgeSearchPort, SearchLimit,
    WikiEntry, WikiEntryId,
};

#[test]
fn wiki_entry_serde_shape_remains_compatible() {
    let entry = WikiEntry::new("entry-1", "标题", "内容", vec!["rust".into()], vec![0.5; 4]);
    let json = serde_json::to_value(&entry).expect("WikiEntry 应可序列化");

    assert_eq!(json["entry_id"], "entry-1");
    assert_eq!(json["title"], "标题");
    assert_eq!(json["content"], "内容");
    assert_eq!(json["tags"], serde_json::json!(["rust"]));
    assert_eq!(json["embedding"], serde_json::json!([0.5, 0.5, 0.5, 0.5]));
    assert!(json["temporal_meta"].is_null());

    let restored: WikiEntry = serde_json::from_value(json).expect("WikiEntry 应可反序列化");
    assert_eq!(entry, restored);
}

#[test]
fn idempotency_key_roundtrips_as_an_opaque_string() {
    let key = IdempotencyKey::new("write-123");
    let json = serde_json::to_string(&key).expect("幂等键应可序列化");
    assert_eq!(json, r#""write-123""#);
    assert_eq!(serde_json::from_str::<IdempotencyKey>(&json).unwrap(), key);
}

#[test]
fn search_limit_accepts_zero_and_max_but_rejects_larger_values() {
    assert_eq!(SearchLimit::new(0).expect("0 应表示空结果").get(), 0);
    assert_eq!(
        SearchLimit::new(SearchLimit::MAX)
            .expect("上限应被接受")
            .get(),
        SearchLimit::MAX
    );
    assert!(SearchLimit::new(SearchLimit::MAX + 1).is_err());
}

#[test]
fn embedding_spec_rejects_zero_dimension() {
    assert!(EmbeddingSpec::new(0, "test").is_err());
    let spec = EmbeddingSpec::new(384, "nmc").expect("非零维度应被接受");
    assert_eq!(spec.dim, 384);
    assert_eq!(spec.encoder.as_str(), "nmc");
}

#[test]
fn knowledge_query_and_hit_roundtrip_through_json() {
    let query = KnowledgeQuery {
        text: "async rust".into(),
        limit: SearchLimit::new(10).expect("合法 limit"),
    };
    let hit = KnowledgeHit {
        entry_id: WikiEntryId::new("entry-1"),
        rrf_score: 0.75,
        sparse_rank: Some(1),
        dense_rank: None,
    };

    let query_json = serde_json::to_string(&query).expect("query 应可序列化");
    let hit_json = serde_json::to_string(&hit).expect("hit 应可序列化");
    let restored_query: KnowledgeQuery =
        serde_json::from_str(&query_json).expect("query 应可反序列化");
    let restored_hit: KnowledgeHit = serde_json::from_str(&hit_json).expect("hit 应可反序列化");

    assert_eq!(query, restored_query);
    assert_eq!(hit, restored_hit);
    assert_eq!(hit.entry_id.as_str(), "entry-1");
}

#[test]
fn knowledge_search_port_is_object_safe() {
    fn assert_send_sync(_: Arc<dyn KnowledgeSearchPort>) {}

    let _ = assert_send_sync;
}
