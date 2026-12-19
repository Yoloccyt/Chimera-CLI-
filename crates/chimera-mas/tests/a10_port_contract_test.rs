//! A10 知识端口与反向依赖契约。
//!
//! 证明 MAS 的知识检索只消费 L0 端口，且 formal/R2 生产消费已归 L4。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chimera_mas::knowledge::{
    KnowledgeChain, KnowledgeRisk, WikiRetriever, DEFAULT_WIKI_RISK_THRESHOLD,
};
use chimera_mas::MasError;
use nexus_contracts::knowledge::{
    EmbeddingError, EmbeddingSpec, KnowledgeError, KnowledgeHit, KnowledgeQuery,
    KnowledgeSearchPort, QueryEmbedding, SearchLimit, TextEmbeddingPort, WikiEntry, WikiEntryId,
};

fn manifest_section<'a>(manifest: &'a str, section: &str) -> &'a str {
    let start = manifest
        .find(&format!("[{section}]"))
        .unwrap_or_else(|| panic!("missing manifest section {section}"));
    let rest = &manifest[start..];
    let end = rest[1..]
        .find("\n[")
        .map_or(rest.len(), |offset| offset + 1);
    &rest[..end]
}

fn has_dependency(section: &str, dependency: &str) -> bool {
    section.lines().any(|line| {
        let line = line.split('#').next().unwrap_or_default().trim();
        line.strip_prefix(dependency)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
    })
}

#[test]
fn a10_mas_manifest_removes_knowledge_reverse_dependencies() {
    let manifest = include_str!("../Cargo.toml");
    let production = manifest_section(manifest, "dependencies");
    let development = manifest_section(manifest, "dev-dependencies");

    assert!(!has_dependency(production, "repo-wiki"));
    assert!(!has_dependency(production, "nmc-encoder"));
    assert!(!has_dependency(production, "gsoe-evolution"));
    assert!(!has_dependency(development, "repo-wiki"));
    assert!(!has_dependency(development, "nmc-encoder"));
    assert!(has_dependency(development, "gsoe-evolution"));
    assert!(has_dependency(production, "nexus-compute"));
}

#[test]
fn a10_repo_wiki_contract_uses_live_port_without_mas_consumer() {
    let source = include_str!("../../repo-wiki/src/lib.rs");
    assert!(source.contains("CONSUMERS: 1 chimera-cli"));
    assert!(!source.contains("CONSUMERS: 2 chimera-cli,chimera-mas"));

    let live = source
        .split("- LIVE:")
        .nth(1)
        .and_then(|rest| rest.split("- GATED").next())
        .unwrap_or_default();
    assert!(
        live.contains("knowledge_ports"),
        "L0 端口适配由 CLI 生产消费"
    );
    assert!(!source.contains("knowledge_ports(L0 适配;零生产消费者)"));
}

#[test]
fn a10_wiki_retriever_has_no_concrete_knowledge_imports() {
    let source = include_str!("../src/knowledge/wiki_retrieval.rs");
    for forbidden in ["repo_wiki::", "nmc_encoder::", "osa_coordinator::"] {
        assert!(
            !source.contains(forbidden),
            "concrete import remains: {forbidden}"
        );
    }
    assert!(source.contains("Arc<dyn KnowledgeSearchPort>"));
    assert!(source.contains("Arc<dyn TextEmbeddingPort>"));
}

#[test]
fn a10_context_hnsw_and_governance_use_approved_owners() {
    let context = include_str!("../src/context/manager.rs");
    assert!(context.contains("nexus_compute::HnswStore::with_dim"));
    assert!(!context.contains("repo_wiki::HnswStore"));

    for source in [
        include_str!("../src/invariant_report.rs"),
        include_str!("../src/shadow/orchestrator.rs"),
        include_str!("../src/shadow/readiness.rs"),
    ] {
        assert!(!source.contains("gsoe_evolution::"));
        assert!(source.contains("decay_engine"));
    }
}

#[derive(Clone, Copy, Debug)]
enum SearchFailure {
    None,
    Backend,
    InvalidEmbedding,
}

#[derive(Debug)]
struct FakeSearch {
    entries: Vec<WikiEntry>,
    count: usize,
    count_fails: bool,
    search_failure: SearchFailure,
    calls: AtomicUsize,
    last_query: Mutex<Option<(KnowledgeQuery, bool)>>,
}

impl FakeSearch {
    fn new(entries: Vec<WikiEntry>) -> Self {
        let count = entries.len();
        Self {
            entries,
            count,
            count_fails: false,
            search_failure: SearchFailure::None,
            calls: AtomicUsize::new(0),
            last_query: Mutex::new(None),
        }
    }

