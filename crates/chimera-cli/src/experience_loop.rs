//! 经验卡片闭环组合根接线 — §16.1 数据流闭环生产装配(Phase 10 审计修复 Wave 1)
//!
//! 对应架构层: **L10 Interface**(组合根编排,依赖方向 L10→L9/L6/L5/L3/L2/L1 向下合规)
//! 对应规范: `Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范` §16.1 数据流闭环
//!
//! # 修复的断链(Phase 10 审计结论)
//!
//! 审计发现 §16.1 十跳在生产域 0 跳闭合——组件齐备但组合根未装配:
//! 1. `ExperienceCardBus` 生产从未构造(闭环心脏缺失)
//! 2. L3 持久化仅订阅 broadcast——>0.8 高分卡 Critical 通道无人消费
//! 3. L2 `MlcEngine` / L6 卡片回流 / RuntimeAuditor / metrics_sync 均无生产实例
//!
//! 本模块在 chimera-cli 组合根一次性接线五个现成注入点,贯通主链:
//! `L7 卡片 → L1 ExperienceCardBus(分级) → L3 SQLite 持久化(双流) +
//!  L2 卡片系统 + L6 算子路由回流` + `RuntimeAuditor 五维报告周期发布`。
//!
//! # 设计约束
//!
//! - **零新增 crate**(ADR-049 内嵌哲学,38 crate 基线)
//! - **subscribe-before-spawn**(红线 §4.4-3):所有订阅在 spawn 前同步完成
//! - **rusqlite 红线**:持久化经 `ExperienceCardStorage::store`(内部 spawn_blocking)
//! - **诚实降级**:SQLite 文件打开失败时回退内存存储(warn 可观测,不阻断启动)

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use cmt_tiering::ExperienceCardStorage;
use event_bus::{EventBus, ExperienceCardBus, NexusEvent};
use faae_router::{
    spawn_card_feedback_loop, MemorySynthesizer, OperatorRouter, SharedOperatorRouter,
};
use mlc_engine::MlcEngine;
use nexus_contracts::OperatorSelectionStrategy;
use pvl_layer::{CardValidationInput, ExecutionMetadata, ExperienceCardGenerator};
use quest_engine::QuestEngine;
use tokio::task::JoinHandle;
use tracing::warn;

/// §16.3 合成桥（Wave 6）— 实现 L6 `MemorySynthesizer` trait,桥接 L2 合成器
///
/// WHY: L6→L2 直接依赖违反依赖铁律,经 trait 依赖倒置由组合根（L10,
/// 同时依赖 L6 与 L2）实现桥接。选择算子后调用 L2 按需合成,返回摘要文本。
pub struct MlcSynthesizerBridge(Arc<MlcEngine>);

impl MemorySynthesizer for MlcSynthesizerBridge {
    fn synthesize_context(
        &self,
        task_id: &str,
        operator: nexus_contracts::experience_card::AtomicOperator,
    ) -> Option<String> {
        // 默认 token 预算 2048（合成上下文上限,超阈值 score 贪心压缩）
        let memory = self.0.synthesize_context(task_id, operator, 2048)?;
        Some(format!(
            "ancestors={} siblings={} tokens={}",
            memory.ancestor_insights.len(),
            memory.sibling_patterns.len(),
            memory.estimated_tokens
        ))
    }
}

/// 经验卡片 SQLite 热缓存容量(生产默认;与 L3 测试先例同量级)
const HOT_CACHE_CAPACITY: usize = 1024;

/// RuntimeAuditor 五维报告发布周期(秒)
const AUDIT_REPORT_INTERVAL_SECS: u64 = 60;

/// 经验闭环句柄 — 组合根持有,供生命周期管理与下游接线
pub struct ExperienceLoopHandles {
    /// L1 经验卡片总线(闭环心脏,供 Wave 3 卡片生成触发点接线)
    pub card_bus: Arc<ExperienceCardBus>,
    /// L2 记忆引擎(卡片系统消费端)
    pub mlc: Arc<MlcEngine>,
    /// L10 五维审计器(HarnessReportGenerated 生产者)
    pub auditor: Arc<efficiency_monitor::RuntimeAuditor>,
    /// L6 算子路由(卡片反馈回流端)
    pub router: SharedOperatorRouter,
    /// L3 卡片存储(持久化端)
    pub storage: Arc<ExperienceCardStorage>,
    /// L4 零信任沙箱(命令执行注入点,§16.5 拦截率统计载体)
    pub sandbox: Arc<std::sync::Mutex<seccore::Sandbox>>,
    /// 后台任务句柄(生命周期管理)
    pub join_handles: Vec<JoinHandle<()>>,
}

