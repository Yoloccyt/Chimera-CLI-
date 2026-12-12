use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nexus_compute::workflow::{
    run_dag, DagBuildError, DagConfig, DagExit, DagGraph, DagNode, ReadyOrderKind,
};
use nexus_contracts::workflow_contract::{
    BoxFuture as ContractBoxFuture, NodeId, WorkflowError, WorkflowKind, WorkflowNodeSnapshot,
    WorkflowNodeState, WorkflowOutput, WorkflowPort, WorkflowRunId, WorkflowRunState,
    WorkflowSnapshot, WorkflowSubmission,
};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::workflow::audit::{run_record, AuditEvent, SqliteAuditWriter, WorkflowAuditWriter};
use crate::workflow::breaker::FailureRateBreaker;
use crate::workflow::chunked::ChunkedCpuTask;
use crate::workflow::gates::{QueueWaitMetrics, ResourceGates};
use crate::workflow::registry::{IdempotencyKey, NodeTrack, RunHandle, RunRegistry, SnapshotData};
use crate::workflow::state::{NodeReport, RunReport};
use crate::workflow::telemetry::WorkflowTelemetry;
use crate::WikiError;

use super::audit::NoopAuditWriter;
use super::config::WorkflowPortConfig;
use super::driver::{
    derive_run_state, kind_wire, priority_rank, resource_wire, run_state_wire, DagNodes, NodeCtx,
    WikiDriver, WikiShared, WikiState,
};

/// L5 工作流端口 —— `WorkflowSubmission` → 共享 DAG 内核的领域适配
pub struct WikiWorkflowPort {
    registry: Mutex<RunRegistry>,
    audit: Arc<dyn WorkflowAuditWriter>,
    telemetry: Arc<WorkflowTelemetry>,
    config: WorkflowPortConfig,
    gates: Arc<ResourceGates>,
    /// per-class 失败率熔断器（`config.breaker = None` 时不构造 ⇒ 默认零开销）
    ///
    /// WHY 放在端口而非运行上：熔断要跨运行保护已劣化的下游，见
    /// [`crate::workflow::breaker`] 模块头。
    breaker: Option<Arc<FailureRateBreaker>>,
    /// 分块 CPU 执行体注册表（`WorkflowKind` 键控）
    ///
    /// WHY 用 `Arc<Mutex<..>>` 而非裸 `Mutex<..>`：`submit` 是 `&self`（需要内部
    /// 可变性），而节点 future 只能拿到内核的 `Shared` 面——共享同一份 `Arc` 才能让
    /// 「注册发生在端口、读取发生在节点 future」看到同一张表，不会分叉成两个真值源。
    ///
    /// WHY 锁内不 await：注册与查找都是短临界区（插入 / 克隆 `Arc`）。
    chunked: Arc<Mutex<HashMap<WorkflowKind, Arc<dyn ChunkedCpuTask>>>>,
}

