//! 真实核心后端 — QuestEngine 接入（P3-T5，D-P11 裁决：T6 遗留三项之一）
//!
//! 对应架构层: **L10 Interface**（nexus-app-server）
//! 对应任务: **P3-T5**（手册 W16，T6 遗留:CoreBackend 真实接入）
//!
//! # 语义
//! [`QuestBackend`] 包装 `quest-engine::QuestEngine`（L9 编排层真实状态源）:
//! - `submit_turn`:以会话目标创建 Quest（引擎真实状态驱动,QuestCreated 经
//!   EventBus 广播）,产出 Item 流（输入回显 + Quest 摘要）;
//! - `interrupt_turn`:确认中断（Quest 短生命周期,无运行中任务时仅确认）。
//!
//! 替代 [`InMemoryBackend`](crate::server::InMemoryBackend)（MVP 保留一周双跑,
//! 回退路径:构造参数切换）。

use async_trait::async_trait;
use event_bus::EventBus;
use nexus_contracts::app::{Item, ItemId, ItemStatus, Thread, TurnId, UserInput};
use nexus_contracts::UserIntent;
use quest_engine::{QuestEngine, QuestRuntime, QuestRuntimeConfig, QuestRuntimePorts};
use std::sync::Arc;

use crate::server::{BackendError, CoreBackend};

/// 真实核心后端 — 包装 QuestEngine（WI-01 CoreOp 单向驱动核心的 L9 接入）
pub struct QuestBackend {
    /// 编排引擎（真实状态源）
    engine: QuestEngine,
    /// 事件总线（引擎广播 QuestCreated 等）
    _bus: EventBus,
    /// L9 无头运行时；无 tokio 上下文时延迟为空。
    ///
    /// R3-W1：类型改为 `Arc<QuestRuntime>`，使组合根可将同一运行时注入
    /// （`with_engine_and_shared_runtime`），进程内不再启动第二份。
    _runtime: Option<Arc<QuestRuntime>>,
}

fn try_start_runtime(bus: &EventBus, engine: &QuestEngine) -> Option<Arc<QuestRuntime>> {
    try_start_runtime_with_ports(bus, engine, QuestRuntimePorts::default())
}

fn try_start_runtime_with_ports(
    bus: &EventBus,
    engine: &QuestEngine,
    ports: QuestRuntimePorts,
) -> Option<Arc<QuestRuntime>> {
    tokio::runtime::Handle::try_current().is_ok().then(|| {
        Arc::new(QuestRuntime::start_with_ports(
            bus.clone(),
            Arc::new(engine.clone()),
            QuestRuntimeConfig::default(),
            ports,
        ))
    })
}

impl std::fmt::Debug for QuestBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // QuestEngine/EventBus 无 Debug（内部 DashMap 等）:仅输出占位
        f.debug_struct("QuestBackend").finish_non_exhaustive()
    }
}

impl QuestBackend {
    /// 新建后端（内部创建引擎,默认配置）
    #[must_use]
    pub fn new(bus: EventBus) -> Self {
        let engine = QuestEngine::new(bus.clone());
        let runtime = try_start_runtime(&bus, &engine);
        Self {
            engine,
            _bus: bus,
            _runtime: runtime,
        }
    }

    /// 新建后端（注入既有引擎——宿主组合根装配路径）
    #[must_use]
    pub fn with_engine(engine: QuestEngine, bus: EventBus) -> Self {
        let runtime = try_start_runtime(&bus, &engine);
        Self {
            engine,
            _bus: bus,
            _runtime: runtime,
        }
    }

    /// 新建后端并注入 L9 运行时端口（独立使用场景：自启一份运行时）。
    ///
    /// WHY 组合根路径不再使用本构造器：R3-W1 起进程内唯一运行时由 `AppContext`
    /// 持有（`ensure_quest_runtime`），经 [`Self::with_engine_and_shared_runtime`] 注入；
    /// 本构造器仅保留给未接入组合根的独立宿主/测试。
    #[must_use]
    pub fn with_engine_and_ports(
        engine: QuestEngine,
        bus: EventBus,
        ports: QuestRuntimePorts,
    ) -> Self {
        let runtime = try_start_runtime_with_ports(&bus, &engine, ports);
        Self {
            engine,
            _bus: bus,
            _runtime: runtime,
        }
    }

    /// 新建后端并注入组合根持有的**共享** L9 运行时（不再自启第二份）。
    ///
    /// WHY：R3 起运行时所有权归 L10 组合根（`AppContext::ensure_quest_runtime`）；
    /// 后端仅持有 `Arc` 保活（最后一个强引用释放时 `QuestRuntime::drop` 触发 shutdown）。
    #[must_use]
    pub fn with_engine_and_shared_runtime(
        engine: QuestEngine,
        bus: EventBus,
        runtime: Arc<QuestRuntime>,
    ) -> Self {
        Self {
            engine,
            _bus: bus,
            _runtime: Some(runtime),
        }
    }
}

