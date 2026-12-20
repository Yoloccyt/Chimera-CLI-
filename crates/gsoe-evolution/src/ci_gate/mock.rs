use nexus_contracts::HarnessSpec;
use std::future::Future;
use std::pin::Pin;

use super::gate::{CiCoverage, CiFailure, CiFailureKind, CiGate, CiGateError, CiGateResult};
use super::materialize::CandidateBinding;

// ============================================================
// MockCiGate — 测试用桩,可配置返回结果
// ============================================================

/// 测试用 CI 执行门桩 — 可配置返回固定的 `CiGateResult` 或 `CiGateError`
///
/// # 设计意图
///
/// 提供确定性的 CI 执行结果,避免测试依赖 cargo 子进程:
/// - `with_passing_result()`: 永远返回 passed=true
/// - `with_failing_result(failures)`: 返回固定 failures 列表
/// - `with_error(error)`: 永远返回 Err(模拟 cargo 不可达)
///
/// # 使用场景
///
/// - 单元测试:验证通道 B 编排逻辑(不依赖 cargo)
/// - E2E 测试:模拟连续回归场景(显著性检测)
/// - 基准测试:criterion bench 需要确定性输入
///
/// # 不变量
///
/// - `result` 与 `error` 互斥(构造时二选一)
/// - `regression_streak` 由调用方在外部累积(本桩不维护状态)
pub struct MockCiGate {
    /// 固定返回的 Ok 结果(None 表示应返回 Err)
    result: Option<CiGateResult>,
    /// 固定返回的 Err 错误(None 表示应返回 Ok)
    error: Option<CiGateError>,
}

impl MockCiGate {
    /// 创建永远通过的 CI 执行门(streak=0)
    pub fn with_passing_result() -> Self {
        Self {
            result: Some(CiGateResult::passed().with_coverage(CiCoverage::CandidateRelated)),
            error: None,
        }
    }

    /// 创建永远失败的 CI 执行门(指定 failures,streak=0)
    pub fn with_failing_result(failures: Vec<CiFailure>) -> Self {
        Self {
            result: Some(CiGateResult {
                passed: false,
                failures,
                regression_streak: 0,
                coverage: CiCoverage::CandidateRelated,
                candidate_binding: None,
            }),
            error: None,
        }
    }

    /// 创建永远失败的 CI 执行门(指定 regression_streak,用于显著性检测测试)
    ///
    /// WHY 单独构造器:显著性检测需要 mock streak 值,而真实 CI 执行门
    /// 的 streak 由调用方累积。本构造器允许测试直接注入 streak。
    pub fn with_regression_streak(streak: u32) -> Self {
        Self {
            result: Some(CiGateResult {
                passed: false,
                failures: vec![CiFailure::new(
                    CiFailureKind::BenchRegression,
                    format!("mock regression streak = {streak}"),
                )],
                regression_streak: streak,
                coverage: CiCoverage::CandidateRelated,
                candidate_binding: None,
            }),
            error: None,
        }
    }

    /// 创建永远返回错误的 CI 执行门(模拟 cargo 不可达)
    pub fn with_error(error: CiGateError) -> Self {
        Self {
            result: None,
            error: Some(error),
        }
    }
}

