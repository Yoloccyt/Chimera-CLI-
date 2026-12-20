//! ToolRuntime 取消/超时清理契约：先 drain provider，再 cleanup，最后返回终态。

#![allow(clippy::unwrap_used, clippy::expect_used)]
#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use gqep_executor::tool_plane::{
    BoundedToolScheduler, CleanupState, ToolDescriptor, ToolError, ToolInvocation, ToolOrigin,
    ToolOutcome, ToolPriority, ToolProvider, ToolRegistry, ToolRuntime, ToolRuntimeConfig,
    ToolStatus,
};
use nexus_contracts::tool_plan::SideEffectDecl;
use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

fn invocation() -> ToolInvocation {
    ToolInvocation {
        call_id: "cleanup-call".into(),
        tool: "probe.tool".into(),
        args_json: "{}".into(),
        timeout_ms: Some(50),
        priority: ToolPriority::Normal,
        origin: ToolOrigin::Cli,
        quest_id: None,
        task_id: None,
        approved: true,
    }
}

fn descriptor() -> ToolDescriptor {
    ToolDescriptor {
        name: "probe.tool".into(),
        provider: "probe".into(),
        description: "cleanup probe".into(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 50,
        max_concurrency: 1,

        max_rps: 0,
        max_burst: 0,
        tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
        access: nexus_contracts::spec::tool_access::AccessSet::unknown(),
        input_schema: None,
    }
}

fn runtime_with(provider: Arc<dyn ToolProvider>) -> ToolRuntime {
    runtime_with_cleanup_timeout(provider, 30_000)
}

fn runtime_with_cleanup_timeout(
    provider: Arc<dyn ToolProvider>,
    cleanup_timeout_ms: u64,
) -> ToolRuntime {
    let mut registry = ToolRegistry::new();
    registry.register(provider).expect("provider registration");
    ToolRuntime::new(
        Arc::new(registry),
        Arc::new(seccore::execpolicy::ExecPolicy::with_default_action(
            seccore::execpolicy::PolicyAction::Allow,
        )),
        Arc::new(BoundedToolScheduler::new(8, 8, 64, 8)),
        ToolRuntimeConfig {
            default_timeout_ms: 50,
            cleanup_timeout_ms,
            ..ToolRuntimeConfig::default()
        },
    )
}

struct DropProbe(Arc<AtomicBool>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

struct CleanupProvider {
    started: Arc<Notify>,
    dropped: Arc<AtomicBool>,
    cleanup_calls: Arc<AtomicUsize>,
    cleanup_completed: Arc<AtomicBool>,
}

#[async_trait]
impl ToolProvider for CleanupProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![descriptor()]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        let _drop_probe = DropProbe(Arc::clone(&self.dropped));
        self.started.notify_one();
        std::future::pending::<()>().await;
        Ok("unreachable".into())
    }

    async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
        self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
        assert!(
            self.dropped.load(Ordering::SeqCst),
            "cleanup barrier 必须等待 provider future 已 abort/drain"
        );
        self.cleanup_completed.store(true, Ordering::SeqCst);
        CleanupState::Completed
    }
}

struct CleanupFixture {
    provider: Arc<dyn ToolProvider>,
    started: Arc<Notify>,
    dropped: Arc<AtomicBool>,
    cleanup_calls: Arc<AtomicUsize>,
    cleanup_completed: Arc<AtomicBool>,
}

fn cleanup_provider() -> CleanupFixture {
    let started = Arc::new(Notify::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let cleanup_calls = Arc::new(AtomicUsize::new(0));
    let cleanup_completed = Arc::new(AtomicBool::new(false));
    CleanupFixture {
        provider: Arc::new(CleanupProvider {
            started: Arc::clone(&started),
            dropped: Arc::clone(&dropped),
            cleanup_calls: Arc::clone(&cleanup_calls),
            cleanup_completed: Arc::clone(&cleanup_completed),
        }) as Arc<dyn ToolProvider>,
        started,
        dropped,
        cleanup_calls,
        cleanup_completed,
    }
}

#[tokio::test]
async fn cancellation_drains_provider_before_cleanup_and_returns_cancelled() {
    let fixture = cleanup_provider();
    let runtime = runtime_with(Arc::clone(&fixture.provider));
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            fixture.started.notified().await;
            cancel.cancel();
        })
    };

    let outcome = timeout(
        Duration::from_secs(2),
        runtime.invoke(invocation(), &cancel),
    )
    .await
    .expect("runtime must not hang after cancellation");
    canceller.await.expect("canceller task");

    assert_eq!(outcome.status, ToolStatus::Cancelled);
    assert_eq!(outcome.cleanup, CleanupState::Completed);
    assert!(fixture.dropped.load(Ordering::SeqCst));
    assert!(fixture.cleanup_completed.load(Ordering::SeqCst));
    assert_eq!(fixture.cleanup_calls.load(Ordering::SeqCst), 1);
    let metrics = runtime.metrics();
    assert_eq!(metrics.cleanup_completed, 1);
    assert_eq!(metrics.cleanup_unknown, 0);
    assert_eq!(metrics.cleanup_not_required, 0);
}

