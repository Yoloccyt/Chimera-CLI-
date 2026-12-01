//! D-07 状态持久化 E2E(计划 Task 6 Step 6)
#![allow(clippy::expect_used, clippy::unwrap_used)]
//!
//! 覆盖:跨进程恢复(真 `std::process` 边界,非仅线程边界)、revision CAS
//! 冲突、崩溃 outbox(save 后未 mark → drain 重放)、未来 schema 拒绝
//! (旧二进制不打开新文件)、预算超限显式拒绝、旧 schema 快照前向可读。
//!
//! 子进程技巧:父进程以 `current_exe` 拉起测试二进制自身 + 过滤参数,
//! 经 env var 传入状态库路径;子进程入口测试见 `child_process_writer_entry`。
//! 跨进程 = 两个独立 OS 进程顺序 open 同一文件,真实覆盖进程边界。

use std::path::Path;
use std::process::{Command, Stdio};

use decay_engine::ShadowModeCircuitBreaker;
use event_bus::EventBus;
use gsoe_evolution::formal_gate::FormalEvidenceCollector;
use gsoe_evolution::state::migration::SCHEMA_VERSION;
use gsoe_evolution::state::{
    EvolutionSnapshot, EvolutionStateStore, GsoeStateError, PersistedSpec, RegistrySnapshot,
    SignificanceState, SqliteEvolutionStateStore,
};
use gsoe_evolution::types::EvolutionPolicy;
use gsoe_evolution::{GsoeConfig, GsoeError, GsoeEvolutionEngine, SpecRegistry};
use nexus_contracts::spec::formal_props::{
    EvidenceBinding, FormalEvidence, FormalPropertyId, SignalCounts,
};
use nexus_contracts::{ContractSpec, HarnessMeta, HarnessSpec, HopSpec, RetryPolicy};
use nexus_events::NexusEvent;
use std::sync::Arc;

/// 子进程入口的环境变量:值为状态库路径(存在即进入子进程模式)。
const CHILD_ENV: &str = "GSOE_STATE_E2E_CHILD";

fn empty_snapshot() -> EvolutionSnapshot {
    EvolutionSnapshot {
        schema_version: SCHEMA_VERSION,
        revision: 0,
        policy: EvolutionPolicy::default(),
        generation: 0,
        signal_counts: SignalCounts::default(),
        registry: RegistrySnapshot::default(),
        best_checkpoints: vec![],
        significance: SignificanceState::default(),
        rtl_shadow: vec![],
    }
}

fn make_spec(name: &str, version: u32, parent: Option<u32>) -> HarnessSpec {
    HarnessSpec {
        meta: HarnessMeta {
            name: name.to_string(),
            version,
            immutable: false,
            parent,
            task_type: None,
        },
        contracts: vec![ContractSpec {
            name: "no_panic".to_string(),
            property: "fuzz_target_must_not_panic".to_string(),
            description: None,
            from: None,
            to: None,
            fields: vec![],
        }],
        hops: vec![HopSpec {
            name: "generate_input".to_string(),
            input_type: None,
            output_type: None,
            contracts: vec!["no_panic".to_string()],
            description: None,
            order: vec!["Architect.propose".to_string()],
            on_veto: None,
            fallback: None,
        }],
        retry: RetryPolicy::default(),
        auxiliary: Some(
            "acceptance_gates = [\"tests_pass\", \"bench_no_regression\", \"invariants_clean\", \"redline_scan_clean\"]"
                .to_string(),
        ),
    }
}

/// 全 Satisfied 证据采集器(与 engine.rs 测试夹具同形)。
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
                    nexus_contracts::spec::formal_props::VerificationResult::Satisfied {
                        samples_tested: 8,
                    },
                )
            }),
        ))
    }
}

/// 以全通过证据跑一轮持久化提交,返回回执(事件未发布)。
async fn evolve_collecting(engine: &mut GsoeEvolutionEngine) -> gsoe_evolution::CommitReceipt {
    let proposal = engine.propose().expect("proposal");
    let evidence = SatisfiedCollector
        .collect(proposal.binding(), proposal.new_policy())
        .expect("evidence");
    let mut breaker = ShadowModeCircuitBreaker::new();
    engine
        .commit_for_persistence(proposal, evidence, &mut breaker, None)
        .await
        .expect("guarded commit")
}

fn open_store(path: &Path) -> SqliteEvolutionStateStore {
    SqliteEvolutionStateStore::open(path).expect("打开状态库")
}

// ============================================================
// 跨进程恢复(真 OS 进程边界)
// ============================================================