    fn snapshot(&self) -> (Vec<WikiEntry>, usize, bool, SearchFailure) {
        (
            self.entries.clone(),
            self.count,
            self.count_fails,
            self.search_failure,
        )
    }
}

impl Clone for FakeSearch {
    fn clone(&self) -> Self {
        let (_entries, count, count_fails, search_failure) = self.snapshot();
        let last_query = self.last_query.lock().unwrap().clone();
        Self {
            entries: self.entries.clone(),
            count,
            count_fails,
            search_failure,
            calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
            last_query: Mutex::new(last_query),
        }
    }
}

impl KnowledgeSearchPort for FakeSearch {
    fn search<'a>(
        &'a self,
        query: KnowledgeQuery,
        embedding: Option<QueryEmbedding>,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<KnowledgeHit>, KnowledgeError>> + Send + 'a>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_query.lock().unwrap() = Some((query.clone(), embedding.is_some()));
        let (entries, _count, _count_fails, failure) = self.snapshot();
        Box::pin(async move {
            match failure {
                SearchFailure::Backend => Err(KnowledgeError::Backend("offline".into())),
                SearchFailure::InvalidEmbedding if embedding.is_none() => Ok(entries
                    .iter()
                    .take(query.limit.get())
                    .enumerate()
                    .map(|(index, entry)| KnowledgeHit {
                        entry_id: WikiEntryId::new(entry.entry_id.clone()),
                        rrf_score: 1.0 / (index as f32 + 1.0),
                        sparse_rank: Some(index as u32 + 1),
                        dense_rank: None,
                    })
                    .collect()),
                SearchFailure::InvalidEmbedding => Err(KnowledgeError::InvalidEmbedding {
                    reason: "dimension mismatch".into(),
                }),
                SearchFailure::None => {
                    let limit = query.limit.get();
                    Ok(entries
                        .iter()
                        .take(limit)
                        .enumerate()
                        .map(|(index, entry)| KnowledgeHit {
                            entry_id: WikiEntryId::new(entry.entry_id.clone()),
                            rrf_score: 1.0 / (index as f32 + 1.0),
                            sparse_rank: Some(index as u32 + 1),
                            dense_rank: embedding.as_ref().map(|_| index as u32 + 1),
                        })
                        .collect())
                }
            }
        })
    }

    fn get_many<'a>(
        &'a self,
        ids: &'a [WikiEntryId],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<WikiEntry>, KnowledgeError>> + Send + 'a>> {
        let entries = self.entries.clone();
        let ids = ids.to_vec();
        Box::pin(async move {
            Ok(ids
                .iter()
                .filter_map(|id| {
                    entries
                        .iter()
                        .find(|entry| entry.entry_id == id.as_str())
                        .cloned()
                })
                .collect())
        })
    }

    fn count<'a>(
        &'a self,
    ) -> Pin<Box<dyn Future<Output = Result<usize, KnowledgeError>> + Send + 'a>> {
        let (_entries, count, fails, _failure) = self.snapshot();
        Box::pin(async move {
            if fails {
                Err(KnowledgeError::Backend("count offline".into()))
            } else {
                Ok(count)
            }
        })
    }
}

#[derive(Debug)]
struct FakeEmbedder {
    fails: bool,
    calls: AtomicUsize,
}

impl FakeEmbedder {
    fn new(fails: bool) -> Self {
        Self {
            fails,
            calls: AtomicUsize::new(0),
        }
    }
}

impl TextEmbeddingPort for FakeEmbedder {
    fn embed<'a>(
        &'a self,
        text: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<QueryEmbedding, EmbeddingError>> + Send + 'a>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let fails = self.fails;
        let text = text.to_owned();
        Box::pin(async move {
            if fails {
                return Err(EmbeddingError::Failed("encoder offline".into()));
            }
            Ok(QueryEmbedding {
                spec: EmbeddingSpec::new(2, "fake").unwrap(),
                values: vec![f32::from(text.len() as u8), 1.0],
            })
        })
    }
}

fn entries() -> Vec<WikiEntry> {
    (0..3)
        .map(|index| {
            WikiEntry::new(
                format!("entry-{index}"),
                format!("Title {index}"),
                format!("Content {index}"),
                vec!["rust".into()],
                vec![1.0, 0.0],
            )
        })
        .collect()
}

fn build_retriever(
    search: Arc<FakeSearch>,
    embedder: Arc<FakeEmbedder>,
    threshold: usize,
) -> WikiRetriever {
    WikiRetriever::new(search, embedder, threshold)
}

