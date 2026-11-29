//! ADR-333 D2/D4 仲裁面机证：BudgetArbiter 原子语义 + scheduler 接线行为。
//!
//! 覆盖五条机证：
//! 1. 并发峰值不变量：N 线程竞争 try_acquire，任意时刻在飞 ≤ total（原子计数断言）；
//! 2. RAII 归还：permit drop 后预算复原，循环 acquire/drop 不流失；
//! 3. snapshot 口径：`waiting_by_layer = 累计尝试 − 累计签发` 的逐层隔离断言；
//! 4. 注入 scheduler：fail-open 下饱和不拒绝任何 acquire，仲裁在飞上界精确成立；
//! 5. None 注入对照：慢 provider 场景下与未注入 scheduler 完成序逐位一致
//!    （ADR-333 D2「默认禁用 = 现状零行为变化」的行为级证明）。

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use gqep_executor::tool_plane::{
    ArbiterSnapshot, BoundedToolScheduler, BudgetArbiter, BudgetLayer, ToolScheduler,
};

const TOOL_PLANE_IDX: usize = BudgetLayer::ToolPlane as usize;
const GATHER_IDX: usize = BudgetLayer::Gather as usize;
const PLAN_IDX: usize = BudgetLayer::PlanRunner as usize;

/// M1：并发竞争下在飞峰值 ≤ total，且可观测到 total 个并发持有者。
///
/// 判据用原子计数而非墙钟：16 线程抢 4 个预算位，每个持有者入队后
/// 立即采样 snapshot().issued 并记入共享峰值；任何时刻 issued 越界
/// 都会被某个采样捕到（CAS 上界是硬不变量，采样只需证明"真的打满过"）。
#[test]
fn concurrent_try_acquire_peak_within_total() {
    const TOTAL: usize = 4;
    const THREADS: usize = 16;
    let arbiter = Arc::new(BudgetArbiter::new(
        NonZeroUsize::new(TOTAL).expect("TOTAL > 0"),
    ));
    let held = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));

    let mut handles = Vec::new();
    for _ in 0..THREADS {
        let arbiter = Arc::clone(&arbiter);
        let held = Arc::clone(&held);
        let peak = Arc::clone(&peak);
        let release = Arc::clone(&release);
        handles.push(thread::spawn(move || {
            let permit = loop {
                if let Some(permit) = arbiter.try_acquire(BudgetLayer::ToolPlane) {
                    break permit;
                }
                std::thread::yield_now();
            };
            held.fetch_add(1, Ordering::SeqCst);
            peak.fetch_max(arbiter.snapshot().issued, Ordering::SeqCst);
            while !release.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            drop(permit);
            held.fetch_sub(1, Ordering::SeqCst);
        }));
    }

    // 等到打满 total 个持有者（带时限，卡死即红而非挂测）。
    let deadline = Instant::now() + Duration::from_secs(10);
    while held.load(Ordering::SeqCst) < TOTAL && Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(
        held.load(Ordering::SeqCst),
        TOTAL,
        "total={TOTAL} 个预算位必须能被 {THREADS} 个并发线程全部同时持有"
    );
    assert_eq!(
        arbiter.snapshot().issued,
        TOTAL,
        "打满时刻仲裁面在飞数必须恰为 total"
    );
    assert!(
        peak.load(Ordering::SeqCst) <= TOTAL,
        "任意采样时刻在飞数 {} 越界 total={TOTAL}",
        peak.load(Ordering::SeqCst)
    );

    release.store(true, Ordering::Release);
    for handle in handles {
        handle.join().expect("worker thread panicked");
    }
    assert_eq!(
        arbiter.snapshot().issued,
        0,
        "全部 permit 归还后在飞数必须归零（无预算流失）"
    );
}

