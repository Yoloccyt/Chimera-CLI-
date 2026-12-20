//! L5 进化算子路由选择基准 — 聚合表 O(K) 与全历史扫描 O(N) 对照。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use criterion::{criterion_group, criterion_main, Criterion};
use gsoe_evolution::operators::router::{EvolutionOperatorRouter, OperatorSelectionRecord};
use gsoe_evolution::OperatorContext;
use nexus_contracts::experience_card::{AtomicOperator, ExecutionStatus};
use nexus_contracts::OperatorSelectionStrategy;

fn router_with_history(n: usize) -> EvolutionOperatorRouter {
    let mut router = EvolutionOperatorRouter::new(OperatorSelectionStrategy::Greedy);
    for i in 0..n {
        let op = if i % 2 == 0 {
            AtomicOperator::Draft
        } else {
            AtomicOperator::Improve
        };
        let score = 0.4 + (i % 6) as f32 / 10.0;
        router.record_result("bench-task", op, score, ExecutionStatus::Success);
    }
    router
}

fn bench_context() -> OperatorContext {
    OperatorContext {
        task_id: "bench".to_string(),
        task_type: "bench".to_string(),
        parent_card: None,
        error_signature: None,
        requirements: "bench".to_string(),
        code: None,
        card_query: None,
    }
}

fn full_scan_greedy(history: &[OperatorSelectionRecord], task: &str) -> AtomicOperator {
    let ops = [AtomicOperator::Draft, AtomicOperator::Crossover];
    let mut best = ops[0];
    let mut best_score = -1.0f32;
    for op in ops {
        let scores: Vec<f32> = history
            .iter()
            .filter(|r| {
                r.task_type == task
                    && r.selected_operator == op
                    && r.execution_status == ExecutionStatus::Success
            })
            .map(|r| r.result_score)
            .collect();
        let score = if scores.is_empty() {
            0.0
        } else {
            scores.iter().sum::<f32>() / scores.len() as f32
        };
        if score > best_score {
            best_score = score;
            best = op;
        }
    }
    best
}

fn bench_operator_select(c: &mut Criterion) {
    let ctx = bench_context();
    let mut group = c.benchmark_group("operator_select");
    for &n in &[256usize, 4096] {
        let mut router = router_with_history(n);
        group.bench_function(format!("aggregate/n={n}"), |b| {
            b.iter(|| {
                let selected = router.select_operator("bench-task", &ctx);
                std::hint::black_box(selected);
            });
        });

        let history = router_with_history(n).export_history();
        group.bench_function(format!("full_scan/n={n}"), |b| {
            b.iter(|| std::hint::black_box(full_scan_greedy(&history, "bench-task")));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_operator_select);
criterion_main!(benches);
