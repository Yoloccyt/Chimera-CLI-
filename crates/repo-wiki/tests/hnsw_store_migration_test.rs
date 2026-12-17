//! A2 回归：repo-wiki 的两个公开路径重导出同一通用实现，并映射错误边界。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use nexus_compute::HnswStore as ComputeHnswStore;
use nexus_contracts::{VectorStore, VectorStoreExt};
use repo_wiki::types::HnswConfig;
use repo_wiki::{HnswStore, WikiError};

#[test]
fn a2_repo_paths_are_the_same_nexus_compute_type() {
    let store: ComputeHnswStore = HnswStore::with_dim(3);
    let module_path: &repo_wiki::vector::hnsw_store::HnswStore = &store;
    assert_eq!(module_path.backend(), nexus_contracts::VectorBackend::Hnsw);
}

#[test]
fn a2_repo_config_constructor_remains_source_compatible() {
    let config = HnswConfig::new(16, 100, 6, 50, 100);
    let store = HnswStore::with_config(3, &config);
    store.upsert("a", &[1.0, 0.0, 0.0], ()).unwrap();
    assert_eq!(store.top_k(&[1.0, 0.0, 0.0], 1, "").unwrap()[0].id, "a");
}

#[tokio::test]
async fn a2_vector_errors_map_to_existing_wiki_error_variants() {
    let store = HnswStore::with_dim(3);
    let err: WikiError = store.upsert("bad", &[1.0, 0.0], ()).unwrap_err().into();
    assert!(matches!(err, WikiError::VectorIndexError(_)));
    assert!(err.to_string().contains("dimension mismatch"));

    let err: WikiError = store
        .top_k_blocking(vec![1.0, 0.0], 1)
        .await
        .unwrap_err()
        .into();
    assert!(matches!(err, WikiError::VectorIndexError(_)));
}

#[tokio::test]
async fn a2_repo_reexport_preserves_sync_and_async_search_behavior() {
    let store = HnswStore::with_params(3, 16, 100, 6, 50, 100);
    store
        .insert_batch(vec![
            ("a".into(), vec![1.0, 0.0, 0.0], ()),
            ("b".into(), vec![0.9, 0.1, 0.0], ()),
        ])
        .unwrap();
    store.remove("b").unwrap();

    let sync_hits = store.top_k(&[1.0, 0.0, 0.0], 5, "").unwrap();
    let async_hits: Vec<nexus_contracts::VectorHit> =
        store.top_k_blocking(vec![1.0, 0.0, 0.0], 5).await.unwrap();
    assert_eq!(sync_hits, async_hits);
    assert_eq!(sync_hits.len(), 1);
    assert_eq!(sync_hits[0].id, "a");
}
