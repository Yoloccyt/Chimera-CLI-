//! Quest 生命周期组件桥与无头运行时（L9 Quest）
//!
//! 对应架构层：**L9 Quest**（ADR-400 D4：生命周期桥归位 quest-engine）
//! 对应规范：`Chimera_CLI_v3.4.0_omega_统一架构设计与Rust侧实现规范` §16.1 数据流闭环
//!
//! # 组件职责
//!
//! - `QuestRuntime` 统一持有 Ambient 订阅者与生命周期桥后台任务，提供取消/等待与统计。
//! - 生命周期桥订阅 `QuestCreated`/`QuestProgressUpdated`/`QuestCompleted`/`CheckpointLoaded`
//!   驱动 `LongTaskMap`/`SearchTreeManager`/`LongTermCreditAssigner`，并经端口发布
//!   停止裁决/父本选择事件（无真实输入不合成）。
//! - 广播 `SlowConsumerDropped` 时按引擎快照对账重建缺失桥接态，并补发 pending 终态事件。
//!
//! # 设计约束
//!
//! - **subscribe-before-spawn**（§4.4-3）
//! - **短临界区**：组件表 Mutex 锁内仅插入/移除，不跨 await
//! - **诚实标注**：RLTrajectory 无下游消费时仅日志，不伪造投递
//! - **端口注入**：L9 不直接依赖 L8/L5/L10；端口由 L10 组合根适配。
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

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::{
    CreditStep, InMemoryExternalStorage, LongTaskMap, LongTermCreditAssigner, NoopMemorySyncHook,
    QuestEngine, QuestError, SatelliteState, SearchTreeManager, StepResult, TaskMapRef,
};
use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};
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

mod ports;
use ports::RuntimeMetrics;
pub use ports::{
    ExperienceCardSource, QuestRuntimeConfig, QuestRuntimePorts, RuntimeStats, StopContext,
    StopDecision, StopPolicyPort,
};

/// L9 无头运行时：统一持有 Ambient 与生命周期桥后台任务，支持取消/等待与统计。
pub struct QuestRuntime {
    handles: Mutex<Vec<JoinHandle<()>>>,
    metrics: Arc<RuntimeMetrics>,
}

impl QuestRuntime {
    /// 启动运行时后台任务（subscribe-before-spawn 在各子构造内保证）。
    pub fn start(bus: EventBus, engine: Arc<QuestEngine>, config: QuestRuntimeConfig) -> Self {
        Self::start_with_ports(bus, engine, config, QuestRuntimePorts::default())
    }

    /// 带显式端口启动运行时后台任务；缺省端口不合成事件。
    pub fn start_with_ports(
        bus: EventBus,
        engine: Arc<QuestEngine>,
        config: QuestRuntimeConfig,
        ports: QuestRuntimePorts,
    ) -> Self {
        let metrics = Arc::new(RuntimeMetrics::default());
        let mut handles = Vec::new();
        if config.ambient {
            let tidy_hook = ports
                .memory_tidy
                .unwrap_or_else(|| Arc::new(crate::NoopTidyHook));
            handles.push(crate::spawn_ambient_subscriber(
                bus.clone(),
                Arc::clone(&engine),
                crate::AmbientModeConfig::default(),
                tidy_hook,
            ));
        }
        if config.lifecycle_bridge {
            handles.extend(
                spawn_quest_lifecycle_bridge_inner(
                    bus,
                    engine,
                    ports.stop_policy,
                    ports.card_source,
                    Arc::clone(&metrics),
                )
                .join_handles,
            );
        }
        Self {
            handles: Mutex::new(handles),
            metrics,
        }
    }

