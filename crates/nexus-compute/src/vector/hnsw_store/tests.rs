//! 通用 HNSW 实现的行为与并发不变量测试。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

#[derive(Debug, Clone, Copy)]
struct TestHnswConfig {
    max_nb_connection: usize,
    max_elements: usize,
    max_layer: usize,
    ef_construction: usize,
    ef_search: Option<usize>,
}

impl Default for TestHnswConfig {
    fn default() -> Self {
        Self {
            max_nb_connection: DEFAULT_MAX_NB_CONNECTION,
            max_elements: DEFAULT_MAX_ELEMENTS,
            max_layer: DEFAULT_MAX_LAYER,
            ef_construction: DEFAULT_EF_CONSTRUCTION,
            ef_search: None,
        }
    }
}

impl TestHnswConfig {
    fn new(
        max_nb_connection: usize,
        max_elements: usize,
        max_layer: usize,
        ef_construction: usize,
        ef_search: usize,
    ) -> Self {
        Self {
            max_nb_connection,
            max_elements,
            max_layer,
            ef_construction,
            ef_search: Some(ef_search),
        }
    }
}

impl HnswConfigSource for TestHnswConfig {
    fn max_nb_connection(&self) -> usize {
        self.max_nb_connection
    }

    fn max_elements(&self) -> usize {
        self.max_elements
    }

    fn max_layer(&self) -> usize {
        self.max_layer
    }

    fn ef_construction(&self) -> usize {
        self.ef_construction
    }

    fn ef_search(&self) -> Option<usize> {
        self.ef_search
    }
}

fn make_store() -> HnswStore {
    HnswStore::with_params(4, 16, 100, 6, 50, 100)
}

fn unit_vec(components: &[f32]) -> Vec<f32> {
    let norm: f32 = components.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        return vec![0.0; components.len()];
    }
    components.iter().map(|x| x / norm).collect()
}

fn effective_ef_search(store: &HnswStore) -> usize {
    store
        .ef_search
        .unwrap_or_else(|| adaptive_ef_search(store.state.read().unwrap().entries.len()))
}

#[test]
fn test_with_dim_creates_empty_store() {
    let store = HnswStore::with_dim(512);
    let stats = store.stats().unwrap();
    assert!(stats.is_empty());
    assert_eq!(stats.dimension, 512);
    assert_eq!(stats.backend, VectorBackend::Hnsw);
}

#[test]
fn test_with_params_custom_values() {
    let store = HnswStore::with_params(128, 32, 5000, 10, 150, 30);
    assert_eq!(store.dim, 128);
    assert_eq!(store.ef_search, Some(30));
}

#[test]
fn test_default_returns_512_dim_store() {
    let store = HnswStore::default();
    let stats = store.stats().unwrap();
    assert_eq!(stats.dimension, 512);
    assert!(stats.is_empty());
}

#[test]
fn test_upsert_single_entry() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 1);
}

#[test]
fn test_upsert_multiple_entries() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    store.upsert("c", &[0.0, 0.0, 1.0, 0.0], ()).unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 3);
}

#[test]
fn test_upsert_dimension_mismatch() {
    let result = make_store().upsert("a", &[1.0, 0.0, 0.0], ());
    assert!(matches!(
        result,
        Err(VectorError::DimensionMismatch {
            expected: 4,
            actual: 3
        })
    ));
}

#[test]
fn test_upsert_overwrites_existing() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("a", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 1);
    let results = store.top_k(&[0.0, 1.0, 0.0, 0.0], 1, "").unwrap();
    assert_eq!(results[0].id, "a");
    assert!((results[0].score - 1.0).abs() < 1e-5);
}

#[test]
fn test_top_k_empty_store() {
    assert!(make_store()
        .top_k(&[1.0, 0.0, 0.0, 0.0], 5, "")
        .unwrap()
        .is_empty());
}

