use std::time::Instant;

use nexus_contracts::workflow_contract::{
    BoxFuture, WorkflowContext, WorkflowError, WorkflowKind, WorkflowOutput, WorkflowTask,
};

use super::{check_entry, record_and_map, sha256_hex, WikiIndexRebuildTask};

impl WorkflowTask for WikiIndexRebuildTask {
    fn kind(&self) -> WorkflowKind {
        WorkflowKind::WikiIndexRebuild
    }

    fn run_async<'a>(
        &'a self,
        _input: &'a [u8],
        context: &'a WorkflowContext,
    ) -> BoxFuture<'a, Result<WorkflowOutput, WorkflowError>> {
        Box::pin(async move {
            check_entry(context)?;
            let started = Instant::now();
            let rebuilds_before = self.store.metrics().rebuilds.snapshot().total;
            let entries = self.store.count().await.map_err(record_and_map)?;
            let rebuild = self
                .store
                .ensure_hnsw_index_for_workflow(super::super::driver::current_cpu_task_kind());
            tokio::time::timeout_at(tokio::time::Instant::from_std(context.deadline), rebuild)
                .await
                .map_err(|_| WorkflowError::DeadlineExceeded)?
                .map_err(record_and_map)?;
            if Instant::now() > context.deadline {
                return Err(WorkflowError::DeadlineExceeded);
            }
            let epoch = self
                .store
                .hnsw_built_epoch()
                .map(|value| value.to_string())
                .unwrap_or_else(|| "unchanged".to_string());
            let rebuilds = self
                .store
                .metrics()
                .rebuilds
                .snapshot()
                .total
                .saturating_sub(rebuilds_before);
            let digest = sha256_hex(format!("hnsw:{epoch}:{entries}").as_bytes());
            Ok(WorkflowOutput {
                output_digest: digest,
                artifacts: Vec::new(),
                metrics: vec![
                    ("total_entries".to_string(), f64::from(entries)),
                    ("rebuild_attempts".to_string(), rebuilds as f64),
                    (
                        "duration_ms".to_string(),
                        started.elapsed().as_millis() as f64,
                    ),
                ],
            })
        })
    }
}
