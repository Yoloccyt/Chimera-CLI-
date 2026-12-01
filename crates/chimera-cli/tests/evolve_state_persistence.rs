#![cfg(feature = "r2_unfreeze")]
#![allow(clippy::expect_used, clippy::unwrap_used)]
//! D-07 修复评审(I-2)组合层级回归钉。
//!
//! store 层 e2e 直接调 store(用 max_seq 置标),盖不住组合根 persist_now
//! 这一层;本文件以真实 `EvolutionOrchestrator` + 真实 store 钉住:
//! step() 成功后 outbox 必须**整批** published(revision ≠ seq 上界,
//! 旧实现 mark(revision) 会漏标同批 seq>revision 的行,重启即重复重放)。

use std::sync::Arc;

use chimera_cli::composition::EvolutionOrchestrator;
use decay_engine::ShadowModeCircuitBreaker;
use event_bus::EventBus;
use gsoe_evolution::formal_gate::FormalEvidenceCollector;
use gsoe_evolution::state::{EvolutionSnapshot, EvolutionStateStore, SqliteEvolutionStateStore};
use gsoe_evolution::types::EvolutionPolicy;
use gsoe_evolution::{GsoeConfig, GsoeError, GsoeEvolutionEngine};
use nexus_contracts::spec::formal_props::{
    EvidenceBinding, FormalEvidence, FormalPropertyId, VerificationResult,
};

/// 全 Satisfied 证据采集器(strict 门可通过形态)。
struct SatisfiedCollector;

impl FormalEvidenceCollector for SatisfiedCollector {
    fn collect(
        &self,
        binding: &EvidenceBinding,
        _candidate: &EvolutionPolicy,
    ) -> Result<FormalEvidence, GsoeError> {
        Ok(FormalEvidence::from_results(
            binding.clone(),
            FormalPropertyId::ALL.into_iter().map(|property| {
                (
                    property,
                    VerificationResult::Satisfied { samples_tested: 8 },
                )
            }),
        ))
    }
}

fn orchestrator_with_store(bus: EventBus, db_path: &std::path::Path) -> EvolutionOrchestrator {
    let store = Arc::new(SqliteEvolutionStateStore::open(db_path).expect("打开状态库"));
    EvolutionOrchestrator::new(
        GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus.clone()),
        ShadowModeCircuitBreaker::with_event_bus(bus.clone()),
        bus,
        Arc::new(SatisfiedCollector),
        // Task 7(D-20):测试隔离用共享路由器实例(装配一致性由 gated_surfaces 对拍)。
        chimera_cli::composition::EvolutionFeedbackPlane::for_test().router,
    )
    .with_state_store(store)
}

#[tokio::test]
async fn step_marks_whole_outbox_batch_published() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("state.db");
    let mut orchestrator = orchestrator_with_store(EventBus::new(), &db_path);

    orchestrator.step().await.expect("step 应成功");

    // 以第二实例(进程边界视角)读库:成功 step 后 outbox 必须为空。
    // 每批 2 事件(seq=1,2;revision=1),旧 mark(revision) 会漏标 seq=2。
    let store2 = SqliteEvolutionStateStore::open(&db_path).expect("重开");
    assert!(
        store2.drain_outbox().await.expect("drain").is_empty(),
        "step 成功后 outbox 必须整批置标(评审 I-2 组合层级回归钉)"
    );
    let snapshot = store2.load().await.expect("load").expect("快照");
    assert_eq!(snapshot.revision, 1, "状态应已持久化");
    assert_eq!(snapshot.generation, 1, "世代应已持久化");
}

#[tokio::test]
async fn hydrate_replays_unpublished_outbox_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("state.db");

    // 手工构造「save 后未 mark」的崩溃残留
    let store = SqliteEvolutionStateStore::open(&db_path).expect("打开");
    let snapshot = EvolutionSnapshot {
        schema_version: gsoe_evolution::state::migration::SCHEMA_VERSION,
        revision: 0,
        policy: EvolutionPolicy::default(),
        generation: 0,
        signal_counts: Default::default(),
        registry: Default::default(),
        best_checkpoints: vec![],
        significance: Default::default(),
        rtl_shadow: vec![],
    };
    let event = nexus_events::NexusEvent::GsoePolicyUpdated {
        metadata: nexus_contracts::EventMetadata::new("gsoe-evolution"),
        generation: 1,
        improvement: 0.5,
        new_mutation_rate: 0.1,
        new_selection_pressure: 1.5,
    };
    let receipt = store.save(&snapshot, 0, vec![event]).await.expect("save");
    assert_eq!(receipt.outbox_up_to_seq, 1);
    drop(store); // 模拟进程消亡(未 publish、未 mark)

    // 新编排器:hydrate(首个异步操作)必须重放未发布事件
    let bus = EventBus::new();
    let mut rx = bus.subscribe(); // §4.4 红线 3:先订阅
    let mut orchestrator = orchestrator_with_store(bus, &db_path);
    orchestrator.state_revision().await.expect("hydrate");

    let replayed = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
        .await
        .expect("重放事件超时")
        .expect("重放事件");
    assert!(
        matches!(replayed, nexus_events::NexusEvent::GsoePolicyUpdated { .. }),
        "hydrate 必须重放崩溃残留的未发布事件"
    );

    // 重放 + 置标后,第二实例 drain 必须为空(恢复幂等)
    let store2 = SqliteEvolutionStateStore::open(&db_path).expect("重开");
    assert!(store2.drain_outbox().await.expect("drain").is_empty());
}