#[test]
fn test_top_k_returns_sorted_by_score_desc() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.95, 0.05, 0.0, 0.0], ()).unwrap();
    store.upsert("c", &[0.9, 0.1, 0.0, 0.0], ()).unwrap();
    store.upsert("d", &[0.85, 0.15, 0.0, 0.0], ()).unwrap();
    store.upsert("e", &[0.0, 0.0, 0.0, 1.0], ()).unwrap();
    let results = store.top_k(&[1.0, 0.0, 0.0, 0.0], 3, "").unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].id, "a");
    assert!((results[0].score - 1.0).abs() < 1e-4);
    assert!(results
        .windows(2)
        .all(|pair| pair[0].score >= pair[1].score));
}

#[test]
fn test_top_k_k_larger_than_size() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    assert_eq!(store.top_k(&[1.0, 0.0, 0.0, 0.0], 10, "").unwrap().len(), 1);
}

#[test]
fn test_top_k_k_zero_returns_empty() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    assert!(store
        .top_k(&[1.0, 0.0, 0.0, 0.0], 0, "")
        .unwrap()
        .is_empty());
}

#[test]
fn test_top_k_query_dimension_mismatch() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    assert!(matches!(
        store.top_k(&[1.0, 0.0, 0.0], 1, ""),
        Err(VectorError::DimensionMismatch { .. })
    ));
}

#[test]
fn test_top_k_identical_vector_high_score() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    let results = store.top_k(&[1.0, 0.0, 0.0, 0.0], 1, "").unwrap();
    assert_eq!(results[0].id, "a");
    assert!((results[0].score - 1.0).abs() < 1e-4);
}

#[test]
fn test_top_k_namespace_param_accepted() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    assert!(store.top_k(&[1.0, 0.0, 0.0, 0.0], 1, "agent-ns").is_ok());
    assert!(store.top_k(&[1.0, 0.0, 0.0, 0.0], 1, "").is_ok());
}

#[test]
fn test_top_k_score_in_valid_range() {
    let store = make_store();
    store
        .upsert("a", &unit_vec(&[1.0, 0.0, 0.0, 0.0]), ())
        .unwrap();
    store
        .upsert("b", &unit_vec(&[0.0, 1.0, 0.0, 0.0]), ())
        .unwrap();
    let query = unit_vec(&[1.0, 1.0, 0.0, 0.0]);
    for hit in store.top_k(&query, 2, "").unwrap() {
        assert!((0.0..=1.0).contains(&hit.score));
    }
}

#[test]
fn test_remove_idempotent() {
    assert!(make_store().remove("nonexistent").is_ok());
}

#[test]
fn test_remove_deletes_entry() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.remove("a").unwrap();
    assert!(store.stats().unwrap().is_empty());
}

#[test]
fn test_remove_excludes_from_search() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.9, 0.1, 0.0, 0.0], ()).unwrap();
    store.upsert("c", &[0.8, 0.2, 0.0, 0.0], ()).unwrap();
    store.upsert("d", &[0.7, 0.3, 0.0, 0.0], ()).unwrap();
    store.remove("a").unwrap();
    let results = store.top_k(&[1.0, 0.0, 0.0, 0.0], 10, "").unwrap();
    assert!(!results.iter().any(|hit| hit.id == "a"));
    assert!(!results.is_empty());
}

#[test]
fn test_remove_and_reinsert() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.remove("a").unwrap();
    store.upsert("a", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 1);
    assert_eq!(
        store.top_k(&[0.0, 1.0, 0.0, 0.0], 1, "").unwrap()[0].id,
        "a"
    );
}

#[test]
fn test_insert_batch_inserts_all() {
    let store = make_store();
    store
        .insert_batch(vec![
            ("a".into(), vec![1.0, 0.0, 0.0, 0.0], ()),
            ("b".into(), vec![0.0, 1.0, 0.0, 0.0], ()),
            ("c".into(), vec![0.0, 0.0, 1.0, 0.0], ()),
        ])
        .unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 3);
}

#[test]
fn test_insert_batch_empty_is_ok() {
    assert!(make_store().insert_batch(Vec::new()).is_ok());
}

