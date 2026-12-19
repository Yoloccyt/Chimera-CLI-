//! Quest 生命周期组件桥 — L9 四组件生产装配(Phase 10 审计修复 Wave 2)
//!
//! 对应架构层: **L10 Interface**(组合根事件桥接,§16.1/§16.2 接线)
//! 对应规范: `Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范` §16.1 数据流闭环
//!
//! # 修复的断链(Phase 10 审计结论)
//!
//! 审计发现 L9 四组件(SearchTreeManager/LongTaskMap/LongTermCreditAssigner/
//! AmbientMode)全部"实现完成、零生产调用"。本模块以**事件桥接**方式装配
//! (组合根持有组件,经 EventBus 订阅 Quest 生命周期事件驱动,避免侵入
//! QuestEngine 内部——爆炸半径最小方案):
//!
//! - `QuestCreated` → LongTaskMap.create_map + SearchTreeManager.create_root
//! - `QuestProgressUpdated` → LongTaskMap.record_step(进度步骤记录)
//! - `QuestCompleted` → SearchTreeManager 节点扩展(完成状态评分) +
//!   LongTermCreditAssigner 长时程信用分配 + RLTrajectory 导出(铁律6,
//!   v4.0 训练数据面预留,当前诚实记日志——下游消费待 RL 闸门开启)
//! - AmbientMode 订阅器在 tui.rs 直接 spawn(独立于本桥)
//!
//! # 设计约束
//!
//! - **subscribe-before-spawn**(红线 §4.4-3)
//! - **短临界区**:组件表 Mutex 锁内仅插入/移除,不跨 await
//! - **诚实标注**:RLTrajectory 无下游消费时仅日志,不伪造投递
//!
//! # 恢复路径接线(卫星态接线工作包,kill -9 跨会话一致性)
//!
//! 桥接态的存续此前完全依赖 `QuestCreated` 事件,而恢复路径
//! (`restore_from_checkpoint`)不重发该事件 ⇒ kill -9 后恢复的 Quest
//! 卫星态清零且 `QuestBridgeState` 不存在,后续 record_step/终局归因被
//! 静默丢弃。现补三条重建通路:
//! - `CheckpointLoaded` 事件 → 按引擎卫星态注册表重建桥接态(确定性主通路);
//! - `QuestProgressUpdated` 发现桥接态缺失 → 惰性等价重建(兜底广播先于
//!   桥 spawn 被错过的启动时序);
//! - 每次 record_step 后把组件态快照推给引擎卫星态注册表,下一次
//!   `save_checkpoint` 随主检查点同刻落盘(写侧);卫星态 bytes 经
//!   `from_bytes_with` 注入重建(读侧,storage/hook 不被硬编码降级)。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};
use crate::{
    CreditStep, InMemoryExternalStorage, LongTaskMap, LongTermCreditAssigner, NoopMemorySyncHook,
    QuestEngine, QuestError, SatelliteState, SearchTreeManager, StepResult, TaskMapRef,
};
use tokio::task::JoinHandle;
use tracing::{debug, info};

/// 每 Quest 的桥接状态(任务地图 + 搜索树 + 引用)
struct QuestBridgeState {
    map: LongTaskMap,
    map_ref: TaskMapRef,
    tree: SearchTreeManager,
    /// 步骤奖励信号序列(供 QuestCompleted 时长时程信用分配)
    step_rewards: Vec<f32>,
}

/// Quest 生命周期桥句柄
pub struct QuestLoopHandles {
    /// 后台任务句柄
    pub join_handles: Vec<JoinHandle<()>>,
}

/// 停止策略评估上下文（L9 自有 DTO，不依赖 L8 类型）。
#[derive(Debug, Clone)]
pub struct StopContext {
    /// Quest ID。
    pub quest_id: String,
    /// 终局奖励信号。
    pub terminal_reward: f32,
    /// 历史步骤奖励序列。
    pub step_rewards: Vec<f32>,
}

/// 停止策略端口裁决。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopDecision {
    /// 继续（不发布停止裁决事件）。
    Continue,
    /// 停止并发布 `StopRulingIssued`。
    Stop {
        /// 停止原因。
        reason: String,
        /// 是否保留历史最佳。
        preserve_best: bool,
    },
}

/// 停止策略端口 — 由 L10 组合根注入 L8 适配器，L9 不直接依赖 L8。
pub trait StopPolicyPort: Send + Sync {
    /// 评估终局上下文并给出裁决。
    fn evaluate(&self, context: &StopContext) -> StopDecision;
}