/// 经验卡片 SQLite 路径:`~/.chimera/experience_cards.db`
///
/// 与 `default_config_path()`(~/.chimera/omega.yaml)同目录,跨平台 home 展开。
pub fn experience_db_path() -> PathBuf {
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".chimera")
        .join("experience_cards.db")
}

/// 装配经验卡片闭环主链(§16.1 生产接线)
///
/// # 接线清单
/// 1. 构造 `ExperienceCardBus`(分级投递:>0.8 Critical mpsc / (0.5,0.8] broadcast)
/// 2. L3 `ExperienceCardStorage`(SQLite 五复合索引)+ **双流持久化订阅**
///    (broadcast + Critical——修复审计缺口:高分卡此前无人持久化)
/// 3. L2 `MlcEngine::with_card_bus`(卡片系统消费)
/// 4. L6 `spawn_card_feedback_loop`(全库唯一双流消费者,驱动算子统计回流)
/// 5. `RuntimeAuditor` 事件计数订阅 + 周期 `generate_report`
///    (内部发布 `HarnessReportGenerated`,打通 TUI SelfAssessmentPanel;
///    M13 起注入共享 DecbGovernor,第 6 维 budget_discipline 真实消费 get_stats)
/// 6. `spawn_metrics_subscriber`(协调度量,修复 metrics_sync 孤儿订阅器)
/// 7. `enable_strategy_cap=true` 时挂载 `spawn_strategy_cap_subscriber`
///    (推理悖论主动降级闭环,ADR-063;默认 off = 零行为变更)
///
/// # 参数
/// - `enable_strategy_cap`:策略封顶守卫启用开关;`false` 时不挂载订阅器,
///   行为与启用前完全一致;`true` 时 L8 StrategyCapGuard 消费
///   `CoordinationRatioReported` 驱动审议策略封顶(JoinHandle 收进 join_handles,
///   遵循反模式 #7 关键路径句柄管理,不 fire-and-forget)。
///
/// # 错误
/// - 内存存储构造失败(极端场景)上抛;SQLite 打开失败诚实降级为内存存储
pub async fn spawn_experience_loop(
    nexus_bus: EventBus,
    engine: Arc<QuestEngine>,
    enable_strategy_cap: bool,
    prometheus_enabled: bool,
) -> anyhow::Result<ExperienceLoopHandles> {
    let mut join_handles: Vec<JoinHandle<()>> = Vec::new();

    // 1. L1 卡片总线(闭环心脏)
    let card_bus = Arc::new(ExperienceCardBus::new());

    // 2. L3 持久化(5.2 装配分区,ADR-251 D-W5-B):SQLite 打开是本装配唯一的
    //    ms 级重活——抽为独立惰性 future,与「订阅器群」并行;打开失败诚实
    //    降级内存存储(warn 可观测)。
    //    WHY 惰性:storage_fut 构造不启动任何 I/O,真正执行在下方 join!。
    let db_path = experience_db_path();
    let storage_fut = open_storage_or_fallback(&db_path);

    // 3. L2 记忆引擎 + 卡片总线消费(with_card_bus 内部 subscribe 后 spawn)
    //    [约束①②串行主体:card_bus→mlc;router←mlc;feedback←router,ADR-251]
    let mlc = Arc::new(
        MlcEngine::new_in_memory(nexus_bus.clone())
            .context("MlcEngine 构造失败")?
            .with_card_bus(&card_bus),
    );

    // 4. L6 算子路由 + 卡片反馈回流(ThreeFactor 策略默认,可经 apply_strategy 热切换)
    //    §16.3 合成接线(Wave 6):with_synthesizer 注入 L2 合成桥——选择算子后
    //    按需合成上下文(依赖倒置,不引入 L6→L2 直接依赖)。
    let router: SharedOperatorRouter = Arc::new(std::sync::Mutex::new(
        OperatorRouter::new(OperatorSelectionStrategy::ThreeFactor)
            .with_synthesizer(Arc::new(MlcSynthesizerBridge(Arc::clone(&mlc)))),
    ));
    join_handles.push(spawn_card_feedback_loop(&card_bus, Arc::clone(&router)));

    // 4b. 分区 B:订阅器群(原 §5~§A1 各点**顺序逐字保留**,每点内部
    //     subscribe-before-spawn 红线原样成立;成员仅依赖 nexus_bus/engine,
    //     与 storage 打开互无数据依赖)。惰性 async 块,join! 才执行;
    //     auditor/sandbox 随块返回供 handles 暴露。
    let bus_side_fut = async {
        let mut handles: Vec<JoinHandle<()>> = Vec::new();

        // 5. RuntimeAuditor:事件计数订阅 + 周期五维报告(发布 HarnessReportGenerated)
        //    M13(decb 重路由):组合根构造共享 DecbGovernor 注入审计器——第 6 维
        //    budget_discipline 每次报告经 get_stats() 真实消费(L9→L8 向下非内环,
        //    ADR-179 读侧真实)。
        //    ⚠ 读侧真 ≠ 维度真(C-78/M58 实测):**写侧在生产为 0 调用**——
        //    `DecbGovernor::record_consumption` 的唯一适配器 `DecbCostCallback`
        //    无任何生产构造点,全仓 hit 只在测试与 `///` 文档行 ⇒ 利用率恒为 0。
        //    因此 `budget_discipline()` 在零消耗时按证据纪律返回 NEUTRAL(0.5),
        //    不再把"没记账"报成满分 1.0。接上写侧见 ADR-225 §5 T-19。
        let decb = Arc::new(
            decb_governor::DecbGovernor::with_event_bus(
                decb_governor::DecbConfig::default(),
                nexus_bus.clone(),
            )
            .context("DecbGovernor 构造失败(默认配置校验)")?,
        );
        let auditor = Arc::new(
            efficiency_monitor::RuntimeAuditor::with_event_bus(nexus_bus.clone())
                .with_decb_governor(decb),
        );
        let mut rx_audit = nexus_bus.subscribe();
        let auditor_for_loop = Arc::clone(&auditor);
        handles.push(tokio::spawn(async move {
            let mut interval =
                tokio::time::interval(Duration::from_secs(AUDIT_REPORT_INTERVAL_SECS));
            // 首个 tick 立即返回,先消费避免启动瞬间发空报告
            interval.tick().await;
            loop {
                tokio::select! {
                    r = rx_audit.recv() => {
                        match r {
                            Ok(event) => auditor_for_loop.record_event(&event),
                            // EventReceiver 将 broadcast Lagged 包装为 SlowConsumerDropped
                            Err(event_bus::EventBusError::SlowConsumerDropped { .. }) => continue,
                            Err(_) => break,
                        }
                    }
                    _ = interval.tick() => {
                        // generate_report 内部 publish_report → HarnessReportGenerated
                        // (sync + publish_blocking,§4.4 红线 8 合规)
                        let _report = auditor_for_loop.generate_report();
                    }
                }
            }
        }));

        // 5b/5c. O-1+O-3 可观测装配(行为与原内联逐字一致;抽 fn 守 fn-length 棘轮)。
        attach_observability(&nexus_bus, prometheus_enabled, &mut handles);
        // 6. 协调度量订阅器(修复 metrics_sync 孤儿:P2-1 三重悖论推理悖论红线)
        handles.push(quest_engine::spawn_metrics_subscriber(
            Arc::clone(&engine),
            &nexus_bus,
        ));

        // 7. 策略封顶守卫(推理悖论主动降级闭环,ADR-063)——默认 off,零行为变更
        //    开启时 L8 StrategyCapGuard 订阅 CoordinationRatioReported,经滞后带
        //    状态机驱动审议策略封顶降/升档,变更发布 ParliamentStrategyCapChanged。
        //    WHY 收进 handles:后台关键路径句柄必须管理(反模式 #7,
        //    不 fire-and-forget),与 metrics/审计订阅器同生命周期。
        if enable_strategy_cap {
            let cap_guard = Arc::new(parliament::StrategyCapGuard::default());
            handles.push(parliament::spawn_strategy_cap_subscriber(
                Arc::clone(&cap_guard),
                nexus_bus.clone(),
            ));
        }

        // 8. §16.4 变体/父本事件消费订阅器(Phase 10 Wave 4):
        //    订阅 VariantApproved + ParentSelected——修复审计发现的这两类事件
        //    仅发布无消费(孤儿)问题。VariantApproved 登记到批准注册表(供路由
        //    查询外部认可信号);ParentSelected 同步 L5 三因子选择器访问统计
        //    (UCB 演化一致)并登记选择历史。
        let variant_registry = Arc::new(std::sync::Mutex::new(
            faae_router::ApprovedVariantRegistry::default(),
        ));
        let variant_history = Arc::new(std::sync::Mutex::new(
            faae_router::ParentSelectionHistory::default(),
        ));
        // 注入独立选择器实例:与 OperatorRouter 内部选择器解耦,事件同步面独立演化
        let selector_for_events = Arc::new(std::sync::Mutex::new(
            gsoe_evolution::ThreeFactorSelector::new(1.414, 0.1, 1.0),
        ));
        handles.push(faae_router::spawn_variant_event_subscriber(
            &nexus_bus,
            Arc::clone(&variant_registry),
            Some(Arc::clone(&selector_for_events)),
            Arc::clone(&variant_history),
        ));

        // 9. §16.5 L1 吞吐量周期报告器(Phase 10 Wave 6):
        //    修复审计发现的规范要求"Event Bus 吞吐量"无实现——真实采集
        //    published_total 差分速率,周期发布 BusThroughputReported 观测面事件。
        handles.push(event_bus::spawn_throughput_reporter(nexus_bus.clone(), 60));

        // 10. §16.5 L4 沙箱拦截率周期报告器(Phase 10 Wave 6):
        //     修复审计发现的"L4 拦截率/误拦截率比率统计"缺失——零信任沙箱
        //     真实采集请求/拦截原子计数(误拦截率需人工真值,标注 v4.0 预留),
        //     周期发布 SecurityInterceptionReported 观测面事件。
        //     Sandbox 共享句柄暴露在 handles 供命令执行路径注入(未来装配)。
        let sandbox = Arc::new(std::sync::Mutex::new(
            seccore::Sandbox::with_default_policy().with_event_bus(nexus_bus.clone()),
        ));
        {
            let sb = sandbox.lock().unwrap_or_else(|e| e.into_inner());
            handles.push(seccore::spawn_interception_reporter(
                nexus_bus.clone(),
                sb.interception_stats_handle(),
                60,
            ));
        }

        // A1/ADR-197: L1 计算池饱和观测周期报告器 —— 与上面两个报告器同族。
        // WHY 在装配层启动:nexus-core 拥有池统计但不持 EventBus(热路径不引 IO 侧依赖),
        // 而本层同时持有二者——零新增跨层依赖边（见 telemetry 模块头说明）。
        handles.push(nexus_core::compute::spawn_saturation_reporter(
            nexus_bus.clone(),
            60,
        ));

        // ADR-200 D1(V5): 因果归因 tap —— 订阅侧常驻,零发布路径改动。
        // 触发集事件(SlowConsumerDropped/BudgetExceeded)到达时自动产出 5s 窗口
        // 因果链诊断(可选 JSONL 经 CHIMERA_ATTRIBUTION_DUMP_PATH 门控)。
        // subscribe-before-spawn 由 spawn_attribution_tap 内部保证;句柄收进
        // handles 同报告器族生命周期纪律(反模式 #7,不 fire-and-forget)。
        handles.push(event_bus::attribution::spawn_attribution_tap(&nexus_bus).into_task());

        anyhow::Ok((auditor, sandbox, handles))
    };

    // 5. 并行汇合:storage 打开 ↔ 订阅器群装配(两条互无数据依赖的支线;
    //    两支线各自可失败,错误语义与改造前逐位一致——任一失败即整装配失败)
    let (storage_res, bus_side) = tokio::join!(storage_fut, bus_side_fut);
    let storage = storage_res?;
    let (auditor, sandbox, bus_handles) = bus_side?;
    join_handles.extend(bus_handles);

    // 2b. 双流持久化订阅(broadcast + Critical;subscribe-before-spawn 红线)。
    //    WHY 位于 join 后:订阅者依赖 storage;card_bus 的两个订阅者(mlc 在
    //    join 前、持久化在此)在订阅完成前均无 card 生产者(join 后才有
    //    触发点),订阅序互换无语义影响(ADR-251 D-W5-B)。
    join_handles.push(spawn_card_persistence_subscriber(
        &card_bus,
        Arc::clone(&storage),
    ));

    // 8. L7 卡片生成触发点(§16.1 源头断链修复,Wave 3):
    //    订阅 PredictionVerified → ExperienceCardGenerator 生成卡片投递卡片总线。
    //    WHY 组合根订阅驱动而非改 pvl-layer 内部:零 L7 改动,依赖方向
    //    L10→L7 向下合规;同时消化 PredictionVerified 孤儿发布(有真实消费者)。
    //    WHY 留在串行主体:依赖 card_bus,不属分区 B(仅依赖 nexus_bus);
    //    且须在两个 card_bus 订阅者就绪后启动。
    join_handles.push(spawn_card_generation_trigger(
        &nexus_bus,
        Arc::clone(&card_bus),
    ));

    Ok(ExperienceLoopHandles {
        card_bus,
        mlc,
        auditor,
        router,
        storage,
        sandbox,
        join_handles,
    })
}