impl CiGate for MockCiGate {
    fn execute<'a>(
        &'a self,
        _candidate_spec: &'a HarnessSpec,
        _binding: &'a CandidateBinding,
    ) -> Pin<Box<dyn Future<Output = Result<CiGateResult, CiGateError>> + Send + 'a>> {
        Box::pin(async move {
            if let Some(err) = &self.error {
                // 复用错误:clone 后返回(避免移动 self.error)
                let err = match err {
                    CiGateError::SubprocessUnavailable { reason } => {
                        CiGateError::SubprocessUnavailable {
                            reason: reason.clone(),
                        }
                    }
                    CiGateError::SubprocessTimeout { timeout_secs } => {
                        CiGateError::SubprocessTimeout {
                            timeout_secs: *timeout_secs,
                        }
                    }
                    CiGateError::InvalidCandidate { reason } => CiGateError::InvalidCandidate {
                        reason: reason.clone(),
                    },
                    CiGateError::CandidateBindingMismatch { reason } => {
                        CiGateError::CandidateBindingMismatch {
                            reason: reason.clone(),
                        }
                    }
                    CiGateError::InvariantCheckFailed { reason } => {
                        CiGateError::InvariantCheckFailed {
                            reason: reason.clone(),
                        }
                    }
                    CiGateError::OutputLimitExceeded { stream, limit } => {
                        CiGateError::OutputLimitExceeded {
                            stream,
                            limit: *limit,
                        }
                    }
                };
                return Err(err);
            }
            // 复制 result(Clone 已派生)返回
            Ok(self.result.clone().unwrap_or_else(CiGateResult::passed))
        })
    }
}

// ============================================================
// 单元测试(P5.2.1)
// ============================================================

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::ci_gate::materialize::test_support::{bind_materialized, make_test_spec};

    // ============================================================
    // MockCiGate 测试
    // ============================================================

    #[tokio::test]
    async fn test_mock_ci_gate_passing_result() {
        let gate = MockCiGate::with_passing_result();
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        let result = gate
            .execute(&spec, &binding)
            .await
            .expect("MockCiGate 应返回 Ok");
        assert!(result.passed);
        assert!(result.failures.is_empty());
    }

    #[tokio::test]
    async fn test_mock_ci_gate_failing_result() {
        let failures = vec![CiFailure::new(CiFailureKind::TestFailed, "mock failure")];
        let gate = MockCiGate::with_failing_result(failures);
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        let result = gate
            .execute(&spec, &binding)
            .await
            .expect("MockCiGate 应返回 Ok");
        assert!(!result.passed);
        assert_eq!(result.failures.len(), 1);
        assert_eq!(result.failures[0].kind, CiFailureKind::TestFailed);
    }

    #[tokio::test]
    async fn test_mock_ci_gate_with_regression_streak() {
        let gate = MockCiGate::with_regression_streak(3);
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        let result = gate.execute(&spec, &binding).await.unwrap();
        assert!(!result.passed);
        assert_eq!(result.regression_streak, 3);
        assert!(result.has_bench_regression());
    }

    #[tokio::test]
    async fn test_mock_ci_gate_with_error() {
        let gate = MockCiGate::with_error(CiGateError::SubprocessUnavailable {
            reason: "cargo missing".into(),
        });
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        let result = gate.execute(&spec, &binding).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            CiGateError::SubprocessUnavailable { reason } => {
                assert!(reason.contains("cargo missing"));
            }
            other => panic!("期望 SubprocessUnavailable, 收到: {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_mock_ci_gate_with_timeout_error() {
        let gate = MockCiGate::with_error(CiGateError::SubprocessTimeout { timeout_secs: 60 });
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        let result = gate.execute(&spec, &binding).await;
        assert!(result.is_err());
        match result.unwrap_err() {
            CiGateError::SubprocessTimeout { timeout_secs } => {
                assert_eq!(timeout_secs, 60);
            }
            other => panic!("期望 SubprocessTimeout, 收到: {other:?}"),
        }
    }

    /// 验证 MockCiGate 可被作为 `Arc<dyn CiGate>` 共享(与 JudgeClient 模式一致)
    #[tokio::test]
    async fn test_mock_ci_gate_can_be_shared_as_arc_dyn() {
        use std::sync::Arc;
        let gate: Arc<dyn CiGate> = Arc::new(MockCiGate::with_passing_result());
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        // 克隆 Arc 后仍可调用
        let gate_clone = Arc::clone(&gate);
        let result = gate_clone.execute(&spec, &binding).await.unwrap();
        assert!(result.passed);
    }
}