/// M2：RAII 归还——饱和后 drop 一个即可再签发，循环 acquire/drop 不流失。
#[test]
fn permit_drop_returns_budget() {
    let arbiter = Arc::new(BudgetArbiter::new(NonZeroUsize::new(2).expect("2 > 0")));
    let p1 = arbiter.try_acquire(BudgetLayer::ToolPlane);
    let p2 = arbiter.try_acquire(BudgetLayer::ToolPlane);
    assert!(p1.is_some() && p2.is_some(), "前两签必成功");
    assert!(
        arbiter.try_acquire(BudgetLayer::ToolPlane).is_none(),
        "饱和后第三签必 fail-open 返 None（不阻塞、不 panic）"
    );

    drop(p1);
    let p3 = arbiter
        .try_acquire(BudgetLayer::ToolPlane)
        .expect("drop 一个立即空出一个预算位");
    drop(p2);
    drop(p3);

    // 循环 acquire/drop ×total 后余量仍完整（防「归还路径有泄漏」的慢流失）。
    for _ in 0..2 {
        let permit = arbiter
            .try_acquire(BudgetLayer::Gather)
            .expect("循环内签发必成功");
        drop(permit);
    }
    let permit = arbiter
        .try_acquire(BudgetLayer::ToolPlane)
        .expect("循环后仍能获得：预算无流失");
    drop(permit);
    assert_eq!(arbiter.snapshot().issued, 0);
}

/// M3：snapshot 计数口径——`waiting_by_layer = 累计尝试 − 累计签发`，
/// 逐层隔离，且 fail-open 的 None 尝试同样计入尝试侧（观测口径吃得到压力）。
#[test]
fn snapshot_attempt_based_waiting_semantics() {
    let arbiter = Arc::new(BudgetArbiter::new(NonZeroUsize::new(1).expect("1 > 0")));

    let fresh = arbiter.snapshot();
    assert_eq!(fresh.total, 1);
    assert_eq!(fresh.issued, 0);
    assert_eq!(fresh.waiting_by_layer, [0, 0, 0], "初始三层积压全零");

    // 占满唯一预算位；再施加 2 次饱和尝试（fail-open 返 None）。
    let permit = arbiter
        .try_acquire(BudgetLayer::ToolPlane)
        .expect("首签必成功");
    assert!(arbiter.try_acquire(BudgetLayer::ToolPlane).is_none());
    assert!(arbiter.try_acquire(BudgetLayer::ToolPlane).is_none());
    // 另一层的尝试独立计数。
    assert!(arbiter.try_acquire(BudgetLayer::Gather).is_none());

    let snap = arbiter.snapshot();
    assert_eq!(snap.issued, 1, "在飞数 = 已签发未归还");
    assert_eq!(
        snap.waiting_by_layer[TOOL_PLANE_IDX], 2,
        "ToolPlane：3 次尝试 − 1 次签发 = 2 个未获签积压"
    );
    assert_eq!(
        snap.waiting_by_layer[GATHER_IDX], 1,
        "Gather 层尝试独立计数，不串层"
    );
    assert_eq!(snap.waiting_by_layer[PLAN_IDX], 0, "未尝试的层保持零");

    // 口径要点：积压是**累计差**口径，归还 permit 不回退尝试数——
    // 在飞下降体现为 issued 字段，不体现为 waiting 下降。
    drop(permit);
    let after_drop = arbiter.snapshot();
    assert_eq!(after_drop.issued, 0, "归还后 issued 归零");
    assert_eq!(
        after_drop.waiting_by_layer[TOOL_PLANE_IDX], 2,
        "waiting 为累计差口径：已发生的尝试不被抹除（doc 口径的断言形式）"
    );
}

#[test]
fn concurrent_snapshots_preserve_layer_totals() {
    let arbiter = Arc::new(BudgetArbiter::new(NonZeroUsize::new(4).expect("4 > 0")));
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for i in 0..8 {
        let arbiter = Arc::clone(&arbiter);
        let stop = Arc::clone(&stop);
        workers.push(thread::spawn(move || {
            let layer = [
                BudgetLayer::Gather,
                BudgetLayer::ToolPlane,
                BudgetLayer::PlanRunner,
            ][i % 3];
            while !stop.load(Ordering::Acquire) {
                drop(arbiter.try_acquire(layer));
            }
        }));
    }
    for _ in 0..2_000 {
        let snap = arbiter.snapshot();
        assert!(snap.issued <= snap.total);
        for layer in 0..3 {
            assert!(snap.acquired_total[layer] <= snap.attempts_total[layer]);
            assert_eq!(
                snap.unmet_acquires_total[layer],
                snap.attempts_total[layer] - snap.acquired_total[layer]
            );
        }
    }
    stop.store(true, Ordering::Release);
    for worker in workers {
        worker.join().expect("worker");
    }
}

