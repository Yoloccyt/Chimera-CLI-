//! 数据管道与数据源实现 — 后台事件聚合、系统资源采集与测试桩
//!
//! 包含 [`DataPipeline`](后台事件聚合管道)、[`SysMetricsCollector`](系统资源采集器)、
//! [`StubDataSource`](测试桩数据源)以及辅助函数。
//!
//! 对应架构层:L10 Interface

use chrono::Utc;
use nexus_contracts::{Quest, Task, TaskStatus, ThinkingMode};
use nexus_events::{EventMetadata, NexusEvent};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};

use super::metrics_history::MetricsHistory;
use super::resource_history::MetricSample;
use super::snapshot::{
    AsaInterventionSummary, BudgetMetrics, DataSnapshot, DataSourceConfig, HealthMetrics,
    MemoryMetrics, RedTeamAuditSummary, SecurityState, SkepticVetoSummary, TuiDataSource,
};
use super::sync::*;
use crate::error::TuiError;
use crate::subscriber::EventSubscriber;
use crate::types::{CpuMetrics, DiskMetrics, MemMetrics, NetworkMetrics, SystemMetrics, TickMode};

// ============================================================
// P8 系统资源指标采集器 — SysMetricsCollector
// ============================================================

/// 系统资源指标采集器 — 通过 sysinfo 采集 OS 级 CPU/内存/磁盘/网络指标
///
/// 发布者:DataPipeline 每个 tick 调用 refresh_and_snapshot()。
/// 消费:L10 TUI ResourceMonitor / Health 面板。
///
/// # 实现说明
/// - CPU 使用率基于两次 refresh 之间的差值计算(sysinfo 的 CPU usage 需要
///   至少两次采样才能计算差值)
/// - 首次调用返回全零(无历史基准),后续调用返回实际差值
/// - 网络速率基于两次采样的累计值差值与时间间隔计算
/// - 磁盘 I/O 速率在 sysinfo 0.32 中不可用(Disk 无 usage() 方法),设为 0
pub struct SysMetricsCollector {
    /// sysinfo 系统实例(持有以复用内部缓存)
    system: sysinfo::System,
    /// 网络接口集合(持有以复用内部缓存,避免每 tick 重建)
    ///
    /// WHY 复用:原实现每 tick `Networks::new_with_refreshed_list()` 重建
    /// 全部网络接口对象(评估报告 P0-2);字段化后仅 `refresh()` 增量刷新。
    networks: sysinfo::Networks,
    /// 上次采样时间(用于计算速率)
    last_sample_time: Instant,
    /// 上次累计接收字节(网络)
    last_rx_bytes: u64,
    /// 上次累计发送字节(网络)
    last_tx_bytes: u64,
}

impl SysMetricsCollector {
    /// 创建新的系统资源采集器
    pub fn new() -> Self {
        // 性能重构 W2：不再 `System::new_all()` + `refresh_all()`（两次全量扫描，
        // 含全进程表/磁盘）。本采集器全部消费点仅 `cpus()`/`total_memory()`/…/
        // `total_swap()`（见 `refresh_and_snapshot`），**零进程依赖**；构造期各刷一次
        // CPU/内存，满足 sysinfo「至少两次采样才出非零 usage」前提。
        let mut system = sysinfo::System::new();
        system.refresh_cpu_all();
        system.refresh_memory();
        let networks = sysinfo::Networks::new_with_refreshed_list();
        let total_rx: u64 = networks.values().map(|n| n.total_received()).sum();
        let total_tx: u64 = networks.values().map(|n| n.total_transmitted()).sum();

        Self {
            system,
            networks,
            last_sample_time: Instant::now(),
            last_rx_bytes: total_rx,
            last_tx_bytes: total_tx,
        }
    }

    /// 刷新系统指标并返回快照
    ///
    /// 每个 DataPipeline tick 调用一次。首次调用后即可获得非零 CPU 值
    /// (构造时已做初始刷新)。
    pub fn refresh_and_snapshot(&mut self) -> SystemMetrics {
        self.system.refresh_cpu_all();
        self.system.refresh_memory();

        let now = Instant::now();
        let elapsed = now.duration_since(self.last_sample_time);
        let elapsed_secs = elapsed.as_secs_f64();
        self.last_sample_time = now;

        // --- CPU ---
        let cpu_count = self.system.cpus().len();
        let per_core: Vec<f32> = self
            .system
            .cpus()
            .iter()
            .map(|cpu| cpu.cpu_usage())
            .collect();
        let global_usage = if !per_core.is_empty() {
            per_core.iter().sum::<f32>() / per_core.len() as f32
        } else {
            0.0
        };
        let cpu = CpuMetrics {
            global_usage,
            per_core_usage: per_core,
            core_count: cpu_count,
        };

        // --- 内存 ---
        let total_mem = self.system.total_memory();
        let used_mem = self.system.used_memory();
        let available_mem = self.system.available_memory();
        let usage_percent = if total_mem > 0 {
            (used_mem as f32 / total_mem as f32) * 100.0
        } else {
            0.0
        };
        let swap_total = self.system.total_swap();
        let swap_used = self.system.used_swap();
        let memory = MemMetrics {
            total_bytes: total_mem,
            used_bytes: used_mem,
            available_bytes: available_mem,
            usage_percent,
            swap_total_bytes: swap_total,
            swap_used_bytes: swap_used,
        };

        // --- 磁盘 ---
        let disk = DiskMetrics::default();

        // --- 网络 ---
        // 复用持有实例,仅增量刷新(避免每 tick 重建全部网络接口对象)
        self.networks.refresh();
        let current_rx: u64 = self.networks.values().map(|n| n.total_received()).sum();
        let current_tx: u64 = self.networks.values().map(|n| n.total_transmitted()).sum();
        let (rx_rate, tx_rate) = if elapsed_secs > 0.0 {
            let rx = ((current_rx.saturating_sub(self.last_rx_bytes)) as f64 / elapsed_secs) as u64;
            let tx = ((current_tx.saturating_sub(self.last_tx_bytes)) as f64 / elapsed_secs) as u64;
            (rx, tx)
        } else {
            (0, 0)
        };
        self.last_rx_bytes = current_rx;
        self.last_tx_bytes = current_tx;
        let network = NetworkMetrics {
            rx_bytes_per_sec: rx_rate,
            tx_bytes_per_sec: tx_rate,
            total_rx_bytes: current_rx,
            total_tx_bytes: current_tx,
        };

        SystemMetrics {
            cpu,
            memory,
            disk,
            network,
        }
    }
}

impl Default for SysMetricsCollector {
    fn default() -> Self {
        Self::new()
    }
}