#[tokio::test]
async fn a10_search_uses_ports_and_preserves_hit_order() {
    let search = Arc::new(FakeSearch::new(entries()));
    let embedder = Arc::new(FakeEmbedder::new(false));
    let retriever = build_retriever(Arc::clone(&search), Arc::clone(&embedder), 2);

    let found = retriever.search("rust", 2).await.unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].entry_id, "entry-0");
    assert_eq!(found[1].entry_id, "entry-1");
    assert_eq!(embedder.calls.load(Ordering::SeqCst), 1);
    let (query, had_embedding) = search.last_query.lock().unwrap().clone().unwrap();
    assert_eq!(query.text, "rust");
    assert_eq!(query.limit.get(), 2);
    assert!(had_embedding);
}

#[tokio::test]
async fn a10_embedding_failure_degrades_to_sparse_only() {
    let search = Arc::new(FakeSearch::new(entries()));
    let embedder = Arc::new(FakeEmbedder::new(true));
    let retriever = build_retriever(Arc::clone(&search), embedder, DEFAULT_WIKI_RISK_THRESHOLD);

    assert_eq!(retriever.search("rust", 3).await.unwrap().len(), 3);
    let (_query, had_embedding) = search.last_query.lock().unwrap().clone().unwrap();
    assert!(!had_embedding);
    assert_eq!(search.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a10_dimension_mismatch_retries_once_without_embedding() {
    let mut search = FakeSearch::new(entries());
    search.search_failure = SearchFailure::InvalidEmbedding;
    let search = Arc::new(search);
    let embedder = Arc::new(FakeEmbedder::new(false));
    let retriever = build_retriever(Arc::clone(&search), embedder, DEFAULT_WIKI_RISK_THRESHOLD);

    assert_eq!(retriever.search("rust", 3).await.unwrap().len(), 3);
    assert_eq!(search.calls.load(Ordering::SeqCst), 2);
    let (_query, had_embedding) = search.last_query.lock().unwrap().clone().unwrap();
    assert!(!had_embedding);
}

#[tokio::test]
async fn a10_backend_and_retrieval_failures_are_mapped_to_mas_error() {
    let mut search = FakeSearch::new(entries());
    search.search_failure = SearchFailure::Backend;
    let retriever = build_retriever(
        Arc::new(search),
        Arc::new(FakeEmbedder::new(false)),
        DEFAULT_WIKI_RISK_THRESHOLD,
    );
    assert!(matches!(
        retriever.search("rust", 3).await,
        Err(MasError::KnowledgeRetrievalFailed { .. })
    ));
}

#[tokio::test]
async fn a10_search_limit_contract_is_enforced() {
    let search = Arc::new(FakeSearch::new(entries()));
    let embedder = Arc::new(FakeEmbedder::new(false));
    let retriever = build_retriever(Arc::clone(&search), Arc::clone(&embedder), 3);

    assert!(retriever.search("rust", 0).await.unwrap().is_empty());
    assert_eq!(embedder.calls.load(Ordering::SeqCst), 0);
    assert_eq!(search.calls.load(Ordering::SeqCst), 0);
    assert!(matches!(
        retriever.search("rust", SearchLimit::MAX + 1).await,
        Err(MasError::KnowledgeRetrievalFailed { .. })
    ));
}

#[tokio::test]
async fn a10_risk_uses_port_count_and_fails_closed() {
    let mut search = FakeSearch::new(entries());
    let retriever = build_retriever(
        Arc::new(search.clone()),
        Arc::new(FakeEmbedder::new(false)),
        3,
    );
    assert_eq!(retriever.check_risk().await, KnowledgeRisk::Low);
    assert_eq!(retriever.risk_threshold(), 3);

    search.count = 4;
    let retriever = build_retriever(
        Arc::new(search.clone()),
        Arc::new(FakeEmbedder::new(false)),
        3,
    );
    assert_eq!(retriever.check_risk().await, KnowledgeRisk::High);

    search.count_fails = true;
    let retriever = build_retriever(
        Arc::new(search),
        Arc::new(FakeEmbedder::new(false)),
        DEFAULT_WIKI_RISK_THRESHOLD,
    );
    assert_eq!(retriever.check_risk().await, KnowledgeRisk::High);
}

#[tokio::test]
async fn a10_knowledge_chain_consumes_port_backed_retriever() {
    let retriever = build_retriever(
        Arc::new(FakeSearch::new(entries())),
        Arc::new(FakeEmbedder::new(false)),
        DEFAULT_WIKI_RISK_THRESHOLD,
    );
    let chain = KnowledgeChain::new(None, None, Some(retriever));
    assert_eq!(chain.search("rust", 1).await.unwrap(), "Title 0");
}