/// L3 经验卡片存储打开:SQLite 优先,失败诚实降级内存存储(warn 可观测)。
///
/// 5.2(ADR-251 D-W5-B)自 `spawn_experience_loop` 主体抽出:这是装配唯一的
/// ms 级 I/O,独立成 future 后才可与订阅器群并行(分区 A)。
async fn open_storage_or_fallback(
    db_path: &std::path::Path,
) -> anyhow::Result<Arc<ExperienceCardStorage>> {
    match ExperienceCardStorage::new(&db_path.to_string_lossy(), HOT_CACHE_CAPACITY).await {
        Ok(s) => Ok(Arc::new(s)),
        Err(e) => {
            warn!(
                path = %db_path.display(),
                error = %e,
                "经验卡片 SQLite 打开失败,降级为内存存储(重启后卡片不保留)"
            );
            Ok(Arc::new(
                ExperienceCardStorage::new_in_memory(HOT_CACHE_CAPACITY)
                    .await
                    .context("内存卡片存储构造失败")?,
            ))
        }
    }
}

/// 2b. 卡片双流持久化订阅器：从 `spawn_experience_loop` 抽出入独立 fn 以守
/// fn-length 棘轮(≤200)，行为与原内联逐字一致（先同步 subscribe 再 spawn，
/// 遵 §4.4-3 红线；两个接收端均留在任务内，不上抛）。
fn spawn_card_persistence_subscriber(
    card_bus: &Arc<ExperienceCardBus>,
    storage: Arc<ExperienceCardStorage>,
) -> JoinHandle<()> {
    let mut rx_broadcast = card_bus.subscribe();
    let mut rx_critical = card_bus.subscribe_critical();
    let storage_for_loop = Arc::clone(&storage);
    tokio::spawn(async move {
        loop {
            // 两通道任意到达即持久化(Critical 高分卡不再丢失)
            // WHY 类型差异:broadcast 分流 recv 返回 Result(Lagged 可观测);
            // Critical 分流为 bounded mpsc::Receiver(容量 4096,满载时发布方
            // 采样丢弃计数),recv 返回 Option(None=关闭)——消费端签名两态一致。
            let card = tokio::select! {
                r = rx_broadcast.recv() => match r {
                    Ok(c) => c,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        warn!(lag = n, "卡片持久化 broadcast Lagged,丢弃 {n} 张");
                        continue;
                    }
                    Err(_) => break,
                },
                r = rx_critical.recv() => match r {
                    Some(c) => c,
                    None => break,
                },
            };
            let card_id = card.card_id.to_string();
            if let Err(e) = storage_for_loop.store(&card).await {
                warn!(card_id, error = %e, "经验卡片持久化失败");
            }
        }
    })
}