/// 内存桩数据源 — 返回包含示例 Quest 与 Budget 数据的快照
///
/// WHY: TUI 默认启动时不强制要求真实 event-bus 连接；提供一个无依赖的
/// 桩实现，使 `TuiApp::new` 保持向后兼容，同时让 demo/stub 模式也能展示
/// 有意义的数据，而不是空面板。
#[derive(Debug, Default, Clone)]
pub struct StubDataSource {
    config: DataSourceConfig,
}

impl StubDataSource {
    /// 创建新的示例桩数据源
    pub fn new() -> Self {
        Self::default()
    }

    /// 使用指定数据源配置创建示例桩数据源(P4.3)
    ///
    /// WHY:让默认 `TuiApp::new` 路径同样尊重 `TuiConfig.tick_interval_ms`,
    /// 保证 "TuiConfig 驱动数据源 tick" 在桩模式下与生产管道行为一致,
    /// 而非仅在 CLI 实时管道生效。
    pub fn with_config(config: DataSourceConfig) -> Self {
        Self { config }
    }
}

impl TuiDataSource for StubDataSource {
    fn snapshot(&self) -> Result<Arc<DataSnapshot>, TuiError> {
        let mut snapshot = DataSnapshot::default();

        snapshot.quest_list.push(Quest {
            quest_id: "stub-q1".into(),
            title: "Demo Quest".into(),
            tasks: vec![
                Task {
                    task_id: "stub-t1".into(),
                    description: "completed demo task".into(),
                    status: TaskStatus::Completed,
                    dependencies: vec![],
                },
                Task {
                    task_id: "stub-t2".into(),
                    description: "pending demo task".into(),
                    status: TaskStatus::Pending,
                    dependencies: vec![],
                },
            ],
            thinking_mode: ThinkingMode::Standard,
            checkpoint_id: None,
            priority: 128,
        });

        snapshot.budget_metrics = BudgetMetrics {
            total_consumption: 350.0,
            remaining_budget: 650.0,
            utilization_rate: 0.35,
            current_tier: "High".into(),
            coefficient: 1.0,
            is_exceeded: false,
            alert: None,
        };

        snapshot.memory_metrics = MemoryMetrics {
            hit_rate_percent: 87.5,
            evictions: 12,
            context_window_size: 4096,
            compressed_ratio: 0.72,
            cache_hits: 120,
            cache_misses: 18,
            tier: "L1".into(),
        };

        snapshot.security_state = SecurityState {
            active_vetoes: vec![SkepticVetoSummary {
                quest_id: "stub-q1".into(),
                veto_reason: "demo veto".into(),
                frozen_capabilities: vec!["demo-cap".into()],
                timestamp: Utc::now(),
            }],
            recent_audits: vec![RedTeamAuditSummary {
                vulnerability_type: "prompt_injection".into(),
                failed_probes: 1,
                total_probes: 10,
                detection_rate: 0.1,
                remediation_suggestion: "add input validation".into(),
                timestamp: Utc::now(),
            }],
            recent_interventions: vec![AsaInterventionSummary {
                operation_id: "stub-op".into(),
                action: "Warn".into(),
                safety_score: 0.6,
                block_reason: None,
                timestamp: Utc::now(),
            }],
            frozen_capabilities: vec!["demo-cap".into()],
            // R-05:stub 无违规,如实置 0(事件流派生计数,不伪造非零)
            sandbox_violation_count: 0,
        };

        snapshot.health_metrics = HealthMetrics {
            events_per_second: 42.0,
            slow_consumer_count: 1,
            average_latency_ms: 15.5,
            health_score: HealthMetrics::compute_health_score(1),
        };

        snapshot.budget_history = vec![30, 32, 35, 33, 36, 38, 35];
        snapshot.memory_history = vec![80, 82, 85, 83, 86, 88, 87];
        snapshot.event_rate_history = vec![30, 35, 40, 38, 42, 45, 42];

        snapshot.decay_metrics = crate::types::DecayMetrics {
            coefficient: 0.85,
            recent_events: vec!["capability_frozen:cap-1".into()],
            cycle_start: Some(Utc::now()),
            // P2-11: stub 数据源默认 fallback_count_delta = 0(无 learner 异常)
            fallback_count_delta: 0,
        };
        snapshot.decay_history = vec![1000, 980, 950, 920, 880, 860, 850];

        snapshot.router_metrics = crate::types::RouterMetrics {
            kvbsr_stats: crate::types::RouterStatsInfo {
                hit_rate: 0.87,
                p50_latency_us: 120,
                p95_latency_us: 480,
                p99_latency_us: 950,
                hot_capabilities: vec![("search".into(), 42), ("read_file".into(), 28)],
            },
            sesa_stats: crate::types::RouterStatsInfo {
                hit_rate: 0.72,
                p50_latency_us: 200,
                p95_latency_us: 800,
                p99_latency_us: 1500,
                hot_capabilities: vec![("activate".into(), 15)],
            },
            faae_stats: crate::types::RouterStatsInfo {
                hit_rate: 0.91,
                p50_latency_us: 60,
                p95_latency_us: 280,
                p99_latency_us: 650,
                hot_capabilities: vec![("tool_call".into(), 88)],
            },
        };

        snapshot.mcp_nodes = vec![
            crate::types::McpNodeStatus {
                node_id: "mcp-node-1".into(),
                status: crate::types::NodeStatus::Online,
                throughput: 120,
                last_seen: Some(Utc::now()),
            },
            crate::types::McpNodeStatus {
                node_id: "mcp-node-2".into(),
                status: crate::types::NodeStatus::Degraded,
                throughput: 45,
                last_seen: Some(Utc::now()),
            },
        ];

        snapshot.chtc_state = crate::types::ChtcState {
            adapters: vec![
                crate::types::ChtcAdapterInfo {
                    adapter_id: "vscode-ext".into(),
                    adapter_type: "vscode".into(),
                    compatibility_score: 95,
                    recent_requests: vec![("tool_call".into(), 42)],
                    is_online: true,
                },
                crate::types::ChtcAdapterInfo {
                    adapter_id: "jetbrains-plugin".into(),
                    adapter_type: "jetbrains".into(),
                    compatibility_score: 88,
                    recent_requests: vec![("tool_call".into(), 18)],
                    is_online: true,
                },
            ],
        };

        // Arc 共享事件流:写时复制追加(默认快照 Arc 强计数为 1,make_mut 免拷贝)
        Arc::make_mut(&mut snapshot.latest_events).push_back(NexusEvent::CacheHit {
            metadata: EventMetadata::new("stub"),
            cache_key: "demo".into(),
        });

        Ok(Arc::new(snapshot))
    }