impl std::fmt::Debug for WikiWorkflowPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WikiWorkflowPort")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl WikiWorkflowPort {
    /// 打开端口:启动审计写线程（与 WikiStore 同库,独立版本键）
    pub fn open(db_path: &std::path::Path, config: WorkflowPortConfig) -> Result<Self, WikiError> {
        let audit = SqliteAuditWriter::open(db_path)?;
        Ok(Self::with_audit(Arc::new(audit), config))
    }

    /// 无 DB 构造（测试/装配缺审计面时;计数器仍工作,落盘为 Noop）
    #[must_use]
    pub fn in_memory(config: WorkflowPortConfig) -> Self {
        Self::with_audit(Arc::new(NoopAuditWriter::default()), config)
    }

    /// 注入自定义审计写器（含遥测句柄访问）
    #[must_use]
    pub fn with_audit(audit: Arc<dyn WorkflowAuditWriter>, config: WorkflowPortConfig) -> Self {
        Self {
            registry: Mutex::new(RunRegistry::new(config.max_runs)),
            audit,
            telemetry: Arc::new(WorkflowTelemetry::new()),
            gates: Arc::new(ResourceGates::new(&config)),
            // 默认 None ⇒ 不构造熔断器对象（零开销、零行为变更）
            breaker: config
                .breaker
                .clone()
                .map(FailureRateBreaker::new)
                .map(Arc::new),
            // 默认空表 ⇒ 默认路径连查找都不做（零开销、零行为变更）
            chunked: Arc::new(Mutex::new(HashMap::new())),
            config,
        }
    }

    /// 注册分块 CPU 执行体（显式 opt-in；W-V7 P5 SubTask 5.5）
    ///
    /// # WHY 必须显式注册
    /// `run_cpu` 的入参是不透明字节，适配层不得擅自切分（详见
    /// [`crate::workflow::chunked`] 模块头）；分块能力因此由执行体自己声明。
    ///
    /// # WHY 重复注册必须拒绝而不是覆盖
    /// 静默覆盖会让「后注册的没生效 / 前注册的被顶掉」在观测面上不可诊断——两个
    /// 执行体的块语义若不同（块大小解释、merge 规则），覆盖等于静默改变节点产出。
    ///
    /// # 错误
    /// 同 `kind` 已注册 ⇒ [`WikiError::InvalidInput`]（不覆盖既有注册）。
    pub fn register_chunked_cpu_handler(
        &self,
        handler: Arc<dyn ChunkedCpuTask>,
    ) -> Result<(), WikiError> {
        let kind = handler.kind();
        let mut chunked = self.chunked.lock().unwrap_or_else(|e| e.into_inner());
        if chunked.contains_key(&kind) {
            return Err(WikiError::InvalidInput(format!(
                "分块 CPU 执行体重复注册（kind = {}），拒绝覆盖既有注册",
                kind_wire(kind)
            )));
        }
        chunked.insert(kind, handler);
        Ok(())
    }

    /// 读单节点的排队等待度量（观测出口;W-V7 P5 SubTask 5.2）
    ///
    /// # WHY 是 inherent 方法而非 `WorkflowPort` trait 方法
    /// L0 `WorkflowPort` 只有提交/取消/快照三方法且本波次**禁止改 L0**;
    /// 等待度量是 L5 的实现细节，用 inherent 方法暴露既不扩契约面，也不让
    /// 其它端口实现被迫补齐。
    ///
    /// # 与 [`Self::run_report`] 的关系
    /// 本方法是 `run_report` 的**子集视图**（单节点、只含两段等待）；
    /// `run_report` 是它的超集（整运行 + 终态计数 + 耗时/错误码/产出 digest）。
    /// 本方法保留是因为既有测试与调用方按单节点取数，删除属破坏性变更。
    ///
    /// # 错误
    /// - 未知 `run_id` ⇒ `InvalidInput`;
    /// - run 已知但节点不在图内 ⇒ `InvalidInput`。
    ///
    /// 节点存在但尚未取到资源门 permit 时返回全 0（区别于「未知」，
    /// 后者才是需要显式报错的情形）。
    pub async fn node_wait_metrics(
        &self,
        run_id: WorkflowRunId,
        node_id: NodeId,
    ) -> Result<QueueWaitMetrics, WorkflowError> {
        let snapshot_arc = self.snapshot_of(&run_id)?;
        let data = snapshot_arc.lock().unwrap_or_else(|e| e.into_inner());
        let Some(track) = data.nodes.get(&node_id) else {
            return Err(WorkflowError::InvalidInput(format!(
                "unknown node: {}",
                node_id.as_str()
            )));
        };
        let permit_wait_ms = track.permit_wait_ms.unwrap_or(0);
        let limiter_wait_ms = track.limiter_wait_ms.unwrap_or(0);
        Ok(QueueWaitMetrics {
            permit_wait_ms,
            limiter_wait_ms,
            total_wait_ms: permit_wait_ms.saturating_add(limiter_wait_ms),
        })
    }

    /// 取运行句柄的共享快照（短临界区；未知 `run_id` ⇒ `InvalidInput`）。
    ///
    /// WHY 抽出来：`snapshot` / `node_wait_metrics` / `run_report` 三处都要做
    /// 「锁注册表 → 克隆 `Arc` → 释放 → 再锁快照」这同一段；写三遍必然漂移。
    fn snapshot_of(
        &self,
        run_id: &WorkflowRunId,
    ) -> Result<Arc<Mutex<SnapshotData>>, WorkflowError> {
        let snapshot_arc = {
            let registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            registry
                .runs
                .get(run_id)
                .map(|handle| Arc::clone(&handle.snapshot))
        };
        snapshot_arc
            .ok_or_else(|| WorkflowError::InvalidInput(format!("unknown run: {}", run_id.as_str())))
    }

    /// 读运行级聚合报告（W-V7 P5 SubTask 5.6）
    ///
    /// # WHY 是 inherent 方法而非 L0 `WorkflowPort` 扩展
    /// L0 契约只有提交/取消/快照三方法且本波次**禁止改 L0**；报告里的耗时/错误码/
    /// 产出 digest/终态计数是 L5 的实现细节，上提会让其它端口实现被迫补齐。
    ///
    /// # 口径
    /// - `state` / 每节点 `state` / `attempts` / `error` 与 [`WorkflowPort::snapshot`]
    ///   **同源**（同一份 `SnapshotData`）；
    /// - `error_code` / `duration_ms` / `output_digest` 与审计行**同源**（节点 future
    ///   用同一个取值同时写审计与 track，不二次推断）；
    /// - 节点恒按 `node_id` 字典序（与 `snapshot` 同款确定性理由）。
    ///
    /// # 错误
    /// 未知 `run_id` ⇒ [`WorkflowError::InvalidInput`]（与 `snapshot` 同款）。
    pub async fn run_report(&self, run_id: WorkflowRunId) -> Result<RunReport, WorkflowError> {
        let snapshot_arc = self.snapshot_of(&run_id)?;
        let data = snapshot_arc.lock().unwrap_or_else(|e| e.into_inner());
        let mut nodes: Vec<NodeReport> = data
            .nodes
            .iter()
            .map(|(node_id, track)| NodeReport {
                node_id: node_id.clone(),
                kind: track.kind.clone(),
                resource: track.resource.clone(),
                state: track.state,
                attempts: track.attempts,
                error: track.error.clone(),
                error_code: track.error_code.clone(),
                duration_ms: track.duration_ms,
                permit_wait_ms: track.permit_wait_ms,
                limiter_wait_ms: track.limiter_wait_ms,
                output_digest: track.output_digest.clone(),
            })
            .collect();
        // 确定性排序：报告是观测面，排序键 = node_id 字符串（与 snapshot 同款）
        nodes.sort_by(|left, right| left.node_id.as_str().cmp(right.node_id.as_str()));
        let mut succeeded = 0u32;
        let mut failed = 0u32;
        let mut skipped = 0u32;
        let mut cancelled = 0u32;
        for node in &nodes {
            match node.state {
                WorkflowNodeState::Succeeded => succeeded += 1,
                WorkflowNodeState::Failed => failed += 1,
                WorkflowNodeState::Skipped => skipped += 1,
                WorkflowNodeState::Cancelled => cancelled += 1,
                _ => {}
            }
        }
        Ok(RunReport {
            run_id,
            dag_id: data.dag_id.clone(),
            state: data.run_state,
            started_at: data.started_at.clone(),
            finished_at: data.finished_at.clone(),
            total: u32::try_from(nodes.len()).unwrap_or(u32::MAX),
            nodes,
            succeeded,
            failed,
            skipped,
            cancelled,
        })
    }

    /// 遥测句柄（注册/读数）
    #[must_use]
    pub fn telemetry(&self) -> &Arc<WorkflowTelemetry> {
        &self.telemetry
    }

    /// 审计丢弃计数的共享原子量（供 `metrics::registry` 注册进 Prometheus）
    #[must_use]
    pub fn audit_dropped(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.audit.dropped_counter()
    }

    /// 审计 flush（停机/测试确定性回执;异步等待写线程排空）
    ///
    /// # WHY 返回 `Result`
    /// 旧实现 `let _ = self.audit.flush().await` 把两类失败一起吞掉：
    /// ① 队列满导致 flush 请求未入队（旧签名下 ack 被丢弃、`rx` 恒 `Err`）；
    /// ② 写线程已退出导致回执通道关闭。两者都意味着「审计可能未落盘」，
    /// 停机路径与测试必须能诊断，故显式上抛。
    pub async fn flush_audit(&self) -> Result<(), WikiError> {
        let ack = self.audit.flush()?;
        ack.await.map_err(|_| {
            WikiError::WorkflowStorage(
                "审计 flush 回执通道已关闭（写线程退出），此前事件未确认落盘".to_string(),
            )
        })
    }

    /// 校验并映射提交为内核图 + 节点视图
    fn build_graph_and_nodes(
        submission: &WorkflowSubmission,
        aging_tick_threshold: u64,
    ) -> Result<(DagGraph, DagNodes), WorkflowError> {
        let spec = &submission.spec;
        let ids: Vec<NodeId> = spec.nodes.iter().map(|node| node.id.clone()).collect();
        // TaskPriority 四档 → u8 排名(单一真值源在 L0)
        let priorities: Vec<u8> = spec
            .nodes
            .iter()
            .map(|node| priority_rank(node.priority))
            .collect();
        let mut edges: Vec<(NodeId, NodeId)> = Vec::new();
        for node in &spec.nodes {
            for dep in &node.dependencies {
                // 内核边语义 = (前驱, 后继):dep 是 node 的依赖
                edges.push((dep.clone(), node.id.clone()));
            }
        }
        let graph = DagGraph::build(
            &ids,
            &edges,
            // 阈值 0 = 关闭防饥饿(内核 age 守卫);优先级就绪序不受阈值影响
            ReadyOrderKind::Priority {
                aging_tick_threshold: Some(aging_tick_threshold),
            },
            &priorities,
        )
        .map_err(|error| match error {
            DagBuildError::DuplicateNodeId(id) => {
                WorkflowError::InvalidInput(format!("duplicate node id: {id}"))
            }
            DagBuildError::UnknownNode(id) => {
                WorkflowError::InvalidInput(format!("unknown dependency: {id}"))
            }
            DagBuildError::Cycle => WorkflowError::InvalidInput("graph contains a cycle".into()),
        })?;
        let dag_nodes: DagNodes = spec
            .nodes
            .iter()
            .map(|node_spec| {
                let handler = submission
                    .handlers
                    .get(&node_spec.kind)
                    .cloned()
                    .ok_or_else(|| {
                        WorkflowError::InvalidInput(format!(
                            "no handler registered for kind {:?}",
                            node_spec.kind
                        ))
                    })?;
                let input = submission
                    .inputs
                    .get(&node_spec.id)
                    .cloned()
                    .unwrap_or_default();
                Ok(DagNode {
                    id: node_spec.id.clone(),
                    data: NodeCtx {
                        spec: node_spec.clone(),
                        input: Arc::new(input),
                        handler,
                        attempts: Arc::new(AtomicU32::new(0)),
                    },
                })
            })
            .collect::<Result<Vec<_>, WorkflowError>>()?;
        Ok((graph, dag_nodes))
    }

    /// 注册一次运行：幂等判定 + 有界注册表插入 + 运行头审计。
    ///
    /// # WHY 抽出来
    /// `submit` 逼近 200 行红线（`scripts/audit_fnlen.py`），把「注册」与
    /// 「驱动」拆开既让两段各自可读，也让「幂等判定与插入必须同一次持锁」这条
    /// 不变量有了唯一的落点。
    ///
    /// # 强制不变量
    /// - **check-then-insert 原子**：幂等查表与插入在同一次持锁内完成，否则两次
    ///   并发的相同提交会各自插入一个 run，去重形同虚设；
    /// - **锁内不 await**：锁内只有查找 / 分配 / 插入（既有铁律）。
    fn register_run(
        &self,
        submission: &WorkflowSubmission,
        node_total: u32,
    ) -> Result<Registration, WorkflowError> {
        // WHY 默认关时不计算键：默认路径连摘要都不算，零额外开销、零行为变更。
        let key = self
            .config
            .idempotency_enabled
            .then(|| IdempotencyKey::from_submission(submission));

        let mut registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = key.as_ref() {
            if let Some(existing) = registry.find_by_key(key) {
                drop(registry);
                // 命中：不递增 runs_submitted、不写运行头审计、不新建句柄/快照
                self.telemetry.idempotent_hits.inc();
                return Ok(Registration::Hit(existing));
            }
        }

        // 有界 RunRegistry:满载驱逐已完成运行,仍满拒绝（显式背压）
        let run_id = WorkflowRunId::new(
            uuid::Uuid::new_v7(uuid::Timestamp::now(uuid::NoContext)).to_string(),
        );
        let cancel = CancellationToken::new();
        let flag = Arc::new(AtomicBool::new(false));
        let started_at = chrono::Utc::now().to_rfc3339();
        let dag_id = submission.spec.id.to_string();
        let snapshot = Arc::new(Mutex::new(SnapshotData {
            run_state: WorkflowRunState::Running,
            nodes: submission
                .spec
                .nodes
                .iter()
                .map(|node_spec| {
                    (
                        node_spec.id.clone(),
                        NodeTrack {
                            state: WorkflowNodeState::Pending,
                            attempts: 0,
                            error: None,
                            permit_wait_ms: None,
                            limiter_wait_ms: None,
                            kind: kind_wire(node_spec.kind),
                            resource: resource_wire(node_spec.resource),
                            duration_ms: None,
                            error_code: None,
                            output_digest: None,
                        },
                    )
                })
                .collect(),
            started_at: started_at.clone(),
            finished_at: None,
            dag_id: dag_id.clone(),
        }));
        let finished = Arc::new(AtomicBool::new(false));
        let handle = RunHandle {
            cancel: cancel.clone(),
            flag: Arc::clone(&flag),
            snapshot: Arc::clone(&snapshot),
            finished: Arc::clone(&finished),
        };
        // WHY 默认路径走 `insert` 薄封装：默认配置下 `by_key` 恒空，
        // 该调用与重构前的单次 `insert` 逐字等价（零行为变更）。
        match key {
            Some(key) => registry.insert_with_key(run_id.clone(), handle, Some(key))?,
            None => registry.insert(run_id.clone(), handle)?,
        }
        drop(registry);

        self.telemetry.runs_submitted.inc();
        // 运行头审计(UPSERT 第一写)
        self.audit.submit(AuditEvent::Run(run_record(
            run_id.as_str(),
            &dag_id,
            "running",
            started_at.clone(),
            None,
            node_total,
            0,
            0,
            0,
            0,
            None,
        )));

        Ok(Registration::Fresh(FreshRun {
            run_id: run_id.clone(),
            shared: WikiShared {
                gates: Arc::clone(&self.gates),
                audit: Arc::clone(&self.audit),
                telemetry: Arc::clone(&self.telemetry),
                cancelled: flag,
                cancel,
                run_id,
                cpu_task_kind: self.config.cpu_task_kind,
                snapshot: Arc::clone(&snapshot),
                finished,
                dag_id,
                started_at,
                node_total,
                retry_budget: Arc::new(AtomicU32::new(self.config.max_retry_budget)),
                retry_budget_limit: self.config.max_retry_budget,
                breaker: self.breaker.clone(),
                chunked: Arc::clone(&self.chunked),
                cpu_chunk_size: self.config.cpu_chunk_size,
            },
            state: WikiState { snapshot },
        }))
    }
}

