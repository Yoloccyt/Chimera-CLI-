use nexus_contracts::knowledge::{KnowledgeQuery, SearchLimit};
use nexus_contracts::workflow_contract::{
    BoxFuture, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowTask,
};
use serde::{Deserialize, Serialize};

use super::{check_entry, record_and_map, sha256_hex, WikiSearchTask};

/// WikiSearch 节点输入（JSON）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSearchInput {
    /// 关键词查询文本
    pub text: String,
    /// 结果上限（SearchLimit 校验，0 = 空结果）
    pub limit: usize,
}

impl WorkflowTask for WikiSearchTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiSearch
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let parsed: WikiSearchInput = serde_json::from_slice(input).map_err(|error| {
                WorkflowError::InvalidInput(format!("WikiSearch 输入解析失败: {error}"))
            })?;
            let limit = SearchLimit::new(parsed.limit)
                .map_err(|error| WorkflowError::InvalidInput(format!("检索上限非法: {error}")))?;
            let hits = self
                .store
                .search(
                    KnowledgeQuery {
                        text: parsed.text,
                        limit,
                    },
                    None,
                )
                .await
                .map_err(record_and_map)?;
            let digest = sha256_hex(
                hits.iter()
                    .map(|hit| hit.entry_id.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
                    .as_bytes(),
            );
            let hit_count = hits.len() as f64;
            *self.sinks.search.lock().await = hits;
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: Vec::new(),
                metrics: vec![("hits".to_string(), hit_count)],
            })
        })
    }
}