#[tokio::test]
async fn timeout_aborts_provider_then_runs_cleanup_before_returning_timeout() {
    let fixture = cleanup_provider();
    let runtime = runtime_with(Arc::clone(&fixture.provider));

    let outcome = timeout(
        Duration::from_secs(2),
        runtime.invoke(invocation(), &CancellationToken::new()),
    )
    .await
    .expect("runtime must not hang after timeout");

    assert_eq!(outcome.status, ToolStatus::Timeout);
    assert_eq!(outcome.cleanup, CleanupState::Completed);
    assert!(fixture.dropped.load(Ordering::SeqCst));
    assert_eq!(fixture.cleanup_calls.load(Ordering::SeqCst), 1);
}

struct RemoteProvider {
    started: Arc<Notify>,
}

#[async_trait]
impl ToolProvider for RemoteProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![descriptor()]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        self.started.notify_one();
        std::future::pending::<Result<String, ToolError>>().await
    }
}

#[tokio::test]
async fn remote_provider_without_cleanup_ack_is_unknown_not_completed() {
    let started = Arc::new(Notify::new());
    let runtime = runtime_with(Arc::new(RemoteProvider {
        started: Arc::clone(&started),
    }));
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            started.notified().await;
            cancel.cancel();
        })
    };

    let outcome = runtime.invoke(invocation(), &cancel).await;
    canceller.await.expect("canceller task");

    assert_eq!(outcome.status, ToolStatus::Cancelled);
    assert_eq!(outcome.cleanup, CleanupState::Unknown);
    assert_eq!(runtime.metrics().cleanup_unknown, 1);
}

struct HangingCleanupProvider {
    started: Arc<Notify>,
    cleanup_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolProvider for HangingCleanupProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![descriptor()]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        self.started.notify_one();
        std::future::pending::<Result<String, ToolError>>().await
    }

    async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
        self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
        std::future::pending::<CleanupState>().await
    }
}

struct UncooperativeProvider {
    release: Arc<std::sync::Mutex<std::sync::mpsc::Receiver<()>>>,
    cleanup_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolProvider for UncooperativeProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![descriptor()]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        // abort 无法中断正占用 worker 的同步阻塞；用它证明 drain 本身必须有界。
        let guard = self
            .release
            .lock()
            .map_err(|error| ToolError::Provider(error.to_string()))?;
        let _ = guard.recv();
        Ok("unreachable".into())
    }

    async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
        self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
        CleanupState::Completed
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uncooperative_provider_drain_expires_as_unknown_without_cleanup_overlap() {
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let cleanup_calls = Arc::new(AtomicUsize::new(0));
    let runtime = runtime_with_cleanup_timeout(
        Arc::new(UncooperativeProvider {
            release: Arc::new(std::sync::Mutex::new(release_rx)),
            cleanup_calls: Arc::clone(&cleanup_calls),
        }),
        40,
    );
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = release_tx.send(());
    });
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            cancel.cancel();
        })
    };

    let started_at = std::time::Instant::now();
    let outcome = timeout(
        Duration::from_millis(250),
        runtime.invoke(invocation(), &cancel),
    )
    .await
    .expect("provider drain 超时后 runtime.invoke 必须有界返回");
    canceller.await.expect("canceller task");

    assert!(started_at.elapsed() < Duration::from_millis(250));
    assert_eq!(outcome.status, ToolStatus::Cancelled);
    assert_eq!(
        outcome.cleanup,
        CleanupState::Unknown,
        "provider 尚未 drain，不得与 cleanup 重叠或伪报完成"
    );
    assert_eq!(cleanup_calls.load(Ordering::SeqCst), 0);
    releaser.await.expect("release blocking provider");
}

#[tokio::test]
async fn cleanup_deadline_expiry_is_unknown_not_completed() {
    let started = Arc::new(Notify::new());
    let cleanup_calls = Arc::new(AtomicUsize::new(0));
    let runtime = runtime_with_cleanup_timeout(
        Arc::new(HangingCleanupProvider {
            started: Arc::clone(&started),
            cleanup_calls: Arc::clone(&cleanup_calls),
        }),
        25,
    );
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            started.notified().await;
            cancel.cancel();
        })
    };

    let outcome = timeout(
        Duration::from_secs(2),
        runtime.invoke(invocation(), &cancel),
    )
    .await
    .expect("cleanup deadline 必须阻止永久等待");
    canceller.await.expect("canceller task");

    assert_eq!(outcome.status, ToolStatus::Cancelled);
    assert_eq!(outcome.cleanup, CleanupState::Unknown);
    assert_eq!(cleanup_calls.load(Ordering::SeqCst), 1);
}

