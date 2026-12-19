//! D-3（降级）—— scheduler 许可等待观测性：`wait_us_total` + 8 桶直方图
//!
//! 背景：调度排队成本此前只隐含在单调用延迟里，无法与执行耗时分离归因。
//! 本文件锁两件事：① 慢 provider 阻塞时等待量与直方图桶非零；② 观测成本
//! 不污染 dispatch_alloc_budget 棘轮（Instant 栈操作 + 纯原子计数，零堆分配）。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gqep_executor::tool_plane::{
    BoundedToolScheduler, BudgetArbiter, ToolDescriptor, ToolError, ToolInvocation, ToolOrigin,
    ToolPriority, ToolProvider, ToolRegistry, ToolRuntime, ToolRuntimeConfig,
};
use nexus_contracts::tool_plan::SideEffectDecl;
use tokio_util::sync::CancellationToken;

fn descriptor(name: &str, provider: &str) -> ToolDescriptor {
    ToolDescriptor {
        name: name.to_string(),
        provider: provider.to_string(),
        description: "permit-wait metrics test descriptor".to_string(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 30_000,
        max_concurrency: 0,

        max_rps: 0,
        max_burst: 0,
        tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
        access: nexus_contracts::spec::tool_access::AccessSet::write(
            nexus_contracts::spec::tool_access::ResourceRef::path("shared"),
        ),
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

/// 慢 provider（provider 额度=1，调用睡 200ms）：第 2 个并发调用必须等 ≈200ms
/// ⇒ wait_us_total ≥ 100ms 且 ≥100ms 桶恰有一票。
///
/// 判据稳健性说明：首个 acquire 的等待时长受宿主调度抖动影响（可能落入
/// <100µs 或 <500µs 桶），故只断①总量下界、②≥100ms 桶精确一票、③桶总数==2、
/// ④50–100ms 桶必须为零（200ms 的等待不可能被抖动拉低到 100ms 以下）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_provider_records_permit_wait_histogram() {
    struct SlowProvider;
    #[async_trait]
    impl ToolProvider for SlowProvider {
        fn provider_id(&self) -> &str {
            "p-slow"
        }
        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![descriptor("p-slow.op", "p-slow")]
        }
        async fn invoke(
            &self,
            _inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok("ok".to_string())
        }
    }

    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(SlowProvider)).unwrap();
    // max_provider_inflight=1：第 2 个调用只能在第 1 个的 permit 释放后通过，
    // 其等待 ≈ 第 1 个调用的完整执行时长（200ms）。
    let registry = Arc::new(registry);
    let arbiter = Arc::new(BudgetArbiter::new(NonZeroUsize::new(2).expect("2 > 0")));
    let runtime = Arc::new(ToolRuntime::new(
        Arc::clone(&registry),
        Arc::new(seccore::execpolicy::ExecPolicy::with_default_action(
            seccore::execpolicy::PolicyAction::Allow,
        )),
        Arc::new(
            BoundedToolScheduler::new(32, 32, 256, 1).with_arbiter(Some(Arc::clone(&arbiter))),
        ),
        ToolRuntimeConfig {
            default_timeout_ms: 30_000,
            max_payload_bytes: 4_096,
            max_batch: 64,
            cleanup_timeout_ms: 30_000,
        },
    ));

    let before = runtime.metrics();
    assert_eq!(before.wait_us_total, 0, "初始等待总量必须为 0");
    assert!(
        before.permit_wait_hist.iter().all(|&b| b == 0),
        "初始直方图必须全零"
    );

    let cancel = CancellationToken::new();
    let (o1, o2) = tokio::join!(
        runtime.invoke(invocation("w1", "p-slow.op"), &cancel),
        runtime.invoke(invocation("w2", "p-slow.op"), &cancel),
    );
    assert_eq!(o1.status, gqep_executor::tool_plane::ToolStatus::Ok);
    assert_eq!(o2.status, gqep_executor::tool_plane::ToolStatus::Ok);

    let snap = runtime.metrics();
    assert!(
        snap.wait_us_total >= 100_000,
        "等待总量必须 ≥100ms（微秒计），实测 {}µs",
        snap.wait_us_total
    );
    assert_eq!(
        snap.permit_wait_hist.iter().sum::<u64>(),
        2,
        "两次 acquire 成功必须各记一票"
    );
    assert_eq!(
        snap.permit_wait_hist[7], 1,
        "≈200ms 的等待必须落入 ≥100ms 桶"
    );
    assert_eq!(
        snap.permit_wait_hist[6], 0,
        "200ms 等待不可能落入 50–100ms 桶"
    );
    assert_eq!(snap.resource_wait_hist.iter().sum::<u64>(), 2);
    assert_eq!(snap.execution_duration_hist.iter().sum::<u64>(), 2);
    assert!(snap.execution_p95_us().is_some());
    assert_eq!(snap.cleanup_not_required, 2);
    let budget = snap
        .arbiter
        .expect("runtime must expose its installed arbiter");
    assert_eq!(budget.total, 2);
    assert_eq!(budget.issued, 0);
    assert_eq!(budget.attempts_total[1], 2);
    assert_eq!(budget.acquired_total[1], 2);

    let resource_runtime = Arc::new(ToolRuntime::new(
        Arc::clone(&registry),
        Arc::new(seccore::execpolicy::ExecPolicy::with_default_action(
            seccore::execpolicy::PolicyAction::Allow,
        )),
        Arc::new(BoundedToolScheduler::new(32, 32, 256, 2)),
        ToolRuntimeConfig::default(),
    ));
    let (r1, r2) = tokio::join!(
        resource_runtime.invoke(invocation("r1", "p-slow.op"), &cancel),
        resource_runtime.invoke(invocation("r2", "p-slow.op"), &cancel),
    );
    assert_eq!(r1.status, gqep_executor::tool_plane::ToolStatus::Ok);
    assert_eq!(r2.status, gqep_executor::tool_plane::ToolStatus::Ok);
    let resource_snap = resource_runtime.metrics();
    assert!(resource_snap.resource_wait_us_total >= 100_000);
    assert_eq!(resource_snap.resource_wait_hist.iter().sum::<u64>(), 2);
}