    fn config(&self) -> &DataSourceConfig {
        &self.config
    }
}

/// 本 tick 是否需要用最新 deque 重建 `latest_events` 快照（性能重构 D6）。
///
/// 谓词覆盖**两类会让 deque 内容变化的动作**：push（`events_this_tick`）与
/// trim（`trimmed_this_tick`）。今天 trim 只在有新事件入队后才可达（长度只在
/// push 后增长），所以两个条件在现网等价；但"只有新事件才重建"若写死成单一
/// 条件，任何后来加入的**非 push 型淘汰**（时间窗、按字节裁剪）都会让快照静默
/// 停留在旧内容上——面板显示的是上一批事件，而且没有任何测试会红。
/// 把等价关系显式写成两个入参，等于把这个坑从"注释里的未来"变成判据。
///
/// 无变化时复用上份 `Arc`，避免旧实现 `!deque.is_empty()` 那种失效（首次事件后
/// deque 永不为空 ⇒ 每 tick 全量 clone，实测 256 条 = 24.36 µs，见
/// `benches/data_pipeline_bench.rs` 的 `snapshot_swap_segment/256`）。
///
/// WHY 抽为纯函数：`pipeline.rs` 的后台循环难以直接单测，把守卫条件下沉为可
/// 表驱动断言的纯函数（事件驱动快照的**唯一判定入口**）。
fn should_replace_event_snapshot(events_this_tick: usize, trimmed_this_tick: usize) -> bool {
    events_this_tick > 0 || trimmed_this_tick > 0
}

/// 数据管道 — 后台聚合事件并生成统一快照
///
/// WHY:将事件订阅、去重、状态同步与快照生成封装为独立生命周期，
/// 让 TUI 主循环只读 `DataSnapshot`，不直接处理 event-bus 细节。
#[derive(Debug)]
pub struct DataPipeline {
    config: DataSourceConfig,
    task: Mutex<Option<JoinHandle<()>>>,
    subscriber: Arc<Mutex<Option<EventSubscriber>>>,
    // P2 性能(P-1):内部存储 Arc<DataSnapshot>,每 tick 构建新快照后原子 swap。
    // WHY 读取方(事件循环 update / 导出 / metrics_dashboard)仅做引用计数递增,
    // 不再每帧整包深拷贝 latest_events / 历史曲线(原实现 `guard.clone()`)。
    snapshot: Arc<Mutex<Arc<DataSnapshot>>>,
}

impl DataPipeline {
    /// 创建数据管道并启动后台聚合任务
    ///
    /// # 参数
    /// - `subscriber`: 已订阅 event-bus 的事件订阅者
    /// - `config`: 数据源配置，包含 tick 间隔与容量限制
    pub fn new(subscriber: EventSubscriber, config: DataSourceConfig) -> Self {
        Self::new_internal(subscriber, config, None)
    }

    /// 创建数据管道并接入指标历史持久化层(Concord T1.6,P4② 接线)
    ///
    /// 与 `new` 的差异:后台循环额外承担两项历史职责(均在慢同步节奏上,
    /// 不占用每 250ms tick 的关键路径):
    /// - 每 1s 将最新 CPU/内存采样幂等写入 SQLite(fire-and-forget 后台任务,
    ///   §4.4 #7 幂等操作失败仅记日志);
    /// - 每 30s 以 200ms 预算回填持久化历史到快照(R7:超时保持上次回填降级)。
    pub fn new_with_history(
        subscriber: EventSubscriber,
        config: DataSourceConfig,
        history: Arc<MetricsHistory>,
    ) -> Self {
        Self::new_internal(subscriber, config, Some(history))
    }

