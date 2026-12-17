//! 变体适应度批量评估并行化（P2-T13，v4.0 注入表 W13-14，Shadow 限定）
//!
//! 对应架构层: **L5 Knowledge**（gsoe-evolution）
//! 对应任务: **P2-T13**（滚动注入续期）
//!
//! # R2 约束（Shadow 限定）
//! gsoe 变体评估 rayon 化在 **Shadow 通道**内（v4.0 注入表 W13-14：
//! "gsoe 变体评估 rayon（Shadow 限定，R2 约束）"）——并行化只加速
//! 评估计算，不改变任何策略写入路径（转正仍须议会审批 ADR-142）。
//!
//! # 模块面状态：GATED（零生产消费者；ADR-359 D-3）
//!
//! WHY 标 GATED 而非 LIVE：本模块的 `score_batch` / `select_elite` **没有任何
//! 外部消费者**——全仓 grep 的命中只有本模块自身的单元测试与 `mlc-engine` 的
//! 一处文档引用（非代码引用）。生产进化链路的适应度评估走的是
//! `policy/fitness.rs` 的 `evaluate_population`，与本模块无关。
//!
//! # 两套「适应度」互不可比（ADR-359 D-3）
//!
//! 本模块的样本级评分 = `0.6·success_rate + 0.4·confidence`（输入是变体快照的
//! 成功率与置信度），而生产口径 `policy/fitness.rs` 的评分 = `(reward + 1) / 2`
//! （输入是单条 rollout 的奖励）。二者**无任何换算关系**——同名的「适应度」在
//! 两个模块里指两个不同的量，跨模块比较必然出错。本模块仅供影子并行评估使用。
//!
//! # 设计
//! 复用 Phase 1 ComputeBridge（nexus-core::compute）：批量适应度评分经
//! `bridge().route(GsoeEvaluate, n)` 三态判定 → `spawn_compute_batch` 并行；
//! 结果与串行逐元素一致（确定性断言，Ω₂）；保留串行回退
//! （env CHIMERA_NO_PARALLEL_GSOE，OnceLock 启动期一次读取）。

use nexus_compute::bridge;

/// 适应度评分输入（变体快照——纯数据，无 IO）
#[derive(Debug, Clone, PartialEq)]
pub struct FitnessSample {
    /// 变体 ID
    pub variant_id: String,
    /// 成功率（0-1）
    pub success_rate: f32,
    /// 置信度（0-1）
    pub confidence: f32,
}

impl FitnessSample {
    /// 新建样本
    #[must_use]
    pub fn new(variant_id: impl Into<String>, success_rate: f32, confidence: f32) -> Self {
        Self {
            variant_id: variant_id.into(),
            success_rate,
            confidence,
        }
    }
}

/// 环境开关（启动期一次读取，不在热路径——禁 feature 标志）
fn parallel_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("CHIMERA_NO_PARALLEL_GSOE").is_err())
}

/// 合并并行结果与串行基准 —— 失败回退到同式串行值，绝不折算成 0 分
///
/// WHY 不取 `unwrap_or(0.0)`（审计 S-3）：适应度 0 与"真的最差"在数值上不可区分，
/// 一次池内 panic 就会把候选变体误判为最差并参与精英选择；而本处的串行表达式
/// 是同一算式的无副作用版本，回退后仍保证“并行与串行逐元素一致”的既有契约。
///
/// 长度与输入一一对应（调用方按下标索引，不得丢项）。
#[must_use]
fn merge_with_serial(
    results: Vec<Result<f32, nexus_compute::ComputeError>>,
    samples: &[FitnessSample],
) -> Vec<f32> {
    results
        .into_iter()
        .zip(samples)
        .map(|(result, sample)| {
            result.unwrap_or_else(|err| {
                // 只为失败项计算回退值，避免并行前再串行评分整个批次。
                let fallback = score(sample);
                tracing::warn!(
                    variant_id = %sample.variant_id,
                    error = %err,
                    fallback,
                    "并行适应度评分失败，回退串行同式值（不计 0 分）"
                );
                fallback
            })
        })
        .collect()
}

fn score(sample: &FitnessSample) -> f32 {
    0.6 * sample.success_rate + 0.4 * sample.confidence
}