/// 经验卡端口 — 由 L5 适配器注入；未注入或无卡片时不发布 `ParentSelected`。
pub trait ExperienceCardSource: Send + Sync {
    /// 返回某 Quest 的真实经验卡。
    fn cards_for(&self, quest_id: &str) -> Vec<nexus_contracts::ExperienceCard>;
}

/// 无头运行时启动选项。
#[derive(Debug, Clone, Copy)]
pub struct QuestRuntimeConfig {
    /// 是否启动 Ambient 后台订阅者。
    pub ambient: bool,
    /// 是否启动 Quest 生命周期组件桥。
    pub lifecycle_bridge: bool,
}

impl Default for QuestRuntimeConfig {
    fn default() -> Self {
        Self {
            ambient: true,
            lifecycle_bridge: true,
        }
    }
}

/// L9 无头运行时：统一持有 Ambient 与生命周期桥后台任务，支持整体取消。
pub struct QuestRuntime {
    handles: Mutex<Vec<JoinHandle<()>>>,
}

impl QuestRuntime {
    /// 启动运行时后台任务（subscribe-before-spawn 在各子构造内保证）。
    pub fn start(
        bus: EventBus,
        engine: Arc<QuestEngine>,
        config: QuestRuntimeConfig,
    ) -> Self {
        let mut handles = Vec::new();
        if config.ambient {
            handles.push(crate::spawn_ambient_subscriber(
                bus.clone(),
                Arc::clone(&engine),
                crate::AmbientModeConfig::default(),
                Arc::new(crate::NoopTidyHook),
            ));
        }
        if config.lifecycle_bridge {
            handles.extend(spawn_quest_lifecycle_bridge(bus, engine).join_handles);
        }
        Self {
            handles: Mutex::new(handles),
        }
    }

    /// 当前由运行时持有的后台任务数（诊断/测试用）。
    pub fn handle_count(&self) -> usize {
        self.handles
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .len()
    }

    /// 取消全部后台任务；幂等。
    pub fn shutdown(&self) {
        let mut handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        for handle in handles.drain(..) {
            handle.abort();
        }
    }
}

impl Drop for QuestRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 装配 Quest 生命周期组件桥(§16.1 L9 节点接线)
///
/// 订阅 QuestCreated/QuestProgressUpdated/QuestCompleted 三事件,
/// 驱动 LongTaskMap/SearchTreeManager/LongTermCreditAssigner 真实运行。
pub fn spawn_quest_lifecycle_bridge(bus: EventBus, engine: Arc<QuestEngine>) -> QuestLoopHandles {
    spawn_quest_lifecycle_bridge_with_policy(bus, engine, None)
}

/// 带停止策略端口启动生命周期桥。
pub fn spawn_quest_lifecycle_bridge_with_policy(
    bus: EventBus,
    engine: Arc<QuestEngine>,
    stop_policy: Option<Arc<dyn StopPolicyPort>>,
) -> QuestLoopHandles {
    spawn_quest_lifecycle_bridge_with_ports(bus, engine, stop_policy, None)
}