/// O-1 + O-3 (ADR-191 D1/D3) 可观测装配：EfficiencyMonitor 告警链 + 可选
/// Prometheus 指标落盘导出。从 `spawn_experience_loop` 抽出入独立 fn 以守
/// fn-length 棘轮(≤200)，行为与原内联逐字一致：5b 默认仅在有真实丢弃时
/// 告警⇒零常态变化；5c 未设 `CHIMERA_METRICS_DUMP_PATH` 则不 spawn。
/// N9：metrics dump 触发判据（纯函数，可测）。`prometheus.enabled` 是总开关
/// （默认 true 保持现状）；env `CHIMERA_METRICS_DUMP_PATH` 提供落盘路径。
/// 二者皆满足才返回路径；enabled=false 即使设 env 也不 dump（死配置真实生效）。
fn metrics_dump_path(prometheus_enabled: bool, env_path: Option<String>) -> Option<String> {
    if prometheus_enabled {
        env_path
    } else {
        None
    }
}

fn attach_observability(
    nexus_bus: &EventBus,
    prometheus_enabled: bool,
    join_handles: &mut Vec<JoinHandle<()>>,
) {
    // 5b. EfficiencyMonitor:闭合 ADR-191 D3 —— 周期采样 Critical 旁路丢弃计数,
    //     计数增加时发布 `CriticalEventDropped`(metric_name=CRITICAL_DROPPED_METRIC_NAME),
    //     由 TUI `CriticalDroppedSync` 消费。start_event_subscriber 内部先同步 subscribe
    //     (broadcast + Critical mpsc 双通道)再 spawn(§4.4-3 红线)且克隆所需状态入后台
    //     任务,故局部 monitor 可在启动后安全 drop。默认配置仅在有真实丢弃时告警⇒零常态行为变化。
    {
        let monitor = efficiency_monitor::EfficiencyMonitor::with_event_bus(
            efficiency_monitor::MonitorConfig::default(),
            nexus_bus.clone(),
        );
        if let Err(e) = monitor.start_event_subscriber() {
            tracing::warn!(
                error = ?e,
                "EfficiencyMonitor 事件订阅启动失败(Critical 丢弃告警链未闭合)"
            );
        }
    }

    // 5c. O-1(ADR-191 D1 后半)：可选 Prometheus 文本指标落盘导出。设
    //     CHIMERA_METRICS_DUMP_PATH 则周期(5s)把 bus.logger().render_metrics() 写该
    //     文件(供无 HTTP 环境抓取/巡检);未设=不 spawn,零常态行为变化。用 tokio::fs::write
    //     异步写不在 publish 热路径同步导出(红线);先取 owned String 避免 &borrow 跨 await。
    let env_path = std::env::var("CHIMERA_METRICS_DUMP_PATH").ok();
    if let Some(dump_path) = metrics_dump_path(prometheus_enabled, env_path) {
        let dump_bus = nexus_bus.clone();
        join_handles.push(tokio::spawn(async move {
            let mut it = tokio::time::interval(Duration::from_secs(5));
            it.tick().await; // 首个 tick 立即返回，跳过
            loop {
                it.tick().await;
                if let Some(text) = dump_bus.logger().map(|l| l.render_metrics()) {
                    let _ = tokio::fs::write(&dump_path, text).await;
                }
            }
        }));
    }
}

