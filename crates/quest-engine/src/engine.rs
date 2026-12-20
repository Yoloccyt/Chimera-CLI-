//! QuestEngine 实现 — 任务分解、生命周期管理与事件广播
//!
//! 对应架构层:L9 Quest
//! 对应创新点:TTG(Thinking Toggle Governance)+ LHQP(Long-Horizon Quest Persistence)
//!
//! # 核心职责
//! - 从 `UserIntent` 分解任务图(DAG),校验无环后创建 Quest
//! - 维护 Task 状态机(Pending→Running→Completed/Failed),广播进度事件
//! - 切换思考模式(TTG),广播模式切换事件供 Parliament 调整预算
//! - 完成 Quest 时广播 ExecutionCompleted 与 QuestCompleted 终态事件(双写兼容期)
//! - LHQP 检查点持久化:Task 完成达阈值自动保存,支持崩溃恢复;保存后回写 `checkpoint_id`
//!
//! # 线程安全
//! 基于 `DashMap<String, Quest>`,支持并发 create/update/get。
//! `EventBus` 内部基于 `tokio::broadcast`,Clone 廉价(Arc 引用计数)。
//!
//! # 架构红线
//! - 所有状态变更通过 Event Bus 广播(§2.2 依赖铁律)
//! - 单函数 ≤ 200 行,禁止 unwrap()/expect()
//! - 持锁状态下不可 await,避免死锁与长时间持锁

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use dashmap::DashMap;
use event_bus::EventBus;
use nexus_contracts::BudgetTier;
use nexus_events::{EventMetadata, NexusEvent, QuestStatus};
// B4a/ADR-311: 领域类型直连 L0（nexus-core 仅保留 NexusState/StateChangeListener 面）
use nexus_contracts::{Checkpoint, Quest, Task, TaskStatus, ThinkingMode, UserIntent};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::checkpoint::{CheckpointManager, SatelliteState};
use crate::config::QuestConfig;
use crate::coordination_metrics::{
    CoordinationCostSample, CoordinationMetricsCollector, CoordinationMetricsConfig,
    InferenceGainSample,
};
use crate::dag::{sort_tasks_topologically, validate_dag};
use crate::decompose::dependency_inference;
use crate::error::QuestError;
use crate::metrics_sync::PendingCoordSample;
use crate::state::{QuestLifecycleState, QuestSlot, TerminalEventKind, TerminalReason};
use crate::ttg::TtgGovernor;

/// Quest Engine — 长期任务分解与生命周期管理
///
/// 管理 Quest 注册表,通过 Event Bus 广播生命周期事件。
/// 可选配置 `CheckpointManager` 启用 LHQP 检查点持久化。
/// 可选配置 `TtgGovernor` 启用基于复杂度和预算的自动思考模式选择。
/// 可跨 async 任务共享(Send + Sync),所有方法满足 Send 约束。
///
/// # Clone 语义（ADR-257 D1 案 β：浅共享）
///
/// Clone 产生**同一引擎状态的两个视图**（非独立副本）：`quests`/`pending_samples`
/// 等为 Arc 分片容器（共享）、`event_bus` Clone=Arc（共享）、
/// `metrics`/`ttg_governor`/`checkpoint_manager` 经 Arc 内化共享（ADR-257），
/// 仅 `config` 为值快照复制。与 [`SubAgentQuestEngine`](nexus_app_server)
/// 「共享 QuestEngine」的装配语义一致——两个视图对同一 Quest 注册表可见。
#[derive(Clone)]
pub struct QuestEngine {
    /// Quest 注册表(quest_id → 单写者槽位)
    quests: Arc<DashMap<String, Arc<Mutex<QuestSlot>>>>,
    /// 事件总线(基于 Arc,Clone 廉价)
    event_bus: EventBus,
    /// 引擎配置
    config: QuestConfig,
    /// 检查点管理器(Option 允许禁用检查点功能)
    ///
    /// WHY:Option 而非直接持有 — 测试场景或内存模式无需持久化,
    /// None 时 save_checkpoint/restore_from_checkpoint 返回明确错误
    checkpoint_manager: Option<CheckpointManager>,
    /// TTG 思考模式治理器(Option 允许禁用自动模式选择)
    ///
    /// WHY Option:简单场景或测试不需要 TTG 自动治理,
    /// None 时 create_quest 使用默认 ThinkingMode::Standard,
    /// Some 时 create_quest 自动调用 select_mode_and_publish 选择最优模式。
    ttg_governor: Option<TtgGovernor>,
    /// P2-1: 协调成本/推理增益比值度量收集器(三重悖论推理悖论红线)
    ///
    /// 默认启用,记录 Quest 生命周期中的协调成本(Event Bus 延迟、TTG 切换延迟)
    /// 与推理增益(任务成功率),定期计算比值评估推理悖论风险。
    /// 内部使用 `std::sync::Mutex`,线程安全且不跨 `.await` 点(§4.4 反模式 #1)。
    metrics: CoordinationMetricsCollector,
    /// 协调度量接线闭环:按 quest_id 索引的待合并样本缓存
    ///
    /// 由 `metrics_sync::ingest_metrics_event` 填充(审议延迟/委托开销/
    /// 共识质量/TTG 延迟),`complete_quest` 时 take 并经 builder 合入
    /// 度量样本;`cancel_quest` 同步清理防泄漏。
    pending_samples: Arc<DashMap<String, PendingCoordSample>>,
    /// 卫星态注册表(quest_id → 最新组件态快照,卫星态接线工作包)
    ///
    /// WHY 内存注册表而非直通组件:搜索树/任务地图由上游桥(chimera-cli
    /// quest_loop)持有运行态,引擎只承载"最新快照"两个字段——
    /// **写侧**:`set_satellite_state`(桥每次 record_step 后更新);
    /// **读侧**:`save_checkpoint` 读取并随主检查点同刻落盘(载荷富化,
    /// durability 语义不变),`satellite_state`(恢复路径读回)。
    /// `restore_from_checkpoint` 从磁盘 sidecar 还原时回填本表,供
    /// 下游桥在 CheckpointLoaded 后重建组件态(kill -9 跨会话一致性)。
    /// WHY Arc<DashMap>:与 pending_samples 同款浅共享内核(ADR-257),
    /// Clone 视图对同一注册表可见。
    satellites: Arc<DashMap<String, SatelliteState>>,
    /// 终态事件发布串行锁（锁外发布，防止并发 flush 重复发同一事件）。
    terminal_flush_lock: Arc<tokio::sync::Mutex<()>>,
}

fn checkpoint_legacy_compat_enabled() -> bool {
    std::env::var("CHIMERA_L9_CHECKPOINT_LEGACY")
        .map(|v| v != "0")
        .unwrap_or(true)
}

impl QuestEngine {
    fn slot(&self, quest_id: &str) -> Option<Arc<Mutex<QuestSlot>>> {
        self.quests
            .get(quest_id)
            .map(|entry| Arc::clone(entry.value()))
    }

    fn lock_slot(slot: &Arc<Mutex<QuestSlot>>) -> MutexGuard<'_, QuestSlot> {
        slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 创建 QuestEngine,使用默认配置(不启用检查点与 TTG)
    pub fn new(event_bus: EventBus) -> Self {
        Self::with_config(event_bus, QuestConfig::default())
    }