#[test]
fn test_insert_batch_dimension_mismatch_is_atomic() {
    let store = make_store();
    store.upsert("seed", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    let generation = store.state.read().unwrap().generation;
    let err = store
        .insert_batch(vec![
            ("valid".into(), vec![1.0, 0.0, 0.0, 0.0], ()),
            ("invalid".into(), vec![1.0, 0.0], ()),
        ])
        .unwrap_err();
    assert!(matches!(
        err,
        VectorError::BatchDimensionMismatch {
            ref entry_id,
            expected: 4,
            actual: 2
        } if entry_id == "invalid"
    ));
    assert_eq!(store.stats().unwrap().entry_count, 1);
    assert_eq!(store.state.read().unwrap().generation, generation);
    assert!(!store
        .top_k(&[1.0, 0.0, 0.0, 0.0], 10, "")
        .unwrap()
        .iter()
        .any(|hit| hit.id == "valid"));
}

#[test]
fn a4_non_finite_inputs_leave_hnsw_generation_unchanged() {
    let store = make_store();
    store.upsert("seed", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    let generation = store.state.read().unwrap().generation;

    for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(store.upsert("bad", &[1.0, value, 0.0, 0.0], ()).is_err());
        assert!(store.top_k(&[1.0, value, 0.0, 0.0], 1, "").is_err());
        assert!(store
            .insert_batch(vec![
                ("batch-good".into(), vec![0.0, 1.0, 0.0, 0.0], ()),
                ("batch-bad".into(), vec![1.0, value, 0.0, 0.0], ()),
            ])
            .is_err());
        assert_eq!(store.state.read().unwrap().generation, generation);
    }

    let hits = store.top_k(&[1.0, 0.0, 0.0, 0.0], 10, "").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "seed");
}

#[test]
fn test_insert_batch_upsert_existing() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store
        .insert_batch(vec![
            ("a".into(), vec![0.0, 1.0, 0.0, 0.0], ()),
            ("b".into(), vec![0.0, 0.0, 1.0, 0.0], ()),
        ])
        .unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 2);
    assert_eq!(
        store.top_k(&[0.0, 1.0, 0.0, 0.0], 1, "").unwrap()[0].id,
        "a"
    );
}

#[test]
fn test_compact_empty_store() {
    let store = make_store();
    store.compact().unwrap();
    assert!(store.stats().unwrap().is_empty());
}

#[test]
fn test_compact_preserves_entries() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    store.compact().unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 2);
    assert_eq!(
        store.top_k(&[1.0, 0.0, 0.0, 0.0], 1, "").unwrap()[0].id,
        "a"
    );
}

#[test]
fn test_compact_clears_tombstones() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    store.remove("a").unwrap();
    store.compact().unwrap();
    let results = store.top_k(&[1.0, 0.0, 0.0, 0.0], 10, "").unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].id, "b");
    assert!(store.state.read().unwrap().tombstones.is_empty());
}

#[test]
fn test_stats_correct_count() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    let stats = store.stats().unwrap();
    assert_eq!(stats.entry_count, 2);
    assert_eq!(stats.dimension, 4);
    assert_eq!(stats.backend, VectorBackend::Hnsw);
    assert_eq!(stats.memory_bytes, 32);
}

#[test]
fn test_stats_empty_store() {
    let stats = make_store().stats().unwrap();
    assert!(stats.is_empty());
    assert_eq!(stats.memory_bytes, 0);
}

#[test]
fn test_stats_after_remove() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    store.remove("a").unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 1);
}

#[test]
fn test_backend_returns_hnsw() {
    assert_eq!(make_store().backend(), VectorBackend::Hnsw);
}

#[test]
fn test_full_lifecycle_upsert_search_remove_compact() {
    let store = make_store();
    store
        .insert_batch(vec![
            ("a".into(), vec![1.0, 0.0, 0.0, 0.0], ()),
            ("b".into(), vec![0.0, 1.0, 0.0, 0.0], ()),
            ("c".into(), vec![0.0, 0.0, 1.0, 0.0], ()),
        ])
        .unwrap();
    assert_eq!(
        store.top_k(&[1.0, 0.0, 0.0, 0.0], 2, "").unwrap()[0].id,
        "a"
    );
    store.remove("b").unwrap();
    store.compact().unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 2);
    assert!(store
        .top_k(&[0.0, 1.0, 0.0, 0.0], 10, "")
        .unwrap()
        .iter()
        .all(|hit| hit.id != "b"));
}

