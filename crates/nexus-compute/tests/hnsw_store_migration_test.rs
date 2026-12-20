//! A2 回归：通用 HNSW 实现位于 nexus-compute，且不再依赖 repo-wiki 错误类型。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use nexus_compute::{HnswStore, VectorError};
use nexus_contracts::{util::cosine_similarity_slices, VectorBackend, VectorStore, VectorStoreExt};

fn assert_error_type<E: std::error::Error>() {}

#[test]
fn a2_root_and_vector_paths_export_one_generic_store() {
    let from_root: nexus_compute::vector::hnsw_store::HnswStore = HnswStore::with_dim(3);
    assert_eq!(from_root.backend(), VectorBackend::Hnsw);
    assert_error_type::<<HnswStore as VectorStore>::Error>();
}

#[test]
fn a2_generic_store_preserves_lifecycle_and_stats() {
    let store = HnswStore::with_params(3, 16, 100, 6, 50, 100);
    store
        .insert_batch(vec![
            ("a".into(), vec![1.0, 0.0, 0.0], ()),
            ("b".into(), vec![0.9, 0.1, 0.0], ()),
        ])
        .unwrap();
    store.upsert("a", &[0.0, 1.0, 0.0], ()).unwrap();
    store.remove("b").unwrap();

    let hits = store.top_k(&[0.0, 1.0, 0.0], 5, "ignored").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "a");
    assert!((hits[0].score - 1.0).abs() < 1e-5);
    assert_eq!(store.stats().unwrap().entry_count, 1);
    assert_eq!(store.stats().unwrap().memory_bytes, 12);

    store.compact().unwrap();
    assert_eq!(store.top_k(&[0.0, 1.0, 0.0], 1, "").unwrap()[0].id, "a");
}

#[test]
fn a2_generic_store_returns_structured_vector_errors() {
    let store = HnswStore::with_dim(3);
    let err = store.upsert("bad", &[1.0, 0.0], ()).unwrap_err();
    assert!(matches!(
        err,
        VectorError::DimensionMismatch {
            expected: 3,
            actual: 2
        }
    ));
    assert!(err.to_string().contains("dimension mismatch"));

    let err = store
        .insert_batch(vec![("bad".into(), vec![1.0; 4], ())])
        .unwrap_err();
    assert!(matches!(
        err,
        VectorError::BatchDimensionMismatch {
            ref entry_id,
            expected: 3,
            actual: 4
        } if entry_id == "bad"
    ));
}

#[tokio::test]
async fn a2_blocking_search_uses_generic_error_and_preserves_results() {
    let store = HnswStore::with_params(3, 16, 100, 6, 50, 100);
    store.upsert("a", &[1.0, 0.0, 0.0], ()).unwrap();
    let hits = store.top_k_blocking(vec![1.0, 0.0, 0.0], 1).await.unwrap();
    assert_eq!(hits[0].id, "a");

    let err = store.top_k_blocking(vec![1.0, 0.0], 1).await.unwrap_err();
    assert!(matches!(err, VectorError::DimensionMismatch { .. }));
}

#[test]
fn a2_small_index_top_k_matches_brute_force_cosine() {
    let store = HnswStore::with_params(4, 16, 100, 6, 50, 100);
    let vectors: Vec<(String, Vec<f32>)> = (0..40)
        .map(|index| {
            let value = index as f32;
            let vector = vec![
                1.0 + value * 0.01,
                0.5 + (index * 7 % 13) as f32 * 0.03,
                0.25 + (index * 11 % 17) as f32 * 0.02,
                0.75 + (index * 5 % 19) as f32 * 0.04,
            ];
            (format!("v{index}"), vector)
        })
        .collect();
    for (id, vector) in &vectors {
        store.upsert(id, vector, ()).unwrap();
    }

    let query = [0.8, 1.2, 0.4, 0.9];
    let mut expected: Vec<(String, f32)> = vectors
        .iter()
        .map(|(id, vector)| (id.clone(), cosine_similarity_slices(&query, vector)))
        .collect();
    expected.sort_by(|left, right| right.1.total_cmp(&left.1));
    expected.truncate(10);

    let actual = store.top_k(&query, 10, "").unwrap();
    assert_eq!(actual.len(), expected.len());
    for (hit, (id, score)) in actual.iter().zip(expected) {
        assert_eq!(
            hit.id, id,
            "小索引必须走精确余弦扫描，不得由随机层数改变 Top-K"
        );
        assert!((hit.score - score).abs() < 1e-6, "score mismatch for {id}");
    }
}