#[async_trait]
impl CoreBackend for QuestBackend {
    async fn submit_turn(
        &self,
        thread: &Thread,
        turn_id: &TurnId,
        input: &UserInput,
    ) -> Result<Vec<Item>, BackendError> {
        // 1. 构造用户意图（真实引擎输入:goal 作为标题锚点,raw_text 为输入）
        let intent = UserIntent {
            intent_id: format!("intent-{}", turn_id.as_str()),
            raw_text: String::from(&*input.text),
            multimodal_inputs: Vec::new(),
            risk_level: 0,
        };
        // 2. 引擎创建 Quest（真实状态驱动:任务分解 + DAG 校验 + QuestCreated 广播）
        let quest = self
            .engine
            .create_quest(intent)
            .await
            .map_err(BackendError::internal)?;
        // 3. 产出 Item 流（输入回显 + Quest 状态摘要）
        let mut items = Vec::new();
        items.push(Item::new(
            ItemId::new(format!("{}-1", turn_id.as_str())),
            thread.thread_id.clone(),
            turn_id.clone(),
            "message",
            ItemStatus::Completed,
            &input.text,
        ));
        items.push(Item::new(
            ItemId::new(format!("{}-2", turn_id.as_str())),
            thread.thread_id.clone(),
            turn_id.clone(),
            "quest_state",
            ItemStatus::Completed,
            &format!(
                r#"{{"quest_id":"{}","title":"{}","tasks":{}}}"#,
                quest.quest_id,
                quest.title,
                quest.tasks.len()
            ),
        ));
        Ok(items)
    }

    async fn interrupt_turn(&self, turn_id: &TurnId) -> Result<(), BackendError> {
        tracing::info!(turn = %turn_id.as_str(), "回合中断信号已确认（Quest 短生命周期）");
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code
mod tests {
    use super::*;
    use event_bus::EventBus;
    use nexus_contracts::app::{Thread, ThreadId};

    /// QuestBackend 真实接入 — submit_turn 经 QuestEngine 产出真实 Quest 状态
    #[tokio::test]
    async fn quest_backend_real_engine() {
        let bus = EventBus::new();
        let backend = QuestBackend::new(bus);
        let thread = Thread::new(ThreadId::new("goal-1::run-1"), "goal-1", "run-1", 1_000);
        let turn = TurnId::new("turn-1");
        let input = UserInput {
            text: "分析项目依赖".into(),
            extras: None,
        };
        let items = backend
            .submit_turn(&thread, &turn, &input)
            .await
            .expect("真实引擎必须成功");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, Box::<str>::from("message"));
        assert_eq!(items[0].payload, Box::<str>::from("分析项目依赖"));
        assert_eq!(items[1].kind, Box::<str>::from("quest_state"));
        // quest_state 载荷含真实 quest_id（引擎生成,非空）
        assert!(items[1].payload.contains("quest_id"));
    }

    #[tokio::test]
    async fn with_engine_shares_registry_with_composition_root() {
        let bus = EventBus::new();
        let shared = QuestEngine::new(bus.clone());
        let backend = QuestBackend::with_engine(shared.clone(), bus);
        let thread = Thread::new(ThreadId::new("goal-share::run-1"), "goal-share", "run-1", 1);
        let input = UserInput {
            text: "共享引擎验证".into(),
            extras: None,
        };
        backend
            .submit_turn(&thread, &TurnId::new("turn-share"), &input)
            .await
            .unwrap();
        assert_eq!(
            shared.list_quests().len(),
            1,
            "宿主创建的 Quest 必须对共享组合根引擎可见"
        );
    }

    /// 中断确认 — 无运行中任务时仅确认（不报错）
    #[tokio::test]
    async fn quest_backend_interrupt() {
        let bus = EventBus::new();
        let backend = QuestBackend::new(bus);
        let r = backend.interrupt_turn(&TurnId::new("turn-1")).await;
        assert!(r.is_ok());
    }

    /// R3-W1：注入组合根共享运行时后，QuestBackend 不得再自启第二份。
    #[tokio::test]
    async fn shared_runtime_injected_without_second_start() {
        let bus = EventBus::new();
        let engine = QuestEngine::new(bus.clone());
        let runtime = Arc::new(QuestRuntime::start_with_ports(
            bus.clone(),
            Arc::new(engine.clone()),
            QuestRuntimeConfig::default(),
            QuestRuntimePorts::default(),
        ));
        let before = runtime.handle_count();
        assert!(before > 0, "共享运行时必须持有后台任务");
        let backend =
            QuestBackend::with_engine_and_shared_runtime(engine.clone(), bus, Arc::clone(&runtime));
        assert_eq!(
            runtime.handle_count(),
            before,
            "注入共享运行时后句柄数不得翻倍（无第二份 QuestRuntime）"
        );
        let thread = Thread::new(
            ThreadId::new("goal-shared::run-1"),
            "goal-shared",
            "run-1",
            1,
        );
        let input = UserInput {
            text: "共享运行时验证".into(),
            extras: None,
        };
        backend
            .submit_turn(&thread, &TurnId::new("turn-shared"), &input)
            .await
            .expect("共享运行时下真实引擎仍应可驱动");
        assert_eq!(engine.list_quests().len(), 1, "Quest 必须对共享引擎可见");
    }
}