struct PanickingCleanupProvider {
    started: Arc<Notify>,
    cleanup_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolProvider for PanickingCleanupProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![descriptor()]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        self.started.notify_one();
        std::future::pending::<Result<String, ToolError>>().await
    }

    async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
        self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
        panic!("cleanup probe panic")
    }
}

#[tokio::test]
async fn cleanup_panic_is_contained_as_unknown_before_timeout_returns() {
    let started = Arc::new(Notify::new());
    let cleanup_calls = Arc::new(AtomicUsize::new(0));
    let runtime = runtime_with(Arc::new(PanickingCleanupProvider {
        started: Arc::clone(&started),
        cleanup_calls: Arc::clone(&cleanup_calls),
    }));
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            started.notified().await;
            cancel.cancel();
        })
    };

    let outcome = timeout(
        Duration::from_secs(1),
        runtime.invoke(invocation(), &cancel),
    )
    .await
    .expect("cleanup panic 不得逃逸出 runtime");
    canceller.await.expect("canceller task");
    assert_eq!(outcome.status, ToolStatus::Cancelled);
    assert_eq!(outcome.cleanup, CleanupState::Unknown);
    assert_eq!(cleanup_calls.load(Ordering::SeqCst), 1);
}

struct ImmediateProvider;

#[async_trait]
impl ToolProvider for ImmediateProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![descriptor()]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        Ok("ok".into())
    }
}

struct DroppedCleanupProvider {
    started: Arc<Notify>,
    cleanup_dropped: Arc<AtomicBool>,
}

#[async_trait]
impl ToolProvider for DroppedCleanupProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![descriptor()]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        self.started.notify_one();
        std::future::pending().await
    }

    async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
        let _probe = DropProbe(Arc::clone(&self.cleanup_dropped));
        std::future::pending().await
    }
}

#[tokio::test]
async fn timed_out_cleanup_future_is_dropped_before_unknown_is_returned() {
    let started = Arc::new(Notify::new());
    let cleanup_dropped = Arc::new(AtomicBool::new(false));
    let runtime = runtime_with_cleanup_timeout(
        Arc::new(DroppedCleanupProvider {
            started: Arc::clone(&started),
            cleanup_dropped: Arc::clone(&cleanup_dropped),
        }),
        20,
    );
    let outcome = tokio::time::timeout(
        Duration::from_secs(1),
        runtime.invoke(invocation(), &CancellationToken::new()),
    )
    .await
    .expect("cleanup timeout must be bounded");
    assert_eq!(outcome.status, ToolStatus::Timeout);
    assert_eq!(outcome.cleanup, CleanupState::Unknown);
    assert!(cleanup_dropped.load(Ordering::SeqCst));
}

struct SlowDrainProvider {
    cleanup_finished: Arc<AtomicBool>,
}

#[async_trait]
impl ToolProvider for SlowDrainProvider {
    fn provider_id(&self) -> &str {
        "probe"
    }

    fn descriptors(&self) -> Vec<ToolDescriptor> {
        vec![descriptor()]
    }

    async fn invoke(
        &self,
        _inv: &ToolInvocation,
        _cancel: CancellationToken,
    ) -> Result<String, ToolError> {
        std::thread::sleep(Duration::from_millis(15));
        Ok("late".into())
    }

    async fn cleanup(&self, _inv: &ToolInvocation, _cancel: CancellationToken) -> CleanupState {
        tokio::time::sleep(Duration::from_millis(100)).await;
        self.cleanup_finished.store(true, Ordering::SeqCst);
        CleanupState::Completed
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn drain_and_cleanup_share_the_entry_cleanup_deadline() {
    let cleanup_finished = Arc::new(AtomicBool::new(false));
    let runtime = runtime_with_cleanup_timeout(
        Arc::new(SlowDrainProvider {
            cleanup_finished: Arc::clone(&cleanup_finished),
        }),
        25,
    );
    let cancel = CancellationToken::new();
    let canceller = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            cancel.cancel();
        })
    };
    let outcome = runtime.invoke(invocation(), &cancel).await;
    canceller.await.expect("canceller");
    assert_eq!(outcome.cleanup, CleanupState::Unknown);
    assert!(
        !cleanup_finished.load(Ordering::SeqCst),
        "cleanup 不得借用重置后的新 deadline"
    );
}

#[tokio::test]
async fn normal_completion_needs_no_cleanup() {
    let runtime = runtime_with(Arc::new(ImmediateProvider));
    let outcome = runtime
        .invoke(invocation(), &CancellationToken::new())
        .await;

    assert_eq!(outcome.status, ToolStatus::Ok);
    assert_eq!(outcome.cleanup, CleanupState::NotRequired);
    assert_eq!(runtime.metrics().cleanup_not_required, 1);
    let _: ToolOutcome = outcome;
}