/// M4：经 scheduler 注入的仲裁面——8 个 acquire 全部放行（fail-open），
/// 但在飞仲裁预算被精确钳到 total（3 < 8）。
///
/// 车道/provider 都宽（8/8），唯一约束来自仲裁面；若 consult 漏接线，
/// issued 会是 8 而非 3，本测试即红。
#[tokio::test]
async fn injected_arbiter_bounds_in_flight_exactly() {
    use gqep_executor::tool_plane::{ToolDescriptor, ToolInvocation, ToolPriority};
    use nexus_contracts::tool_plan::SideEffectDecl;
    use tokio_util::sync::CancellationToken;

    const ARBITER_TOTAL: usize = 3;
    const CALLS: usize = 8;
    let arbiter = Arc::new(BudgetArbiter::new(
        NonZeroUsize::new(ARBITER_TOTAL).expect("ARBITER_TOTAL > 0"),
    ));
    let scheduler =
        Arc::new(BoundedToolScheduler::new(8, 8, 64, 8).with_arbiter(Some(Arc::clone(&arbiter))));

    let invocation = ToolInvocation {
        call_id: "arb-m4".to_string(),
        tool: "probe.t".to_string(),
        args_json: "{}".to_string(),
        timeout_ms: None,
        priority: ToolPriority::Normal,
        origin: gqep_executor::tool_plane::ToolOrigin::Cli,
        quest_id: None,
        task_id: None,
        approved: true,
    };
    let descriptor = ToolDescriptor {
        name: "probe.t".to_string(),
        provider: "probe".to_string(),
        description: "arbiter probe".to_string(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 5_000,
        max_concurrency: 8,

        max_rps: 0,
        max_burst: 0,
        tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
        access: nexus_contracts::spec::tool_access::AccessSet::read(
            nexus_contracts::spec::tool_access::ResourceRef::path("probe"),
        ),
        input_schema: None,
    };
    let cancel = CancellationToken::new();

    // 并发 8 个 acquire 并全部持有：车道/provider 宽到不会拒，
    // 仲裁面饱和后 fail-open 继续 ⇒ 8 个全部成功、其中恰 3 个占预算。
    let mut permits = Vec::new();
    for _ in 0..CALLS {
        permits.push(
            scheduler
                .acquire(&invocation, &descriptor, &cancel)
                .await
                .expect("fail-open 语义下饱和不产生任何拒绝"),
        );
    }
    let snap: ArbiterSnapshot = arbiter.snapshot();
    assert_eq!(
        snap.issued, ARBITER_TOTAL,
        "8 个 acquire 在飞，仲裁预算必须恰被钳到 {ARBITER_TOTAL}（实测 {} ⇒ consult 未接线或上界失效）",
        snap.issued
    );

    drop(permits);
    // 归还全部许可后等 issued 归零（同线程内 drop 是即时的，直接断言）。
    assert_eq!(
        arbiter.snapshot().issued,
        0,
        "ToolPermit 集体 drop 后仲裁预算全额归还"
    );
}

/// M5（ADR-333 D2 行为级锁）：`with_arbiter(None)` 与未调用 builder 的
/// scheduler 在慢 provider 场景下**完成序逐位一致**。
///
/// 探针复用 `tests/scheduler_permit_order.rs` 的病形（4 慢 + 4 快、
/// 车道 4 / provider 2）：该结构对取序扰动最敏感，任何多余等待都会
/// 把快调用挤到慢调用之后。两 runtime 各自独立运行、共享同一探针形状，
/// 完成序必须相等且快调用全部先于慢调用。
#[tokio::test]
async fn none_injection_bit_identical_under_slow_provider() {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use gqep_executor::tool_plane::{
        ToolDescriptor, ToolError, ToolInvocation, ToolOrigin, ToolPriority, ToolProvider,
        ToolRegistry, ToolRuntime, ToolRuntimeConfig, ToolStatus,
    };
    use nexus_contracts::tool_plan::SideEffectDecl;
    use tokio_util::sync::CancellationToken;

    struct SpeedProvider {
        id: &'static str,
        sleep_ms: u64,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    impl SpeedProvider {
        fn descriptor(&self) -> ToolDescriptor {
            ToolDescriptor {
                name: format!("{}.t", self.id),
                provider: self.id.to_string(),
                description: "speed probe".to_string(),
                side_effect: SideEffectDecl::ReadOnly,
                timeout_ms: 5_000,
                max_concurrency: 8,

                max_rps: 0,
                max_burst: 0,
                tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
                access: nexus_contracts::spec::tool_access::AccessSet::read(
                    nexus_contracts::spec::tool_access::ResourceRef::path("probe"),
                ),
                input_schema: None,
            }
        }
    }

    #[async_trait]
    impl ToolProvider for SpeedProvider {
        fn provider_id(&self) -> &str {
            self.id
        }

        fn descriptors(&self) -> Vec<ToolDescriptor> {
            vec![self.descriptor()]
        }

        async fn invoke(
            &self,
            inv: &ToolInvocation,
            _cancel: CancellationToken,
        ) -> Result<String, ToolError> {
            if self.sleep_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.sleep_ms)).await;
            }
            self.log.lock().unwrap().push(self.id);
            Ok(inv.args_json.clone())
        }
    }

    fn invocation(tool: &str, call_id: &str) -> ToolInvocation {
        ToolInvocation {
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            args_json: "{}".to_string(),
            timeout_ms: None,
            priority: ToolPriority::Normal,
            origin: ToolOrigin::Llm,
            quest_id: None,
            task_id: None,
            approved: true,
        }
    }

    /// 同一探针形状跑一遍，返回完成序。
    async fn run_probe(with_none_arbiter: bool) -> Vec<&'static str> {
        let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));
        let mut registry = ToolRegistry::new();
        registry
            .register(Arc::new(SpeedProvider {
                id: "p-slow",
                sleep_ms: 400,
                log: Arc::clone(&log),
            }))
            .expect("register p-slow");
        registry
            .register(Arc::new(SpeedProvider {
                id: "p-fast",
                sleep_ms: 0,
                log: Arc::clone(&log),
            }))
            .expect("register p-fast");

        let base = BoundedToolScheduler::new(4, 4, 64, 2);
        let scheduler = if with_none_arbiter {
            // None 注入：必须等价于从未调用 builder（ADR-333 D2 零行为变化）。
            Arc::new(base.with_arbiter(None))
        } else {
            Arc::new(base)
        };
        let cfg = ToolRuntimeConfig {
            ..ToolRuntimeConfig::default()
        };
        let rt = Arc::new(ToolRuntime::new(
            Arc::new(registry),
            Arc::new(seccore::execpolicy::ExecPolicy::with_default_action(
                seccore::execpolicy::PolicyAction::Allow,
            )),
            scheduler,
            cfg,
        ));

        let mut batch: Vec<ToolInvocation> = (0..4)
            .map(|i| invocation("p-slow.t", &format!("s{i}")))
            .collect();
        batch.extend((0..4).map(|i| invocation("p-fast.t", &format!("f{i}"))));

        let outcomes = rt.invoke_batch(batch, &CancellationToken::new()).await;
        assert_eq!(
            outcomes
                .iter()
                .filter(|o| matches!(o.status, ToolStatus::Overloaded))
                .count(),
            0,
            "并发受限只能延后，不得产生拒绝"
        );
        // 先落值再返回：guard 临时值作块尾表达式时生命周期被延至块尾（E0597）。
        let order = log.lock().unwrap().clone();
        order
    }

    let plain = run_probe(false).await;
    let injected_none = run_probe(true).await;

    assert_eq!(plain.len(), 8, "未注入侧 8 条全部完成");
    assert_eq!(injected_none.len(), 8, "None 注入侧 8 条全部完成");
    assert_eq!(
        plain, injected_none,
        "None 注入与未注入的完成序必须逐位一致（实测 {plain:?} vs {injected_none:?}）"
    );
    let first_slow = injected_none
        .iter()
        .position(|p| *p == "p-slow")
        .expect("慢 provider 必须完成");
    assert_eq!(
        first_slow, 4,
        "四条快调用必须先全部完成（首慢位 = 4），实测序 {injected_none:?}"
    );
}