/// 子进程入口:被父进程以 current_exe + 过滤参数拉起。
/// 正常全量测试运行中(无 env)为零开销 no-op。
#[test]
fn child_process_writer_entry() {
    let Ok(db_path) = std::env::var(CHILD_ENV) else {
        return; // 普通测试运行:跳过
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("child runtime");
    rt.block_on(async {
        let store = open_store(Path::new(&db_path));
        let mut snapshot = empty_snapshot();
        snapshot.generation = 41;
        snapshot.policy = EvolutionPolicy::new(0.2, 2.0, 0.3, 8).expect("policy");
        store.save(&snapshot, 0, vec![]).await.expect("child save");
    });
    // 立即退出:绕过后续 test harness 统计,状态码 0 = 成功
    std::process::exit(0);
}

#[test]
fn cross_process_recovery_child_writes_parent_reads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("state.db");
    let exe = std::env::current_exe().expect("current_exe");

    // 父进程 = 消费者;子进程(独立 OS 进程) = 生产者
    let status = Command::new(exe)
        .args(["child_process_writer_entry", "--exact", "--nocapture"])
        .env(CHILD_ENV, &db_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn child");
    assert!(status.success(), "子进程写入失败");

    // 父进程以独立 open 实例读取:revision CAS 与快照内容必须延续
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let store = open_store(&db_path);
        let snapshot = store
            .load()
            .await
            .expect("load")
            .expect("子进程应已落盘快照");
        assert_eq!(snapshot.revision, 1, "跨进程修订号应延续");
        assert_eq!(snapshot.generation, 41);
        assert_eq!(snapshot.policy.mutation_rate, 0.2);
        // 父进程继续写:expected_revision 必须基于子进程的 1
        let receipt = store.save(&snapshot, 1, vec![]).await.expect("CAS save");
        assert_eq!(receipt.revision, 2);
    });
}

// ============================================================
// 引擎 + 谱系跨「重启」延续(两次顺序 open 模拟两次 evolve)
// ============================================================

#[tokio::test]
async fn two_evolve_runs_continue_policy_generation_and_lineage() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("state.db");
    let store = open_store(&db_path);

    // ---- 第一次 evolve 进程 ----
    let bus = EventBus::new();
    let mut engine = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus);
    let mut registry = SpecRegistry::new();
    registry
        .register(make_spec("quest-parse", 1, None))
        .expect("v1");
    registry
        .register(make_spec("quest-parse", 2, Some(1)))
        .expect("v2");

    let receipt = evolve_collecting(&mut engine).await;
    assert_eq!(receipt.events.len(), 2);
    let mut snapshot = empty_snapshot();
    snapshot.policy = engine.current_policy().clone();
    snapshot.generation = engine.generation();
    snapshot.signal_counts = engine.signal_counts();
    snapshot.registry = registry.capture();
    store
        .save(&snapshot, 0, receipt.events.clone())
        .await
        .expect("save");
    engine.publish_commit_events(&receipt.events);
    let pending = store.drain_outbox().await.expect("drain");
    assert_eq!(pending.len(), 2);
    let max_seq = pending.iter().map(|event| event.seq).max().expect("seq");
    store.mark_outbox_published(max_seq).await.expect("mark");
    assert_eq!(engine.generation(), 1);

    // ---- 第二次 evolve 进程(新实例顺序 open 同一文件) ----
    let store2 = open_store(&db_path);
    let snapshot2 = store2.load().await.expect("load").expect("快照");
    let mut engine2 = GsoeEvolutionEngine::try_new(GsoeConfig::default()).expect("engine2");
    engine2
        .restore_core_state(
            snapshot2.policy.clone(),
            snapshot2.generation,
            snapshot2.signal_counts,
        )
        .expect("restore");
    let mut registry2 = SpecRegistry::new();
    registry2
        .restore(snapshot2.registry)
        .expect("registry restore");

    // 策略/世代延续;谱系延续(恢复后 v2 已注册 → v3 可续接 parent 链)
    assert_eq!(engine2.generation(), 1);
    assert_eq!(engine2.current_policy(), &snapshot2.policy);
    assert_eq!(
        registry2
            .get_active("quest-parse")
            .expect("active")
            .meta
            .version,
        1
    );
    registry2
        .register(make_spec("quest-parse", 3, Some(2)))
        .expect("v3 应能续接谱系");
    assert_eq!(
        registry2.list_versions("quest-parse"),
        vec![1, 2, 3],
        "恢复后的谱系应完整(无 ParentMissing/NonMonotonic)"
    );

    // outbox 已全部置标 → drain 为空
    assert!(store2.drain_outbox().await.expect("drain").is_empty());
}

// ============================================================
// 崩溃 outbox:save 后未发布未置标 → 重放
// ============================================================