/// 批量适应度评分 — 串/并行双路径，结果逐元素一致
///
/// 综合分 = 0.6·成功率 + 0.4·置信度（纯计算，无 IO/await——rayon 契约）。
#[must_use]
pub fn score_batch(samples: &[FitnessSample]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    if !parallel_enabled() {
        return samples.iter().map(score).collect();
    }
    // ComputeBridge 路由（GsoeEvaluate 阈值 500，Phase 1 已登记）→ 并行
    let kind = nexus_compute::TaskKind::GsoeEvaluate;
    match bridge().route(kind, samples.len()) {
        nexus_compute::DispatchPlan::Rayon => {
            // spawn_compute_batch 接受闭包迭代器（每 item 一闭包）
            // WHY cloned：闭包需 'static（rayon 池跨线程），样本为小值复制捕获
            let closures = samples.iter().cloned().map(|s| move || score(&s));
            let results = bridge().spawn_compute_batch(kind, closures);
            // 与串行逐元素一致（确定性；并行仅加速，不改语义）；
            // 失败项回退串行同式值而不是 0.0（见 [`merge_with_serial`]）
            merge_with_serial(results, samples)
        }
        _ => samples.iter().map(score).collect(),
    }
}

/// 精英选择（top-k 变体）— 批量评分后 O(n) 部分选择
///
/// WHY 复用 score_batch：先并行打分，再 `select_nth_unstable` 取前 k
/// （红线：Top-K 禁 sort_by 全排序）。
#[must_use]
pub fn select_elite(samples: &[FitnessSample], k: usize) -> Vec<FitnessSample> {
    if samples.is_empty() || k == 0 {
        return Vec::new();
    }
    let scores = score_batch(samples);
    let mut idx: Vec<usize> = (0..samples.len()).collect();
    let k = k.min(samples.len());
    idx.select_nth_unstable_by(k - 1, |&a, &b| {
        scores[b]
            .partial_cmp(&scores[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    idx.truncate(k);
    idx.sort_by(|&a, &b| {
        scores[b]
            .partial_cmp(&scores[a])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.cmp(&b))
    });
    idx.into_iter().map(|i| samples[i].clone()).collect()
}

// ============================================================
// 单元测试
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn samples(n: usize) -> Vec<FitnessSample> {
        (0..n)
            .map(|i| FitnessSample::new(format!("v{i}"), (i % 10) as f32 / 10.0, 0.5))
            .collect()
    }

    #[test]
    fn score_formula() {
        let s = FitnessSample::new("v1", 0.8, 0.2);
        // 0.6*0.8 + 0.4*0.2 = 0.56
        let scores = score_batch(&[s]);
        assert!((scores[0] - 0.56).abs() < 1e-6);
    }

    #[test]
    fn parallel_matches_serial_deterministic() {
        // 强制并行（阈值下走 Inline 也断言一致——双路径一致性）
        let samples = samples(1000);
        let scores = score_batch(&samples);
        for (i, s) in samples.iter().enumerate() {
            let expected = 0.6 * s.success_rate + 0.4 * s.confidence;
            assert!(
                (scores[i] - expected).abs() < 1e-6,
                "并行必须与串行逐元素一致"
            );
        }
    }

    /// A2/审计 S-3：并行失败必须回退串行同式值，不得折算成 0 分
    #[test]
    fn merge_falls_back_to_serial_not_zero() {
        use nexus_compute::ComputeError;

        let s = samples(3);
        let serial: Vec<f32> = s
            .iter()
            .map(|x| 0.6 * x.success_rate + 0.4 * x.confidence)
            .collect();
        let results = vec![
            Ok(0.9),
            Err(ComputeError::Panicked),
            Err(ComputeError::Saturated),
        ];
        let merged = merge_with_serial(results, &s);

        assert_eq!(merged.len(), 3, "长度必须与输入对齐（调用方按下标索引）");
        assert!((merged[0] - 0.9).abs() < 1e-6, "成功项保留并行值");
        assert!(
            (merged[1] - serial[1]).abs() < 1e-6 && (merged[2] - serial[2]).abs() < 1e-6,
            "失败项回退串行同式值,不得为 0.0"
        );
        // 串行值本身非零 —— 证明回退不会退化为"最差候选"
        assert!(merged[1] > 0.0 && merged[2] > 0.0);
    }

    #[test]
    fn select_elite_top_k() {
        let samples = samples(20);
        let elite = select_elite(&samples, 5);
        assert_eq!(elite.len(), 5);
        // 精英按综合分降序
        let scores: Vec<f32> = elite
            .iter()
            .map(|s| 0.6 * s.success_rate + 0.4 * s.confidence)
            .collect();
        for w in scores.windows(2) {
            assert!(w[0] >= w[1], "精英必须按分数降序");
        }
    }

    #[test]
    fn empty_and_zero_k() {
        assert!(score_batch(&[]).is_empty());
        assert!(select_elite(&[], 3).is_empty());
        let samples = samples(5);
        assert!(select_elite(&samples, 0).is_empty());
    }

    #[test]
    fn deterministic_same_input() {
        let samples = samples(50);
        assert_eq!(
            score_batch(&samples),
            score_batch(&samples),
            "同输入必须同输出(Ω₂)"
        );
        assert_eq!(select_elite(&samples, 7), select_elite(&samples, 7));
    }
}
