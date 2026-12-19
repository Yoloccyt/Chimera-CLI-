//! P-11 —— provider 容量注册期确定性化（`seed_provider_cap` / `seed_provider_caps`）
//!
//! 背景：scheduler 首 acquire 路径只能看到**单个** descriptor 的声明，同一
//! provider 多 descriptor 声明值不一致时容量由首达调用方决定（scheduler.rs
//! 曾登记的已知偏差）。修复 = 注册期（composition 装配期，零流量前提）经
//! `ToolRegistry::provider_min_concurrency` 取同 provider 全部声明的 min，
//! `seed_provider_cap` 覆写 per-provider 条目，容量自此与调用顺序无关。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gqep_executor::tool_plane::{
    BoundedToolScheduler, ToolDescriptor, ToolError, ToolInvocation, ToolOrigin, ToolPriority,
    ToolProvider, ToolRegistry, ToolRuntime, ToolRuntimeConfig, ToolScheduler, ToolStatus,
};
use nexus_contracts::tool_plan::SideEffectDecl;
use tokio_util::sync::CancellationToken;

fn descriptor(name: &str, provider: &str, max_concurrency: usize) -> ToolDescriptor {
    ToolDescriptor {
        name: name.to_string(),
        provider: provider.to_string(),
        description: "P-11 seed test descriptor".to_string(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 5_000,
        max_concurrency,
        max_rps: 0,
        max_burst: 0,
        tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
        // 容量测试夹具不访问业务资源；Unknown 会按契约全局串行并掩盖 provider 额度判据。
        access: nexus_contracts::spec::tool_access::AccessSet::default(),
        input_schema: None,
    }
}

fn invocation(call_id: &str, tool: &str) -> ToolInvocation {
    ToolInvocation {
        call_id: call_id.to_string(),
        tool: tool.to_string(),
        args_json: "{}".to_string(),
        timeout_ms: None,
        priority: ToolPriority::Normal,
        origin: ToolOrigin::Cli,
        quest_id: None,
        task_id: None,
        approved: false,
    }
}

/// registry 聚合定义：同 provider 多 descriptor 声明取 min；全 0 / 未知 ⇒ None。
#[test]
fn registry_provider_min_concurrency_aggregates_declarations() {
    struct TwoDeclProvider;
    #[async_trait]
    impl ToolProvider for TwoDeclProvider {
        fn provider_id(&self) -> &str {
            "p-mixed"
        }
        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![
                descriptor("p-mixed.tight", "p-mixed", 2),
                descriptor("p-mixed.loose", "p-mixed", 8),
            ]
        }
        async fn invoke(
            &self,
            _inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            Ok("ok".to_string())
        }
    }
    struct SilentProvider;
    #[async_trait]
    impl ToolProvider for SilentProvider {
        fn provider_id(&self) -> &str {
            "p-silent"
        }
        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![descriptor("p-silent.op", "p-silent", 0)]
        }
        async fn invoke(
            &self,
            _inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            Ok("ok".to_string())
        }
    }

    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(TwoDeclProvider)).unwrap();
    registry.register(Arc::new(SilentProvider)).unwrap();

    assert_eq!(
        registry.provider_min_concurrency("p-mixed"),
        Some(2),
        "声明 2 与 8 的聚合 min 必须为 2"
    );
    assert_eq!(
        registry.provider_min_concurrency("p-silent"),
        None,
        "声明 0（无声明）必须回落 None ⇒ config 额度"
    );
    assert_eq!(
        registry.provider_min_concurrency("p-unknown"),
        None,
        "未知 provider 必须返 None"
    );
}

/// scheduler 级核心判据：seed Some(2) 后，第 3 个并发 acquire 必须等待
///（在飞峰值钳在 2）；且 seed 值对后续流量具有权威性（descriptor 声明 8 不再生效）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seeded_cap_clamps_third_acquire() {
    let scheduler = BoundedToolScheduler::new(32, 32, 256, 8);
    scheduler.seed_provider_cap("p-mixed", Some(2));
    // 声明 8：若 seed 未生效，容量将是 min(config 8, decl 8) = 8，第 3 个立即通过。
    let desc = descriptor("p-mixed.a", "p-mixed", 8);
    let cancel = CancellationToken::new();

    let p1 = scheduler
        .acquire(&invocation("c1", "p-mixed.a"), &desc, &cancel)
        .await
        .unwrap();
    let p2 = scheduler
        .acquire(&invocation("c2", "p-mixed.a"), &desc, &cancel)
        .await
        .unwrap();

    let third_inv = invocation("c3", "p-mixed.a");
    let third = scheduler.acquire(&third_inv, &desc, &cancel);
    tokio::pin!(third);
    tokio::select! {
        _ = &mut third => panic!("第 3 个 acquire 不应在 seed 容量 2 已满时通过"),
        _ = tokio::time::sleep(Duration::from_millis(100)) => {}
    }
    let snap = scheduler.snapshot();
    assert_eq!(
        snap.peak_in_flight, 2,
        "在飞峰值必须钳在 seed 容量 2（实测 {}）",
        snap.peak_in_flight
    );
    assert_eq!(snap.waiters, 1, "第 3 个调用必须处于等待");

    drop(p1);
    let p3 = third.await.expect("释放一个许可后第 3 个 acquire 必须通过");
    drop(p2);
    drop(p3);
}