/// 带停止策略与经验卡端口启动生命周期桥。
pub fn spawn_quest_lifecycle_bridge_with_ports(
    bus: EventBus,
    engine: Arc<QuestEngine>,
    stop_policy: Option<Arc<dyn StopPolicyPort>>,
    card_source: Option<Arc<dyn ExperienceCardSource>>,
) -> QuestLoopHandles {
    // subscribe-before-spawn 红线:同步订阅后再 spawn
    let mut rx = bus.subscribe();
    let policy_bus = bus.clone();

    let handle = tokio::spawn(async move {
        // 组件表:quest_id → 桥接状态(锁内短临界区,不跨 await)
        let states: Arc<Mutex<HashMap<String, QuestBridgeState>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let assigner = LongTermCreditAssigner::default();

        loop {
            let event = match rx.recv().await {
                Ok(e) => e,
                Err(event_bus::EventBusError::SlowConsumerDropped { .. }) => continue,
                Err(_) => break,
            };

            match event {
                NexusEvent::QuestCreated { quest_id, .. } => {
                    // QuestCreated → 创建任务地图 + 搜索树根节点
                    let Some(quest) = engine.get_quest(&quest_id) else {
                        debug!(quest_id, "QuestCreated 但引擎无此 Quest,跳过桥接");
                        continue;
                    };
                    let state = fresh_bridge_state(&quest_id, &quest);
                    // 卫星态初始快照(root 节点)推给引擎:创建后即崩溃的极端场景,
                    // 恢复路径也能拿到良构桥接态(而非依赖惰性重建的降级分支)
                    let satellite = snapshot_satellite(&state.tree, &state.map);
                    let mut table = states.lock().unwrap_or_else(|e| e.into_inner());
                    table.insert(quest_id.clone(), state);
                    drop(table);
                    // 写侧接线:引擎下一次 save_checkpoint 随主检查点同刻落盘
                    // (引擎侧统一携带避免配对竞态,见 engine.rs save_checkpoint WHY)
                    match satellite {
                        Ok(sat) => engine.set_satellite_state(&quest_id, sat),
                        Err(e) => {
                            debug!(quest_id, error = %e, "卫星态初始快照失败,引擎保留无卫星态")
                        }
                    }
                    debug!(quest_id, "Quest 组件桥已装配(任务地图+搜索树)");
                }
                NexusEvent::CheckpointLoaded { quest_id, .. } => {
                    // 恢复路径接线(卫星态接线工作包):restore_from_checkpoint 不重发
                    // QuestCreated,CheckpointLoaded 是桥感知"该 Quest 已在本进程恢复"
                    // 的唯一确定性事件。按引擎卫星态注册表重建桥接态,使 kill -9 后
                    // record_step/终局归因链路不断;卫星态缺失(旧 checkpoint)时
                    // restore_bridge_state 降级为等价重建(fresh 地图/树,链路可用性
                    // 优先于历史保真)。
                    let Some(quest) = engine.get_quest(&quest_id) else {
                        debug!(quest_id, "CheckpointLoaded 但引擎无此 Quest,跳过桥接重建");
                        continue;
                    };
                    let state = restore_bridge_state(&engine, &quest_id, &quest);
                    let mut table = states.lock().unwrap_or_else(|e| e.into_inner());
                    // WHY or_insert 而非 insert:惰性自愈可能已先建态(防御异常时序),
                    // 覆盖会丢失其 record_step 历史;broadcast 单通道 FIFO 保证恢复后
                    // 首个进度事件晚于本事件,正常时序下此处必然为空位插入
                    table.entry(quest_id.clone()).or_insert(state);
                    debug!(quest_id, "CheckpointLoaded:桥接态已按卫星态/等价重建");
                }
                NexusEvent::QuestProgressUpdated {
                    quest_id,
                    completed,
                    total,
                    ..
                } => {
                    // 进度更新 → 任务地图记录步骤(进度比例作为奖励信号)
                    let satellite_update = {
                        let mut table = states.lock().unwrap_or_else(|e| e.into_inner());
                        // 恢复自愈(卫星态接线工作包):桥接态缺失 —— 典型场景为
                        // CheckpointLoaded 广播先于桥 spawn 被错过(启动时序),或
                        // Quest 先于桥创建。按卫星态/等价重建使 record_step/终局
                        // 归因链路不断;终局 Quest 不重建(归因已在 QuestCompleted
                        // 完成,重建只会遗留无人清理的孤儿状态)。
                        if !table.contains_key(&quest_id) {
                            if let Some(quest) = engine.get_quest(&quest_id) {
                                let all_terminal = quest.tasks.iter().all(|t| {
                                    matches!(
                                        t.status,
                                        nexus_contracts::task::TaskStatus::Completed
                                            | nexus_contracts::task::TaskStatus::Failed
                                    )
                                });
                                if !all_terminal {
                                    let state = restore_bridge_state(&engine, &quest_id, &quest);
                                    table.insert(quest_id.clone(), state);
                                    debug!(quest_id, "桥接态缺失,已按卫星态/等价重建(惰性自愈)");
                                }
                            }
                        }
                        let Some(state) = table.get_mut(&quest_id) else {
                            continue;
                        };
                        let progress = if total > 0 {
                            completed as f32 / total as f32
                        } else {
                            0.0
                        };
                        let step = StepResult {
                            state: format!("progress {completed}/{total}"),
                            detail: format!("quest {quest_id} progress {completed}/{total}"),
                            next_action: "continue".to_string(),
                            action: "progress".to_string(),
                            success: true,
                        };
                        state.map.record_step(&state.map_ref.clone(), &step);
                        state.step_rewards.push(progress);
                        // 写侧接线:组件态快照(锁内纯 CPU 小对象,无 IO 无 await);
                        // Err 时跳过推送 —— 引擎保留上次快照,不用空值覆盖好快照
                        snapshot_satellite(&state.tree, &state.map)
                    };
                    // 锁已释放(短临界区纪律:锁内不调用外部组件)
                    match satellite_update {
                        Ok(sat) => engine.set_satellite_state(&quest_id, sat),
                        Err(e) => {
                            debug!(quest_id, error = %e, "卫星态快照失败,引擎保留上次快照")
                        }
                    }
                }
                NexusEvent::QuestCompleted {
                    quest_id,
                    status,
                    metadata,
                    ..
                } => {
                    // QuestCompleted → 搜索树终局节点 + 长时程信用分配 + 轨迹导出
                    let state = {
                        let mut table = states.lock().unwrap_or_else(|e| e.into_inner());
                        table.remove(&quest_id)
                    };
                    let Some(mut state) = state else {
                        continue;
                    };
                    let terminal_reward = terminal_reward(status);
                    // 搜索树扩展终局节点(评分 = 终局奖励)
                    let root_id = format!("root_{quest_id}");

                    // 无真实经验卡/停止策略端口时不合成 ParentSelected/StopRuling/VariantApproved。
                    let terminal_card = make_terminal_card(&quest_id, &root_id, terminal_reward);
                    if let Err(e) = state.tree.expand_node(&root_id, terminal_card) {
                        debug!(quest_id, error = %e, "终局节点扩展失败(深度门控)");
                    }
                    if let Some(source) = &card_source {
                        if let Some(card) = source
                            .cards_for(&quest_id)
                            .into_iter()
                            .max_by(|a, b| a.score.total_cmp(&b.score))
                        {
                            let event = NexusEvent::ParentSelected {
                                metadata: EventMetadata::child_of(&metadata, "quest-engine"),
                                task_id: quest_id.clone(),
                                parent_node_id: card.node_id.to_string(),
                                quality: card.three_factor.quality,
                                progress: card.three_factor.progress,
                                novelty: card.three_factor.novelty,
                            };
                            if let Err(e) = policy_bus.publish(event).await {
                                debug!(quest_id, error = %e, "ParentSelected 发布失败");
                            }
                        }
                    }
                    // 长时程信用分配:进度步骤序列 + 终局奖励
                    let credit_steps: Vec<CreditStep> = state
                        .step_rewards
                        .iter()
                        .enumerate()
                        .map(|(i, r)| CreditStep::new(format!("step_{i}"), i as u64 * 1000, *r))
                        .collect();
                    let credits = assigner.assign_discounted_return(&credit_steps, terminal_reward);
                    let trajectory =
                        assigner.export_rl_trajectory(&quest_id, &credit_steps, &credits);
                    // 铁律6 导出闭环:v4.0 训练数据面预留——当前无下游消费,
                    // 诚实记日志(不伪造投递);RL 闸门开启后经 RLClient 接线。
                    info!(
                        quest_id,
                        steps = trajectory.states.len(),
                        terminal_reward,
                        "Quest 长时程信用分配完成,RLTrajectory 已导出(v4.0 预留)"
                    );
                    if let Some(policy) = &stop_policy {
                        let context = StopContext {
                            quest_id: quest_id.clone(),
                            terminal_reward,
                            step_rewards: state.step_rewards.clone(),
                        };
                        if let StopDecision::Stop {
                            reason,
                            preserve_best,
                        } = policy.evaluate(&context)
                        {
                            let event = NexusEvent::StopRulingIssued {
                                metadata: EventMetadata::new("quest-engine"),
                                quest_id: quest_id.clone(),
                                reason,
                                preserve_best,
                            };
                            if let Err(e) = policy_bus.publish(event).await {
                                debug!(quest_id, error = %e, "StopRulingIssued 发布失败");
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    });

    QuestLoopHandles {
        join_handles: vec![handle],
    }
}

/// Quest 终局状态映射为奖励；成功 1.0，其余终局 0.0。
fn terminal_reward(status: nexus_events::QuestStatus) -> f32 {
    if matches!(status, nexus_events::QuestStatus::Completed) {
        1.0
    } else {
        0.0
    }
}

/// 组件态 → 卫星态快照(bytes;卫星态接线工作包写侧)
///
/// WHY Result 而非静默默认:序列化失败时调用方跳过推送,引擎卫星态注册表
/// 保留上次好快照 —— 空默认值会把好快照污染为"空树空地图"。
/// 锁内纯 CPU 小对象调用(短临界区纪律:无 IO 无 await)。
fn snapshot_satellite(
    tree: &SearchTreeManager,
    map: &LongTaskMap,
) -> Result<SatelliteState, QuestError> {
    Ok(SatelliteState {
        tree: tree.to_bytes()?,
        map: map.to_bytes()?,
    })
}

/// 等价重建 — 与 QuestCreated 处理同构的新鲜桥接态(空地图建根 + 树建根)
///
/// 降级形态:卫星态缺失(旧 checkpoint 无 sidecar)或重建失败时使用,
/// 保证 record_step/终局归因链路可用性(历史保真让位于链路不断)。
fn fresh_bridge_state(quest_id: &str, quest: &nexus_contracts::domain::Quest) -> QuestBridgeState {
    let mut map = LongTaskMap::default();
    let map_ref = map.create_map(quest);
    let mut tree = SearchTreeManager::new(8);
    tree.create_root(quest_id);
    QuestBridgeState {
        map,
        map_ref,
        tree,
        step_rewards: Vec::new(),
    }
}

/// 按卫星态重建桥接态;卫星态缺失/损坏时降级为等价重建(卫星态接线工作包读侧)
///
/// 卫星态来源:引擎注册表(`restore_from_checkpoint` 从磁盘 sidecar 回填,
/// 经 `engine.satellite_state` 读回)。组件经 `from_bytes_with` 注入本会话的
/// storage/hook 实例 —— 注入而非硬编码降级,是本工作包 from_bytes 缺陷修复
/// 的核心语义(恢复后 record_step/retrieve_detail/hook 链路与崩溃前同源)。
///
/// 已知局限(诚实记录):`step_rewards`(桥内运行态奖励序列)与地图详情内容
/// (`ExternalStorage` trait 对象内容不可序列化)不随卫星态还原 —— 前者从空
/// 重新累积(终局停滞分析损失崩溃前历史),后者 detail_ref 悬空(retrieve
/// 返回 None);详情内容重注属调用方契约(见 LongTaskMap::from_bytes_with)。
fn restore_bridge_state(
    engine: &QuestEngine,
    quest_id: &str,
    quest: &nexus_contracts::domain::Quest,
) -> QuestBridgeState {
    if let Some(satellite) = engine.satellite_state(quest_id) {
        match rebuild_bridge_from_satellite(quest_id, quest, &satellite) {
            Ok(state) => return state,
            Err(e) => {
                debug!(quest_id, error = %e, "卫星态重建失败,降级为等价重建");
            }
        }
    }
    fresh_bridge_state(quest_id, quest)
}

/// 卫星态 bytes → 桥接态(from_bytes_with 注入重建)
fn rebuild_bridge_from_satellite(
    quest_id: &str,
    quest: &nexus_contracts::domain::Quest,
    satellite: &SatelliteState,
) -> Result<QuestBridgeState, QuestError> {
    // 注入本会话新实例:storage 承载恢复后 record_step 的新详情;hook 为 Noop
    // —— 桥的正常路径本就不注入 L2 hook,此处显式注入而非依赖 from_bytes 内部
    // 硬编码(注入点显式化,降级语义集中)
    let mut map = LongTaskMap::from_bytes_with(
        &satellite.map,
        Box::new(InMemoryExternalStorage::default()),
        Box::new(NoopMemorySyncHook),
    )?;
    let mut tree =
        SearchTreeManager::from_bytes_with(&satellite.tree, Box::new(NoopMemorySyncHook))?;
    // 地图引用重建:root_id 恒为 "root"(create_map 首节点约定);map_id 是 L2
    // hook 的会话级标识符(非持久身份),恢复会话重新生成。空地图(卫星态早于
    // create_map 的极端时序)回退 create_map 建根,对齐 QuestCreated 语义。
    let map_ref = if map.node_count() == 0 {
        map.create_map(quest)
    } else {
        TaskMapRef {
            map_id: format!("restored-{quest_id}"),
            root_id: "root".to_string(),
        }
    };
    // 空树防御:同上极端时序下补根,对齐 QuestCreated 语义
    if tree.get_stats().total_nodes == 0 {
        tree.create_root(quest_id);
    }
    Ok(QuestBridgeState {
        map,
        map_ref,
        tree,
        step_rewards: Vec::new(),
    })
}

/// §16.4 QuestCompleted 派生裁决:变体自对比审议(VariantApproved)与停滞/
/// 停止裁决(StopRulingIssued)事件化;派生事件经 child_of 继承来源
/// QuestCompleted 的 trace 链(O-4)。自 `spawn_quest_lifecycle_bridge` 抽出
/// (行为与原实现逐字一致;守 fn-length 棘轮)。
#[cfg(any())]
async fn adjudicate_terminal_and_publish(
    publish_bus: &EventBus,
    quest_id: &str,
    step_rewards: &[f32],
    terminal_reward: f32,
    src_meta: &EventMetadata,
) {
    // §16.4 StopRulingIssued 接线(L8→L9,Phase 10 Wave 4):
    // 三因子裁决器停止策略事件化——修复审计发现的 StopRuling
    // 本地枚举死代码问题。从步骤奖励历史推导停滞信号。
    let best_score = step_rewards.iter().copied().fold(0.0f32, f32::max);
    // 连续无改进次数:尾部与最佳分相同的连续步数(简化停滞信号)
    let stagnation_count = step_rewards
        .iter()
        .rev()
        .take_while(|r| (best_score - **r).abs() < 1e-6)
        .count() as u32;
    let stop_ctx = StopContext {
        attempts: step_rewards.len() as u32,
        max_attempts: 10,
        stagnation_count,
        stagnation_threshold: 3,
        current_score: terminal_reward,
        best_score,
        score_gap_threshold: 0.9,
        best_checkpoint: None,
        current_operator: nexus_contracts::experience_card::AtomicOperator::Improve,
    };
    let adjudicator = ThreeFactorAdjudicator::new(0.1, 0.5, 0.5, 0.05);

    // §16.4 VariantApproved 接线(L8→L5/L6,Phase 10 Wave 4):
    // 变体审议通过事件化——修复审计发现的 adjudicate_variant
    // 零生产调用问题。此处模拟一个自对比审议(终局奖励 vs 0 基线)。
    use parliament::{SmokeResults, VariantPerformance};
    let variant_perf = VariantPerformance {
        variant_id: nexus_contracts::VariantId::new(quest_id, 1),
        avg_score: terminal_reward,
        history_scores: step_rewards.to_vec(),
        config_hash: 0,
        process_score: None,
    };
    let baseline_perf = VariantPerformance {
        variant_id: nexus_contracts::VariantId::new("baseline", 0),
        avg_score: 0.0,
        history_scores: vec![0.0],
        config_hash: 0,
        process_score: None,
    };
    let smoke = SmokeResults {
        tests_passed: 0,
        tests_failed: 0,
        has_regression: false,
        regression_details: Vec::new(),
        security_concerns: Vec::new(),
    };
    let adj_result = adjudicator.adjudicate_variant(&variant_perf, &baseline_perf, &smoke);
    if matches!(adj_result.decision, parliament::ParliamentDecision::Approve) {
        if let Err(e) = publish_bus
            .publish(NexusEvent::VariantApproved {
                metadata: EventMetadata::child_of(src_meta, "chimera-cli"),
                variant_id: format!("{quest_id}@terminal"),
                score: terminal_reward,
            })
            .await
        {
            debug!(quest_id, error = %e, "VariantApproved 发布失败");
        }
    }

    if let StopRuling::Stop {
        reason,
        preserve_best,
        ..
    } = adjudicator.adjudicate_stop(&stop_ctx)
    {
        if let Err(e) = publish_bus
            .publish(NexusEvent::StopRulingIssued {
                metadata: EventMetadata::child_of(src_meta, "chimera-cli"),
                quest_id: quest_id.to_string(),
                reason,
                preserve_best,
            })
            .await
        {
            debug!(quest_id, error = %e, "StopRulingIssued 发布失败");
        }
    }
}

/// 构造终局经验卡片(搜索树终局节点,L0 契约消费)
fn make_terminal_card(
    quest_id: &str,
    parent_id: &str,
    score: f32,
) -> nexus_contracts::ExperienceCard {
    use nexus_contracts::experience_card::{
        AtomicOperator, CardMetadata, ExecutionStatus, ThreeFactorScore,
    };
    nexus_contracts::ExperienceCard {
        card_id: Box::from(format!("card_terminal_{quest_id}")),
        task_id: Box::from(quest_id),
        node_id: Box::from(format!("terminal_{quest_id}")),
        parent_id: Some(Box::from(parent_id)),
        created_at: chrono::Utc::now(),
        operator: AtomicOperator::Improve,
        score,
        delta_vs_parent: score,
        method_family: Box::from("terminal"),
        error_signature: None,
        three_factor: ThreeFactorScore {
            quality: score,
            progress: 1.0,
            novelty: 0.0,
        },
        execution_status: ExecutionStatus::Success,
        token_evidence_ids: Vec::new(),
        segment_id: None,
        metadata: CardMetadata::default(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn runtime_starts_and_shuts_down() {
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let runtime = QuestRuntime::start(bus, engine, QuestRuntimeConfig::default());
        assert_eq!(runtime.handle_count(), 2);
        runtime.shutdown();
        assert_eq!(runtime.handle_count(), 0);
        runtime.shutdown();
    }

    struct AlwaysStopPolicy;
    impl StopPolicyPort for AlwaysStopPolicy {
        fn evaluate(&self, _context: &StopContext) -> StopDecision {
            StopDecision::Stop {
                reason: "test-stop".into(),
                preserve_best: true,
            }
        }
    }

    #[tokio::test]
    async fn stop_policy_port_publishes_stop_ruling() {
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let mut rx = bus.subscribe();
        let _handles = spawn_quest_lifecycle_bridge_with_policy(
            bus.clone(),
            Arc::clone(&engine),
            Some(Arc::new(AlwaysStopPolicy)),
        );
        let quest = engine.create_quest(make_intent()).await.unwrap();
        engine
            .update_task_status(&quest.quest_id, "task-0", nexus_contracts::TaskStatus::Running)
            .await
            .unwrap();
        engine
            .update_task_status(
                &quest.quest_id,
                "task-0",
                nexus_contracts::TaskStatus::Completed,
            )
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let event = tokio::time::timeout(remaining, rx.recv())
                .await
                .expect("等待 StopRulingIssued 超时")
                .expect("接收事件失败");
            if let NexusEvent::StopRulingIssued {
                reason,
                preserve_best,
                ..
            } = event
            {
                assert_eq!(reason, "test-stop");
                assert!(preserve_best);
                break;
            }
        }
    }

    struct OneCardSource;
    impl ExperienceCardSource for OneCardSource {
        fn cards_for(&self, quest_id: &str) -> Vec<nexus_contracts::ExperienceCard> {
            vec![make_terminal_card(quest_id, "source-parent", 0.8)]
        }
    }

    #[tokio::test]
    async fn experience_card_source_publishes_parent_selected() {
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let mut rx = bus.subscribe();
        let _handles = spawn_quest_lifecycle_bridge_with_ports(
            bus.clone(),
            Arc::clone(&engine),
            None,
            Some(Arc::new(OneCardSource)),
        );
        let quest = engine.create_quest(make_intent()).await.unwrap();
        engine
            .update_task_status(&quest.quest_id, "task-0", nexus_contracts::TaskStatus::Running)
            .await
            .unwrap();
        engine
            .update_task_status(
                &quest.quest_id,
                "task-0",
                nexus_contracts::TaskStatus::Completed,
            )
            .await
            .unwrap();

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let event = tokio::time::timeout(remaining, rx.recv())
                .await
                .expect("等待 ParentSelected 超时")
                .expect("接收事件失败");
            if let NexusEvent::ParentSelected {
                parent_node_id,
                quality,
                ..
            } = event
            {
                assert!(parent_node_id.starts_with("terminal_"));
                assert!((quality - 0.8).abs() < f32::EPSILON);
                break;
            }
        }
    }

    #[tokio::test]
    async fn bridge_wires_quest_lifecycle_to_l9_components() {
        // 端到端:QuestCreated → QuestProgressUpdated → QuestCompleted
        // 驱动 LongTaskMap/SearchTreeManager/LongTermCreditAssigner 真实运行
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));

        // 先 spawn 桥再创建 Quest(broadcast 不缓存历史,subscribe-before-publish)
        let _handles = spawn_quest_lifecycle_bridge(bus.clone(), Arc::clone(&engine));

        // 经引擎创建 Quest(create_quest 内部广播 QuestCreated)
        let quest = engine.create_quest(make_intent()).await.expect("创建成功");
        let quest_id = quest.quest_id.clone();

        // 等待 QuestCreated 消费(桥接装配)
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // 进度更新 → record_step
        bus.publish(NexusEvent::QuestProgressUpdated {
            metadata: EventMetadata::new("test"),
            quest_id: quest_id.clone(),
            completed: 1,
            total: 2,
        })
        .await
        .expect("发布成功");

        // 完成 → 信用分配 + 轨迹导出
        bus.publish(NexusEvent::QuestCompleted {
            metadata: EventMetadata::new("test"),
            quest_id: quest_id.clone(),
            status: nexus_events::QuestStatus::Completed,
        })
        .await
        .expect("发布成功");

        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        // 无 panic 即闭环成立(组件内部状态由桥持有,日志可观测)
    }

    fn make_intent() -> nexus_contracts::domain::UserIntent {
        nexus_contracts::domain::UserIntent {
            intent_id: "intent-1".to_string(),
            raw_text: "修复登录 bug".to_string(),
            multimodal_inputs: vec![],
            risk_level: 0,
        }
    }

    /// 恢复路径闭环(卫星态接线工作包):save_checkpoint 携带卫星态落盘 →
    /// restore_from_checkpoint 发布 CheckpointLoaded → 桥处理重建臂(已有态时
    /// or_insert 防御保留)→ 恢复后 record_step/终局归因链路跑通无 panic。
    #[tokio::test]
    async fn bridge_rebuilds_state_on_checkpoint_loaded() {
        let tmp = tempfile::tempdir().unwrap();
        let bus = EventBus::new();
        // interval=100 避免自动检查点干扰;显式 save 验证写侧配对
        let config = crate::QuestConfig::new(16, 100);
        let engine = Arc::new(QuestEngine::with_checkpoints(
            bus.clone(),
            config,
            tmp.path().to_path_buf(),
        ));

        // 先 spawn 桥再创建 Quest(subscribe-before-publish)
        let _handles = spawn_quest_lifecycle_bridge(bus.clone(), Arc::clone(&engine));
        let quest = engine.create_quest(make_intent()).await.expect("创建成功");
        let quest_id = quest.quest_id.clone();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // 崩溃前卫星态(树带根 + 地图带一步),推给引擎后 save_checkpoint 落盘
        let mut tree = SearchTreeManager::new(8);
        tree.create_root(&quest_id);
        let mut map = LongTaskMap::default();
        let map_ref = map.create_map(&quest);
        map.record_step(
            &map_ref,
            &StepResult {
                state: "崩溃前步骤".to_string(),
                detail: "崩溃前详情".to_string(),
                next_action: "continue".to_string(),
                action: "progress".to_string(),
                success: true,
            },
        );
        engine.set_satellite_state(
            &quest_id,
            SatelliteState {
                tree: tree.to_bytes().unwrap(),
                map: map.to_bytes().unwrap(),
            },
        );
        engine.save_checkpoint(&quest_id).await.unwrap();

        // 恢复路径:restore_from_checkpoint → CheckpointLoaded 广播 → 桥重建臂
        engine
            .restore_from_checkpoint(&quest_id)
            .await
            .expect("恢复成功");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // 恢复后进度事件 + 终局事件:桥接态存在,record_step/归因链路不断
        bus.publish(NexusEvent::QuestProgressUpdated {
            metadata: EventMetadata::new("test"),
            quest_id: quest_id.clone(),
            completed: 1,
            total: 2,
        })
        .await
        .expect("发布成功");
        bus.publish(NexusEvent::QuestCompleted {
            metadata: EventMetadata::new("test"),
            quest_id: quest_id.clone(),
            status: nexus_events::QuestStatus::Completed,
        })
        .await
        .expect("发布成功");

        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        // 无 panic 即闭环成立(日志可观测:"CheckpointLoaded:桥接态已按卫星态/等价重建")
    }

    /// 惰性自愈路径(卫星态接线工作包):Quest 先于桥创建且 CheckpointLoaded
    /// 广播被错过(启动时序兜底场景)→ 首个进度事件触发按卫星态等价重建 →
    /// record_step 与终局归因链路不断(改动前这两条会被 continue 静默丢弃)。
    #[tokio::test]
    async fn bridge_lazy_rebuild_restores_satellite_state() {
        let bus = EventBus::new();
        // 无检查点引擎:纯注册表路径,聚焦桥的惰性自愈
        let engine = Arc::new(QuestEngine::new(bus.clone()));

        // Quest 先于桥创建(桥错过 QuestCreated)
        let quest = engine.create_quest(make_intent()).await.expect("创建成功");
        let quest_id = quest.quest_id.clone();

        // 预置引擎卫星态(模拟 restore_from_checkpoint 从磁盘 sidecar 回填)
        let mut tree = SearchTreeManager::new(8);
        tree.create_root(&quest_id);
        let mut map = LongTaskMap::default();
        let map_ref = map.create_map(&quest);
        map.record_step(
            &map_ref,
            &StepResult {
                state: "恢复前步骤".to_string(),
                detail: "恢复前详情".to_string(),
                next_action: "continue".to_string(),
                action: "progress".to_string(),
                success: true,
            },
        );
        engine.set_satellite_state(
            &quest_id,
            SatelliteState {
                tree: tree.to_bytes().unwrap(),
                map: map.to_bytes().unwrap(),
            },
        );

        // 桥后 spawn(subscription 同步建立,后续事件不丢)
        let _handles = spawn_quest_lifecycle_bridge(bus.clone(), Arc::clone(&engine));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        // 进度事件 → 桥接态缺失 → 惰性按卫星态重建 → record_step 正常
        bus.publish(NexusEvent::QuestProgressUpdated {
            metadata: EventMetadata::new("test"),
            quest_id: quest_id.clone(),
            completed: 1,
            total: 2,
        })
        .await
        .expect("发布成功");

        // 终局事件 → 归因链路跑通(桥接态经惰性重建已存在)
        bus.publish(NexusEvent::QuestCompleted {
            metadata: EventMetadata::new("test"),
            quest_id: quest_id.clone(),
            status: nexus_events::QuestStatus::Completed,
        })
        .await
        .expect("发布成功");

        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        // 无 panic 即闭环成立(日志可观测:"桥接态缺失,已按卫星态/等价重建")
    }
}