/// 注册结果 —— 幂等命中 vs 新建运行
enum Registration {
    /// 幂等命中：返回既有 `run_id`（不新建句柄/快照/审计，也不 spawn 驱动任务）
    Hit(WorkflowRunId),
    /// 新建运行：携带驱动共享面与记账面
    Fresh(FreshRun),
}

/// 新建运行的驱动入参（注册成功后的全部句柄）
struct FreshRun {
    run_id: WorkflowRunId,
    shared: WikiShared,
    state: WikiState,
}

/// 驱动一次运行至终局并记账（`tokio::spawn` 的整段终局体）。
///
/// # WHY 抽成自由函数
/// 终局记账是纯 owned 数据 + 一次内核 await，与端口实例无共享借用；抽出来后
/// `submit` 只剩「建图 → 注册 → 派发」三步，长度回到红线以内。
async fn drive_run(
    graph: DagGraph,
    dag_nodes: DagNodes,
    shared: WikiShared,
    mut state: WikiState,
    max_parallel: usize,
    deadline: tokio::time::Instant,
) {
    let report = run_dag::<NodeId, NodeCtx, WorkflowOutput, WorkflowError, WikiDriver>(
        graph,
        &dag_nodes,
        &shared,
        &mut state,
        DagConfig {
            max_parallel,
            deadline: Some(deadline),
            cancel: Some(shared.cancel.clone()),
        },
    )
    .await;
    // 保险丝出口归一(评审 I1):取消 / 运行级 deadline(TimedOut)两条路径上,
    // 在飞 future 被 drop、未派发节点留非终态——内核 `blocked` 只覆盖排空
    // 出口,Halt/派发顶断出口的残留此前无归一、无审计行,且被终局计数
    // 忽略(可把超时运行误报为 Succeeded/Partial)。
    let cancelled = shared.cancelled.load(Ordering::Relaxed);
    let timed_out = matches!(report.exit, DagExit::TimedOut { .. });
    if cancelled || timed_out {
        let (terminal, wire, error): (WorkflowNodeState, &str, Option<String>) = if cancelled {
            (WorkflowNodeState::Cancelled, "cancelled", None)
        } else {
            (
                WorkflowNodeState::Failed,
                "failed",
                Some("workflow deadline exceeded".to_string()),
            )
        };
        let mut snapshot = state.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        for dag_node in &dag_nodes {
            let Some(track) = snapshot.nodes.get_mut(&dag_node.id) else {
                continue;
            };
            if matches!(
                track.state,
                WorkflowNodeState::Pending
                    | WorkflowNodeState::Ready
                    | WorkflowNodeState::Running
                    | WorkflowNodeState::RetryWait
            ) {
                track.state = terminal;
                track.error = error.clone();
                // 终态审计行:此前这些节点在保险丝出口上完全无行
                shared.sink().record_node(
                    &dag_node.data.spec,
                    wire,
                    dag_node.data.attempts.load(Ordering::Relaxed),
                    None,
                    None,
                    error.clone(),
                    // 保险丝出口（取消 / 运行级 deadline）不经 handler
                    None,
                );
            }
        }
    }
    // 终局:节点计数 → 运行状态 → 快照/审计/遥测/完成标记
    let (run_state, counts) = {
        let mut snapshot = state.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        let mut succeeded = 0u32;
        let mut failed = 0u32;
        let mut skipped = 0u32;
        let mut node_cancelled = 0u32;
        for track in snapshot.nodes.values() {
            match track.state {
                WorkflowNodeState::Succeeded => succeeded += 1,
                WorkflowNodeState::Failed => failed += 1,
                WorkflowNodeState::Skipped => skipped += 1,
                WorkflowNodeState::Cancelled => node_cancelled += 1,
                _ => {}
            }
        }
        let run_state = derive_run_state(cancelled, succeeded, failed, skipped, node_cancelled);
        snapshot.run_state = run_state;
        snapshot.finished_at = Some(chrono::Utc::now().to_rfc3339());
        (run_state, (succeeded, failed, skipped, node_cancelled))
    };
    shared.audit.submit(AuditEvent::Run(run_record(
        shared.run_id.as_str(),
        &shared.dag_id,
        run_state_wire(run_state),
        shared.started_at.clone(),
        Some(chrono::Utc::now().to_rfc3339()),
        shared.node_total,
        counts.0,
        counts.1,
        counts.2,
        counts.3,
        None,
    )));
    shared
        .telemetry
        .record_run_finished(run_state_wire(run_state));
    // 置完成标记:RunRegistry 满载驱逐的判定依据
    shared.finished.store(true, Ordering::Relaxed);
}