    /// 共享构造内核:`history=None` 即经典无持久化管道(零行为变化)
    fn new_internal(
        subscriber: EventSubscriber,
        config: DataSourceConfig,
        history: Option<Arc<MetricsHistory>>,
    ) -> Self {
        let snapshot = Arc::new(Mutex::new(Arc::new(DataSnapshot::default())));
        let snapshot_clone = Arc::clone(&snapshot);
        // 感知延迟优化(§7.7 设计,2026-09-13):订阅者事件唤醒句柄——
        // 必须在 subscriber 被包进 Mutex 之前提取。
        let event_notify = subscriber.notify_handle();
        let subscriber = Arc::new(Mutex::new(Some(subscriber)));
        let subscriber_clone = Arc::clone(&subscriber);
        let tick_ms = config.tick_interval_ms;
        let eco_tick_ms = config.eco_tick_interval_ms;
        let event_backlog_threshold = config.event_backlog_threshold;
        let max_event_history = config.max_event_history;
        let max_chat_messages = config.max_chat_messages;
        let max_quest_list_size = config.max_quest_list_size;
        let max_history_len = config.max_history_len;
        let max_security_summaries = config.max_security_summaries;
        let max_frozen_capabilities = config.max_frozen_capabilities;
        let snapshot_interval_s = config.snapshot_interval_s;
        let max_snapshots = config.max_snapshots;
        // Concord T1.7:预算指标陈旧判定的 ttl(消费 DataSourceConfig 字段)
        let budget_ttl_ms = config.budget_metrics_ttl_ms;

        let task = tokio::spawn(async move {
            let mut current_tick_ms = tick_ms;
            let mut eco_countdown: u32 = 0;
            let mut tick_mode = TickMode::Normal;
            let mut quest_sync = QuestSync::new();
            let mut budget_sync = BudgetSync::new();
            let mut memory_sync = MemorySync::new();
            let mut security_sync = SecuritySync::new();
            let mut health_sync = HealthSync::new(max_history_len);
            let mut decay_sync = DecaySync::new();
            let mut router_sync = RouterSync::new();
            let mut mcp_nodes_sync = McpNodesSync::new();
            let mut chtc_sync = ChtcSync::new();
            let mut osa_sync = OsaSync::new();
            let mut clv_sync = ClvSync::new();
            let mut chat_sync = ChatSync::new(max_chat_messages);
            let mut action_feedback_sync = ActionFeedbackSync::new();
            let mut critical_dropped_sync = CriticalDroppedSync::new();
            // PS-2(F-1):协议握手回执同步器(ADR-082)
            let mut handshake_sync = HandshakeSync::new();
            // PS-2(F-6):子代理任务失败聚合(AgentTaskFailed,Critical)
            let mut agent_failure_sync = AgentFailureSync::new();
            // PS-2 批次1:议会数据(取代 L10→L8 越层直调)
            let mut parliament_sync = ParliamentSync::new();
            // PS-2 批次2:GQEP 超时统计(取代 L10→L7 越层直调)
            let mut gqep_timeout_sync = GqepTimeoutSync::new();
            let mut sys_collector: Option<SysMetricsCollector> = None;
            // Arc 共享事件流:无新事件 tick 时快照直接共享 Arc(零拷贝),
            // 有事件 tick 写时复制后替换(评估报告 P0-2)
            let mut latest_events: Arc<VecDeque<NexusEvent>> = Arc::new(VecDeque::new());
            // tick 内临时累积缓冲(事件消费后写入,本 tick 结束时整体替换为 Arc)
            let mut latest_event_deque: VecDeque<NexusEvent> = VecDeque::new();

            let mut budget_history: VecDeque<u64> = VecDeque::with_capacity(max_history_len);
            let mut memory_history: VecDeque<u64> = VecDeque::with_capacity(max_history_len);
            let mut event_rate_history: VecDeque<u64> = VecDeque::with_capacity(max_history_len);
            let mut decay_history: VecDeque<u64> = VecDeque::with_capacity(max_history_len);
            let mut sys_metrics_history: VecDeque<u64> = VecDeque::with_capacity(max_history_len);
            // F-39 喂数接线:网络速率历史(重 tick 与 sysinfo 采集同节奏推进,
            // KB/s —— 渲染端与瞬时值 /1024 口径一致)
            let mut net_rx_history: VecDeque<u64> = VecDeque::with_capacity(max_history_len);
            let mut net_tx_history: VecDeque<u64> = VecDeque::with_capacity(max_history_len);

            let mut timeline_snapshots: VecDeque<crate::types::TimelineSnapshot> =
                VecDeque::with_capacity(max_snapshots);
            let mut total_event_count: u64 = 0;
            let mut events_since_last_snapshot: u64 = 0;
            let mut last_timeline_snapshot: chrono::DateTime<chrono::Utc> = chrono::Utc::now();
            // 快照生成号:每 tick 递增,供 TuiApp::update 跳过无变化帧的字段拷贝
            let mut revision: u64 = 0;

            // === Concord T1.6(P4②):指标历史同步器状态 ===
            // 慢同步节奏:每 4 个 tick(250ms×4=1s)执行一次持久化(R7 缓解,
            // 避免 SQLite 写放大占用 250ms tick 预算);计数从 4 起步使首 tick
            // 即完成首次回填+采样,测试与重启场景即时可见。
            let mut history_slow_counter: u32 = HISTORY_SLOW_EVERY;
            // 上次成功回填时刻(None = 尚未回填,下个慢 tick 立即执行)
            let mut last_backfill: Option<Instant> = None;
            // 回填缓存:成功后驻留,超时/失败时保持上次结果(优雅降级)
            let mut cpu_backfill: Vec<MetricSample> = Vec::new();
            let mut mem_backfill: Vec<MetricSample> = Vec::new();
            // FC-C(2026-09-06 复评):刷新请求挂起标志 —— 消费到
            // RefreshStateRequested 后跳过一次休眠,立即重建快照并递增
            // revision(事件丢失/Lagged 后的对齐语义)。
            let mut refresh_pending = false;
            // 感知延迟优化(§7.7,2026-09-13):事件驱动即时 tick 状态
            // - is_light_tick:事件唤醒的 tick 只做数据新鲜化,跳过按 tick 语义
            //   的副作用(趋势 history/sys 采样/慢同步计数,见循环体内标注)
            // - last_tick_at:唤醒 tick 的真实 elapsed 供 eps 修正
            // - last_sys_metrics:最近系统采样(轻量 tick 复用,避免 sysinfo
            //   高频采集)
            let mut is_light_tick = false;
            let mut last_tick_at = Instant::now();
            let mut last_sys_metrics: Option<SystemMetrics> = None;

            loop {
                // FC-C:刷新挂起时跳过本次休眠(立即 tick);其余按节拍休眠。
                // 感知延迟优化(§7.7):Normal 模式下 select! 等待「定时到期」或
                // 「事件到达」——事件到达即唤醒(不等剩余间隔),把「事件 → 快照」
                // 最坏等待从 ~250ms 压到毫秒级。
                // Eco(背压降频)模式不启用唤醒:背压时事件风暴会打破节流,
                // 保持 1s 纯定时节奏(决策记录于 §7.7)。
                if refresh_pending {
                    refresh_pending = false;
                } else if matches!(tick_mode, TickMode::Normal) {
                    tokio::select! {
                        _ = time::sleep(Duration::from_millis(current_tick_ms)) => {
                            is_light_tick = false;
                        }
                        _ = event_notify.notified() => {
                            is_light_tick = true;
                        }
                    }
                } else {
                    time::sleep(Duration::from_millis(current_tick_ms)).await;
                    is_light_tick = false;
                }

                // Concord T1.6:块作用域限定 subscriber guard 生命周期(同快照
                // guard 理由:历史回填 .await 要求循环内无存活 MutexGuard)。
                // v3.5 G-48 分解:该形状收进 `Self::drain_events`（非 async 函数，
                // guard 止于函数返回）⇒ 循环体内不再出现任何加锁表达式。
                let Some(events) = Self::drain_events(&subscriber_clone) else {
                    break;
                };

                let (last_quest_idx, last_budget_idx) = Self::last_update_indices(&events);

                let events_this_tick = events.len();
                for (idx, event) in events.into_iter().enumerate() {
                    // FC-C(2026-09-06 复评):刷新请求 → 置挂起标志,下一循环
                    // 跳过休眠立即重建快照(revision 随 tick 递增,下游 update
                    // 感知新 revision 后重新对齐)。
                    if matches!(event, NexusEvent::RefreshStateRequested { .. }) {
                        refresh_pending = true;
                    }
                    let is_deduped_quest = matches!(&event, NexusEvent::QuestListUpdated { .. })
                        && Some(idx) != last_quest_idx;
                    let is_deduped_budget =
                        matches!(&event, NexusEvent::BudgetMetricsUpdated { .. })
                            && Some(idx) != last_budget_idx;

                    if !is_deduped_quest && !is_deduped_budget {
                        quest_sync.apply_event(&event);
                        budget_sync.apply_event(&event);
                    }
                    memory_sync.apply_event(&event);
                    security_sync.apply_event(
                        &event,
                        max_security_summaries,
                        max_frozen_capabilities,
                    );
                    health_sync.apply_event(&event);
                    decay_sync.apply_event(&event);
                    router_sync.apply_event(&event);
                    mcp_nodes_sync.apply_event(&event);
                    chtc_sync.apply_event(&event);
                    osa_sync.apply_event(&event);
                    clv_sync.apply_event(&event);
                    chat_sync.apply_event(&event);
                    action_feedback_sync.apply_event(&event);
                    critical_dropped_sync.apply_event(&event);
                    handshake_sync.apply_event(&event);
                    agent_failure_sync.apply_event(&event);
                    parliament_sync.apply_event(&event);
                    gqep_timeout_sync.apply_event(&event);
                    // P2 性能(P-1):事件由 `events` 所有权转移,不再逐条 clone
                    latest_event_deque.push_back(event);
                }

                // 与 `while len > max { pop_front }` 等价；顺带把淘汰条数算出来当判据入参
                let trimmed_this_tick = latest_event_deque.len().saturating_sub(max_event_history);
                latest_event_deque.drain(..trimmed_this_tick);
                // 事件累积窗口语义(事件驱动分批,2026-09-13):此前 deque 每批
                // 替换 latest_events 后清空——事件唤醒使突发被分批消费,批间
                // 替换会吞掉前批事件(突发完整性破坏)。改为 deque **累积**
                // (max_event_history 有界截断)+ 克隆替换:latest_events 始终
                // =「最近 max_event_history 条事件」,与 EventStream 面板语义一致。
                // WHY clone 而非 move:deque 残留继续累积(跨 tick 合并)。
                // 守卫的两个入参理由见 `should_replace_event_snapshot`
                if should_replace_event_snapshot(events_this_tick, trimmed_this_tick) {
                    latest_events = Arc::new(latest_event_deque.clone());
                }

                // 感知延迟:唤醒 tick 的真实间隔可能远小于配置 tick_ms(事件到达
                // 即唤醒),eps 用真实 elapsed 计算避免被系统性低估(max(1) 防除零)
                let real_elapsed_ms = last_tick_at.elapsed().as_millis() as u64;
                let eps_input_ms = if is_light_tick {
                    real_elapsed_ms.max(1)
                } else {
                    tick_ms
                };
                let eps = health_sync.compute_events_per_second(events_this_tick, eps_input_ms);
                let budget = budget_sync.metrics();
                // Concord T1.7:每 tick 比对最后更新时刻与 ttl → 陈旧标志
                // (budget_metrics_ttl_ms 消费点,M0 TODO 闭环)
                let budget_stale = budget_is_stale(
                    budget_sync.last_update_ms(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                    budget_ttl_ms,
                );
                let memory = memory_sync.metrics();
                let decay = decay_sync.metrics();

                total_event_count += events_this_tick as u64;
                events_since_last_snapshot += events_this_tick as u64;

                // === 轻量 tick 副作用保护(感知延迟优化,§7.7 时间语义) ===
                // 事件唤醒的轻量 tick 只做「数据新鲜化」(syncers + 重建快照),
                // 跳过全部按 tick 语义的副作用,避免高频唤醒破坏既有节奏:
                // - 趋势 history 保持 250ms 粒度(高频点会稀释 64 点时间窗口)
                // - sys 采样保持其内部节奏(sysinfo 采集有真实成本)
                // - 慢同步计数不递增(SQLite 持久化节奏不变,防写放大)
                let sys_metrics = if is_light_tick {
                    // 复用上次采样;首个 tick 即被唤醒的兜底:现场采样一次
                    match &last_sys_metrics {
                        Some(m) => m.clone(),
                        None => {
                            let m = sys_collector
                                .get_or_insert_with(SysMetricsCollector::new)
                                .refresh_and_snapshot();
                            last_sys_metrics = Some(m.clone());
                            m
                        }
                    }
                } else {
                    push_history(
                        &mut budget_history,
                        (budget.utilization_rate * 100.0) as u64,
                        max_history_len,
                    );
                    push_history(
                        &mut memory_history,
                        memory.hit_rate_percent as u64,
                        max_history_len,
                    );
                    push_history(&mut event_rate_history, eps as u64, max_history_len);
                    push_history(
                        &mut decay_history,
                        (decay.coefficient * 1000.0) as u64,
                        max_history_len,
                    );

                    let sys_collector = sys_collector.get_or_insert_with(SysMetricsCollector::new);
                    let m = sys_collector.refresh_and_snapshot();
                    push_history(
                        &mut sys_metrics_history,
                        (m.cpu.global_usage * 10.0) as u64,
                        max_history_len,
                    );
                    // F-39:网络速率与 CPU 同点喂数(同一 sysinfo 采样内推入,
                    // 节奏天然对齐;轻量 tick 复用上次采样故不重复推点)
                    push_history(
                        &mut net_rx_history,
                        m.network.rx_bytes_per_sec / 1024,
                        max_history_len,
                    );
                    push_history(
                        &mut net_tx_history,
                        m.network.tx_bytes_per_sec / 1024,
                        max_history_len,
                    );
                    last_sys_metrics = Some(m.clone());
                    m
                };

                let quest_list = truncate_quests(quest_sync.quests(), max_quest_list_size);
                let paused_quest_count = quest_sync.paused_quest_count();
                let health_sync_metrics = health_sync.metrics();
                let health = HealthMetrics {
                    events_per_second: eps,
                    health_score: HealthMetrics::compute_health_score_with_backlog(
                        health_sync_metrics.slow_consumer_count,
                        quest_list.len(),
                    ),
                    ..health_sync_metrics
                };

                let now = chrono::Utc::now();
                let elapsed_secs = now
                    .signed_duration_since(last_timeline_snapshot)
                    .num_seconds();
                if elapsed_secs >= snapshot_interval_s as i64 {
                    let rate = if elapsed_secs > 0 {
                        events_since_last_snapshot / elapsed_secs as u64
                    } else {
                        0
                    };
                    let timeline_entry = crate::types::TimelineSnapshot {
                        timestamp: now,
                        event_count: total_event_count,
                        event_rate: rate,
                        budget_utilization: budget.utilization_rate,
                        health_score: health.health_score,
                        decay_coefficient: decay.coefficient,
                    };
                    timeline_snapshots.push_back(timeline_entry);
                    while timeline_snapshots.len() > max_snapshots {
                        // VecDeque 队首丢弃 O(1)(原 Vec::remove(0) 为 O(n))
                        timeline_snapshots.pop_front();
                    }
                    last_timeline_snapshot = now;
                    events_since_last_snapshot = 0;
                }

                // === Concord T1.6:历史慢同步(1s 节奏;未接线时零开销) ===
                // 轻量 tick 不递增计数(SQLite 写节奏与事件频率解耦,防写放大)
                if let Some(h) = history.as_ref() {
                    if !is_light_tick {
                        history_slow_counter += 1;
                    }
                    if history_slow_counter >= HISTORY_SLOW_EVERY {
                        history_slow_counter = 0;
                        let now_ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0);
                        // 采样写入:幂等 INSERT(ON CONFLICT REPLACE),fire-and-forget
                        // 后台任务(§4.4 #7:幂等操作失败仅记日志,不阻塞主循环)
                        let hw = Arc::clone(h);
                        let cpu_v = f64::from(sys_metrics.cpu.global_usage);
                        let mem_v = f64::from(sys_metrics.memory.usage_percent);
                        tokio::spawn(async move {
                            if let Err(e) = hw.insert(now_ms, "cpu_usage", cpu_v).await {
                                tracing::warn!(error = %e, "cpu_usage 历史持久化失败");
                            }
                            if let Err(e) = hw.insert(now_ms, "mem_usage", mem_v).await {
                                tracing::warn!(error = %e, "mem_usage 历史持久化失败");
                            }
                        });
                        // 回填:首个慢 tick 立即执行,此后每 30s 一次(低频全量读)
                        let backfill_due = last_backfill.is_none_or(|t| {
                            t.elapsed() >= Duration::from_secs(HISTORY_BACKFILL_SECS)
                        });
                        if backfill_due {
                            match backfill_resource_history(h, now_ms).await {
                                Some((c, m)) => {
                                    cpu_backfill = c;
                                    mem_backfill = m;
                                    last_backfill = Some(Instant::now());
                                }
                                None => {
                                    // 超时/失败:保持上次回填(R7 降级);不更新
                                    // last_backfill 使下个慢 tick 即时重试
                                    if cpu_backfill.is_empty() && mem_backfill.is_empty() {
                                        tracing::warn!("历史回填超预算或失败,本周期降级为空历史");
                                    }
                                }
                            }
                        }
                    }
                }

                // tick 时刻推进(唤醒 tick 的真实 elapsed 供 eps 修正)
                last_tick_at = Instant::now();
                revision += 1;
                let snap = DataSnapshot {
                    revision,
                    quest_list,
                    paused_quest_count,
                    latest_events: latest_events.clone(),
                    budget_metrics: budget,
                    budget_metrics_stale: budget_stale,
                    memory_metrics: memory,
                    security_state: security_sync.state(),
                    health_metrics: health,
                    budget_history: budget_history.iter().copied().collect(),
                    memory_history: memory_history.iter().copied().collect(),
                    event_rate_history: event_rate_history.iter().copied().collect(),
                    decay_metrics: decay,
                    router_metrics: router_sync.metrics(),
                    mcp_nodes: mcp_nodes_sync.nodes(),
                    chtc_state: chtc_sync.state(),
                    decay_history: decay_history.iter().copied().collect(),
                    timeline_snapshots: timeline_snapshots.iter().cloned().collect(),
                    osa_sparsity: osa_sync.sparsity(),
                    osa_context_mask: osa_sync.context_mask(),
                    osa_sparsity_history: osa_sync.sparsity_history(),
                    clv_summary: clv_sync.summary(),
                    // PROBE P0.4:HCW 召回读数(由 HcwRecallReported 事件同步)
                    recall_needle_at_8: osa_sync.recall_needle_at_8(),
                    recall_position_bias: osa_sync.recall_position_bias(),
                    recall_chain_success: osa_sync.recall_chain_success(),
                    sys_metrics,
                    sys_metrics_history: sys_metrics_history.iter().copied().collect(),
                    net_rx_history: net_rx_history.iter().copied().collect(),
                    net_tx_history: net_tx_history.iter().copied().collect(),
                    resource_cpu_backfill: cpu_backfill.clone(),
                    resource_mem_backfill: mem_backfill.clone(),
                    tick_mode,
                    chat_messages: chat_sync.messages(),
                    chat_status: chat_sync.status(),
                    action_feedback: action_feedback_sync.latest(),
                    action_feedback_seq: action_feedback_sync.seq(),
                    action_feedback_request_id: action_feedback_sync.latest_request_id(),
                    // PS-2(F-1):握手回执进快照(app 侧状态变化时上屏)
                    handshake: handshake_sync.latest(),
                    // PS-2(F-6):子代理失败聚合进快照(安全面板态势 + 状态栏告警)
                    agent_failures: agent_failure_sync.recent(),
                    agent_failure_total: agent_failure_sync.total(),
                    agent_failure_seq: agent_failure_sync.seq(),
                    // PS-2 批次1:议会数据进快照(面板只读快照,不再直调 L8)
                    parliament: parliament_sync.state(),
                    // PS-2 批次2:GQEP 超时计数进快照(面板只读快照,不再直调 L7)
                    gqep_timeouts: gqep_timeout_sync.stats(),
                    critical_event_dropped_count: critical_dropped_sync.count(),
                };
                // Concord T1.6:显式块作用域限定 guard 生命周期——本循环内存在
                // 历史回填 .await,MutexGuard(!Send)若存活至循环回边跨越 await
                // 会使 spawn future 非 Send(红线 #1:禁止持锁跨 await)。
                {
                    let mut guard = snapshot_clone.lock().unwrap_or_else(|poisoned| {
                        tracing::warn!(
                            "TUI data pipeline snapshot mutex was poisoned; recovering state"
                        );
                        poisoned.into_inner()
                    });
                    *guard = Arc::new(snap);
                }

                // Eco 判定的 backlog 代理 = **本 tick 消费的事件数**(事件率的直接
                // 度量)。WHY 非 latest_events.len():事件唤醒使消费节奏变为
                // 「更频繁、更小批」,部分消费的中间态(如 128/1000)会被误判为
                // 高积压触发 1s 降频——events_this_tick 与旧 250ms 语义等价
                // (250ms tick 下 latest_events.len() ≈ 本 tick drain 数)。
                let backlog = events_this_tick;
                let previous_mode = tick_mode;
                let (next_mode, next_countdown) =
                    eco_transition(tick_mode, eco_countdown, backlog, event_backlog_threshold);
                tick_mode = next_mode;
                eco_countdown = next_countdown;
                match (previous_mode, tick_mode) {
                    (TickMode::Normal, TickMode::Eco) => {
                        current_tick_ms = eco_tick_ms;
                        tracing::info!(
                            "DataPipeline tick mode switched to Eco (backlog={backlog} >= threshold={event_backlog_threshold})"
                        );
                    }
                    (TickMode::Eco, TickMode::Normal) => {
                        current_tick_ms = tick_ms;
                        tracing::info!(
                            "DataPipeline tick mode switched back to Normal (backlog={backlog})"
                        );
                    }
                    _ => {}
                }
            }
        });

        Self {
            config,
            task: Mutex::new(Some(task)),
            subscriber,
            snapshot,
        }
    }

