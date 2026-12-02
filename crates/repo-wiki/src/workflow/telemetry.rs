//! repo-wiki 工作流遥测 — Prometheus 指标（x-23 Task 9 Step 5）
//!
//! 对应架构层:L5 Knowledge（repo-wiki::workflow 的观测面）
//!
//! # 设计
//! - 计数器三族:**运行提交**、**运行终态**（state 标签）、**节点终态**
//!   （kind × state 标签）——与 `WorkflowRunState` / `WorkflowNodeState` 的
//!   snake_case 线名同口径（L0 契约的线名是唯一真值源）;
//! - 可独立构造（`WorkflowTelemetry::new` 零注册可用,单测直读计数）,
//!   可选挂入外部 `Registry` 供抓取;
//! - 本模块零业务类型之外的依赖,指标名 `wiki_workflow_*`。

use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::registry::Registry;

/// 工作流遥测计数器
#[derive(Debug, Default)]
pub struct WorkflowTelemetry {
    /// 已受理的 DAG 提交总数
    pub runs_submitted: Counter,
    /// 运行终态计数（标签:`state` = running/succeeded/partial/failed/cancelled/interrupted）
    pub runs_finished: Family<[(String, String); 1], Counter>,
    /// 节点终态计数（标签:`kind`,`state` = pending/ready/running/retry_wait/
    /// succeeded/failed/skipped/cancelled）
    pub nodes_finished: Family<[(String, String); 2], Counter>,
    /// 外部取消请求总数（含幂等重复取消）
    pub cancel_requests: Counter,
}

impl WorkflowTelemetry {
    /// 新建（未注册;计数器可直接 `get()` 读数）
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 挂入外部 Registry（子系统 `wiki_workflow`）
    pub fn register(&self, registry: &mut Registry) {
        registry.register(
            "wiki_workflow_runs_submitted",
            "Workflow DAG submissions accepted",
            self.runs_submitted.clone(),
        );
        registry.register(
            "wiki_workflow_runs_finished",
            "Workflow runs by terminal state",
            self.runs_finished.clone(),
        );
        registry.register(
            "wiki_workflow_nodes_finished",
            "Workflow nodes by kind and terminal state",
            self.nodes_finished.clone(),
        );
        registry.register(
            "wiki_workflow_cancel_requests",
            "Workflow cancellation requests",
            self.cancel_requests.clone(),
        );
    }

    /// 记录一次运行终态
    pub fn record_run_finished(&self, state: &str) {
        self.runs_finished
            .get_or_create(&[("state".into(), state.into())])
            .inc();
    }

    /// 记录一次节点终态
    pub fn record_node_finished(&self, kind: &str, state: &str) {
        self.nodes_finished
            .get_or_create(&[("kind".into(), kind.into()), ("state".into(), state.into())])
            .inc();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom
mod tests {
    use super::*;

    #[test]
    fn counters_increment_and_label() {
        let telemetry = WorkflowTelemetry::new();
        telemetry.runs_submitted.inc();
        telemetry.record_run_finished("succeeded");
        telemetry.record_run_finished("succeeded");
        telemetry.record_run_finished("partial");
        telemetry.record_node_finished("wiki_ingest", "succeeded");
        telemetry.record_node_finished("wiki_ingest", "failed");
        telemetry.record_node_finished("wiki_search", "succeeded");
        telemetry.cancel_requests.inc();

        // 0.22 Family 无 get 读数面;get_or_create 幂等(不存在则建 0 值计数)
        assert_eq!(telemetry.runs_submitted.get(), 1);
        assert_eq!(
            telemetry
                .runs_finished
                .get_or_create(&[("state".into(), "succeeded".into())])
                .get(),
            2
        );
        assert_eq!(
            telemetry
                .runs_finished
                .get_or_create(&[("state".into(), "partial".into())])
                .get(),
            1
        );
        assert_eq!(
            telemetry
                .nodes_finished
                .get_or_create(&[
                    ("kind".into(), "wiki_ingest".into()),
                    ("state".into(), "succeeded".into())
                ])
                .get(),
            1
        );
        assert_eq!(telemetry.cancel_requests.get(), 1);
    }
}
