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
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::Registry;

/// 资源门排队等待直方图桶（毫秒）。
///
/// **待校准**：本组边界无生产基线支撑，**禁止**写入 `scripts/perf_thresholds.toml`
/// 之类的硬门——在真实分布出来之前，任何阈值断言都只是在给噪声定罪。
///
/// WHY 取这组边界：覆盖三个可区分的量级——「无竞争」（< 1ms，节点 future
/// 与调度循环同拍推进）、「轻度排队」（10~100ms，permit 交接跨了一次调度
/// 循环）与「饱和」（≥ 1s，资源门长期被占）。桶过密会放大标签基数与存储
/// 成本，过疏会把三种状态压成同一个桶而失去诊断价值。
///
/// WHY 改桶会丢历史：prometheus-client 的 `Histogram` 在构造时固化桶，重定桶
/// 等于换一条新时间序列，旧样本不会迁移。
pub const PERMIT_WAIT_BUCKETS_MS: [f64; 13] = [
    0.5, 1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0, 2500.0, 5000.0,
];

/// 直方图构造器（`Family` 的 `MetricConstructor`）。
///
/// WHY 用 `fn` 指针而非捕获闭包：`Family` 要能被 `Clone` 进外部 `Registry`，
/// `fn` 指针是 `Copy` 且类型可名状，捕获闭包会给字段类型带来不可名状的
/// 泛型参数。
fn new_permit_wait_histogram() -> Histogram {
    Histogram::new(PERMIT_WAIT_BUCKETS_MS.iter().copied())
}

/// permit 等待直方图族（标签:`resource`）。
///
/// WHY 用别名：`Family<[(String, String); 1], Histogram, fn() -> Histogram>`
/// 内联写进字段会触发 `clippy::type_complexity`；别名让字段类型与既有
/// `Family<[..], Counter>` 字段同款可读。
type PermitWaitFamily = Family<[(String, String); 1], Histogram, fn() -> Histogram>;

/// 工作流遥测计数器
#[derive(Debug)]
pub struct WorkflowTelemetry {
    /// 已受理的 DAG 提交总数
    pub runs_submitted: Counter,
    /// 运行终态计数（标签:`state` = running/succeeded/partial/failed/cancelled/interrupted）
    pub runs_finished: Family<[(String, String); 1], Counter>,
    /// 节点终态计数（标签:`kind`,`state` = pending/ready/running/retry_wait/
    /// succeeded/failed/skipped/cancelled）
    pub nodes_finished: Family<[(String, String); 2], Counter>,
    /// 节点失败按**稳定错误码**计数（标签:`error_code`）
    ///
    /// WHY 单列一簇而非并进 `nodes_finished`:`nodes_finished` 的标签是
    /// 「哪类节点、哪个终态」，回答不了「哪一类故障在涨」；稳定码是
    /// `WikiError::error_code()` 的编译期字面量，跨版本可比，按它分桶才能
    /// 让告警面板在文案改写后不断链（见 `crate::error` 的 `ClassifiedError`）。
    /// 仅在有码（`WikiError` 归因）时打点；非 `WikiError` 归因的失败不落桶，
    /// 避免造出「unknown」这类既非稳定码又无诊断价值的标签值。
    pub node_errors_by_code: Family<[(String, String); 1], Counter>,
    /// 外部取消请求总数（含幂等重复取消）
    pub cancel_requests: Counter,
    /// 提交幂等命中总数（去重命中既有 run、不新建运行的次数）
    ///
    /// WHY 与 `runs_submitted` 分开记：命中既不产生新运行也不写运行头审计，
    /// 混进 `runs_submitted` 会让「实际受理了多少个运行」这个问题失真。
    pub idempotent_hits: Counter,
    /// 资源门排队等待直方图（标签:`resource` = `ResourceClass` 的 serde 线名）
    ///
    /// WHY 用直方图而非计数/求和：排队等待是分布量，「平均等待」会把「偶尔
    /// 卡 5s」和「一直卡 5ms」压成同一个数，运维面无法据此判断是否该加并发。
    pub permit_wait_ms: PermitWaitFamily,
    /// run 级重试预算耗尽次数（`WorkflowPortConfig::max_retry_budget > 0` 时才可能非零）
    ///
    /// WHY 单列一簇：预算耗尽是一次**调度决策**而非节点终态，混进
    /// `nodes_finished` 会让「有多少节点真的失败了」这个问题失真；单独计数才能
    /// 回答「有多少次重试是被预算掐掉的」——那是调参 `max_retry_budget` 的唯一依据。
    pub retry_budget_exhausted: Counter,
    /// 熔断拒绝次数（`WorkflowPortConfig::breaker = Some(_)` 时才可能非零）
    ///
    /// WHY 与 `retry_budget_exhausted` 同款理由：熔断拒绝发生在资源门之前，
    /// 节点从未执行过 handler，既不是重试也不是真实的下游失败，必须能被单独
    /// 观测，否则「下游劣化」会伪装成「节点变慢」。
    pub breaker_rejections: Counter,
}