    /// 非阻塞读取当前快照
    pub fn snapshot(&self) -> Arc<DataSnapshot> {
        let guard = self.snapshot.lock().unwrap_or_else(|poisoned| {
            tracing::warn!("TUI data pipeline snapshot mutex was poisoned; recovering state");
            poisoned.into_inner()
        });
        guard.clone()
    }

    /// 返回数据源配置
    pub fn config(&self) -> &DataSourceConfig {
        &self.config
    }

    /// 取走本 tick 已到达的事件；subscriber 已被 `shutdown()` 取走时返回 `None`（后台循环据此退出）。
    ///
    /// WHY 单独成函数：与 [`Self::take_locked`] 同款理由——guard 的生命周期止于本函数
    /// 返回，且本函数非 async，调用点拿到的已是 owned `Vec`，词法门与编译器都能直接
    /// 判定「不持锁跳 await」。毒化恢复语义与原逐处写法逐字一致（日志文本不变）。
    ///
    /// Phase 6B/T6B.4：整批经 `EventSubscriber::drain_all` 一次锁取走。旧写法是
    /// `while let Some(e) = sub.try_recv()` —— 每事件一次 lock/unlock，且每次放锁都给
    /// 转发任务插队 push 的机会，同一 tick 的批次边界因此不确定。
    fn drain_events(slot: &Mutex<Option<EventSubscriber>>) -> Option<Vec<NexusEvent>> {
        let mut guard = slot.lock().unwrap_or_else(|poisoned| {
            tracing::warn!("TUI data pipeline subscriber mutex was poisoned; recovering state");
            poisoned.into_inner()
        });
        let sub = guard.as_mut()?;
        Some(sub.drain_all())
    }

