//! 形式化验证器 CI 门禁聚合性能基准 — R2 解冻阶段③ 前置 2
//! 以及 P1-2 M0-Critic 守卫性能基准
//!
//! 对应架构层: L5 gsoe-evolution
//! 对应 ADR: ADR-052 待办 2 / ADR-049 决策 6(性能可证伪)
//!
//! # SLO 目标
//!
//! CI 门禁在每次进化提交时调用,聚合 7~N 个验证结果必须低开销:
//! - `evaluate`:聚合 7 属性 SLO < 10µs(CI 路径,非热路径但需快速反馈)
//! - `run_m0_guard`:M0-Critic 守卫 P1-2 SLO < 1µs(纯计算,无 I/O)
//!
//! # 运行
//! ```powershell
//! cargo bench -p gsoe-evolution --bench formal_gate_eval
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used)] // test/bench/example code idiom; E-5 targets production code
use criterion::{black_box, criterion_group, criterion_main, Criterion};
use gsoe_evolution::aegis::{AegisCritic, AegisCriticConfig};
use gsoe_evolution::formal_gate::FormalVerifierGate;
use nexus_contracts::formal_props::{
    CandidateDigest, EvidenceBinding, FormalEvidence, FormalPropertyId, ProposalId, SignalCounts,
    VerificationResult,
};
use nexus_contracts::{HarnessMeta, HarnessSpec, RetryPolicy};

/// 构造七属性 Satisfied 结果。
fn satisfied_results() -> FormalEvidence {
    let binding = EvidenceBinding::new(
        ProposalId::new("bench-proposal"),
        CandidateDigest::new([0; 32]),
        0,
        SignalCounts::default(),
    );
    FormalEvidence::from_results(
        binding,
        FormalPropertyId::ALL.into_iter().map(|property| {
            (
                property,
                VerificationResult::Satisfied {
                    samples_tested: 100,
                },
            )
        }),
    )
}

/// 门禁聚合开销(Strict 合法七属性输入)。
fn bench_evaluate(c: &mut Criterion) {
    let gate = FormalVerifierGate::new();
    let results = satisfied_results();
    c.bench_function("formal_gate/evaluate/7", |b| {
        b.iter(|| black_box(gate.evaluate(black_box(&results))));
    });
}

/// M0-Critic 守卫开销: 单次 run_m0_guard 调用（含分数派生 + 三项验证）
///
/// SLO: < 1µs（纯计算，无 I/O）
fn bench_m0_critic_guard(c: &mut Criterion) {
    let critic = AegisCritic::with_config(AegisCriticConfig::m0(true, 2.0));

    let base = HarnessSpec {
        meta: HarnessMeta {
            name: "bench-m0-guard".into(),
            version: 1,
            immutable: false,
            parent: None,
            task_type: None,
        },
        contracts: vec![],
        hops: vec![],
        retry: RetryPolicy::default(), // max_attempts=5
        auxiliary: None,
    };
    let mut candidate = base.clone();
    candidate.meta.version = 2;
    candidate.meta.parent = Some(1);
    candidate.retry.max_attempts = 3; // 改进: 5→3, 分数提升

    let mut group = c.benchmark_group("m0_critic_guard");
    group.bench_function("run_m0_guard_improving", |b| {
        b.iter(|| {
            let result = critic.run_m0_guard(black_box(&candidate), black_box(&base));
            let _ = black_box(result);
        });
    });
    group.finish();
}

criterion_group!(benches, bench_evaluate, bench_m0_critic_guard);
criterion_main!(benches);