impl Default for WorkflowTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkflowTelemetry {
    /// 新建（未注册;计数器可直接 `get()` 读数）
    #[must_use]
    pub fn new() -> Self {
        Self {
            runs_submitted: Counter::default(),
            runs_finished: Family::default(),
            nodes_finished: Family::default(),
            node_errors_by_code: Family::default(),
            cancel_requests: Counter::default(),
            idempotent_hits: Counter::default(),
            permit_wait_ms: Family::new_with_constructor(
                new_permit_wait_histogram as fn() -> Histogram,
            ),
            retry_budget_exhausted: Counter::default(),
            breaker_rejections: Counter::default(),
        }
    }

    /// 本遥测注册进 `Registry` 的指标**注册名**清单（稳定清单）。
    ///
    /// WHY 与 `register` 同源维护：注册出口 `metrics::registry` 的幂等冲突检测
    /// 与门禁断言都依赖这份清单；两处各写一份必然漂移。
    /// 命名口径同 `register`：Counter 注册名不带 `_total`（编码时自动追加）。
    #[must_use]
    pub fn metric_names() -> &'static [&'static str] {
        &[
            "wiki_workflow_runs_submitted",
            "wiki_workflow_runs_finished",
            "wiki_workflow_nodes_finished",
            "wiki_workflow_node_errors_by_code",
            "wiki_workflow_cancel_requests",
            "wiki_workflow_idempotent_hits",
            "wiki_workflow_permit_wait_ms",
            "wiki_workflow_retry_budget_exhausted",
            "wiki_workflow_breaker_rejections",
        ]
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
            "wiki_workflow_node_errors_by_code",
            "Workflow node failures by stable error code",
            self.node_errors_by_code.clone(),
        );
        registry.register(
            "wiki_workflow_cancel_requests",
            "Workflow cancellation requests",
            self.cancel_requests.clone(),
        );
        registry.register(
            "wiki_workflow_idempotent_hits",
            "Workflow submissions deduplicated by idempotency key",
            self.idempotent_hits.clone(),
        );
        registry.register(
            "wiki_workflow_permit_wait_ms",
            "Workflow resource gate queue wait in milliseconds (buckets pending calibration)",
            self.permit_wait_ms.clone(),
        );
        registry.register(
            "wiki_workflow_retry_budget_exhausted",
            "Workflow retries cut off by the run-level retry budget",
            self.retry_budget_exhausted.clone(),
        );
        registry.register(
            "wiki_workflow_breaker_rejections",
            "Workflow nodes rejected by the per-class failure-rate breaker",
            self.breaker_rejections.clone(),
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

    /// 记录一次带**稳定错误码**的节点失败
    ///
    /// WHY 只收 `&str` 而非 `WikiError`:本模块零业务类型依赖（见模块头
    /// 「设计」），错误码在 `error_map` 之外的捕获点已降为纯字符串。
    pub fn record_node_error_code(&self, error_code: &str) {
        self.node_errors_by_code
            .get_or_create(&[("error_code".into(), error_code.into())])
            .inc();
    }

    /// 记录一次资源门排队等待（标签:`resource` = `ResourceClass` 的 serde 线名）
    ///
    /// WHY 收 `&str` 而非 `ResourceClass`:本模块零业务类型依赖（见模块头
    /// 「设计」），线名在 `workflow::mod` 侧统一换算，避免两处各写一份映射表。
    pub fn record_permit_wait(&self, resource: &str, wait_ms: u64) {
        self.permit_wait_ms
            .get_or_create(&[("resource".into(), resource.into())])
            .observe(wait_ms as f64);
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

    /// 稳定错误码分桶:同码累加、异码分桶、无码不打点。
    #[test]
    fn node_errors_are_bucketed_by_stable_error_code() {
        let telemetry = WorkflowTelemetry::new();
        telemetry.record_node_error_code("wiki.write_queue_full");
        telemetry.record_node_error_code("wiki.write_queue_full");
        telemetry.record_node_error_code("wiki.database_error");

        assert_eq!(
            telemetry
                .node_errors_by_code
                .get_or_create(&[("error_code".into(), "wiki.write_queue_full".into())])
                .get(),
            2,
            "同一稳定码必须累加到同一桶"
        );
        assert_eq!(
            telemetry
                .node_errors_by_code
                .get_or_create(&[("error_code".into(), "wiki.database_error".into())])
                .get(),
            1,
            "不同稳定码必须分桶"
        );
    }
}