#[tokio::test]
async fn crash_before_publish_replays_outbox_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("state.db");
    let store = open_store(&db_path);

    // 第一次提交:正常发布+置标(置标上界 = 本批 seq 最大值,与 revision 无关)
    let mut engine = GsoeEvolutionEngine::try_new(GsoeConfig::default()).expect("engine");
    let first = evolve_collecting(&mut engine).await;
    let mut snapshot = empty_snapshot();
    snapshot.generation = engine.generation();
    snapshot.policy = engine.current_policy().clone();
    let receipt1 = store
        .save(&snapshot, 0, first.events.clone())
        .await
        .expect("save1");
    engine.publish_commit_events(&first.events);
    let first_pending = store.drain_outbox().await.expect("drain1");
    assert_eq!(first_pending.len(), 2);
    let first_max_seq = first_pending
        .iter()
        .map(|event| event.seq)
        .max()
        .expect("seq");
    store
        .mark_outbox_published(first_max_seq)
        .await
        .expect("mark1");

    // 第二次提交:save 成功,但「发布前崩溃」(不 publish、不 mark)
    let second = evolve_collecting(&mut engine).await;
    snapshot.generation = engine.generation();
    let receipt2 = store
        .save(&snapshot, receipt1.revision, second.events.clone())
        .await
        .expect("save2");
    assert_eq!(receipt2.revision, 2);
    // I-2 钉:第二批事件 seq=3,4,上界与 revision(2) 无关
    assert_eq!(receipt2.outbox_up_to_seq, 4);
    drop(engine); // 模拟进程消亡

    // ---- 重启进程 ----
    let bus = EventBus::new();
    let mut rx = bus.subscribe(); // §4.4 红线 3:先订阅
    let store2 = open_store(&db_path);
    let drained = store2.drain_outbox().await.expect("drain");
    assert_eq!(drained.len(), 2, "未发布的第二次提交事件应重放");
    assert!(matches!(
        drained[0].event,
        NexusEvent::GsoePolicyUpdated { generation: 2, .. }
    ));
    assert!(matches!(
        drained[1].event,
        NexusEvent::EvolutionTriggered { generation: 3, .. }
    ));

    // 重放到新引擎的事件总线
    let engine2 = GsoeEvolutionEngine::with_event_bus(GsoeConfig::default(), bus);
    engine2.publish_commit_events(
        &drained
            .iter()
            .map(|event| event.event.clone())
            .collect::<Vec<_>>(),
    );
    let replayed = rx.recv().await.expect("重放事件 1");
    assert!(matches!(replayed, NexusEvent::GsoePolicyUpdated { .. }));

    // mark 后 drain 清空(崩溃恢复幂等)
    let max_seq = drained.iter().map(|event| event.seq).max().expect("seq");
    store2.mark_outbox_published(max_seq).await.expect("mark");
    assert!(store2.drain_outbox().await.expect("drain2").is_empty());
}

// ============================================================
// CAS 冲突(两个实例 = 两个进程视角)
// ============================================================

#[tokio::test]
async fn cas_conflict_between_instances() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    let store_a = open_store(&path);
    let store_b = open_store(&path);
    let snapshot = empty_snapshot();

    store_a.save(&snapshot, 0, vec![]).await.expect("a save");
    assert!(matches!(
        store_b.save(&snapshot, 0, vec![]).await,
        Err(GsoeStateError::RevisionConflict {
            expected: 0,
            actual: 1
        })
    ));
    // 同步 revision 后成功(冲突不损坏库)
    store_b.save(&snapshot, 1, vec![]).await.expect("b save");
}

// ============================================================
// 未来 schema 拒绝(旧二进制不打开新文件)
// ============================================================

#[tokio::test]
async fn future_schema_meta_rejected_on_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    let store = open_store(&path);
    store
        .save(&empty_snapshot(), 0, vec![])
        .await
        .expect("save");
    drop(store);

    // 手工写高版本 schema_meta(模拟新版本二进制写过的文件)
    let conn = rusqlite::Connection::open(&path).expect("open raw");
    conn.execute(
        "UPDATE schema_meta SET value = '7' WHERE key = 'schema_version'",
        [],
    )
    .expect("bump version");
    drop(conn);

    assert!(matches!(
        SqliteEvolutionStateStore::open(&path),
        Err(GsoeStateError::FutureSchema { found: 7, .. })
    ));
}

// ============================================================
// 预算超限:显式拒绝且不写库
// ============================================================

#[tokio::test]
async fn budget_exceeded_rejected_and_db_untouched() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    let store = open_store(&path);

    let mut snapshot = empty_snapshot();
    snapshot.registry.specs = (0..=gsoe_evolution::state::MAX_SPEC_VERSIONS as u32)
        .map(|index| PersistedSpec {
            name: format!("spec-{index}"),
            version: 1,
            spec: make_spec(&format!("spec-{index}"), 1, None),
            source: "spec-registry".into(),
        })
        .collect();

    assert!(matches!(
        store.save(&snapshot, 0, vec![]).await,
        Err(GsoeStateError::BudgetExceeded { .. })
    ));
    assert!(store.load().await.expect("load").is_none());
}