#[test]
fn test_repeated_upsert_no_duplicate_in_search() {
    let store = make_store();
    let versions: [[f32; 4]; 5] = [
        [1.0, 0.1, 0.0, 0.0],
        [0.0, 1.0, 0.1, 0.0],
        [0.1, 0.0, 1.0, 0.0],
        [0.0, 0.1, 0.0, 1.0],
        [0.2, 0.3, 0.4, 0.5],
    ];
    let last = unit_vec(&versions[4]);
    for version in &versions {
        store.upsert("a", &unit_vec(version), ()).unwrap();
    }
    let results = store.top_k(&last, 10, "").unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].id, "a");
}

#[test]
fn test_distance_to_score_conversion() {
    assert_eq!(HnswStore::distance_to_score(0.0), 1.0);
    assert_eq!(HnswStore::distance_to_score(1.0), 0.0);
    assert_eq!(HnswStore::distance_to_score(2.0), 0.0);
    assert_eq!(HnswStore::distance_to_score(-0.5), 1.0);
}

#[test]
fn test_medium_scale_100_entries() {
    let store = HnswStore::with_params(100, 8, 200, 6, 50, 30);
    for i in 0..100u32 {
        let mut vector = vec![0.0f32; 100];
        vector[i as usize] = 1.0;
        store.upsert(&format!("entry-{i}"), &vector, ()).unwrap();
    }
    let mut query = vec![0.0f32; 100];
    query[0] = 1.0;
    let results = store.top_k(&query, 5, "").unwrap();
    assert_eq!(results.len(), 5);
    assert_eq!(results[0].id, "entry-0");
}

#[test]
fn a7_concurrent_same_id_upsert_is_one_atomic_mapping() {
    let store = std::sync::Arc::new(make_store());
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|worker| {
            let store = std::sync::Arc::clone(&store);
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                for i in 0..100 {
                    let mut vector = vec![0.0; 4];
                    vector[(worker + i) % 4] = 1.0;
                    store.upsert("same", &vector, ()).unwrap();
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap();
    }
    assert_eq!(store.stats().unwrap().entry_count, 1);
    let state = store.state.read().unwrap();
    assert_eq!(state.id_to_dataid.len(), 1);
    assert_eq!(state.entries.len(), 1);
    assert_eq!(state.tombstones.len(), 799);
}

#[test]
fn a7_compact_write_race_does_not_drop_new_entries() {
    let store = std::sync::Arc::new(make_store());
    for i in 0..20 {
        let mut vector = vec![0.0; 4];
        vector[i % 4] = 1.0;
        store.upsert(&format!("seed-{i}"), &vector, ()).unwrap();
    }
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
    let threads: Vec<_> = (0..4)
        .map(|worker| {
            let store = std::sync::Arc::clone(&store);
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                for i in 0..100 {
                    let mut vector = vec![0.0; 4];
                    vector[(worker + i) % 4] = 1.0;
                    store
                        .upsert(&format!("new-{worker}-{i}"), &vector, ())
                        .unwrap();
                }
            })
        })
        .collect();
    barrier.wait();
    for _ in 0..20 {
        match store.compact() {
            Ok(()) | Err(VectorError::StaleSnapshot { .. }) => {}
            Err(error) => panic!("compact failed unexpectedly: {error}"),
        }
    }
    for thread in threads {
        thread.join().unwrap();
    }
    store.compact().unwrap();
    assert_eq!(store.stats().unwrap().entry_count, 420);
    let state = store.state.read().unwrap();
    assert_eq!(state.id_to_dataid.len(), 420);
    assert_eq!(state.entries.len(), 420);
    assert!(state.tombstones.is_empty());
}

#[test]
fn test_with_config_uses_custom_params() {
    let config = TestHnswConfig::new(32, 50_000, 20, 300, 100);
    let store = HnswStore::with_config(512, &config);
    assert_eq!(store.dim, 512);
    assert_eq!(store.ef_search, Some(100));
    assert_eq!(store.build_params.max_nb_connection, 32);
    assert_eq!(store.build_params.max_elements, 50_000);
    assert_eq!(store.build_params.max_layer, 20);
    assert_eq!(store.build_params.ef_construction, 300);
}