    /// 求同一 tick 内「最后一次」Quest/Budget 批量更新事件的下标（去重依据）。
    ///
    /// WHY 纯函数：把“同一批内重复的批量更新只保留最后一次”这条规则从 900 行的
    /// 事件循环里拿出来，既可单测，也不再随循环一起膨胀。
    fn last_update_indices(events: &[NexusEvent]) -> (Option<usize>, Option<usize>) {
        let mut quest = None::<usize>;
        let mut budget = None::<usize>;
        for (idx, event) in events.iter().enumerate() {
            match event {
                NexusEvent::QuestListUpdated { .. } => quest = Some(idx),
                NexusEvent::BudgetMetricsUpdated { .. } => budget = Some(idx),
                _ => {}
            }
        }
        (quest, budget)
    }

    /// 取走 `Mutex<Option<T>>` 内的值；guard 的生命周期止于本函数返回。
    ///
    /// WHY 单独成函数：`shutdown()` 需要先取值再 `.await`。写成
    /// `let v = self.field.lock()….take();` 时 guard 虽是语句级临时量
    ///（编译器可证不跨 await），但本仓词法门 `check_await_across_guard.py` 对
    /// 跨行方法链一律判为「guard 存活到后续 await」（SCANNER 过近似，同一处
    /// 历史上已两次被迫 re-key 豁免行号）。把取值形状收进非 async 辅助函数后，
    /// await 语句里不再出现任何加锁表达式，门与人都能直接判定「不持锁」，
    /// 两处豁免条目（`await_guard_allowlist.txt` / `lock_await_freeze.txt`）随之整条删除。
    /// 毒化恢复语义与原逐处写法逐字一致（仅把互斥体名字参数化，日志文本不变）。
    fn take_locked<T>(slot: &Mutex<Option<T>>, site: &str) -> Option<T> {
        slot.lock()
            .unwrap_or_else(|poisoned| {
                tracing::warn!("TUI data pipeline {site} mutex was poisoned; recovering state");
                poisoned.into_inner()
            })
            .take()
    }

