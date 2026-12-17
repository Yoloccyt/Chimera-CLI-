//! L10 知识端口装配契约;当前无生产消费者,能力保持 GATED。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use chimera_cli::knowledge_ports::KnowledgePorts;
use chimera_mas::knowledge::KnowledgeRisk;
use nexus_contracts::knowledge::{
    EmbeddingError, EmbeddingSpec, QueryEmbedding, TextEmbeddingPort, WikiEntry,
};
use repo_wiki::WikiStore;

struct FakeEmbedder;

impl TextEmbeddingPort for FakeEmbedder {
    fn embed<'a>(
        &'a self,
        text: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<QueryEmbedding, EmbeddingError>> + Send + 'a>> {
        let text = text.to_string();
        Box::pin(async move {
            let spec = EmbeddingSpec::new(2, "fake")
                .map_err(|error| EmbeddingError::Failed(error.to_string()))?;
            Ok(QueryEmbedding {
                spec,
                values: vec![text.len() as f32, 1.0],
            })
        })
    }
}

#[tokio::test]
async fn knowledge_ports_adapt_wiki_store_without_claiming_production_wiring() {
    let temp = tempfile::tempdir().unwrap();
    let store = Arc::new(WikiStore::open(&temp.path().join("wiki.db")).unwrap());
    for entry in [
        WikiEntry::new(
            "first",
            "First",
            "rust first",
            vec!["rust".into()],
            vec![0.0; 512],
        ),
        WikiEntry::new(
            "second",
            "Second",
            "rust second",
            vec!["rust".into()],
            vec![0.0; 512],
        ),
    ] {
        store.insert(entry).await.unwrap();
    }

    let ports = KnowledgePorts::from_wiki_store(Arc::clone(&store), Arc::new(FakeEmbedder));
    let retriever = ports.wiki_retriever(1);
    let found = retriever.search("rust", 2).await.unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].entry_id, "first");
    assert_eq!(found[1].entry_id, "second");
    assert_eq!(retriever.check_risk().await, KnowledgeRisk::High);
}

#[test]
fn knowledge_ports_remain_gated_outside_composition_root() {
    let module = include_str!("../src/knowledge_ports.rs");
    assert!(module.contains("GATED"));
    assert_eq!(
        production_constructor_sites("KnowledgePorts"),
        Vec::<PathBuf>::new()
    );
    assert_eq!(
        production_constructor_sites("WikiRetriever"),
        Vec::<PathBuf>::new()
    );
    assert_eq!(
        production_constructor_sites("KnowledgeChain"),
        Vec::<PathBuf>::new()
    );
}

fn production_constructor_sites(symbol: &str) -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let needle = format!("{symbol}::");
    let assembly = root.join("knowledge_ports.rs");
    let mut sites = Vec::new();
    collect_constructor_sites(&root, &needle, &mut sites);
    sites.retain(|path| path != &assembly);
    sites.sort();
    sites
}

fn collect_constructor_sites(directory: &Path, needle: &str, sites: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(directory).unwrap();
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_constructor_sites(&path, needle, sites);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let source = std::fs::read_to_string(&path).unwrap();
            if source.contains(needle) {
                sites.push(path);
            }
        }
    }
}