#[test]
fn test_with_config_default_params() {
    let store = HnswStore::with_config(512, &TestHnswConfig::default());
    assert_eq!(store.ef_search, None);
    assert_eq!(effective_ef_search(&store), DEFAULT_EF_SEARCH);
    assert_eq!(
        store.build_params.max_nb_connection,
        DEFAULT_MAX_NB_CONNECTION
    );
    assert_eq!(store.build_params.ef_construction, DEFAULT_EF_CONSTRUCTION);
}

#[test]
fn test_compact_preserves_custom_params() {
    let config = TestHnswConfig::new(32, 100, 10, 150, 80);
    let store = HnswStore::with_config(4, &config);
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    store.remove("a").unwrap();
    store.compact().unwrap();
    assert_eq!(
        store.top_k(&[0.0, 1.0, 0.0, 0.0], 1, "").unwrap()[0].id,
        "b"
    );
    assert_eq!(store.build_params.max_nb_connection, 32);
    assert_eq!(store.build_params.ef_construction, 150);
}

#[test]
fn test_with_config_functional_search() {
    let config = TestHnswConfig::new(16, 100, 6, 50, 100);
    let store = HnswStore::with_config(4, &config);
    for (id, vector) in [
        ("a", [1.0, 0.0, 0.0, 0.0]),
        ("b", [0.0, 1.0, 0.0, 0.0]),
        ("c", [0.0, 0.0, 1.0, 0.0]),
        ("d", [0.0, 0.0, 0.0, 1.0]),
        ("e", [0.9, 0.1, 0.0, 0.0]),
        ("f", [0.1, 0.9, 0.0, 0.0]),
        ("g", [0.0, 0.1, 0.9, 0.0]),
        ("h", [0.0, 0.0, 0.1, 0.9]),
        ("i", [0.5, 0.5, 0.0, 0.0]),
        ("j", [0.0, 0.0, 0.5, 0.5]),
    ] {
        store.upsert(id, &vector, ()).unwrap();
    }
    let results = store.top_k(&[1.0, 0.0, 0.0, 0.0], 2, "").unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].id, "a");
}

#[test]
fn test_adaptive_ef_search_thresholds() {
    assert_eq!(adaptive_ef_search(0), 50);
    assert_eq!(adaptive_ef_search(9999), 50);
    assert_eq!(adaptive_ef_search(10_000), 100);
    assert_eq!(adaptive_ef_search(99_999), 100);
    assert_eq!(adaptive_ef_search(100_000), 200);
    assert_eq!(adaptive_ef_search(1_000_000), 200);
}

#[test]
fn test_explicit_ef_search_does_not_use_adaptive() {
    let store = HnswStore::with_config(4, &TestHnswConfig::new(16, 100, 6, 50, 150));
    assert_eq!(store.ef_search, Some(150));
    assert_eq!(effective_ef_search(&store), 150);
}

#[test]
fn test_adaptive_ef_search_tracks_index_growth() {
    let store = HnswStore::with_dim(4);
    assert_eq!(effective_ef_search(&store), 50);
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.0, 1.0, 0.0, 0.0], ()).unwrap();
    assert_eq!(effective_ef_search(&store), 50);
    store.remove("a").unwrap();
    assert_eq!(effective_ef_search(&store), 50);
}

#[test]
fn test_with_dim_uses_adaptive_mode() {
    let store = HnswStore::with_dim(512);
    assert_eq!(store.ef_search, None);
    assert_eq!(effective_ef_search(&store), DEFAULT_EF_SEARCH);
}

#[test]
fn test_with_params_uses_explicit_mode() {
    let store = HnswStore::with_params(4, 16, 100, 6, 50, 80);
    assert_eq!(store.ef_search, Some(80));
    assert_eq!(effective_ef_search(&store), 80);
}

#[tokio::test]
async fn test_top_k_blocking_matches_sync_search() {
    let store = make_store();
    store.upsert("a", &[1.0, 0.0, 0.0, 0.0], ()).unwrap();
    store.upsert("b", &[0.9, 0.1, 0.0, 0.0], ()).unwrap();
    let query = vec![1.0, 0.0, 0.0, 0.0];
    assert_eq!(
        store.top_k(&query, 2, "").unwrap(),
        store.top_k_blocking(query, 2).await.unwrap()
    );
}