/// L7 卡片生成触发器 — PredictionVerified → ExperienceCard 投递(§16.1 源头接线)
///
/// 修复审计断链:`generate_and_publish` 生产零调用——PVL 验证完成后
/// 不生成卡片,整条卡片链源头即断。本触发器经组合根订阅 `PredictionVerified`
/// 驱动生成(零 L7 改动);事件仅携 op_id/score,其余验证字段诚实缺省
/// (tokens/耗时未知时填 0,不伪造)。
pub fn spawn_card_generation_trigger(
    nexus_bus: &EventBus,
    card_bus: Arc<ExperienceCardBus>,
) -> JoinHandle<()> {
    // subscribe-before-spawn 红线
    let mut rx = nexus_bus.subscribe();
    // 生成器注入卡片总线(generate_and_publish 自动投递;ExperienceCardBus Clone 廉价)
    let generator =
        ExperienceCardGenerator::new(env!("CARGO_PKG_VERSION")).with_card_bus((*card_bus).clone());

    tokio::spawn(async move {
        loop {
            let event = match rx.recv().await {
                Ok(e) => e,
                Err(event_bus::EventBusError::SlowConsumerDropped { .. }) => continue,
                Err(_) => break,
            };
            if let NexusEvent::PredictionVerified { op_id, score, .. } = event {
                // 事件字段有限,诚实缺省未知验证输入(score>0.5 视为验证通过)
                let metadata = ExecutionMetadata {
                    task_id: op_id.clone(),
                    parent_id: None,
                    operator: nexus_contracts::experience_card::AtomicOperator::Improve,
                    skills_used: Vec::new(),
                };
                let validation = CardValidationInput {
                    success: score > 0.5,
                    score,
                    error_type: None,
                    error_location: None,
                    error_message: None,
                    timed_out: false,
                    execution_time_ms: 0,
                    prompt_tokens: 0,
                    completion_tokens: 0,
                    lines_changed: 0,
                };
                let card = generator.generate_and_publish(&metadata, &validation);
                tracing::debug!(
                    op_id,
                    card_id = %card.card_id,
                    score,
                    "PredictionVerified → 经验卡片已生成并投递卡片总线"
                );
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// N9：prometheus.enabled 是 metrics dump 总开关（默认 true 保持现状）。
    /// enabled=false 即使设 env 路径也不 dump（死配置真实生效）；无路径不 dump。
    #[test]
    fn metrics_dump_respects_prometheus_enabled() {
        assert_eq!(
            metrics_dump_path(true, Some("/tmp/m.prom".into())),
            Some("/tmp/m.prom".into()),
            "enabled=true + 路径 ⇒ dump"
        );
        assert_eq!(
            metrics_dump_path(false, Some("/tmp/m.prom".into())),
            None,
            "enabled=false ⇒ 即使设 env 也不 dump（config 总开关生效）"
        );
        assert_eq!(metrics_dump_path(true, None), None, "无路径 ⇒ 不 dump");
    }

    #[test]
    fn experience_db_path_is_under_chimera_home() {
        let path = experience_db_path();
        let s = path.to_string_lossy();
        assert!(s.contains(".chimera"), "路径应位于 ~/.chimera 下: {s}");
        assert!(s.ends_with("experience_cards.db"));
    }

    #[tokio::test]
    async fn spawn_experience_loop_wires_full_chain() {
        // 端到端装配验证:总线→双流持久化→L2/L6 消费→审计器周期报告
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        // 测试场景用内存降级路径无关紧要:SQLite 失败自动降级
        let handles = spawn_experience_loop(bus.clone(), Arc::clone(&engine), false, true)
            .await
            .expect("装配成功");

        // 五个接线点全部就绪
        assert!(Arc::strong_count(&handles.card_bus) >= 1);
        assert!(Arc::strong_count(&handles.mlc) >= 1);
        assert!(Arc::strong_count(&handles.auditor) >= 1);
        assert!(Arc::strong_count(&handles.storage) >= 1);
        assert!(handles.join_handles.len() >= 4, "至少 4 个后台任务");

        // 发布一张高分卡(>0.8 走 Critical 通道)→ 双流持久化应消费
        let card = make_card("card-1", 0.95);
        handles.card_bus.publish(card);
        // 等待后台任务消费
        tokio::time::sleep(Duration::from_millis(200)).await;
        let count = handles.storage.card_count().await.expect("查询成功");
        assert!(count >= 1, "高分卡应经 Critical 通道持久化");
    }

    #[tokio::test]
    async fn spawn_experience_loop_auditor_consumes_decb() {
        // M13 / decb 重路由验收:组合根装配的审计器已注入共享 DecbGovernor,
        // 第 6 维 budget_discipline 经 get_stats() 真实消费(非装配态空转,
        // ADR-179);未注入路径中性 0.5 的口径在 efficiency-monitor 单元测试覆盖
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(bus, Arc::clone(&engine), false, true)
            .await
            .expect("装配成功");

        let governor = handles
            .auditor
            .decb_governor()
            .expect("装配后审计器应持有 DECB 句柄(M13 接线)");
        // 真实调用证据:句柄可服务 get_stats() 且初始利用率为 0(零消耗)
        let stats = governor.get_stats();
        assert_eq!(stats.utilization_rate, 0.0);
        assert_eq!(stats.current_tier, decb_governor::BudgetTier::HighTier);
    }

    #[tokio::test]
    async fn prediction_verified_drives_card_generation() {
        // Wave 3 源头接线验证:PredictionVerified → 卡片生成 → 卡片总线 → 双流持久化
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(bus.clone(), Arc::clone(&engine), false, true)
            .await
            .expect("装配成功");

        // 发布验证完成事件(模拟 L7 verifier)
        bus.publish(NexusEvent::PredictionVerified {
            metadata: event_bus::EventMetadata::new("pvl-layer"),
            op_id: "op-1".to_string(),
            score: 0.9,
        })
        .await
        .expect("发布成功");

        // 等待触发器生成卡片 + 持久化消费
        tokio::time::sleep(Duration::from_millis(300)).await;
        let count = handles.storage.card_count().await.expect("查询成功");
        assert!(
            count >= 1,
            "PredictionVerified 应驱动卡片生成并持久化(源头断链修复)"
        );
    }

    fn make_card(card_id: &str, score: f32) -> nexus_contracts::ExperienceCard {
        use nexus_contracts::experience_card::{
            AtomicOperator, CardMetadata, ExecutionStatus, ThreeFactorScore,
        };
        nexus_contracts::ExperienceCard {
            card_id: Box::from(card_id),
            task_id: Box::from("task-1"),
            node_id: Box::from(format!("node_{card_id}")),
            parent_id: None,
            created_at: chrono::Utc::now(),
            operator: AtomicOperator::Draft,
            score,
            delta_vs_parent: 0.0,
            method_family: Box::from("test"),
            error_signature: None,
            three_factor: ThreeFactorScore {
                quality: score,
                progress: 0.1,
                novelty: 0.5,
            },
            execution_status: ExecutionStatus::Success,
            token_evidence_ids: Vec::new(),
            segment_id: None,
            metadata: CardMetadata::default(),
        }
    }

    // === 3.3 测试:策略封顶守卫生产接线(推理悖论主动降级闭环,ADR-063) ===

    /// 构造一次越阈 ratio 报告(ratio=2.0 > threshold=1.0)
    async fn publish_ratio_report(bus: &EventBus, ratio: f64, offset: f64) {
        bus.publish(NexusEvent::CoordinationRatioReported {
            metadata: event_bus::EventMetadata::new("quest-engine"),
            coordination_cost_ms: 2000.0,
            inference_gain: 0.5,
            cost_index: 1.0 + offset,
            gain_index: 0.5,
            ratio,
            is_paradox_risk: true,
            threshold: 1.0,
            sample_count: 1,
        })
        .await
        .expect("发布应成功");
    }

    #[tokio::test]
    async fn strategy_cap_guard_fires_when_enabled() {
        // 开启路径:enable=true 时挂载 StrategyCapGuard,连续 3 次越阈 → 降档
        // → 发布 ParliamentStrategyCapChanged(默认 StrategyCapConfig:enter=3)
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(bus.clone(), Arc::clone(&engine), true, true)
            .await
            .expect("装配成功");

        for i in 0..3 {
            publish_ratio_report(&bus, 2.0, i as f64 * 0.1).await;
        }

        // 轮询等待订阅者降档并发布观测事件(异步投递,最久 2s)
        let mut saw_change = false;
        for _ in 0..40 {
            match tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(NexusEvent::ParliamentStrategyCapChanged {
                    old_cap, new_cap, ..
                })) => {
                    assert_eq!(old_cap, "full");
                    assert_eq!(new_cap, "simplified");
                    saw_change = true;
                    break;
                }
                // 其他事件(卡片/审计等)忽略
                Ok(Ok(_)) => continue,
                _ => break,
            }
        }
        // 收尾:abort 后台订阅者,避免泄漏
        for h in handles.join_handles {
            h.abort();
        }
        assert!(saw_change, "开启开关后,越阈应驱动封顶降档并发布观测事件");
    }

    #[tokio::test]
    async fn strategy_cap_guard_inert_when_disabled() {
        // 默认 off 路径:enable=false 时不挂载订阅器,连续越阈不产生任何
        // ParliamentStrategyCapChanged 副作用(行为与未引入本特性前一致)
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let handles = spawn_experience_loop(bus.clone(), Arc::clone(&engine), false, true)
            .await
            .expect("装配成功");

        for i in 0..3 {
            publish_ratio_report(&bus, 2.0, i as f64 * 0.1).await;
        }

        // 观察窗口内不应出现封顶变更事件(守卫未挂载,零副作用)
        let saw_change = matches!(
            tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await,
            Ok(Ok(NexusEvent::ParliamentStrategyCapChanged { .. }))
        );
        for h in handles.join_handles {
            h.abort();
        }
        assert!(!saw_change, "关闭开关后不应发布封顶变更事件");
    }
}