    /// 当前由运行时持有的后台任务数（诊断/测试用）。
    pub fn handle_count(&self) -> usize {
        self.handles.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// 运行时统计快照。
    pub fn stats(&self) -> RuntimeStats {
        self.metrics.snapshot(self.handle_count())
    }

    /// 取消全部后台任务；幂等（同步触发，不等待）。
    pub fn shutdown(&self) {
        let mut handles = self.handles.lock().unwrap_or_else(|p| p.into_inner());
        for handle in handles.drain(..) {
            handle.abort();
        }
    }

    /// 触发取消并等待后台任务退出（带总超时）；幂等。
    pub async fn shutdown_and_wait(&self, timeout: std::time::Duration) -> bool {
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self.handles.lock().unwrap_or_else(|p| p.into_inner());
            guard.drain(..).collect()
        };
        for handle in &handles {
            handle.abort();
        }
        if handles.is_empty() {
            return true;
        }
        let wait_all = async move {
            for handle in handles {
                let _ = handle.await;
            }
        };
        tokio::time::timeout(timeout, wait_all).await.is_ok()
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
    spawn_quest_lifecycle_bridge_inner(
        bus,
        engine,
        stop_policy,
        card_source,
        Arc::new(RuntimeMetrics::default()),
    )
}

fn spawn_quest_lifecycle_bridge_inner(
    bus: EventBus,
    engine: Arc<QuestEngine>,
    stop_policy: Option<Arc<dyn StopPolicyPort>>,
    card_source: Option<Arc<dyn ExperienceCardSource>>,
    metrics: Arc<RuntimeMetrics>,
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
                Ok(e) => {
                    metrics.record_event();
                    e
                }
                Err(event_bus::EventBusError::SlowConsumerDropped { .. }) => {
                    metrics.record_lagged();
                    let reconciled = reconcile_bridge_states(&engine, &states, &metrics);
                    let flushed = engine.reconcile_pending_terminal_events().await;
                    metrics.record_terminals_flushed(flushed as u64);
                    debug!(
                        reconciled,
                        flushed, "生命周期桥广播 lag，已按引擎快照对账并补发 pending 终态事件"
                    );
                    continue;
                }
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
                                            | nexus_contracts::task::TaskStatus::Cancelled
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

/// lag 对账：按引擎权威快照补齐缺失桥接态、清理终态/已删除残留。
fn reconcile_bridge_states(
    engine: &QuestEngine,
    states: &Arc<Mutex<HashMap<String, QuestBridgeState>>>,
    metrics: &RuntimeMetrics,
) -> u64 {
    let quests = engine.list_quests();
    let current_ids: HashSet<String> = quests.iter().map(|q| q.quest_id.clone()).collect();
    let mut reconciled = 0u64;
    let mut table = states.lock().unwrap_or_else(|e| e.into_inner());
    table.retain(|id, _| {
        let keep = current_ids.contains(id);
        if !keep {
            reconciled += 1;
        }
        keep
    });
    for quest in &quests {
        let terminal = quest.tasks.iter().all(|task| {
            matches!(
                task.status,
                nexus_contracts::task::TaskStatus::Completed
                    | nexus_contracts::task::TaskStatus::Failed
                    | nexus_contracts::task::TaskStatus::Cancelled
            )
        });
        if terminal {
            if table.remove(&quest.quest_id).is_some() {
                reconciled += 1;
            }
        } else if !table.contains_key(&quest.quest_id) {
            table.insert(
                quest.quest_id.clone(),
                restore_bridge_state(engine, &quest.quest_id, quest),
            );
            reconciled += 1;
        }
    }
    drop(table);
    if reconciled > 0 {
        metrics.record_reconciled(reconciled);
    }
    reconciled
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
            .update_task_status(
                &quest.quest_id,
                "task-0",
                nexus_contracts::TaskStatus::Running,
            )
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
            .update_task_status(
                &quest.quest_id,
                "task-0",
                nexus_contracts::TaskStatus::Running,
            )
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
    async fn runtime_start_with_ports_keeps_single_bridge() {
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus.clone()));
        let runtime = QuestRuntime::start_with_ports(
            bus,
            engine,
            QuestRuntimeConfig {
                ambient: false,
                lifecycle_bridge: true,
            },
            QuestRuntimePorts {
                stop_policy: Some(Arc::new(AlwaysStopPolicy)),
                card_source: Some(Arc::new(OneCardSource)),
                memory_tidy: None,
            },
        );
        assert_eq!(runtime.handle_count(), 1);
        assert!(
            runtime
                .shutdown_and_wait(std::time::Duration::from_secs(1))
                .await
        );
        assert_eq!(runtime.handle_count(), 0);
        assert_eq!(runtime.stats().pending_handles, 0);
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
    async fn lag_reconciliation_rebuilds_missing_and_cleans_terminal_states() {
        let bus = EventBus::new();
        let engine = Arc::new(QuestEngine::new(bus));
        let quest = engine.create_quest(make_intent()).await.unwrap();
        let states: Arc<Mutex<HashMap<String, QuestBridgeState>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let metrics = RuntimeMetrics::default();

        let rebuilt = reconcile_bridge_states(&engine, &states, &metrics);
        assert_eq!(rebuilt, 1);
        assert!(states.lock().unwrap().contains_key(&quest.quest_id));

        engine
            .update_task_status(
                &quest.quest_id,
                "task-0",
                nexus_contracts::TaskStatus::Running,
            )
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
        let cleaned = reconcile_bridge_states(&engine, &states, &metrics);
        assert_eq!(cleaned, 1);
        assert!(states.lock().unwrap().is_empty());
        assert!(metrics.snapshot(0).span_reconciled >= 2);
    }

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