    /// 创建 QuestEngine,使用自定义配置(不启用检查点与 TTG)
    pub fn with_config(event_bus: EventBus, config: QuestConfig) -> Self {
        // P2-1 后续增强:克隆 EventBus 给协调度量收集器,使 record_and_compute
        // 能自动发布 CoordinationRatioReported 事件(EventBus 内部为 Arc,Clone 廉价)
        let metrics_bus = event_bus.clone();
        Self {
            quests: Arc::new(DashMap::new()),
            event_bus,
            config,
            checkpoint_manager: None,
            ttg_governor: None,
            metrics: CoordinationMetricsCollector::with_event_bus(
                CoordinationMetricsConfig::default(),
                metrics_bus,
            ),
            pending_samples: Arc::new(DashMap::new()),
            satellites: Arc::new(DashMap::new()),
            terminal_flush_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// 创建带检查点持久化的 QuestEngine
    ///
    /// `checkpoint_dir` 为检查点根目录,内部按 `<quest_id>/<checkpoint_id>.bin` 组织
    pub fn with_checkpoints(
        event_bus: EventBus,
        config: QuestConfig,
        checkpoint_dir: PathBuf,
    ) -> Self {
        Self {
            quests: Arc::new(DashMap::new()),
            event_bus,
            config,
            checkpoint_manager: Some(
                CheckpointManager::new(checkpoint_dir)
                    .with_legacy_compat(checkpoint_legacy_compat_enabled()),
            ),
            ttg_governor: None,
            metrics: CoordinationMetricsCollector::new(),
            pending_samples: Arc::new(DashMap::new()),
            satellites: Arc::new(DashMap::new()),
            terminal_flush_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// 创建带检查点持久化与自定义保留数量的 QuestEngine
    pub fn with_checkpoints_and_max_keep(
        event_bus: EventBus,
        config: QuestConfig,
        checkpoint_dir: PathBuf,
        max_keep: usize,
    ) -> Self {
        Self {
            quests: Arc::new(DashMap::new()),
            event_bus,
            config,
            checkpoint_manager: Some(
                CheckpointManager::with_max_keep(checkpoint_dir, max_keep)
                    .with_legacy_compat(checkpoint_legacy_compat_enabled()),
            ),
            ttg_governor: None,
            metrics: CoordinationMetricsCollector::new(),
            pending_samples: Arc::new(DashMap::new()),
            satellites: Arc::new(DashMap::new()),
            terminal_flush_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// 创建带检查点与 TTG 治理器的完整 QuestEngine
    ///
    /// 全功能构造:Quest 创建时自动评估复杂度并选择思考模式,
    /// 模式切换通过 EventBus 发布 ThinkingModeSwitched 事件。
    ///
    /// 注意:无论 `ttg_governor` 是否已持有 EventBus,此方法都会用
    /// engine 的 EventBus 覆盖它,确保两者共享同一事件通道。
    pub fn full(
        event_bus: EventBus,
        config: QuestConfig,
        checkpoint_dir: PathBuf,
        mut ttg_governor: TtgGovernor,
    ) -> Self {
        // 确保 TTG 治理器与 engine 使用同一 EventBus(防止配置漂移)
        ttg_governor.set_event_bus(event_bus.clone());
        Self {
            quests: Arc::new(DashMap::new()),
            event_bus,
            config,
            checkpoint_manager: Some(
                CheckpointManager::new(checkpoint_dir)
                    .with_legacy_compat(checkpoint_legacy_compat_enabled()),
            ),
            ttg_governor: Some(ttg_governor),
            metrics: CoordinationMetricsCollector::new(),
            pending_samples: Arc::new(DashMap::new()),
            satellites: Arc::new(DashMap::new()),
            terminal_flush_lock: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// 在已有引擎视图上挂载检查点能力，共享同一 Quest 注册表与事件总线。
    ///
    /// 供 TUI/宿主在组合根裸引擎上增加持久化而不创建第二个空状态源。
    pub fn with_checkpoint_capability(&self, checkpoint_dir: PathBuf) -> Self {
        let mut view = self.clone();
        view.checkpoint_manager = Some(
            CheckpointManager::new(checkpoint_dir)
                .with_legacy_compat(checkpoint_legacy_compat_enabled()),
        );
        view
    }

    /// 注入 TTG 治理器(延迟绑定场景)
    ///
    /// WHY:某些初始化流程中 TtgGovernor 在 QuestEngine 之后才构造,
    /// 此方法允许延迟注入,与 `set_event_bus` 对称。
    pub fn set_ttg_governor(&mut self, governor: TtgGovernor) {
        self.ttg_governor = Some(governor);
    }

    /// 获取 TTG 治理器引用(若已配置)
    pub fn ttg_governor(&self) -> Option<&TtgGovernor> {
        self.ttg_governor.as_ref()
    }

    /// 获取检查点管理器引用(若已配置)
    pub fn checkpoint_manager(&self) -> Option<&CheckpointManager> {
        self.checkpoint_manager.as_ref()
    }

    /// 更新 Quest 的最新卫星态快照(卫星态接线工作包,写侧)
    ///
    /// WHY 由上游桥调用而非引擎自产:搜索树/任务地图的运行态由桥持有,
    /// 引擎不反序列化组件态——桥每次组件态变更(如 record_step)后把
    /// `to_bytes` 快照推给引擎,下一次 `save_checkpoint` 即随主检查点同刻落盘。
    /// 纯内存 DashMap 插入(无 IO),调用方可高频安全触发。
    pub fn set_satellite_state(&self, quest_id: &str, satellite: SatelliteState) {
        self.satellites.insert(quest_id.to_string(), satellite);
    }

    /// 读取 Quest 的最新卫星态快照(读侧,bytes 克隆返回)
    ///
    /// 恢复路径消费:`restore_from_checkpoint` 从磁盘 sidecar 回填本表后,
    /// 上游桥经此读回并重建任务地图/搜索树(kill -9 跨会话一致性)。
    /// 无快照(未恢复过 / 旧 checkpoint / 已终局清理)返回 None。
    pub fn satellite_state(&self, quest_id: &str) -> Option<SatelliteState> {
        self.satellites.get(quest_id).map(|r| r.clone())
    }

    /// 设置自定义协调度量配置(builder 模式)
    ///
    /// 用于调整推理悖论告警阈值、成本归一化基准与 EWMA 衰减系数。
    /// 注意:此方法会重置度量收集器(清空历史 EWMA 状态),因为配置变更后
    /// 旧的 EWMA 值不再适用于新的归一化基准。
    ///
    /// WHY 保留 EventBus 绑定:收集器的 `event_bus()` 访问器即为此场景设计
    /// ——更换配置不应静默断开 `CoordinationRatioReported` 事件发布链路
    /// (否则 efficiency-monitor 的推理悖论告警会失去数据源)。
    pub fn with_metrics_config(&mut self, config: CoordinationMetricsConfig) -> &mut Self {
        self.metrics = match self.metrics.event_bus().cloned() {
            Some(bus) => CoordinationMetricsCollector::with_event_bus(config, bus),
            None => CoordinationMetricsCollector::with_config(config),
        };
        self
    }

    /// 获取待合并样本缓存引用(crate 内部,供 metrics_sync 模块读写)
    pub(crate) fn pending_samples(&self) -> &DashMap<String, PendingCoordSample> {
        &self.pending_samples
    }

    /// 获取协调度量收集器引用(P2-1 三重悖论推理悖论红线)
    ///
    /// 通过收集器可查询当前的协调成本/推理增益比值与 EWMA 状态:
    /// - `metrics().last_ratio()` — 最近一次计算的比值
    /// - `metrics().snapshot()` — 当前 EWMA 状态快照
    /// - `metrics().sample_count()` — 已采集样本数
    pub fn metrics(&self) -> &CoordinationMetricsCollector {
        &self.metrics
    }

    /// 查询最近一次协调成本/推理增益比值(P2-1 便捷方法)
    ///
    /// 返回 `None` 表示尚未采集任何样本。
    /// `Some(ratio)` 中 `ratio.is_paradox_risk` 为 `true` 时表示推理悖论风险。
    pub fn last_coordination_ratio(
        &self,
    ) -> Option<crate::coordination_metrics::CoordinationToGainRatio> {
        self.metrics.last_ratio()
    }

    /// 保存检查点 — 序列化当前 Quest 状态并发布 CheckpointSaved 事件 `[Critical]`
    ///
    /// WHY Critical 与通道选择(2026-07-31 核对):CheckpointSaved 的
    /// `severity()` = Critical 仅驱动 EventBus **背压优先级**保护(见 event-bus
    /// backpressure 模块);它不走 mpsc 旁路——旁路专属 4 类安全告警事件
    /// (见 bus.rs `is_critical_mpsc_event`)。事件丢失不丢检查点:检查点在
    /// 发布前已由 `cm.save()` 落盘,恢复路径读磁盘而非事件;事件仅供
    /// 审计/TUI 观测,Lagged 丢失只损失一次通知。
    /// 卫星态接线(2026-11 工作包):保存时读取卫星态注册表并随主检查点同刻落盘
    /// (`save_with_satellite` 的 sidecar `.sat`)。WHY 载荷富化而非旁路:
    /// 引擎自动保存(interval 倍数/终态)与桥的组件态更新是两条异步线,若桥
    /// 自行落盘卫星态,引擎的无卫星态保存可能落在其后,恢复取最新检查点时
    /// 卫星态配对错位;由引擎统一携带注册表快照,Quest 快照与卫星态同刻捕获,
    /// 配对天然一致。**durability 语义不变**:同步/后台分支、事件发布、错误
    /// 处理路径逐字保留(engine.rs durability 注释锁),仅落盘内容多一个 sidecar。
    ///
    /// 检查点 ID 回写:落盘成功后以短临界区把 `checkpoint_id` 写回注册表中的
    /// Quest(单调递增保护:自动后台保存与显式保存并发时,旧 ID 不覆盖新 ID)。
    /// 回写发生在发布 `CheckpointSaved` 之前——事件失败不影响磁盘真源与最新 ID。
    /// 注意:序列化快照生成于新 ID 之前,故快照内的 `checkpoint_id` 可能滞后一代;
    /// `restore_from_checkpoint` 会以实际加载的检查点 ID 回填。
    pub async fn save_checkpoint(&self, quest_id: &str) -> Result<Checkpoint, QuestError> {
        let cm = self
            .checkpoint_manager
            .as_ref()
            .ok_or_else(|| QuestError::CheckpointSaveFailed("checkpoints disabled".into()))?;
        // 获取 Quest 快照(get_quest 内部 clone,不持锁返回)
        // WHY Arc::new(quest) 而非引用:cm.save 以 Arc<Quest> 收编编码入阻塞池,
        // 此处为已有所有权的零拷贝移交(引用计数 +1)
        let quest = self
            .get_quest(quest_id)
            .ok_or_else(|| QuestError::QuestNotFound(quest_id.to_string()))?;
        // 卫星态注册表快照(无注册条目 → None,行为与历史等价)
        let satellite = self.satellite_state(quest_id);
        let (revision, terminal_emission) = self
            .slot(quest_id)
            .map(|slot| {
                let guard = Self::lock_slot(&slot);
                (guard.revision, guard.terminal_emission)
            })
            .unwrap_or((0, None));
        let checkpoint = cm
            .save_with_satellite_meta(
                Arc::new(quest),
                satellite.as_ref(),
                revision,
                terminal_emission,
            )
            .await?;

        // 单调回写注册表中的最近检查点 ID(短临界区,无 await)。
        // WHY 单调:UUIDv7 生成的 `cp-*` ID 字典序即时间序,后台保存与显式保存
        // 交错完成时,只允许更大的 ID 覆盖,防止旧快照 ID 回退最新指针。
        // 前提:同进程/时钟不回拨;跨进程时钟回拨与事件顺序单调由 S4 持久化 v2 处理。
        if let Some(slot) = self.slot(quest_id) {
            let mut slot = Self::lock_slot(&slot);
            slot.set_checkpoint_id(&checkpoint.checkpoint_id);
        }

        // 发布 CheckpointSaved 事件(Critical,EventBus 据此优先投递)
        let event = NexusEvent::CheckpointSaved {
            metadata: EventMetadata::new("quest-engine"),
            quest_id: quest_id.to_string(),
            checkpoint_id: checkpoint.checkpoint_id.clone(),
            memory_snapshot_hash: checkpoint.memory_snapshot_hash.clone(),
        };
        self.event_bus.publish(event).await?;
        info!(
            quest_id = %quest_id,
            checkpoint_id = %checkpoint.checkpoint_id,
            "CheckpointSaved 事件已发布"
        );
        Ok(checkpoint)
    }

    /// 从最新检查点恢复 Quest — 发布 CheckpointLoaded 事件
    ///
    /// 流程:
    /// 1. 加载最新检查点并解码 Quest + 卫星态(load_latest_full:磁盘 IO +
    ///    完整性校验 + MessagePack 解码 + 副本克隆全部在阻塞线程池内执行,WP-05)
    /// 2. 存入注册表(覆盖现有条目)
    /// 3. 卫星态回填注册表(卫星态接线工作包):Some → insert 供下游桥经
    ///    `satellite_state` 读回重建组件态;None → remove 防旧恢复残留
    ///    (前次恢复可能注入过卫星态,本次从无卫星态的旧 checkpoint 恢复时
    ///    必须清空,否则桥会拿到与本次 Quest 快照不配对的陈旧组件态)
    /// 4. 发布 CheckpointLoaded 事件
    ///
    /// WHY 签名保持 `Result<Quest>` 不变:恢复侧卫星态经引擎注册表传递而非
    /// 返回值扩展,外部调用方( chimera-cli 等)零改动兼容。
    pub async fn restore_from_checkpoint(&self, quest_id: &str) -> Result<Quest, QuestError> {
        let cm = self
            .checkpoint_manager
            .as_ref()
            .ok_or_else(|| QuestError::CheckpointNotFound("checkpoints disabled".into()))?;
        let (checkpoint, mut registry_quest, mut quest, satellite, revision, terminal_emission) =
            cm.load_latest_full_with_meta(quest_id)
                .await?
                .ok_or_else(|| {
                    QuestError::CheckpointNotFound(format!("no checkpoint for {quest_id}"))
                })?;

        // 用实际加载的检查点 ID 回填两个 Quest 副本:落盘快照的序列化早于
        // 新 checkpoint_id 生成,快照内字段可能滞后一代(见 save_checkpoint 注释)。
        let loaded_checkpoint_id = checkpoint.checkpoint_id.clone();
        registry_quest.checkpoint_id = Some(loaded_checkpoint_id.clone());
        quest.checkpoint_id = Some(loaded_checkpoint_id);

        // 存入注册表(若已存在则覆盖,模拟"崩溃后重启"场景)
        // WHY 无 clone:注册表副本已在阻塞池内克隆完毕(见 load_latest_full),
        // 此处仅所有权移动,async 线程零 payload 拷贝
        self.quests.insert(
            quest_id.to_string(),
            Arc::new(Mutex::new(QuestSlot::restored_with_emission(
                registry_quest,
                revision,
                terminal_emission,
            ))),
        );

        // 卫星态回填:Some 写入,None 清理(语义见方法 doc 步骤 3)
        match satellite {
            Some(sat) => {
                self.satellites.insert(quest_id.to_string(), sat);
            }
            None => {
                self.satellites.remove(quest_id);
            }
        }

        // 发布 CheckpointLoaded 事件
        let event = NexusEvent::CheckpointLoaded {
            metadata: EventMetadata::new("quest-engine"),
            quest_id: quest_id.to_string(),
            checkpoint_id: checkpoint.checkpoint_id,
        };
        self.event_bus.publish(event).await?;
        info!(
            quest_id = %quest_id,
            "CheckpointLoaded 事件已发布,Quest 已从检查点恢复"
        );
        Ok(quest)
    }

    /// 从用户意图创建 Quest — 自动分解任务图并发布 QuestCreated 事件
    ///
    /// 流程:
    /// 1. 调用 `decompose` 按规则分解任务
    /// 2. `validate_dag` 校验无环
    /// 3. `sort_tasks_topologically` 按依赖定序(把"Vec 序恰好等于依赖序"
    ///    从分解器的巧合升为显式不变量)
    /// 4. 生成 quest_id(UUIDv7,时间有序)
    /// 5. 创建 Quest 实例,默认思考模式 Standard
    /// 6. TTG 自动模式选择(若已配置)
    /// 7. 存入 DashMap
    /// 8. 发布 QuestCreated 事件
    pub async fn create_quest(&self, intent: UserIntent) -> Result<Quest, QuestError> {
        // 1. 分解任务
        let tasks = self.decompose(&intent)?;
        // 2. 校验 DAG 无环(Linear 产出线性链、HeuristicDag 产出前向边——
        //    依赖只指向更早任务,结构上均无环;此处为防御性校验)
        validate_dag(&tasks)?;
        // 3. 依赖定序:把"quest.tasks 的 Vec 序恰好等于依赖序"从 decompose 的
        //    巧合升为显式不变量。下游多个消费者直接按 Vec 序取用——
        //    编号任务列表(commands/quest.rs、chimera-cli/src/orchestrator.rs)、
        //    TTG 依赖深度(ttg.rs::compute_dependency_depth)、轨迹导出
        //    (trajectory_exporter.rs)、长任务地图(long_task_map.rs),
        //    定序后任意生产者给出乱序任务表都能被纠正。
        //
        //    WHY 不合并掉上方的 `validate_dag` 走单遍:它当前唯一的生产调用方
        //    就是本行,删了它即用一个新死 API 换一个旧死 API(本仓
        //    scripts/check_dead_contract_apis.py / ADR-197 A6 正是要抓这一类)。
        //    两遍 Kahn 的代价在冷路径上可忽略(任务数受 max_tasks_per_quest
        //    上限约束,且被 UUIDv7 生成 + DashMap 插入 + TTG await + 事件发布
        //    完全掩盖);若未来 DAG 规模增长,须以 criterion 证据再合并单遍。
        let tasks = sort_tasks_topologically(tasks)?;
        // 4. 生成 quest_id(UUIDv7 时间有序,便于跨进程因果追踪)
        let quest_id = format!("quest-{}", Uuid::now_v7());
        // 5. 创建 Quest 实例(默认 Standard,TTG 集成后自动选择)
        let title = extract_title(&intent.raw_text);
        let mut quest = Quest {
            quest_id: quest_id.clone(),
            title,
            tasks,
            thinking_mode: ThinkingMode::Standard,
            checkpoint_id: None,
            priority: 128,
        };
        let task_count = quest.tasks.len() as u32;

        // 6. TTG 自动模式选择(若已配置)
        //    WHY 在插入 DashMap 前选择:减少锁竞争(不需要先插入再 get_mut 更新)
        //    默认 BudgetTier::LowTier — 新 Quest 尚无预算历史,
        //    LowTier 使 TTG 根据复杂度保守选择:简单→Fast,中等→Standard,复杂→Standard。
        //    DECB 启动后通过 ttg_on_budget_adjusted 联动切换到实际档位。
        if let Some(governor) = &self.ttg_governor {
            match governor
                .select_mode_and_publish(&quest_id, &quest, BudgetTier::LowTier)
                .await
            {
                Ok(Some((mode, _reason))) => {
                    quest.thinking_mode = mode;
                    debug!(
                        quest_id = %quest_id,
                        ?mode,
                        "TTG 自动选择思考模式"
                    );
                }
                Ok(None) => {} // 模式未变化,无需操作
                Err(e) => {
                    warn!(
                        quest_id = %quest_id,
                        error = %e,
                        "TTG 自动选择失败,使用默认 Standard 模式"
                    );
                }
            }
        }

        // 7. 存入注册表
        self.quests.insert(
            quest_id.clone(),
            Arc::new(Mutex::new(QuestSlot::new(quest.clone()))),
        );
        debug!(
            quest_id = %quest_id,
            task_count,
            "Quest 已创建并注册"
        );
        // 8. 发布 QuestCreated 事件
        let event = NexusEvent::QuestCreated {
            metadata: EventMetadata::new("quest-engine"),
            quest_id: quest_id.clone(),
            title: quest.title.clone(),
            task_count,
        };
        self.event_bus.publish(event).await?;
        info!(quest_id = %quest_id, "QuestCreated 事件已发布");
        Ok(quest)
    }

    /// 任务分解 — Week 2 阶段使用规则分解器
    ///
    /// 规则:
    /// - 按 `。!?.?`(中英文句末标点)切分 raw_text 为句子
    /// - 每个非空句子作为一个 Task
    /// - 限制在 `max_tasks_per_quest` 内(超出截断)
    /// - 依赖关系:按 `config.dependency_mode` 选择推断策略(WP-E 方案 C)——
    ///   Linear(默认)= 线性链 task_i → task_{i-1},与旧硬编码逐字节等价;
    ///   HeuristicDag = 句首序数/承接词产边,独立句无依赖(波次并行)
    /// - 若无有效句子,创建单个占位 Task
    fn decompose(&self, intent: &UserIntent) -> Result<Vec<Task>, QuestError> {
        let sentences = split_sentences(&intent.raw_text);
        let max = self.config.max_tasks_per_quest as usize;

        // 截断到上限,防止任务爆炸(架构红线:单 Quest ≤ 16 任务)
        // WHY 收敛为 String:依赖推断策略接口(&[String])的所有权边界
        let sentences: Vec<String> = sentences
            .into_iter()
            .take(max)
            .map(str::to_string)
            .collect();

        if sentences.is_empty() {
            // 无有效句子时创建占位任务,保证 Quest 至少有一个 Task
            return Ok(vec![Task {
                task_id: "task-0".to_string(),
                description: intent.raw_text.clone(),
                status: TaskStatus::Pending,
                dependencies: vec![],
            }]);
        }

        // WP-E 方案 C(用户裁决) + R12 合流(ADR-300)：两套旋钮并存且语义正交。
        // - `dag_mode == MultiRoot` ⇒ 句子间无依赖（对方 ADR-231，允许多根并行）；
        // - 否则走 `dependency_inference(dependency_mode)`：Linear 与旧硬编码逐字节等价
        //   （`decompose::tests::linear_matches_legacy` 锁定），HeuristicDag 的边只指向
        //   更早句子 ⇒ 结构上无环，生产路径仍经 create_quest 的 validate_dag 防御校验。
        // WHY MultiRoot 优先于 HeuristicDag：前者是"显式要求无依赖"的强声明，后者是推断
        // 策略；用户显式要无依赖时不应被推断器重新连边。
        let multi_root = matches!(self.config.dag_mode, crate::config::DagMode::MultiRoot);
        let strategy = dependency_inference(self.config.dependency_mode);
        let inferred = strategy.infer(&sentences);

        let tasks = sentences
            .iter()
            .enumerate()
            .map(|(idx, sentence)| Task {
                task_id: format!("task-{idx}"),
                description: sentence.clone(),
                status: TaskStatus::Pending,
                dependencies: if multi_root {
                    Vec::new()
                } else {
                    inferred[idx].clone()
                },
            })
            .collect();
        Ok(tasks)
    }

    /// 更新任务状态 — 校验状态转换合法性并广播 QuestProgressUpdated 事件
    ///
    /// 合法转换:Pending→Running/Failed/Cancelled、Running→Completed/Failed/Cancelled,
    /// 以及同状态幂等转换;非法转换(如 Running→Pending、Completed→Running)返回 `InvalidStatus`。
    ///
    /// 自动检查点:若 Task 转为 Completed 且 `checkpoint_interval > 0`,
    /// 且累计完成数是 interval 的整数倍,触发 save_checkpoint。
    /// WHY:先 drop(entry) 释放 DashMap 写锁,再调用 save_checkpoint,
    /// 避免持锁 await 导致死锁(save_checkpoint 内部 get_quest 重入获取读锁)
    ///
    /// 若本次更新使所有 Task 达终态(Completed/Failed/Cancelled),自动调用
    /// `complete_quest`;同状态幂等重复更新不重复触发终态事件。
    pub async fn update_task_status(
        &self,
        quest_id: &str,
        task_id: &str,
        status: TaskStatus,
    ) -> Result<(), QuestError> {
        let slot = self
            .slot(quest_id)
            .ok_or_else(|| QuestError::QuestNotFound(quest_id.to_string()))?;
        let outcome = {
            let mut slot = Self::lock_slot(&slot);
            slot.update_task(task_id, status)?
        };
        let old_status = outcome.old_status;
        let transitioned = outcome.transitioned;
        let completed = outcome.completed;
        let total = outcome.total;
        let all_terminal = outcome.all_terminal;
        let terminal_status = outcome.terminal_status;
        let quest_id_owned = quest_id.to_string();

        debug!(
            quest_id = %quest_id_owned,
            task_id,
            old = ?old_status,
            new = ?status,
            "Task 状态已更新"
        );

        // 5. 发布 QuestProgressUpdated 事件（进度通知失败不得阻断终态事件 flush）
        let event = NexusEvent::QuestProgressUpdated {
            metadata: EventMetadata::new("quest-engine"),
            quest_id: quest_id_owned.clone(),
            completed,
            total,
        };
        if let Err(e) = self.event_bus.publish(event).await {
            warn!(
                quest_id = %quest_id_owned,
                error = %e,
                "QuestProgressUpdated 事件发布失败(状态已提交,终态事件仍将继续 flush)"
            );
        }

        // 6. 自动检查点:Task 完成 + interval>0 + 完成数是 interval 倍数
        //    WHY:仅 Completed 触发(非 Failed),Failed 由上层决定是否回滚
        //    WP-C2/ADR-286:checkpoint_async=true(默认)时后台 spawn 保存,
        //    把 ~4ms 磁盘固定开销移出状态更新关键路径;终态转换(all_terminal)
        //    前的最后一次检查点**恒同步**(durability 关键点:complete_quest
        //    发布终态事件后上层可能立即销毁 Quest,后台任务来不及
        //    快照就丢终态)。checkpoint_async=false 回滚为内联 await(历史行为)。
        if transitioned
            && status == TaskStatus::Completed
            && self.config.checkpoint_interval > 0
            && completed > 0
            && completed.is_multiple_of(self.config.checkpoint_interval)
        {
            // 检查点保存失败不应阻断 Task 状态更新流程,仅记录告警
            if all_terminal || !self.config.checkpoint_async {
                if let Err(e) = self.save_checkpoint(&quest_id_owned).await {
                    warn!(
                        quest_id = %quest_id_owned,
                        error = %e,
                        "自动检查点保存失败(不影响 Task 状态更新)"
                    );
                }
            } else {
                // 后台保存:fire-and-forget(幂等操作失败仅日志,§4.4 #7 允许;
                // QuestEngine Clone 为浅共享内核,任务内看到同一 Quest 状态)
                let engine = self.clone();
                let quest_id_bg = quest_id_owned.clone();
                tokio::spawn(async move {
                    if let Err(e) = engine.save_checkpoint(&quest_id_bg).await {
                        warn!(
                            quest_id = %quest_id_bg,
                            error = %e,
                            "后台自动检查点保存失败(不影响 Task 状态更新)"
                        );
                    }
                });
            }
        }

        if terminal_status.is_some() || all_terminal {
            if let Err(e) = self.flush_pending_terminal_events(&quest_id_owned).await {
                warn!(
                    quest_id = %quest_id_owned,
                    error = %e,
                    "终态事件发布失败(状态已提交,待 reconcile 重试)"
                );
            }
        }

        Ok(())
    }

    /// 完成 Quest — 发布 ExecutionCompleted 与 QuestCompleted 终态事件
    ///
    /// 事件契约(2026-12 S1 修复):
    /// - `ExecutionCompleted` 保留既有语义与发布顺序(先发),兼容既有订阅者与度量口径;
    /// - `QuestCompleted` 仅在 Quest 仍存在于注册表时发布,`status` 由
    ///   [`derive_quest_status`] 按任务终态派生;Quest 缺失(如已取消)不伪造终态事件;
    /// - `QuestCompleted` 发布失败仅告警不回滚:状态已提交且旧事件已发,返回 `Err`
    ///   会诱导调用方重试并重复发布 `ExecutionCompleted`(单写者/幂等/outbox 由后续状态机任务承接)。
    ///
    /// WHY:result_hash 使用 Quest 标题的简单哈希作为占位,
    /// 后续阶段由 GQEP 执行器提供真实产出哈希
    pub async fn complete_quest(&self, quest_id: &str) -> Result<(), QuestError> {
        // Q-1: 不存在 Quest 不伪造 ExecutionCompleted；状态是权威源。
        let Some(slot) = self.slot(quest_id) else {
            return Ok(());
        };
        {
            let mut slot = Self::lock_slot(&slot);
            let _ = slot.reserve_completion();
        }
        if let Err(e) = self.flush_pending_terminal_events(quest_id).await {
            warn!(
                quest_id = %quest_id,
                error = %e,
                "终态事件发布失败(状态已提交,等待 reconcile 重试)"
            );
        }
        Ok(())
    }

    /// 按位重试单个 Quest 的 pending 终态事件；已发送事件不会重复发布。
    pub async fn flush_pending_terminal_events(&self, quest_id: &str) -> Result<usize, QuestError> {
        let Some(slot) = self.slot(quest_id) else {
            return Ok(0);
        };
        // 串行化发布，避免并发 flush 在“读 pending→发布→标记”间重复发送。
        let _flush_guard = self.terminal_flush_lock.lock().await;
        let mut emitted = 0usize;
        let mut execution_latency_ms: Option<f64> = None;

        loop {
            let (pending, status, requested_by) = {
                let slot_guard = Self::lock_slot(&slot);
                let pending = slot_guard.pending_terminal_events();
                let requested_by = match &slot_guard.terminal {
                    Some(TerminalReason::Cancelled { reason }) => Some(reason.clone()),
                    _ => None,
                };
                (pending, slot_guard.terminal_status(), requested_by)
            };
            if pending.is_empty() {
                break;
            }
            for kind in pending {
                let publish_start = Instant::now();
                let event = match kind {
                    TerminalEventKind::QuestCancelled => NexusEvent::QuestCancelled {
                        metadata: EventMetadata::new("quest-engine"),
                        quest_id: quest_id.to_string(),
                        requested_by: requested_by
                            .clone()
                            .unwrap_or_else(|| "quest-engine".to_string()),
                    },
                    TerminalEventKind::ExecutionCompleted => NexusEvent::ExecutionCompleted {
                        metadata: EventMetadata::new("quest-engine"),
                        quest_id: quest_id.to_string(),
                        result_hash: simple_hash(quest_id),
                    },
                    TerminalEventKind::QuestCompleted => NexusEvent::QuestCompleted {
                        metadata: EventMetadata::new("quest-engine"),
                        quest_id: quest_id.to_string(),
                        status: status.unwrap_or(QuestStatus::Completed),
                    },
                };
                match self.event_bus.publish(event).await {
                    Ok(()) => {
                        if kind == TerminalEventKind::ExecutionCompleted {
                            execution_latency_ms =
                                Some(publish_start.elapsed().as_secs_f64() * 1000.0);
                        }
                        let mut slot_guard = Self::lock_slot(&slot);
                        if slot_guard.mark_terminal_event_sent(kind) {
                            emitted += 1;
                        }
                    }
                    Err(e) => {
                        warn!(
                            quest_id = %quest_id,
                            kind = ?kind,
                            error = %e,
                            "终态事件发布失败,保留 pending 等待 reconcile 重试"
                        );
                        return Err(QuestError::EventBusError(e));
                    }
                }
            }
        }

        let all_done = {
            let slot_guard = Self::lock_slot(&slot);
            slot_guard
                .terminal_emission
                .is_some_and(|emission| emission.is_complete())
        };
        if all_done {
            if let Some(latency_ms) = execution_latency_ms {
                self.record_terminal_metrics(quest_id, latency_ms);
            }
            // 取消不发 ExecutionCompleted，但终局后缓存/卫星态不再参与恢复。
            self.pending_samples.remove(quest_id);
            self.satellites.remove(quest_id);
        }
        Ok(emitted)
    }

    /// 扫描全部 Quest 槽位并重试 pending 终态事件；返回本轮实际补发数量。
    pub async fn reconcile_pending_terminal_events(&self) -> usize {
        let ids: Vec<String> = self
            .quests
            .iter()
            .map(|entry| entry.key().clone())
            .collect();
        let mut emitted = 0usize;
        for quest_id in ids {
            if let Ok(count) = self.flush_pending_terminal_events(&quest_id).await {
                emitted += count;
            }
        }
        emitted
    }

    fn record_terminal_metrics(&self, quest_id: &str, event_bus_latency_ms: f64) {
        // P2-1: 记录协调成本/推理增益比值(若 Quest 存在于注册表)
        // WHY 仅在 Quest 存在时记录:complete_quest 是 pub 方法,可能被外部直接调用,
        // 此时 Quest 可能不在注册表中(如测试场景),保持向后兼容不返回错误。
        if let Some(quest) = self.get_quest(quest_id) {
            let total = quest.tasks.len();
            let completed = quest
                .tasks
                .iter()
                .filter(|t| t.status == TaskStatus::Completed)
                .count();
            let task_success_rate = if total > 0 {
                completed as f32 / total as f32
            } else {
                0.0
            };
            let complexity = self
                .ttg_governor
                .as_ref()
                .map(|g| g.evaluate_complexity(&quest));
            let pending = self
                .pending_samples
                .remove(quest_id)
                .map(|(_, sample)| sample)
                .unwrap_or_default();
            let mut cost = CoordinationCostSample::new(
                event_bus_latency_ms,
                pending.ttg_switch_latency_ms.unwrap_or(0.0),
            );
            if let Some(latency) = pending.parliament_debate_latency_ms {
                cost = cost.with_parliament_debate(latency);
            }
            if let Some(overhead) = pending.delegation_overhead_ms {
                cost = cost.with_delegation_overhead(overhead);
            }
            let mut gain = InferenceGainSample::new(task_success_rate);
            if let Some(quality) = pending.consensus_quality {
                gain = gain.with_consensus_quality(quality);
            }
            let ratio = self.metrics.record_and_compute(&cost, &gain, complexity);
            info!(
                quest_id = %quest_id,
                task_total = total,
                task_success_rate,
                parliament_debate_latency_ms = ?cost.parliament_debate_latency_ms,
                delegation_overhead_ms = ?cost.delegation_overhead_ms,
                consensus_quality = ?gain.consensus_quality,
                coordination_ratio = %ratio.description(),
                "ExecutionCompleted 事件已发布 + P2-1 协调度量已记录(含接线样本)"
            );
        } else {
            info!(quest_id = %quest_id, "ExecutionCompleted 事件已发布(Quest 不在注册表,跳过度量记录)");
        }
    }

    /// 切换思考模式 — 发布 ThinkingModeSwitched 事件
    ///
    /// 当 TTG 治理器已配置时,委托给 `override_mode_and_publish`,
    /// 自动记录覆盖状态并发布事件。未配置时走原有手动切换逻辑。
    ///
    /// WHY 手动覆盖使用 HighTier:手动切换是用户/上层的显式决策,
    /// 不应受当前预算档位约束(Degraded 下用户仍可强制 Deep)。
    /// 预算约束仅作用于 TTG 自动选择路径(见 `ttg_auto_select`)。
    ///
    /// WHY:Parliament 订阅此事件,据此调整预算分配
    /// (Deep 模式消耗更多 token,需提前预留预算)
    pub async fn switch_thinking_mode(
        &self,
        quest_id: &str,
        new_mode: ThinkingMode,
    ) -> Result<(), QuestError> {
        // 协调度量接线闭环:TTG 切换延迟计时(此前 complete_quest 硬编码 0.0)
        let switch_start = Instant::now();

        // TTG 集成路径:委托给治理器,自动记录覆盖 + 发布事件
        if let Some(governor) = &self.ttg_governor {
            let mode = governor
                .override_mode_and_publish(quest_id, new_mode, BudgetTier::HighTier)
                .await?;
            // 同步更新 DashMap 中的 Quest 状态
            self.apply_thinking_mode(quest_id, mode)?;
            self.record_ttg_latency(quest_id, switch_start.elapsed().as_secs_f64() * 1000.0);
            return Ok(());
        }

        // 无 TTG 路径:原有手动切换逻辑
        let slot = self
            .slot(quest_id)
            .ok_or_else(|| QuestError::QuestNotFound(quest_id.to_string()))?;
        let from_mode = {
            let mut slot = Self::lock_slot(&slot);
            let from_mode = slot.quest.thinking_mode;
            if from_mode == new_mode {
                warn!(
                    quest_id = %quest_id,
                    ?new_mode,
                    "思考模式未变化,跳过切换"
                );
                return Ok(());
            }
            slot.set_thinking_mode(new_mode);
            from_mode
        };
        let quest_id_owned = quest_id.to_string();

        let event = NexusEvent::ThinkingModeSwitched {
            metadata: EventMetadata::new("quest-engine"),
            quest_id: quest_id_owned,
            from_mode: format!("{from_mode:?}"),
            to_mode: format!("{new_mode:?}"),
            // WHY reason="manual_switch":此方法为手动切换入口,
            // 区分于 TTG 自动选择与预算联动切换的 reason
            reason: "manual_switch".to_string(),
        };
        self.event_bus.publish(event).await?;
        info!(
            quest_id = %quest_id,
            from = ?from_mode,
            to = ?new_mode,
            "ThinkingModeSwitched 事件已发布"
        );
        Ok(())
    }

    /// 将思考模式应用到 DashMap 中的 Quest(内部辅助)
    ///
    /// WHY:TTG 治理器维护独立的模式注册表,但 Quest 结构体的 thinking_mode
    /// 字段需要同步更新,供 Parliament 等直接读取 Quest 的消费方使用。
    fn apply_thinking_mode(&self, quest_id: &str, mode: ThinkingMode) -> Result<(), QuestError> {
        let slot = self
            .slot(quest_id)
            .ok_or_else(|| QuestError::QuestNotFound(quest_id.to_string()))?;
        let mut slot = Self::lock_slot(&slot);
        slot.set_thinking_mode(mode);
        Ok(())
    }

    /// TTG 自动选择 — 基于 Quest 复杂度与预算档位自动选择思考模式
    ///
    /// 若未配置 TTG 治理器,返回当前 Quest 的模式(不做变更)。
    /// 若已配置,调用 `select_mode_and_publish` 并同步更新 Quest。
    pub async fn ttg_auto_select(
        &self,
        quest_id: &str,
        budget_tier: BudgetTier,
    ) -> Result<ThinkingMode, QuestError> {
        let quest = self
            .get_quest(quest_id)
            .ok_or_else(|| QuestError::QuestNotFound(quest_id.to_string()))?;

        let governor = match &self.ttg_governor {
            Some(g) => g,
            None => return Ok(quest.thinking_mode),
        };

        // 协调度量接线闭环:TTG 自动选择延迟计时
        let select_start = Instant::now();
        let selected = governor
            .select_mode_and_publish(quest_id, &quest, budget_tier)
            .await?;
        self.record_ttg_latency(quest_id, select_start.elapsed().as_secs_f64() * 1000.0);

        match selected {
            Some((mode, _reason)) => {
                self.apply_thinking_mode(quest_id, mode)?;
                Ok(mode)
            }
            None => Ok(quest.thinking_mode),
        }
    }

    /// TTG 预算联动 — DECB 档位变化时自动重新选择思考模式
    ///
    /// 若未配置 TTG 治理器,静默跳过(返回 Ok)。
    /// 配置时委托给 `on_budget_adjusted_and_publish` 并同步更新 Quest。
    pub async fn ttg_on_budget_adjusted(
        &self,
        quest_id: &str,
        old_tier: BudgetTier,
        new_tier: BudgetTier,
    ) -> Result<(), QuestError> {
        let quest = match self.get_quest(quest_id) {
            Some(q) => q,
            None => return Ok(()), // Quest 可能已完成或不存在,静默跳过
        };

        let governor = match &self.ttg_governor {
            Some(g) => g,
            None => return Ok(()),
        };

        if let Some((mode, _reason)) = governor
            .on_budget_adjusted_and_publish(quest_id, old_tier, new_tier, &quest)
            .await?
        {
            self.apply_thinking_mode(quest_id, mode)?;
        }
        Ok(())
    }

    /// 按 ID 获取 Quest 克隆(不存在返回 None)
    pub fn get_quest(&self, quest_id: &str) -> Option<Quest> {
        let slot = self.slot(quest_id)?;
        let quest = Self::lock_slot(&slot).snapshot_quest();
        Some(quest)
    }

    /// 列出所有 Quest(无序，含已取消终态 tombstone)
    pub fn list_quests(&self) -> Vec<Quest> {
        let slots: Vec<_> = self
            .quests
            .iter()
            .map(|entry| Arc::clone(entry.value()))
            .collect();
        slots
            .into_iter()
            .map(|slot| Self::lock_slot(&slot).snapshot_quest())
            .collect()
    }

    /// 查询 Quest 生命周期状态（兼容只读诊断面）。
    pub fn quest_state(&self, quest_id: &str) -> Option<QuestLifecycleState> {
        let slot = self.slot(quest_id)?;
        let state = Self::lock_slot(&slot).state;
        Some(state)
    }

    /// 暂停指定 Quest,并发布 QuestPaused 状态变更事件
    ///
    /// WHY M4:消费 TUI 发布的 QuestPauseRequested 请求,将 Quest 标记为暂停,
    /// 并通过 EventBus 反馈状态变更,完成双向控制闭环。
    pub async fn pause_quest(&self, quest_id: &str, requested_by: &str) -> Result<(), QuestError> {
        let slot = self
            .slot(quest_id)
            .ok_or_else(|| QuestError::QuestNotFound(quest_id.to_string()))?;
        let changed = {
            let mut slot = Self::lock_slot(&slot);
            slot.pause()?
        };
        if !changed {
            return Ok(());
        }
        let event = NexusEvent::QuestPaused {
            metadata: EventMetadata::new("quest-engine"),
            quest_id: quest_id.to_string(),
            requested_by: requested_by.to_string(),
        };
        self.event_bus.publish(event).await?;
        info!(quest_id = %quest_id, "Quest 已暂停");
        Ok(())
    }

    /// 恢复指定 Quest,并发布 QuestResumed 状态变更事件
    pub async fn resume_quest(&self, quest_id: &str, requested_by: &str) -> Result<(), QuestError> {
        let slot = self
            .slot(quest_id)
            .ok_or_else(|| QuestError::QuestNotFound(quest_id.to_string()))?;
        let changed = {
            let mut slot = Self::lock_slot(&slot);
            slot.resume()?
        };
        if !changed {
            return Ok(());
        }
        let event = NexusEvent::QuestResumed {
            metadata: EventMetadata::new("quest-engine"),
            quest_id: quest_id.to_string(),
            requested_by: requested_by.to_string(),
        };
        self.event_bus.publish(event).await?;
        info!(quest_id = %quest_id, "Quest 已恢复");
        Ok(())
    }

    /// 取消指定 Quest，保留 Cancelled tombstone 并发布 QuestCancelled 状态变更事件
    ///
    /// WHY M5:消费 TUI 发布的 QuestCancelRequested 请求,将 Quest 标记为 Cancelled
    /// 并保留可查询终态,通过 EventBus 反馈状态变更,完成取消控制闭环。
    ///
    /// # 幂等语义(与 pause_quest 的 Err 行为不同)
    /// 取消不存在的 quest_id 时记录 warn 并返回 Ok:取消操作的目标状态
    /// (Quest 不存在)在 ID 缺失时已经达成,视为幂等成功,不影响其他 Quest。
    /// 这与 resume_quest 中 `remove` 的幂等性一致,避免上层重试时误报失败。
    pub async fn cancel_quest(&self, quest_id: &str, requested_by: &str) -> Result<(), QuestError> {
        let Some(slot) = self.slot(quest_id) else {
            warn!(
                quest_id = %quest_id,
                "取消请求针对不存在的 Quest,视为幂等成功"
            );
            return Ok(());
        };
        let changed = {
            let mut slot = Self::lock_slot(&slot);
            slot.cancel(requested_by)?
        };
        if !changed {
            // 已取消但有 pending 事件时仍允许补发；无 pending 时幂等返回。
            if let Err(e) = self.flush_pending_terminal_events(quest_id).await {
                warn!(quest_id = %quest_id, error = %e, "取消终态事件补发失败");
            }
            return Ok(());
        }

        if let Err(e) = self.flush_pending_terminal_events(quest_id).await {
            warn!(
                quest_id = %quest_id,
                error = %e,
                "取消终态事件发布失败(状态已提交,等待 reconcile 重试)"
            );
        }

        info!(quest_id = %quest_id, "Quest 已取消");
        Ok(())
    }

    /// 调整指定 Quest 的优先级,并发布 QuestPriorityAdjusted 状态变更事件
    ///
    /// WHY M5:消费 TUI 发布的 QuestPriorityChanged 请求,修改 Quest 的 priority 字段,
    /// 并通过 EventBus 反馈状态变更,供 TUI 刷新 Quest 列表排序,完成优先级控制闭环。
    ///
    /// # 错误处理
    /// quest_id 不存在时返回 `QuestNotFound`(与 pause_quest 一致):
    /// 优先级调整不是幂等操作,无法对不存在的 Quest 修改字段。
    pub async fn adjust_priority(
        &self,
        quest_id: &str,
        new_priority: u8,
        requested_by: &str,
    ) -> Result<(), QuestError> {
        let slot = self
            .slot(quest_id)
            .ok_or_else(|| QuestError::QuestNotFound(quest_id.to_string()))?;
        {
            let mut slot = Self::lock_slot(&slot);
            slot.set_priority(new_priority);
        }

        let event = NexusEvent::QuestPriorityAdjusted {
            metadata: EventMetadata::new("quest-engine"),
            quest_id: quest_id.to_string(),
            new_priority,
            requested_by: requested_by.to_string(),
        };
        self.event_bus.publish(event).await?;
        info!(
            quest_id = %quest_id,
            new_priority,
            "Quest 优先级已调整"
        );
        Ok(())
    }

    /// 查询 Quest 是否处于暂停状态
    pub fn is_paused(&self, quest_id: &str) -> bool {
        self.quest_state(quest_id)
            .is_some_and(|state| state == QuestLifecycleState::Paused)
    }

    /// 获取配置引用(用于测试与调试)
    pub fn config(&self) -> &QuestConfig {
        &self.config
    }
}

/// 校验状态转换合法性 — 委托纯状态机实现，保留模块内测试调用面。
#[cfg(test)]
fn is_valid_transition(from: TaskStatus, to: TaskStatus) -> bool {
    crate::state::is_valid_task_transition(from, to)
}

/// 句子切分 — 按 `。!?.?`(中英文句末标点)切分,保留非空句子
///
/// WHY:Week 2 阶段使用规则分解,后续阶段替换为 LLM 分解器。
/// 此函数仅做简单切分,不处理嵌套引号等复杂语义。
fn split_sentences(text: &str) -> Vec<&str> {
    text.split(['。', '!', '?', '.', '？', '！'])
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect()
}

/// 从原始文本提取标题 — 取第一个句子或前 50 字符
fn extract_title(raw_text: &str) -> String {
    let first_sentence = raw_text
        .split(['。', '!', '?', '.', '？', '！'])
        .next()
        .unwrap_or("")
        .trim();
    if first_sentence.len() <= 50 {
        first_sentence.to_string()
    } else {
        // 截断到 50 字符(按 char 边界,避免切断多字节字符)
        first_sentence.chars().take(50).collect()
    }
}

/// 简单哈希 — 用于占位 result_hash
///
/// WHY:Week 2 阶段不引入 sha2 依赖,使用 FNV-1a 变体作为占位。
/// 后续阶段由 GQEP 执行器提供真实 SHA-256 哈希。
fn simple_hash(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325; // FNV offset basis
    for byte in input.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3); // FNV prime
    }
    format!("{hash:016x}")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::state::derive_quest_status;
    use nexus_contracts::MultimodalInput;

    fn make_intent(text: &str) -> UserIntent {
        UserIntent {
            intent_id: "i-1".into(),
            raw_text: text.into(),
            multimodal_inputs: vec![MultimodalInput::Text(text.into())],
            risk_level: 10,
        }
    }

    /// ADR-257 D1 案 β 浅共享语义锁：Clone 后两视图对同一 Quest 注册表可见——
    /// 任一视图 create_quest，另一视图立即可查（非独立副本）。
    #[tokio::test]
    async fn quest_engine_clone_shares_state() {
        let engine = QuestEngine::new(EventBus::new());
        // 原视图先建一个 Quest
        let q1 = engine.create_quest(make_intent("原始视图")).await.unwrap();
        // Clone 出第二视图
        let cloned = engine.clone();
        // 第二视图能看到第一视图创建的 Quest（共享注册表）
        assert!(
            cloned.get_quest(&q1.quest_id).is_some(),
            "Clone 视图必须看见原视图创建的 Quest"
        );
        // 反向：第二视图新建 Quest，原视图同样可见
        let q2 = cloned.create_quest(make_intent("克隆视图")).await.unwrap();
        assert!(
            engine.get_quest(&q2.quest_id).is_some(),
            "原视图必须看见 Clone 视图创建的 Quest"
        );
        // 两视图注册表规模一致（同一底层 DashMap）
        assert_eq!(engine.list_quests().len(), cloned.list_quests().len());
    }

    #[test]
    fn test_split_sentences_chinese() {
        let s = split_sentences("第一步分析。第二步设计。第三步实现。");
        assert_eq!(s.len(), 3);
        assert_eq!(s[0], "第一步分析");
    }

    #[test]
    fn test_split_sentences_mixed_punctuation() {
        let s = split_sentences("Analyze. Design! Implement? Test.");
        assert_eq!(s.len(), 4);
    }

    #[test]
    fn test_split_sentences_empty() {
        let s = split_sentences("");
        assert!(s.is_empty());
    }

    #[test]
    fn test_split_sentences_only_punctuation() {
        let s = split_sentences("。。。!!!");
        assert!(s.is_empty());
    }

    #[test]
    fn test_is_valid_transition_legal() {
        use TaskStatus::*;
        assert!(is_valid_transition(Pending, Running));
        assert!(is_valid_transition(Running, Completed));
        assert!(is_valid_transition(Running, Failed));
    }

    #[test]
    fn test_is_valid_transition_illegal() {
        use TaskStatus::*;
        assert!(!is_valid_transition(Running, Pending));
        assert!(!is_valid_transition(Completed, Running));
        assert!(!is_valid_transition(Failed, Running));
        assert!(!is_valid_transition(Pending, Completed));
        // Phase 5: Pending→Failed 已合法（调度器可在启动前失败）；
        // Completed→Failed 仍非法（终态不可改写）。
        assert!(!is_valid_transition(Completed, Failed));
    }

    #[test]
    fn test_is_valid_transition_idempotent() {
        use TaskStatus::*;
        assert!(is_valid_transition(Pending, Pending));
        assert!(is_valid_transition(Completed, Completed));
    }

    /// 单调回写守卫:若注册表已有更大的未来 checkpoint_id,旧保存不得回退指针。
    #[tokio::test]
    async fn save_checkpoint_does_not_regress_newer_checkpoint_id() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = QuestEngine::with_checkpoints(
            EventBus::new(),
            QuestConfig::default(),
            tmp.path().to_path_buf(),
        );
        let quest = engine.create_quest(make_intent("单任务。")).await.unwrap();
        let future_id = "cp-ffffffff-ffff-7fff-ffff-ffffffffffff".to_string();
        let mut stored = engine.get_quest(&quest.quest_id).unwrap();
        stored.checkpoint_id = Some(future_id.clone());
        engine.quests.insert(
            quest.quest_id.clone(),
            Arc::new(Mutex::new(QuestSlot::new(stored))),
        );

        let saved = engine.save_checkpoint(&quest.quest_id).await.unwrap();
        assert_ne!(saved.checkpoint_id, future_id);
        assert_eq!(
            engine.get_quest(&quest.quest_id).unwrap().checkpoint_id,
            Some(future_id),
            "旧检查点 ID 不得覆盖注册表中更新的 ID"
        );
    }

    #[test]
    fn test_derive_quest_status_priority_and_incomplete_fallback() {
        use QuestStatus::{
            Cancelled as QuestCancelled, Completed as QuestCompleted, Failed as QuestFailed,
        };
        let task = |status: TaskStatus| Task {
            task_id: "t".to_string(),
            description: "d".to_string(),
            status,
            dependencies: Vec::new(),
        };

        assert_eq!(
            derive_quest_status(&[]),
            QuestFailed,
            "空任务集合不算成功交付"
        );
        assert_eq!(
            derive_quest_status(&[task(TaskStatus::Completed), task(TaskStatus::Completed)]),
            QuestCompleted
        );
        assert_eq!(
            derive_quest_status(&[task(TaskStatus::Completed), task(TaskStatus::Failed)]),
            QuestFailed
        );
        assert_eq!(
            derive_quest_status(&[task(TaskStatus::Completed), task(TaskStatus::Cancelled)]),
            QuestCancelled
        );
        assert_eq!(
            derive_quest_status(&[task(TaskStatus::Cancelled), task(TaskStatus::Failed)]),
            QuestFailed,
            "Failed 优先于 Cancelled"
        );
        assert_eq!(
            derive_quest_status(&[task(TaskStatus::Pending), task(TaskStatus::Completed)]),
            QuestFailed,
            "未终态任务不得虚报为成功交付"
        );
        assert_eq!(
            derive_quest_status(&[task(TaskStatus::Running), task(TaskStatus::Paused)]),
            QuestFailed
        );
    }

    #[test]
    fn test_extract_title_short() {
        let title = extract_title("这是一个短标题。后续内容。");
        assert_eq!(title, "这是一个短标题");
    }

    #[test]
    fn test_extract_title_long() {
        let long =
            "这是一个非常非常非常非常非常非常非常非常非常非常非常非常非常非常非常非常非常长的标题";
        let title = extract_title(long);
        assert!(title.chars().count() <= 50);
    }

    #[test]
    fn test_simple_hash_deterministic() {
        let h1 = simple_hash("test");
        let h2 = simple_hash("test");
        assert_eq!(h1, h2);
        assert_ne!(simple_hash("test"), simple_hash("other"));
    }

    #[test]
    fn test_decompose_linear_chain() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus);
        let intent = make_intent("第一步。第二步。第三步。");
        let tasks = engine.decompose(&intent).unwrap();
        assert_eq!(tasks.len(), 3);
        assert!(tasks[0].dependencies.is_empty());
        assert_eq!(tasks[1].dependencies, vec!["task-0"]);
        assert_eq!(tasks[2].dependencies, vec!["task-1"]);
    }

    /// WP-E 方案 C:HeuristicDag 模式下,句首承接词产生依赖边、独立句无依赖
    #[test]
    fn test_decompose_heuristic_dag_mode() {
        let bus = EventBus::new();
        let config = QuestConfig {
            dependency_mode: crate::decompose::DependencyMode::HeuristicDag,
            ..QuestConfig::default()
        };
        let engine = QuestEngine::with_config(bus, config);
        let intent = make_intent("编译核心。然后运行测试。写文档。");
        let tasks = engine.decompose(&intent).unwrap();
        assert_eq!(tasks.len(), 3);
        assert!(tasks[0].dependencies.is_empty(), "首句无前驱");
        assert_eq!(
            tasks[1].dependencies,
            vec!["task-0"],
            "「然后」承接词必须链到前一句"
        );
        assert!(tasks[2].dependencies.is_empty(), "独立句无依赖(可并行)");
    }

    #[test]
    fn test_decompose_empty_creates_placeholder() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus);
        let intent = make_intent("");
        let tasks = engine.decompose(&intent).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].task_id, "task-0");
    }

    #[test]
    fn test_decompose_respects_max_tasks() {
        let bus = EventBus::new();
        let config = QuestConfig::new(3, 1);
        let engine = QuestEngine::with_config(bus, config);
        let intent = make_intent("一。二。三。四。五。六。");
        let tasks = engine.decompose(&intent).unwrap();
        assert_eq!(tasks.len(), 3); // 截断到 max=3
    }

    #[tokio::test]
    async fn test_create_quest_publishes_event() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus);
        let intent = make_intent("分析需求。设计方案。");
        let quest = engine.create_quest(intent).await.unwrap();
        assert_eq!(quest.tasks.len(), 2);
        let event = rx.recv().await.unwrap();
        match event {
            NexusEvent::QuestCreated { quest_id, .. } => {
                assert_eq!(quest_id, quest.quest_id);
            }
            other => panic!("expected QuestCreated, got {other:?}"),
        }
    }

    // ============================================================
    // P1-6: TTG 集成测试
    // ============================================================

    #[tokio::test]
    async fn test_create_quest_with_ttg_auto_selects_mode() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let governor = TtgGovernor::with_event_bus(crate::ttg::TtgConfig::default(), bus.clone());
        let mut engine = QuestEngine::new(bus);
        engine.set_ttg_governor(governor);

        // 简单意图(2 个句子 = 2 个任务,≤ simple_task_threshold=3)→ Fast
        let intent = make_intent("分析需求。设计方案。");
        let quest = engine.create_quest(intent).await.unwrap();

        // TTG 应为简单任务选择 Fast 模式
        assert_eq!(
            quest.thinking_mode,
            ThinkingMode::Fast,
            "简单任务应自动选择 Fast 模式"
        );

        // 应收 ThinkingModeSwitched + QuestCreated 两个事件
        let mut saw_mode_switch = false;
        let mut saw_quest_created = false;
        for _ in 0..2 {
            let event = rx.recv().await.unwrap();
            match event {
                NexusEvent::ThinkingModeSwitched { to_mode, .. } => {
                    assert_eq!(to_mode, "Fast");
                    saw_mode_switch = true;
                }
                NexusEvent::QuestCreated { .. } => {
                    saw_quest_created = true;
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(saw_mode_switch, "应发布 ThinkingModeSwitched 事件");
        assert!(saw_quest_created, "应发布 QuestCreated 事件");
    }

    #[tokio::test]
    async fn test_create_quest_without_ttg_defaults_standard() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus);
        let intent = make_intent("分析需求。设计方案。");
        let quest = engine.create_quest(intent).await.unwrap();
        // 无 TTG 时应保持默认 Standard
        assert_eq!(quest.thinking_mode, ThinkingMode::Standard);
    }

    #[tokio::test]
    async fn test_ttg_auto_select_updates_quest_in_dashmap() {
        let bus = EventBus::new();
        let governor = TtgGovernor::with_event_bus(crate::ttg::TtgConfig::default(), bus.clone());
        let mut engine = QuestEngine::new(bus);
        engine.set_ttg_governor(governor);

        let intent = make_intent("分析。");
        let quest = engine.create_quest(intent).await.unwrap();
        // DashMap 中的 Quest 也应更新为 Fast
        let stored = engine.get_quest(&quest.quest_id).unwrap();
        assert_eq!(stored.thinking_mode, ThinkingMode::Fast);
    }

    #[tokio::test]
    async fn test_switch_thinking_mode_with_ttg_delegates() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let governor = TtgGovernor::with_event_bus(crate::ttg::TtgConfig::default(), bus.clone());
        let mut engine = QuestEngine::new(bus);
        engine.set_ttg_governor(governor);

        let intent = make_intent("分析需求。");
        let quest = engine.create_quest(intent).await.unwrap();
        // 消费 create_quest 产生的事件
        let _ = rx.recv().await; // ThinkingModeSwitched
        let _ = rx.recv().await; // QuestCreated

        // 手动切换到 Deep — TTG 应记录为手动覆盖
        engine
            .switch_thinking_mode(&quest.quest_id, ThinkingMode::Deep)
            .await
            .unwrap();

        let stored = engine.get_quest(&quest.quest_id).unwrap();
        assert_eq!(stored.thinking_mode, ThinkingMode::Deep);

        // 验证 TTG 治理器记录了覆盖状态
        assert!(engine
            .ttg_governor()
            .unwrap()
            .is_overridden(&quest.quest_id));
    }

    #[tokio::test]
    async fn test_ttg_on_budget_adjusted_integration() {
        let bus = EventBus::new();
        let governor = TtgGovernor::with_event_bus(crate::ttg::TtgConfig::default(), bus.clone());

        // 验证 HighTier 下 12 任务 → Deep(规则 4)— 在 move 到 engine 前测试
        let long_text = "一。二。三。四。五。六。七。八。九。十。十一。十二。";
        let intent = make_intent(long_text);
        // 注:select_mode 内部通过 tasks.len() 计数,此处直接构造 12 任务的 quest
        let quest_with_tasks = Quest {
            quest_id: "test-quest-2".to_string(),
            title: "test".to_string(),
            tasks: (0..12)
                .map(|i| nexus_contracts::domain::Task {
                    task_id: format!("task-{i}"),
                    description: format!("任务 {i}"),
                    dependencies: vec![],
                    status: nexus_contracts::task::TaskStatus::Pending,
                })
                .collect(),
            thinking_mode: ThinkingMode::Standard,
            checkpoint_id: None,
            priority: 128,
        };
        let (mode, _reason) = governor.select_mode(&quest_with_tasks, BudgetTier::HighTier);
        assert_eq!(
            mode,
            ThinkingMode::Deep,
            "12 任务 + HighTier → Deep(规则 4)"
        );

        let mut engine = QuestEngine::new(bus);
        engine.set_ttg_governor(governor);

        // 创建一个复杂 Quest(12 个任务 > complex_task_threshold=10)
        // create_quest 默认使用 LowTier → 规则 3(OR 条件) → Standard
        let quest = engine.create_quest(intent).await.unwrap();
        assert_eq!(
            quest.thinking_mode,
            ThinkingMode::Standard,
            "12 任务 + LowTier → Standard(规则 3 OR 条件)"
        );

        // 模拟预算降级:LowTier → Degraded,应自动切换为 Fast
        engine
            .ttg_on_budget_adjusted(&quest.quest_id, BudgetTier::LowTier, BudgetTier::Degraded)
            .await
            .unwrap();

        let stored = engine.get_quest(&quest.quest_id).unwrap();
        assert_eq!(
            stored.thinking_mode,
            ThinkingMode::Fast,
            "Degraded 预算应强制 Fast"
        );
    }

    #[tokio::test]
    async fn test_ttg_on_budget_adjusted_without_governor_is_noop() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus);
        let intent = make_intent("分析。");
        let quest = engine.create_quest(intent).await.unwrap();

        // 无 TTG 时 ttg_on_budget_adjusted 应静默成功
        let result = engine
            .ttg_on_budget_adjusted(&quest.quest_id, BudgetTier::LowTier, BudgetTier::Degraded)
            .await;
        assert!(result.is_ok());

        // 模式不变
        let stored = engine.get_quest(&quest.quest_id).unwrap();
        assert_eq!(stored.thinking_mode, ThinkingMode::Standard);
    }

    // ============================================================
    // M4 扩展测试:Quest 暂停/恢复控制
    // ============================================================

    #[tokio::test]
    async fn test_pause_resume_quest_updates_state_and_publishes_events() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus);
        let intent = make_intent("分析需求。");
        let quest = engine.create_quest(intent).await.unwrap();

        // 消费 QuestCreated 事件
        let _ = rx.recv().await.unwrap();

        engine
            .pause_quest(&quest.quest_id, "operator")
            .await
            .unwrap();
        assert!(engine.is_paused(&quest.quest_id));

        let event = rx.recv().await.unwrap();
        match event {
            NexusEvent::QuestPaused { quest_id, .. } => {
                assert_eq!(quest_id, quest.quest_id);
            }
            other => panic!("expected QuestPaused, got {other:?}"),
        }

        engine
            .resume_quest(&quest.quest_id, "operator")
            .await
            .unwrap();
        assert!(!engine.is_paused(&quest.quest_id));

        let event = rx.recv().await.unwrap();
        match event {
            NexusEvent::QuestResumed { quest_id, .. } => {
                assert_eq!(quest_id, quest.quest_id);
            }
            other => panic!("expected QuestResumed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_pause_unknown_quest_returns_error() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus);
        let result = engine.pause_quest("nonexistent", "operator").await;
        assert!(matches!(result, Err(QuestError::QuestNotFound(_))));
    }

    #[test]
    fn test_is_paused_defaults_to_false() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus);
        assert!(!engine.is_paused("any-quest"));
    }

    // ============================================================
    // M5 扩展测试:Quest 取消与优先级调整
    // ============================================================

    #[tokio::test]
    async fn test_cancel_quest_removes_and_publishes_event() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus);
        let quest = engine
            .create_quest(make_intent("分析需求。"))
            .await
            .unwrap();
        // 消费 QuestCreated 事件
        let _ = rx.recv().await.unwrap();

        engine
            .cancel_quest(&quest.quest_id, "operator")
            .await
            .unwrap();

        // Quest 应保留为 Cancelled tombstone
        assert_eq!(
            engine.quest_state(&quest.quest_id),
            Some(QuestLifecycleState::Cancelled)
        );

        // 应发布 QuestCancelled 事件
        let event = rx.recv().await.unwrap();
        match event {
            NexusEvent::QuestCancelled {
                quest_id,
                requested_by,
                ..
            } => {
                assert_eq!(quest_id, quest.quest_id);
                assert_eq!(requested_by, "operator");
            }
            other => panic!("expected QuestCancelled, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_cancel_unknown_quest_is_idempotent() {
        // 幂等语义:取消不存在的 Quest 返回 Ok(不发布事件)
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus);
        let result = engine.cancel_quest("nonexistent", "operator").await;
        assert!(result.is_ok(), "取消不存在的 Quest 应幂等成功");
    }

    #[tokio::test]
    async fn test_cancel_quest_clears_paused_state() {
        // 取消已暂停的 Quest 应同时清理暂停标记,避免遗留状态
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus);
        let quest = engine
            .create_quest(make_intent("分析需求。"))
            .await
            .unwrap();
        let _ = rx.recv().await.unwrap(); // QuestCreated

        engine
            .pause_quest(&quest.quest_id, "operator")
            .await
            .unwrap();
        let _ = rx.recv().await.unwrap(); // QuestPaused
        assert!(engine.is_paused(&quest.quest_id));

        engine
            .cancel_quest(&quest.quest_id, "operator")
            .await
            .unwrap();
        let _ = rx.recv().await.unwrap(); // QuestCancelled

        // 取消后暂停标记应被清理(quest 保留为 Cancelled tombstone,但不再处于暂停态)
        assert!(!engine.is_paused(&quest.quest_id));
        assert_eq!(
            engine.quest_state(&quest.quest_id),
            Some(QuestLifecycleState::Cancelled)
        );
    }

    #[tokio::test]
    async fn test_adjust_priority_updates_and_publishes_event() {
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let engine = QuestEngine::new(bus);
        let quest = engine
            .create_quest(make_intent("分析需求。"))
            .await
            .unwrap();
        let _ = rx.recv().await.unwrap(); // QuestCreated
        assert_eq!(quest.priority, 128);

        engine
            .adjust_priority(&quest.quest_id, 200, "operator")
            .await
            .unwrap();

        // 优先级应已更新
        let stored = engine.get_quest(&quest.quest_id).unwrap();
        assert_eq!(stored.priority, 200);

        // 应发布 QuestPriorityAdjusted 事件
        let event = rx.recv().await.unwrap();
        match event {
            NexusEvent::QuestPriorityAdjusted {
                quest_id,
                new_priority,
                requested_by,
                ..
            } => {
                assert_eq!(quest_id, quest.quest_id);
                assert_eq!(new_priority, 200);
                assert_eq!(requested_by, "operator");
            }
            other => panic!("expected QuestPriorityAdjusted, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_adjust_priority_unknown_quest_returns_error() {
        // 不存在 ID 返回 QuestNotFound(与 pause_quest 一致)
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus);
        let result = engine.adjust_priority("nonexistent", 200, "operator").await;
        assert!(matches!(result, Err(QuestError::QuestNotFound(_))));
    }

    /// WP-C2/ADR-286:async 模式下 update_task_status 返回后检查点最终落盘
    ///
    /// WHY 轮询而非即时断言:后台保存是 fire-and-forget,返回时刻不保证已
    /// 落盘(这正是 async 语义);轮询窗口 5s 覆盖 spawn_blocking 调度抖动。
    #[tokio::test]
    async fn test_async_checkpoint_eventually_lands() {
        let dir = tempfile::tempdir().unwrap();
        let config = QuestConfig {
            checkpoint_interval: 1,
            checkpoint_async: true,
            ..QuestConfig::default()
        };
        let bus = EventBus::new();
        let engine = QuestEngine::with_checkpoints(bus, config, dir.path().to_path_buf());
        let intent = make_intent("做一件事。");
        let quest = engine.create_quest(intent).await.unwrap();
        // 状态机合法路径:Pending→Running→Completed
        engine
            .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
            .await
            .unwrap();
        engine
            .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
            .await
            .unwrap();
        // 后台任务最终落盘(interval=1 且 completed=1 是倍数 ⇒ 触发保存)
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut landed = false;
        while std::time::Instant::now() < deadline {
            if !engine
                .checkpoint_manager()
                .unwrap()
                .list_checkpoints(&quest.quest_id)
                .unwrap()
                .is_empty()
            {
                landed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(landed, "async 模式下后台检查点必须在 5s 内落盘");
    }

    /// WP-C2/ADR-286:checkpoint_async=false 回滚为同步内联(历史行为)——
    /// update_task_status 返回前检查点已落盘
    #[tokio::test]
    async fn test_sync_checkpoint_mode_persists_before_return() {
        let dir = tempfile::tempdir().unwrap();
        let config = QuestConfig {
            checkpoint_interval: 1,
            checkpoint_async: false,
            ..QuestConfig::default()
        };
        let bus = EventBus::new();
        let engine = QuestEngine::with_checkpoints(bus, config, dir.path().to_path_buf());
        let intent = make_intent("做一件事。");
        let quest = engine.create_quest(intent).await.unwrap();
        // 状态机合法路径:Pending→Running→Completed
        engine
            .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
            .await
            .unwrap();
        engine
            .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
            .await
            .unwrap();
        // 无轮询:同步语义保证返回即可见
        let ids = engine
            .checkpoint_manager()
            .unwrap()
            .list_checkpoints(&quest.quest_id)
            .unwrap();
        assert_eq!(ids.len(), 1, "同步模式返回前必须已落盘");
    }

    /// WP-C2/ADR-286:async 模式下终态转换(单任务 Quest 完成 = all_terminal)
    /// 的检查点**恒同步**——返回即可见,不等后台任务
    #[tokio::test]
    async fn test_terminal_transition_saves_sync_in_async_mode() {
        let dir = tempfile::tempdir().unwrap();
        let config = QuestConfig {
            checkpoint_interval: 1,
            checkpoint_async: true,
            ..QuestConfig::default()
        };
        let bus = EventBus::new();
        let engine = QuestEngine::with_checkpoints(bus, config, dir.path().to_path_buf());
        let intent = make_intent("唯一任务,完成即终态。");
        let quest = engine.create_quest(intent).await.unwrap();
        // 状态机合法路径:Pending→Running→Completed
        engine
            .update_task_status(&quest.quest_id, "task-0", TaskStatus::Running)
            .await
            .unwrap();
        engine
            .update_task_status(&quest.quest_id, "task-0", TaskStatus::Completed)
            .await
            .unwrap();
        // all_terminal ⇒ 同步保存:无轮询,返回即刻可见
        let ids = engine
            .checkpoint_manager()
            .unwrap()
            .list_checkpoints(&quest.quest_id)
            .unwrap();
        assert_eq!(ids.len(), 1, "终态转换的检查点必须同步落盘(ADR-286)");
    }

    #[tokio::test]
    async fn decompose_multi_root_has_no_synthetic_edges() {
        let config = QuestConfig {
            dag_mode: crate::config::DagMode::MultiRoot,
            ..Default::default()
        };
        let engine = QuestEngine::with_config(EventBus::new(), config);
        let quest = engine
            .create_quest(make_intent("一。二。三。"))
            .await
            .expect("quest");
        assert_eq!(quest.tasks.len(), 3);
        assert!(
            quest.tasks.iter().all(|task| task.dependencies.is_empty()),
            "multi-root must not synthesize linear edges: {:?}",
            quest.tasks
        );
    }

    #[tokio::test]
    async fn decompose_linear_default_unchanged() {
        let engine = QuestEngine::new(EventBus::new());
        let quest = engine
            .create_quest(make_intent("一。二。三。"))
            .await
            .expect("quest");
        assert_eq!(quest.tasks[1].dependencies, vec!["task-0".to_string()]);
        assert_eq!(quest.tasks[2].dependencies, vec!["task-1".to_string()]);
    }

    #[test]
    fn phase5_status_transitions_are_valid() {
        use TaskStatus::*;
        assert!(is_valid_transition(Pending, Failed));
        assert!(is_valid_transition(Pending, Cancelled));
        assert!(is_valid_transition(Running, Cancelled));
        assert!(is_valid_transition(Cancelled, Cancelled));
        assert!(!is_valid_transition(Completed, Running));
    }

    #[tokio::test]
    async fn pending_terminal_events_resume_without_duplicating_sent_events() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus.clone());
        let quest = engine
            .create_quest(make_intent("单任务。"))
            .await
            .expect("quest");
        let mut rx = bus.subscribe();
        let slot = engine.slot(&quest.quest_id).expect("slot");
        {
            let mut guard = QuestEngine::lock_slot(&slot);
            for task in &mut guard.quest.tasks {
                task.status = TaskStatus::Completed;
            }
            guard.reserve_completion().expect("reserve terminal");
            // 模拟 ExecutionCompleted 已成功发布，仅剩 QuestCompleted pending。
            assert!(guard.mark_terminal_event_sent(TerminalEventKind::ExecutionCompleted));
        }

        let emitted = engine
            .flush_pending_terminal_events(&quest.quest_id)
            .await
            .expect("flush");
        assert_eq!(emitted, 1);
        let event = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
            .await
            .expect("应收到补发事件")
            .expect("recv");
        assert!(
            matches!(
                event,
                NexusEvent::QuestCompleted {
                    status: QuestStatus::Completed,
                    ..
                }
            ),
            "只应补发未发送的 QuestCompleted,实际: {event:?}"
        );
        assert_eq!(
            engine
                .flush_pending_terminal_events(&quest.quest_id)
                .await
                .unwrap(),
            0,
            "重复 flush 不得重复发布"
        );
        assert_eq!(engine.reconcile_pending_terminal_events().await, 0);
    }
}
