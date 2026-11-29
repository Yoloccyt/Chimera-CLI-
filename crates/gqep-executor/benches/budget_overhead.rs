//! BudgetArbiter 热路径开销基准（ADR-333 §5 步骤 6）
//!
//! # 为什么需要这个基准
//!
//! 仲裁面 `try_acquire` 声明为「全原子操作、零堆分配、零锁」——这是结构承诺，
//! 必须用基准固化成可回归的判据（性能可证伪原则，AGENTS.md §3.4.1-6）。
//! 本基准只量两个热路径：
//! - `try_acquire_release`：仲裁面裸 `try_acquire`/permit drop 循环（N=10⁴）；
//! - `sched_acquire_with_arbiter`：注入仲裁面的 scheduler `acquire`/release 循环。
//!
//! # 判据形态（参照 `benches/sched_plane.rs` 范式）
//!
//! 结构判据内嵌 bench（每次迭代内断言）+ `black_box` 防优化消除：
//! 裸循环的判据是「全程零饱和」（单线程逐一 acquire/drop，issued 恒 ≤ 1 ≤ total）；
//! scheduler 循环的判据是「仲裁在飞 ≤ total」（ADR-333 D4 fail-open 上界的反面
//! 确认——此处 lane 额度 == total，每轮 release 后重新竞争，issued 永不越界）。
//! 阈值目标（<5µs/许可）由 CI bench_check 定标，本文件只保证相对回归可见。
#![allow(clippy::unwrap_used, clippy::expect_used)] // bench code idiom; E-5 targets production code
#![forbid(unsafe_code)]

use std::num::NonZeroUsize;
use std::sync::Arc;

use criterion::{criterion_group, criterion_main, Criterion};
use gqep_executor::tool_plane::{BoundedToolScheduler, BudgetArbiter, BudgetLayer, ToolScheduler};

/// 仲裁总池：与 ADR-333 D1「默认 16 [目标,待 bench 定标]」同量级取 8，
/// 足以让单线程循环永不触发饱和（结构判据的前提）。
const ARBITER_TOTAL: usize = 8;
/// 裸循环迭代次数（10⁴）：单次 acquire+drop 为纳秒级原子操作，
/// 10⁴ 次把计时抬到毫秒级，远离 criterion 的测量噪声地板。
const ACQUIRE_RELEASE_ITERS: usize = 10_000;

/// 裸仲裁面：try_acquire / permit drop 交替，判据 = 全程零饱和（issued 恒 ≤ total）。
fn bench_try_acquire_release(c: &mut Criterion) {
    let arbiter = Arc::new(BudgetArbiter::new(
        NonZeroUsize::new(ARBITER_TOTAL).expect("ARBITER_TOTAL > 0"),
    ));
    let mut group = c.benchmark_group("budget_overhead");
    group.sample_size(20);

    group.bench_function("try_acquire_release", |b| {
        b.iter(|| {
            for _ in 0..ACQUIRE_RELEASE_ITERS {
                // 单线程循环内 permit 立即 drop：issued 在 0/1 间摆动，
                // 饱和（None）在此形态下结构不可达——若发生即仲裁计数漂移，红。
                let permit = arbiter
                    .try_acquire(BudgetLayer::ToolPlane)
                    .expect("单线程逐一归还的循环内仲裁面不得饱和");
                criterion::black_box(&permit);
                drop(permit);
            }
            let snap = arbiter.snapshot();
            assert!(
                snap.issued <= ARBITER_TOTAL,
                "在飞 {} 越界 total={ARBITER_TOTAL}",
                snap.issued
            );
            assert_eq!(snap.issued, 0, "循环末尾全部归还，在飞必须归零");
            criterion::black_box(snap);
        })
    });

    group.finish();
}

/// 装配态：注入仲裁面的 scheduler acquire/release，判据 = 仲裁在飞 ≤ total。
///
/// lane/provider 额度 == ARBITER_TOTAL：每轮 acquire 后立即 release，
/// 仲裁预算与车道同时复原——issued 采样恒在界内即证明 consult 不泄漏许可。
fn bench_sched_acquire_with_arbiter(c: &mut Criterion) {
    use gqep_executor::tool_plane::{ToolDescriptor, ToolInvocation, ToolOrigin, ToolPriority};
    use nexus_contracts::tool_plan::SideEffectDecl;
    use tokio_util::sync::CancellationToken;

    let rt = tokio::runtime::Runtime::new().expect("创建 tokio runtime 失败");
    let arbiter = Arc::new(BudgetArbiter::new(
        NonZeroUsize::new(ARBITER_TOTAL).expect("ARBITER_TOTAL > 0"),
    ));
    let scheduler = BoundedToolScheduler::new(ARBITER_TOTAL, ARBITER_TOTAL, 64, ARBITER_TOTAL)
        .with_arbiter(Some(Arc::clone(&arbiter)));

    let invocation = ToolInvocation {
        call_id: "bench.arb".to_string(),
        tool: "bench.probe".to_string(),
        args_json: "{}".to_string(),
        timeout_ms: None,
        priority: ToolPriority::Normal,
        origin: ToolOrigin::Cli,
        quest_id: None,
        task_id: None,
        approved: true,
    };
    let descriptor = ToolDescriptor {
        name: "bench.probe".to_string(),
        provider: "bench".to_string(),
        description: "arbiter overhead probe".to_string(),
        side_effect: SideEffectDecl::ReadOnly,
        timeout_ms: 5_000,
        max_concurrency: ARBITER_TOTAL,

        max_rps: 0,
        max_burst: 0,
        tool_class: nexus_contracts::spec::tool_access::ToolClass::Io,
        access: nexus_contracts::spec::tool_access::AccessSet::unknown(),
        input_schema: None,
    };
    let cancel = CancellationToken::new();

    let mut group = c.benchmark_group("budget_overhead");
    group.sample_size(20);

    group.bench_function("sched_acquire_with_arbiter", |b| {
        b.to_async(&rt).iter(|| async {
            for _ in 0..ACQUIRE_RELEASE_ITERS {
                let permit = scheduler
                    .acquire(&invocation, &descriptor, &cancel)
                    .await
                    .expect("lane/provider/仲裁宽同额度的串行循环不得拒绝");
                criterion::black_box(&permit);
                drop(permit); // RAII 三连归还：lane + provider + 仲裁预算
            }
            let snap = arbiter.snapshot();
            assert!(
                snap.issued <= ARBITER_TOTAL,
                "仲裁在飞 {} 越界 total={ARBITER_TOTAL}",
                snap.issued
            );
            criterion::black_box(snap);
        })
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_try_acquire_release,
    bench_sched_acquire_with_arbiter
);
criterion_main!(benches);