// ============================================================
// 旧 schema_version 快照可读(同构兼容)
// ============================================================

#[tokio::test]
async fn older_schema_version_snapshot_loads() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state.db");
    let store = open_store(&path);

    // 旧二进制语义:更早的代码写 schema_version = 0 的同构载荷
    let mut old_snapshot = empty_snapshot();
    old_snapshot.schema_version = SCHEMA_VERSION - 1;
    old_snapshot.generation = 9;
    let payload = old_snapshot.encode().expect("encode");

    // 绕过 save,以「旧文件」形态直写 state 行
    let conn = rusqlite::Connection::open(&path).expect("open raw");
    conn.execute(
        "INSERT INTO state (id, schema_version, revision, payload, updated_at)
         VALUES (1, ?1, 5, ?2, '2026-01-01T00:00:00Z')",
        rusqlite::params![SCHEMA_VERSION, payload],
    )
    .expect("insert old row");
    drop(conn);

    let loaded = store.load().await.expect("load").expect("快照");
    assert_eq!(loaded.generation, 9, "旧版本快照应可读");
    assert_eq!(loaded.revision, 5, "revision 以 state 行为准");
    // 且可作为 CAS 基准继续写
    let receipt = store.save(&loaded, 5, vec![]).await.expect("continue");
    assert_eq!(receipt.revision, 6);
}

// ============================================================
// 注册表 capture/restore 往返 + source 侧表
// ============================================================

#[tokio::test]
async fn registry_capture_restore_preserves_sources_and_active() {
    let mut registry = SpecRegistry::new();
    registry
        .register_with_source(make_spec("quest-parse", 1, None), "manual")
        .expect("v1");
    registry
        .register_with_source(make_spec("quest-parse", 2, Some(1)), "rhi-cg-channel-b")
        .expect("v2");

    let captured = registry.capture();
    assert_eq!(captured.specs.len(), 2);
    let source_v2 = captured
        .specs
        .iter()
        .find(|persisted| persisted.version == 2)
        .map(|persisted| persisted.source.as_str());
    assert_eq!(source_v2, Some("rhi-cg-channel-b"));

    let mut restored = SpecRegistry::new();
    restored.restore(captured).expect("restore");
    assert_eq!(restored.total_specs(), 2);
    assert_eq!(
        restored
            .get_active("quest-parse")
            .expect("active")
            .meta
            .version,
        1
    );
    // 恢复后 capture 的来源侧表保持一致
    let recaptured = restored.capture();
    assert!(recaptured
        .specs
        .iter()
        .any(|persisted| persisted.version == 2 && persisted.source == "rhi-cg-channel-b"));
}

#[tokio::test]
async fn registry_restore_rejects_dangling_active_pointer() {
    let mut snapshot = RegistrySnapshot::default();
    snapshot.specs.push(PersistedSpec {
        name: "quest-parse".into(),
        version: 1,
        spec: make_spec("quest-parse", 1, None),
        source: "spec-registry".into(),
    });
    snapshot.active.insert("quest-parse".into(), 99); // 指向未恢复版本

    let mut registry = SpecRegistry::new();
    assert!(matches!(
        registry.restore(snapshot),
        Err(gsoe_evolution::SpecRegistryError::InternalInvariant { .. })
    ));
}

// ============================================================
// 显著性 streak 精确重放(通道 B 否决证据跨重启延续)
// ============================================================

#[test]
fn significance_state_replay_is_exact() {
    let state = SignificanceState {
        regression_streak: 3,
        observed_runs: 6,
    };
    // 真实累积参照:3 次 pass(打断连续性)+ 3 次 regression → streak=3, n=6
    let mut reference = gsoe_evolution::SignificanceDetector::new();
    reference.record_pass();
    reference.record_pass();
    reference.record_pass();
    reference.record_regression();
    reference.record_regression();
    reference.record_regression();

    let mut replayed = gsoe_evolution::SignificanceDetector::new();
    state.apply_to(&mut replayed);
    assert_eq!(replayed.regression_streak(), reference.regression_streak());
    assert_eq!(replayed.observed_runs(), reference.observed_runs());
    assert!(
        (replayed.p_value() - reference.p_value()).abs() < 1e-12,
        "重放 p_value 应逐项一致"
    );
    assert_eq!(replayed.is_veto_justified(), reference.is_veto_justified());
}

/// 组合根注入形态的镜像:`Arc<dyn EvolutionStateStore>` 可跨 trait 对象使用。
#[allow(dead_code)]
fn store_as_trait_object(store: SqliteEvolutionStateStore) -> Arc<dyn EvolutionStateStore> {
    Arc::new(store)
}
