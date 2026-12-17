use nexus_contracts::workflow_contract::{
    BoxFuture, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowTask,
};
use nexus_contracts::Quest;

use super::{check_entry, record_and_map, sha256_hex, WikiIngestTask};

impl WorkflowTask for WikiIngestTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiIngest
    }

    fn run_async<'a>(
        &'a self,
        input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let quest: Quest = serde_json::from_slice(input).map_err(|error| {
                WorkflowError::InvalidInput(format!("Quest JSON 解析失败: {error}"))
            })?;
            let summary = self
                .store
                .ingest_quest(&quest)
                .await
                .map_err(record_and_map)?;
            let digest = sha256_hex(
                format!(
                    "{}:{}:{}",
                    summary.quest_id, summary.entries_written, summary.anchors_written
                )
                .as_bytes(),
            );
            let metrics = vec![
                (
                    "entries_written".to_string(),
                    summary.entries_written as f64,
                ),
                (
                    "anchors_written".to_string(),
                    summary.anchors_written as f64,
                ),
            ];
            *self.sinks.ingest.lock().await = Some(summary);
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: Vec::new(),
                metrics,
            })
        })
    }
}