/// seed None ⇒ 容量回落 config 值（8）：即便 descriptor 声明 2，第 3 个 acquire
/// 也立即通过——证明 seed 后 per-provider 条目存在性优先于 descriptor 声明
///（seed 的权威性是 P-11 确定性化的另一面，前置条件=零流量时调用）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn seed_none_falls_back_to_config_cap() {
    let scheduler = BoundedToolScheduler::new(32, 32, 256, 8);
    scheduler.seed_provider_cap("p-mixed", None);
    let desc = descriptor("p-mixed.a", "p-mixed", 2);
    let cancel = CancellationToken::new();

    let p1 = scheduler
        .acquire(&invocation("c1", "p-mixed.a"), &desc, &cancel)
        .await
        .unwrap();
    let p2 = scheduler
        .acquire(&invocation("c2", "p-mixed.a"), &desc, &cancel)
        .await
        .unwrap();
    let p3 = scheduler
        .acquire(&invocation("c3", "p-mixed.a"), &desc, &cancel)
        .await
        .unwrap();

    let snap = scheduler.snapshot();
    assert_eq!(
        snap.peak_in_flight, 3,
        "seed(None)=config 额度 8 ⇒ 3 个并发 acquire 全通过（实测 {}）",
        snap.peak_in_flight
    );
    drop((p1, p2, p3));
}

/// 端到端（任务书判据）：同 provider 两个 descriptor 声明 2 与 8、
/// config max_provider_inflight=8，`runtime.seed_provider_caps()` 后
/// 6 个并发调用的 provider 在飞峰值必须钳在 min(2, 8) = 2。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn runtime_seed_clamps_peak_at_min_of_mixed_declarations() {
    #[derive(Default)]
    struct MixedProvider {
        live: AtomicUsize,
        peak: AtomicUsize,
    }

    #[async_trait]
    impl ToolProvider for MixedProvider {
        fn provider_id(&self) -> &str {
            "p-mixed"
        }
        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![
                descriptor("p-mixed.tight", "p-mixed", 2),
                descriptor("p-mixed.loose", "p-mixed", 8),
            ]
        }
        async fn invoke(
            &self,
            _inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            let now = self.live.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            // 足够长，让后到的调用在额度用尽前必然排队（峰值由额度决定而非收尾速度）
            tokio::time::sleep(Duration::from_millis(40)).await;
            self.live.fetch_sub(1, Ordering::SeqCst);
            Ok("ok".to_string())
        }
    }

    let provider = Arc::new(MixedProvider::default());
    let mut registry = ToolRegistry::new();
    registry.register(provider.clone()).unwrap();
    let scheduler = Arc::new(BoundedToolScheduler::new(32, 32, 256, 8));
    let runtime = Arc::new(ToolRuntime::new(
        Arc::new(registry),
        Arc::new(seccore::execpolicy::ExecPolicy::with_default_action(
            seccore::execpolicy::PolicyAction::Allow,
        )),
        scheduler,
        ToolRuntimeConfig {
            default_timeout_ms: 5_000,
            max_payload_bytes: 4_096,
            max_batch: 64,
            cleanup_timeout_ms: 30_000,
        },
    ));
    // P-11：装配期（零流量）预设额度——注册期确定性化，与 acquire 到达顺序无关。
    runtime.seed_provider_caps();

    // 两 tool 各 3 条，同批并发提交（单独一批跑满会被排队掩盖，混批才对照得干净）
    let mut invocations = Vec::with_capacity(6);
    for i in 0..3 {
        invocations.push(invocation(&format!("tight-{i}"), "p-mixed.tight"));
        invocations.push(invocation(&format!("loose-{i}"), "p-mixed.loose"));
    }
    let outcomes = runtime
        .invoke_batch(invocations, &CancellationToken::new())
        .await;

    assert_eq!(outcomes.len(), 6, "结果数必须等于派发数");
    assert!(
        outcomes.iter().all(|o| o.status == ToolStatus::Ok),
        "限流只延后不拒绝，全部调用必须成功: {:?}",
        outcomes
            .iter()
            .map(|o| format!("{:?}", o.status))
            .collect::<Vec<_>>()
    );
    let peak = provider.peak.load(Ordering::SeqCst);
    assert!(
        peak >= 2,
        "阳性对照：峰值必须真的达到过并发 2（实测 {peak}）"
    );
    assert_eq!(
        peak, 2,
        "声明 2 与 8 聚合 min=2 < config=8 ⇒ provider 在飞峰值必须恰为 2（实测 {peak}）"
    );
}