    /// 关闭数据管道，中止并等待后台任务结束
    ///
    /// 取 `&self` 使外部 Arc 持有方可在不回收所有权的情况下清理后台任务。
    /// 先关闭 `EventSubscriber` 的转发任务，再中止数据聚合任务，避免 orphan task。
    pub async fn shutdown(&self) {
        // 加锁与 await 分处于不同语句：guard 在 `take_locked` 返回时已释放。
        if let Some(mut sub) = Self::take_locked(&self.subscriber, "subscriber") {
            sub.shutdown().await;
        }

        let Some(handle) = Self::take_locked(&self.task, "task") else {
            return;
        };
        handle.abort();
        let _ = handle.await;
    }
}

// WHY 实现 Drop:调用者若忘记 `shutdown()` 或提前 drop DataPipeline,
// 仍必须中止后台任务,避免 tokio::task::JoinHandle 被 drop 后任务继续运行
// 成为 orphan task(§4.4 反模式 #7)。
// Drop 仅作为兜底;正常路径仍应显式调用 `shutdown().await` 以优雅关闭 subscriber。
impl Drop for DataPipeline {
    fn drop(&mut self) {
        if let Some(handle) = self
            .task
            .lock()
            .unwrap_or_else(|poisoned| {
                tracing::warn!(
                    "TUI data pipeline task mutex was poisoned during drop; recovering state"
                );
                poisoned.into_inner()
            })
            .take()
        {
            handle.abort();
        }
    }
}

impl TuiDataSource for DataPipeline {
    fn snapshot(&self) -> Result<Arc<DataSnapshot>, TuiError> {
        Ok(DataPipeline::snapshot(self))
    }

    fn config(&self) -> &DataSourceConfig {
        DataPipeline::config(self)
    }
}

// WHY Arc<DataPipeline>: CLI 需要保留 `pipeline` 变量以便在 TUI 退出后调用
// `pipeline.shutdown().await`，同时把数据源的共享引用交给 `TuiApp`。
impl TuiDataSource for Arc<DataPipeline> {
    fn snapshot(&self) -> Result<Arc<DataSnapshot>, TuiError> {
        Ok(DataPipeline::snapshot(self))
    }

    fn config(&self) -> &DataSourceConfig {
        DataPipeline::config(self)
    }
}

/// 辅助函数：截断 quest 列表至配置上限
///
/// WHY 单独函数:DataSnapshot 只保留面板展示所需前 N 个 quest，
/// 同时让 QuestSync 保持完整语义，便于未来按优先级排序后截断。
fn truncate_quests(quests: Vec<Quest>, max: usize) -> Vec<Quest> {
    let mut quests = quests;
    quests.truncate(max);
    quests
}

/// 辅助函数：向历史曲线追加一个点，超过容量时从队首丢弃
///
/// WHY VecDeque:队首丢弃为 O(1),原 Vec::remove(0) 为 O(n)(评估报告 P0-2);
/// 快照构建处 `iter().copied().collect()` 转回 Vec 的拷贝开销与原先的
/// clone 相当,但消除了每次 tick 的 O(n) 队首移除。
/// WHY pub:data_pipeline_bench 需直接测量容量伸缩复杂度(可证伪)。
pub fn push_history(history: &mut VecDeque<u64>, value: u64, max: usize) {
    if history.len() >= max {
        history.pop_front();
    }
    history.push_back(value);
}