impl WorkflowPort for WikiWorkflowPort {
    fn submit<'a>(
        &'a self,
        submission: WorkflowSubmission,
    ) -> ContractBoxFuture<'a, Result<WorkflowRunId, WorkflowError>> {
        // 调度 span(P2-4):run_id 在 future 内生成,故先声明 Empty 再 record
        let span = tracing::info_span!(
            "wiki_workflow_submit",
            dag_id = %submission.spec.id,
            run_id = tracing::field::Empty,
        );
        let span_inner = span.clone();
        Box::pin(
            async move {
                let (graph, dag_nodes) =
                    Self::build_graph_and_nodes(&submission, self.config.aging_tick_threshold)?;

                let node_total = dag_nodes.len() as u32;
                let fresh = match self.register_run(&submission, node_total)? {
                    Registration::Hit(existing) => {
                        span_inner.record("run_id", existing.as_str());
                        // 命中既有运行：不新建句柄/快照/审计，也不 spawn 驱动任务
                        return Ok(existing);
                    }
                    Registration::Fresh(fresh) => fresh,
                };
                span_inner.record("run_id", fresh.run_id.as_str());
                // deadline 钳下界 1ms(防零/负时长),不钳上界——短 deadline 是
                // 运行级超时保险丝的合法配置(评审 I1 测试钉住该路径)
                let deadline = tokio::time::Instant::now()
                    + self.config.run_timeout.max(Duration::from_millis(1));

                let run_id = fresh.run_id.clone();
                tokio::spawn(drive_run(
                    graph,
                    dag_nodes,
                    fresh.shared,
                    fresh.state,
                    self.config.max_parallel,
                    deadline,
                ));
                Ok(run_id)
            }
            .instrument(span),
        )
    }

    fn cancel<'a>(
        &'a self,
        run_id: WorkflowRunId,
    ) -> ContractBoxFuture<'a, Result<(), WorkflowError>> {
        Box::pin(async move {
            let handle = {
                let registry = self.registry.lock().unwrap_or_else(|e| e.into_inner());
                registry.runs.get(&run_id).map(|handle| {
                    (
                        handle.cancel.clone(),
                        Arc::clone(&handle.flag),
                        Arc::clone(&handle.finished),
                    )
                })
            };
            let Some((cancel, flag, finished)) = handle else {
                return Err(WorkflowError::InvalidInput(format!(
                    "unknown run: {}",
                    run_id.as_str()
                )));
            };
            // 已完成运行:幂等成功（取消语义不反转终态）
            if finished.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.telemetry.cancel_requests.inc();
            // 先置协作旗标（任务回读看见）,再取消内核令牌
            flag.store(true, Ordering::Relaxed);
            cancel.cancel();
            Ok(())
        })
    }

    fn snapshot<'a>(
        &'a self,
        run_id: WorkflowRunId,
    ) -> ContractBoxFuture<'a, Result<WorkflowSnapshot, WorkflowError>> {
        Box::pin(async move {
            let snapshot_arc = self.snapshot_of(&run_id)?;
            let data = snapshot_arc.lock().unwrap_or_else(|e| e.into_inner());
            let mut nodes: Vec<WorkflowNodeSnapshot> = data
                .nodes
                .iter()
                .map(|(node_id, track)| WorkflowNodeSnapshot {
                    node_id: node_id.clone(),
                    state: track.state,
                    attempts: track.attempts,
                    error: track.error.clone(),
                })
                .collect();
            // 确定性排序:snapshot 是观测面,排序键 = node_id 字符串
            nodes.sort_by(|a, b| a.node_id.as_str().cmp(b.node_id.as_str()));
            Ok(WorkflowSnapshot {
                run_id,
                state: data.run_state,
                nodes,
                started_at: Some(data.started_at.clone()),
                finished_at: data.finished_at.clone(),
            })
        })
    }
}
