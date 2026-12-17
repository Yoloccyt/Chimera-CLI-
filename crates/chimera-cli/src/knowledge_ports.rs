//! L10 知识端口装配器。
//!
//! # GATED
//!
//! 当前没有真实生产消费者。本模块只提供组合根能力,不接入 `AppContext` 或命令执行路径。
//! L5 已实现知识端口;此处只持有端口并创建 MAS 检索器,不复制适配逻辑。

use std::sync::Arc;

use chimera_mas::knowledge::{WikiRetriever, DEFAULT_WIKI_RISK_THRESHOLD};
use nexus_contracts::knowledge::{KnowledgeSearchPort, TextEmbeddingPort};
use repo_wiki::WikiStore;

/// L10 知识端口集合;仅在显式装配时创建 GATED 的 WikiRetriever。
#[derive(Clone)]
pub struct KnowledgePorts {
    search: Arc<dyn KnowledgeSearchPort>,
    embedder: Arc<dyn TextEmbeddingPort>,
}

impl KnowledgePorts {
    /// 使用已实现的 L0 端口构造装配器。
    pub fn new(search: Arc<dyn KnowledgeSearchPort>, embedder: Arc<dyn TextEmbeddingPort>) -> Self {
        Self { search, embedder }
    }

    /// 装配既有 WikiStore 与调用方提供的嵌入端口。
    pub fn from_wiki_store(store: Arc<WikiStore>, embedder: Arc<dyn TextEmbeddingPort>) -> Self {
        Self::new(store, embedder)
    }

    /// 创建指定风险阈值的 GATED WikiRetriever;不代表已接入生产消费者。
    pub fn wiki_retriever(&self, risk_threshold: usize) -> WikiRetriever {
        WikiRetriever::new(
            Arc::clone(&self.search),
            Arc::clone(&self.embedder),
            risk_threshold,
        )
    }

    /// 使用默认风险阈值创建 GATED WikiRetriever。
    pub fn default_wiki_retriever(&self) -> WikiRetriever {
        self.wiki_retriever(DEFAULT_WIKI_RISK_THRESHOLD)
    }
}

impl std::fmt::Debug for KnowledgePorts {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("KnowledgePorts")
            .field("state", &"GATED")
            .field("search", &"<KnowledgeSearchPort>")
            .field("embedder", &"<TextEmbeddingPort>")
            .finish()
    }
}