// ============================================================
// Concord T1.6(P4②):指标历史同步器常量与回填函数
// ============================================================

/// 慢同步节奏:每 N 个 tick 执行一次历史持久化(250ms×4 = 1s,R7 缓解)
const HISTORY_SLOW_EVERY: u32 = 4;
/// 回填刷新周期(秒):低频全量读,避免每 1s 重复扫描 SQLite
const HISTORY_BACKFILL_SECS: u64 = 30;
/// 单次回填的时间预算(毫秒):超时即降级保持上次结果(R7 预案)
const HISTORY_BACKFILL_BUDGET_MS: u64 = 200;
/// 回填窗口(毫秒):拉取最近 5 分钟历史(与内存滑动窗口容量对齐)
const HISTORY_BACKFILL_WINDOW_MS: u64 = 300_000;

/// 从持久化层回填 CPU/内存历史(带时间预算;Concord T1.6)
///
/// # 返回值
/// - `Some((cpu, mem))`:预算内读取成功(可能为空历史)
/// - `None`:超时或读取失败,调用方应保持上次回填结果(优雅降级)
///
/// WHY 独立函数:时间预算 + 双指标查询的组合逻辑可单测(不需启动完整管道);
/// `query_range` 内部已走 spawn_blocking,本函数只叠加 timeout 护栏。
pub async fn backfill_resource_history(
    history: &MetricsHistory,
    now_ms: u64,
) -> Option<(Vec<MetricSample>, Vec<MetricSample>)> {
    let start = now_ms.saturating_sub(HISTORY_BACKFILL_WINDOW_MS);
    let cpu_fut = history.query_range("cpu_usage", start, now_ms);
    let mem_fut = history.query_range("mem_usage", start, now_ms);
    match time::timeout(Duration::from_millis(HISTORY_BACKFILL_BUDGET_MS), async {
        tokio::try_join!(cpu_fut, mem_fut)
    })
    .await
    {
        Ok(Ok((cpu, mem))) => Some((cpu, mem)),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "历史回填查询失败");
            None
        }
        Err(_) => {
            tracing::warn!(
                budget_ms = HISTORY_BACKFILL_BUDGET_MS,
                "历史回填超时间预算,降级保持上次结果"
            );
            None
        }
    }
}

/// Eco 切换的纯状态转移 —— 把「backlog 越阈 ⇒ Eco / 连续 5 次低 backlog ⇒ 回 Normal」
/// 从周期循环里抽出来，供确定性夹具直接驱动（ADR-222 R8-7：此前该规则零测试覆盖，
/// 只知道 `TickMode` 的 display/serde 与配置默认值有测）。
///
/// 返回 `(mode, countdown)`；`current_tick_ms` 由调用方按 mode 派生，**不参与判定**——
/// 模式是状态、时长是派生量，两者混在一起会让夹具只能靠 `sleep` 验证，从而重新变成
/// 竞速测试（参见 data_test 里 1000 事件/秒 那条同型教训）。
///
/// 行为逐字等价于抽取前的内联 match：
/// - Normal 且 `backlog >= threshold` → 切 Eco，倒计时重置为 5；否则模式与倒计时不动。
/// - Eco 且 `backlog >= threshold` → 倒计时重置为 5（不退出）。
/// - Eco 且 `backlog < threshold` → 倒计时减一；减到 0 才回 Normal（第 5 次才退出）。
#[must_use]
pub fn eco_transition(
    mode: TickMode,
    countdown: u32,
    backlog: usize,
    threshold: usize,
) -> (TickMode, u32) {
    match mode {
        TickMode::Normal => {
            if backlog >= threshold {
                (TickMode::Eco, 5)
            } else {
                (TickMode::Normal, countdown)
            }
        }
        TickMode::Eco => {
            if backlog >= threshold {
                (TickMode::Eco, 5)
            } else {
                let next = countdown.saturating_sub(1);
                if next == 0 {
                    (TickMode::Normal, 0)
                } else {
                    (TickMode::Eco, next)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::should_replace_event_snapshot;

    /// 性能重构 D6 + W2：deque 本 tick 变过（push **或** trim）才重建快照，否则复用旧 Arc。
    ///
    /// WHY 锁住纯函数：后台循环难直接单测，而守卫的零拷贝语义完全由该判定决定。
    /// 两个入参各测正反：`(0,0)` 假 ⇒ 不重建；`(0,1)` 真 ⇒ 只有淘汰也要重建
    /// （今天 trim 只在 push 后可达，两者等价，但把等价写死会让未来的非 push 型
    /// 淘汰静默留旧快照——那条 case 就是这条判据的牙）。
    #[test]
    fn snapshot_replaced_only_on_new_events() {
        assert!(
            !should_replace_event_snapshot(0, 0),
            "无新事件的 tick 不应重建快照（否则退化为每 tick 全量 clone）"
        );
        assert!(should_replace_event_snapshot(1, 0));
        assert!(should_replace_event_snapshot(256, 0));
        // trim 单独也必须触发替换：今天它只在有 push 时可达，但判据不能把
        // "未来任何非 push 型淘汰会静默留旧快照"这件事留给注释。
        assert!(
            should_replace_event_snapshot(0, 1),
            "只发生淘汰（无新事件）时快照仍必须重建"
        );
        assert!(
            !should_replace_event_snapshot(0, 0),
            "两者皆零 ⇒ 复用旧 Arc"
        );
    }

    /// 性能重构 W2：采集器构造不再 `System::new_all()`（枚举全进程表）；CPU/内存仍可用。
    ///
    /// WHY `processes().is_empty()` 作为硬断言：`new_all()` 会填充全进程表，而本采集器
    /// 零进程消费者；该断言直接锁住"不得退回全量枚举"。
    #[test]
    fn collector_uses_targeted_refresh_without_process_scan() {
        let mut c = super::SysMetricsCollector::new();
        assert!(
            c.system.processes().is_empty(),
            "定向构造不应枚举全进程表（旧 new_all() 会填充 processes）"
        );
        let m = c.refresh_and_snapshot();
        assert!(m.cpu.core_count > 0, "CPU 列表未填充");
        assert_eq!(
            m.cpu.core_count,
            m.cpu.per_core_usage.len(),
            "core_count 与每核向量长度应一致"
        );
        assert!(m.memory.total_bytes > 0, "内存总量未填充");
    }
}
