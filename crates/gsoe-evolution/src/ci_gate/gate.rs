use nexus_contracts::HarnessSpec;
use std::future::Future;
use std::pin::Pin;
use thiserror::Error;

use super::cargo::{bounded_stderr, run_cargo_subprocess};
use super::inv9::{candidate_delegation_edges, check_inv9_delegation_acyclic};
use super::materialize::CandidateBinding;

// ============================================================
// CiFailure — CI 执行失败的细分类型
// ============================================================

/// CI 执行失败的细分类型 — 用于诊断与告警图表分类
///
/// WHY enum 而非 String:编译期穷尽性 + 易于聚合统计(如 inv9_violations 计数)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CiFailureKind {
    /// cargo test 失败(单元/集成测试未通过)
    TestFailed,
    /// cargo clippy 失败(lint 警告未消除)
    LintFailed,
    /// INV-7 上下文预算界违反
    Inv7Violated,
    /// INV-8 归档单调性违反
    Inv8Violated,
    /// INV-9 委托图有环
    Inv9Violated,
    /// criterion 基准回归
    BenchRegression,
    /// 形式化属性被违反（R2 解冻前置 2:FormalVerifierGate 聚合 7 验证器裁决）
    ///
    /// WHY 独立变体:形式化属性违规(如衰减一致性/不变量传递闭包被违反)与
    /// test/lint/INV 是不同性质的 CI 失败——它是 R2 解冻的形式化质量门,
    /// 违反表示进化/学习行为不满足形式化安全保证,须阻断合并。
    FormalPropertyViolated,
}

impl CiFailureKind {
    /// 返回人类可读的标识字符串
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TestFailed => "test_failed",
            Self::LintFailed => "lint_failed",
            Self::Inv7Violated => "inv7_violated",
            Self::Inv8Violated => "inv8_violated",
            Self::Inv9Violated => "inv9_violated",
            Self::BenchRegression => "bench_regression",
            Self::FormalPropertyViolated => "formal_property_violated",
        }
    }
}

impl std::fmt::Display for CiFailureKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// CI 执行失败的单条记录 — 携带失败类型与诊断信息
#[derive(Debug, Clone, PartialEq)]
pub struct CiFailure {
    /// 失败类型(用于聚合统计)
    pub kind: CiFailureKind,
    /// 人类可读的失败描述(用于审计日志)
    pub message: String,
}

impl CiFailure {
    /// 创建新的失败记录
    pub fn new(kind: CiFailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

// ============================================================
// CiGateResult — CI 执行结果
// ============================================================

/// CI 执行结果 — 携带通过/失败状态 + 失败详情 + 回归次数
///
/// # 字段语义
///
/// | 字段 | 类型 | 含义 |
/// |------|------|------|
/// | `passed` | bool | CI 总体是否通过(test + clippy + INV-7/8/9) |
/// | `failures` | Vec<CiFailure> | 失败详情(空 Vec 表示无失败) |
/// | `regression_streak` | u32 | 当前连续回归次数(供显著性检测使用) |
/// | `coverage` | CiCoverage | 本次结果与候选的因果关系等级(ADR-359 D-1) |
///
/// WHY `regression_streak` 在此处携带:CI 执行门是回归信号的源头,
/// 显著性检测器从 CiGateResult 中读取 streak 值,避免单独维护状态。
#[derive(Debug, Clone, PartialEq)]
pub struct CiGateResult {
    /// CI 总体是否通过
    pub passed: bool,
    /// 失败详情列表(空表示无失败)
    pub failures: Vec<CiFailure>,
    /// 当前连续回归次数(由调用方在多次 CI 执行间累积)
    pub regression_streak: u32,
    /// 本次结果与候选的**因果关系等级**(ADR-359 D-1)。
    ///
    /// WHY 必须显式:候选 spec 只被物化到隔离目录、从未进入 cargo 的被测面,
    /// 若证据面不声明覆盖范围,就会把「工作树是绿的」表述成「候选通过了 CI」。
    pub coverage: CiCoverage,
    /// 仅生产 CiGate 可写入的候选绑定，防止调用方伪造通过证据。
    pub(super) candidate_binding: Option<CandidateBinding>,
}

/// CI 结果与候选的**因果关系等级**(ADR-359 D-1)。
///
/// # WHY 需要这一维度
/// 候选 spec 的规范 TOML 只被物化到隔离临时目录,而 cargo 子进程的 cwd 是
/// **绑定修订上的工作树** ⇒ cargo 的 test/clippy 结果与候选 spec 无因果关系。
/// 若证据面不声明覆盖范围,「工作树是绿的」就会被表述成「候选通过了 CI」,
/// 证据链形式完整、语义为空。本枚举把「这次结果到底查了候选没有」变成可判定的
/// 机器事实,证据面据此 fail-closed。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CiCoverage {
    /// 结果与候选**无因果关系**:既未让候选进入被测面,也没有检查候选自身的任何属性。
    /// ⇒ **不得**作为候选提升证据(ADR-359 D-1 fail-closed)。
    CandidateUnrelated,
    /// 结果与候选**有因果关系**:候选自身的属性被实际检查(委托图无环),
    /// 且绑定修订上的工作树为绿。⇒ 可作为候选提升证据。
    CandidateRelated,
}

impl CiGateResult {
    /// 创建"通过"结果(无失败,streak=0)
    ///
    /// WHY 覆盖范围默认 `CandidateUnrelated`:手工构造的结果**什么都没验证**,
    /// 与「候选无关」是事实描述,不是保守猜测。
    pub fn passed() -> Self {
        Self {
            passed: true,
            failures: Vec::new(),
            regression_streak: 0,
            coverage: CiCoverage::CandidateUnrelated,
            candidate_binding: None,
        }
    }

    /// 声明本次结果与候选的因果关系等级(ADR-359 D-1)。
    ///
    /// WHY 需要显式声明:覆盖范围是**证据的一部分**——`CandidateUnrelated` 的结果
    /// 不得签发候选提升证据。只有确实检查了候选自身的门才能声明
    /// `CandidateRelated`。
    pub fn with_coverage(mut self, coverage: CiCoverage) -> Self {
        self.coverage = coverage;
        self
    }

    /// 创建"失败"结果(单条失败,streak 由调用方指定)
    pub fn failed(failure: CiFailure, regression_streak: u32) -> Self {
        Self {
            passed: false,
            failures: vec![failure],
            regression_streak,
            coverage: CiCoverage::CandidateUnrelated,
            candidate_binding: None,
        }
    }

    /// 创建"失败"结果(多条失败,streak 由调用方指定)
    pub fn failed_with(failures: Vec<CiFailure>, regression_streak: u32) -> Self {
        Self {
            passed: failures.is_empty(),
            failures,
            regression_streak,
            coverage: CiCoverage::CandidateUnrelated,
            candidate_binding: None,
        }
    }

    /// 是否有 INV-9 违反
    pub fn has_inv9_violation(&self) -> bool {
        self.failures
            .iter()
            .any(|f| f.kind == CiFailureKind::Inv9Violated)
    }

    /// 是否有 bench 回归
    pub fn has_bench_regression(&self) -> bool {
        self.failures
            .iter()
            .any(|f| f.kind == CiFailureKind::BenchRegression)
    }
}

// ============================================================
// CiGateError — CI 执行本身的错误(非 CI 失败)
// ============================================================

/// CI 执行门错误 — CI 执行本身失败(如 cargo 不可达),非 CI 检查失败
///
/// WHY 与 `GsoeError` 分离:CI 执行是 IO 密集型操作,错误类型独立便于
/// 调用方区分"CI 检查未通过"(CiGateResult.passed=false)与"CI 执行本身失败"
/// (Err(CiGateError))。前者是正常否决路径,后者是系统故障。
#[derive(Debug, Error)]
pub enum CiGateError {
    /// cargo 子进程不可达(如 cargo 未安装 / 路径错误)
    #[error("cargo 子进程不可达: {reason}")]
    SubprocessUnavailable {
        /// 失败原因
        reason: String,
    },

    /// cargo 子进程超时
    #[error("cargo 子进程超时: {timeout_secs}s")]
    SubprocessTimeout {
        /// 超时时间(秒)
        timeout_secs: u64,
    },

    /// 候选 spec 或委托图结构非法。
    #[error("候选 spec 非法: {reason}")]
    InvalidCandidate {
        /// 失败原因。
        reason: String,
    },

    /// 候选摘要或物化工作树与绑定不一致。
    #[error("候选绑定不匹配: {reason}")]
    CandidateBindingMismatch {
        /// 不匹配的维度。
        reason: String,
    },

    /// 子进程单个输出流超过固定内存预算，已终止并回收。
    #[error("子进程 {stream} 输出超过 {limit} 字节上限")]
    OutputLimitExceeded {
        /// 超限输出流。
        stream: &'static str,
        /// 单流字节上限。
        limit: usize,
    },

    /// 内部不变量检查异常(如 INV-9 检查 panic)
    #[error("不变量检查异常: {reason}")]
    InvariantCheckFailed {
        /// 失败原因
        reason: String,
    },
}

// ============================================================
// CiGate trait — 通道 B 否决门的统一抽象
// ============================================================

/// CI 执行门 trait — 通道 B 否决门的统一抽象(ADR-044 决策 5)
///
/// # 实现契约
///
/// - 必须 `Send + Sync`(可在 async 任务间共享)
/// - `execute` 方法返回 `Pin<Box<dyn Future>>`,调用方 `.await` 获取结果
/// - 实现不应 panic(可能导致通道 B 不可用)
///
/// # 设计决策(WHY)
///
/// ## boxed Future 而非 async fn in trait
///
/// - 项目虽已引入 `async-trait`(four_operators 使用),但本 trait 沿用
///   `Pin<Box<dyn Future>>` 模式:与 dyn Trait 兼容性等价,且无需为
///   单一 trait 引入宏展开开销
/// - 与仓内其他 dyn-Future trait(如 omega-learner 注入接缝)模式一致
///
/// ## trait 不提供默认实现
///
/// 强制实现者显式提供 CI 执行逻辑,避免忘记实现导致空 CI 检查(防御性编程)。
///
/// # 调用方约束
///
/// - 调用方应在 async 上下文中 `.await` 返回的 Future
/// - 同一 CiGate 实例可被并发调用(实现需保证 Send + Sync)
/// - 调用方负责累积 `regression_streak`(多次 CI 执行间)
pub trait CiGate: Send + Sync {
    /// 执行 CI 检查并返回通过/失败 + 量化指标
    ///
    /// # 参数
    /// - `candidate_spec`: 候选 spec(v_i,被提议的新版本)
    /// - `binding`: 候选 TOML 与接受检查的工作树内容绑定
    ///
    /// # 返回
    /// - `Ok(CiGateResult)`: CI 执行成功(无论通过/失败),携带量化指标
    /// - `Err(CiGateError)`: CI 执行本身失败(如 cargo 不可达)
    fn execute<'a>(
        &'a self,
        candidate_spec: &'a HarnessSpec,
        binding: &'a CandidateBinding,
    ) -> Pin<Box<dyn Future<Output = Result<CiGateResult, CiGateError>> + Send + 'a>>;
}

// ============================================================
// CargoCiGate — 生产路径实现
// ============================================================

/// 生产路径 CI 执行门 — 封装 cargo test + clippy + INV-9 检查
///
/// # 设计
///
/// - **候选委托图**: 每次 execute 从 candidate auxiliary 显式解析
/// - **`enable_subprocess` 开关**: 测试环境可关闭 cargo 子进程执行,仅做 INV-9；
///   禁用时不产生候选提升证据
/// - **async execute**: 内部使用 `tokio::process::Command` 异步执行 cargo
///
/// # 生产路径流程
///
/// 1. 从候选显式解析委托图并调用 `check_inv9_delegation_acyclic`
/// 2. 若 `enable_subprocess=true`,执行 `cargo test --workspace`(异步子进程)
/// 3. 若 `enable_subprocess=true`,执行 `cargo clippy -- -D warnings`(异步子进程)
/// 4. 聚合结果,返回 `CiGateResult`
///
/// # 测试路径
///
/// `with_subprocess_enabled(false)` 跳过 cargo 子进程,仅做 INV-9 检查。
/// 适用于单元测试与 E2E 测试的 INV-9 路径验证(避免 cargo 子进程开销)。
pub struct CargoCiGate {
    /// 是否启用 cargo 子进程执行(默认 true,测试可关闭)
    enable_subprocess: bool,
}

impl CargoCiGate {
    /// 创建生产路径 CI 执行门(启用子进程)
    pub fn new() -> Self {
        Self {
            enable_subprocess: true,
        }
    }

    /// 设置是否启用 cargo 子进程执行(测试用)
    ///
    /// WHY 链式 builder:便于测试快速切换子进程模式,
    /// `CargoCiGate::new().with_subprocess_enabled(false)`
    pub fn with_subprocess_enabled(mut self, enabled: bool) -> Self {
        self.enable_subprocess = enabled;
        self
    }

    /// 返回是否启用子进程执行
    pub fn is_subprocess_enabled(&self) -> bool {
        self.enable_subprocess
    }
}

impl Default for CargoCiGate {
    fn default() -> Self {
        Self::new()
    }
}

impl CiGate for CargoCiGate {
    fn execute<'a>(
        &'a self,
        candidate_spec: &'a HarnessSpec,
        binding: &'a CandidateBinding,
    ) -> Pin<Box<dyn Future<Output = Result<CiGateResult, CiGateError>> + Send + 'a>> {
        Box::pin(async move {
            binding.validate(candidate_spec).await?;
            let mut failures: Vec<CiFailure> = Vec::new();
            let edges = candidate_delegation_edges(candidate_spec)?;

            // 步骤 1: INV-9 委托图无环检查(gsoe-evolution 内独立实现)
            if let Err(cycle_path) = check_inv9_delegation_acyclic(&edges) {
                failures.push(CiFailure::new(
                    CiFailureKind::Inv9Violated,
                    format!("INV-9 委托图有环: cycle_path = {:?}", cycle_path),
                ));
            }

            // 步骤 2 & 3: cargo test + clippy(若启用子进程)
            if self.enable_subprocess {
                // 生产路径:tokio::process 异步子进程 + 超时(W0-F2)。
                // 语义分层(WHY):"执行故障"(子进程不可达/超时)与
                // "检查未通过"(退出码非零)必须分离——前者映射
                // Err(CiGateError)(系统故障,中止本次执行),后者映射
                // CiGateResult.failures(正常否决路径)。此前 std::process
                // 同步阻塞且无超时,两类语义被混为一谈,SubprocessTimeout
                // 变体生产不可达。
                for (args, failure_kind, label) in [
                    (
                        ["test", "--locked", "--workspace", "--", "--quiet"].as_slice(),
                        CiFailureKind::TestFailed,
                        "cargo test",
                    ),
                    (
                        [
                            "clippy",
                            "--locked",
                            "--all-targets",
                            "--",
                            "-D",
                            "warnings",
                        ]
                        .as_slice(),
                        CiFailureKind::LintFailed,
                        "cargo clippy",
                    ),
                ] {
                    let output =
                        run_cargo_subprocess(args, binding.workspace_revision.root()).await?;
                    if !output.status.success() {
                        failures.push(CiFailure::new(
                            failure_kind,
                            format!("{label} 失败: {}", bounded_stderr(&output.stderr)),
                        ));
                    }
                }
            }

            binding.validate(candidate_spec).await?;

            // 步骤 4: 聚合结果
            // regression_streak 由调用方在多次 CI 执行间累积,
            // 单次 execute() 内 streak=0(由调用方在外部根据 passed 累积)
            let passed = failures.is_empty();
            Ok(CiGateResult {
                passed,
                failures,
                regression_streak: 0,
                // WHY 覆盖范围=候选相关(ADR-359 D-1):本次执行**确实检查了候选自身**
                // ——INV-9 委托图无环检查直接作用于候选的 auxiliary;
                // cargo 子进程跑的则是绑定修订上的工作树(其绿不构成候选证据)。
                coverage: CiCoverage::CandidateRelated,
                // 禁用子进程只能用于 INV-9 测试，不能成为生产提升证据。
                candidate_binding: (passed && self.enable_subprocess).then(|| binding.clone()),
            })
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
    use crate::ci_gate::inv9::DelegationEdge;
    use crate::ci_gate::materialize::test_support::{
        bind_materialized, make_candidate_with_edges, make_test_spec,
    };
    use crate::ci_gate::materialize::CandidateCiEvidence;

    // ============================================================
    // CiFailureKind / CiFailure 测试
    // ============================================================

    #[test]
    fn test_ci_failure_kind_as_str() {
        assert_eq!(CiFailureKind::TestFailed.as_str(), "test_failed");
        assert_eq!(CiFailureKind::LintFailed.as_str(), "lint_failed");
        assert_eq!(CiFailureKind::Inv7Violated.as_str(), "inv7_violated");
        assert_eq!(CiFailureKind::Inv8Violated.as_str(), "inv8_violated");
        assert_eq!(CiFailureKind::Inv9Violated.as_str(), "inv9_violated");
        assert_eq!(CiFailureKind::BenchRegression.as_str(), "bench_regression");
    }

    #[test]
    fn test_ci_failure_new() {
        let f = CiFailure::new(CiFailureKind::TestFailed, "test xyz failed");
        assert_eq!(f.kind, CiFailureKind::TestFailed);
        assert_eq!(f.message, "test xyz failed");
    }

    // ============================================================
    // CiGateResult 测试
    // ============================================================

    #[test]
    fn test_ci_gate_result_passed() {
        let r = CiGateResult::passed();
        assert!(r.passed);
        assert!(r.failures.is_empty());
        assert_eq!(r.regression_streak, 0);
    }

    #[test]
    fn test_ci_gate_result_failed() {
        let f = CiFailure::new(CiFailureKind::Inv9Violated, "cycle detected");
        let r = CiGateResult::failed(f, 1);
        assert!(!r.passed);
        assert_eq!(r.failures.len(), 1);
        assert_eq!(r.regression_streak, 1);
    }

    #[test]
    fn test_ci_gate_result_failed_with_multiple() {
        let failures = vec![
            CiFailure::new(CiFailureKind::TestFailed, "test 1"),
            CiFailure::new(CiFailureKind::LintFailed, "lint 1"),
        ];
        let r = CiGateResult::failed_with(failures, 2);
        assert!(!r.passed);
        assert_eq!(r.failures.len(), 2);
        assert_eq!(r.regression_streak, 2);
    }

    #[test]
    fn test_ci_gate_result_failed_with_empty_passes() {
        // 空失败列表 = 通过
        let r = CiGateResult::failed_with(vec![], 0);
        assert!(r.passed);
    }

    #[test]
    fn test_ci_gate_result_has_inv9_violation() {
        let r = CiGateResult::failed(CiFailure::new(CiFailureKind::Inv9Violated, "cycle"), 1);
        assert!(r.has_inv9_violation());
        assert!(!r.has_bench_regression());
    }

    #[test]
    fn test_ci_gate_result_has_bench_regression() {
        let r = CiGateResult::failed(
            CiFailure::new(CiFailureKind::BenchRegression, "10% slower"),
            1,
        );
        assert!(r.has_bench_regression());
        assert!(!r.has_inv9_violation());
    }

    // ============================================================
    // CiGateError 测试
    // ============================================================

    #[test]
    fn test_ci_gate_error_subprocess_unavailable_display() {
        let e = CiGateError::SubprocessUnavailable {
            reason: "cargo not found".into(),
        };
        assert!(e.to_string().contains("cargo 子进程不可达"));
        assert!(e.to_string().contains("cargo not found"));
    }

    #[test]
    fn test_ci_gate_error_subprocess_timeout_display() {
        let e = CiGateError::SubprocessTimeout { timeout_secs: 300 };
        assert!(e.to_string().contains("300"));
    }

    #[test]
    fn test_ci_gate_error_invariant_check_failed_display() {
        let e = CiGateError::InvariantCheckFailed {
            reason: "dfs panic".into(),
        };
        assert!(e.to_string().contains("不变量检查异常"));
    }

    // ============================================================
    // CargoCiGate 测试(子进程禁用,仅测 INV-9 路径)
    // ============================================================

    #[test]
    fn test_cargo_ci_gate_new_defaults() {
        let gate = CargoCiGate::new();
        assert!(gate.is_subprocess_enabled());
    }

    #[test]
    fn test_cargo_ci_gate_with_subprocess_disabled() {
        let gate = CargoCiGate::new().with_subprocess_enabled(false);
        assert!(!gate.is_subprocess_enabled());
    }

    #[tokio::test]
    async fn test_cargo_ci_gate_passes_with_empty_edges_no_subprocess() {
        let gate = CargoCiGate::new().with_subprocess_enabled(false);
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        let result = gate
            .execute(&spec, &binding)
            .await
            .expect("空边 + 无子进程应通过");
        assert!(result.passed);
        assert!(result.failures.is_empty());
        assert!(CandidateCiEvidence::from_ci_result(result).is_err());
    }

    #[tokio::test]
    async fn test_cargo_ci_gate_passes_with_dag_no_subprocess() {
        let edges = vec![
            DelegationEdge::new("root", "a"),
            DelegationEdge::new("a", "b"),
        ];
        let spec = make_candidate_with_edges(&edges);
        let (_workspace, binding) = bind_materialized(&spec).await;
        let gate = CargoCiGate::new().with_subprocess_enabled(false);
        let result = gate
            .execute(&spec, &binding)
            .await
            .expect("DAG + 无子进程应通过");
        assert!(result.passed);
        assert!(result.failures.is_empty());
    }

    #[tokio::test]
    async fn test_cargo_ci_gate_fails_with_cycle_no_subprocess() {
        let edges = vec![DelegationEdge::new("a", "b"), DelegationEdge::new("b", "a")];
        let spec = make_candidate_with_edges(&edges);
        let (_workspace, binding) = bind_materialized(&spec).await;
        let gate = CargoCiGate::new().with_subprocess_enabled(false);
        let result = gate
            .execute(&spec, &binding)
            .await
            .expect("CI 执行应成功(非子进程故障)");
        assert!(!result.passed);
        assert!(result.has_inv9_violation());
        assert_eq!(result.failures.len(), 1);
        assert_eq!(result.failures[0].kind, CiFailureKind::Inv9Violated);
    }

    #[tokio::test]
    async fn test_cargo_ci_gate_self_loop_rejected() {
        let edges = vec![DelegationEdge::new("a", "a")];
        let spec = make_candidate_with_edges(&edges);
        let (_workspace, binding) = bind_materialized(&spec).await;
        let gate = CargoCiGate::new().with_subprocess_enabled(false);
        let result = gate.execute(&spec, &binding).await.unwrap();
        assert!(!result.passed);
        assert!(result.has_inv9_violation());
    }

    #[tokio::test]
    async fn test_cargo_ci_gate_three_node_cycle_rejected() {
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("c", "a"),
        ];
        let spec = make_candidate_with_edges(&edges);
        let (_workspace, binding) = bind_materialized(&spec).await;
        let gate = CargoCiGate::new().with_subprocess_enabled(false);
        let result = gate.execute(&spec, &binding).await.unwrap();
        assert!(!result.passed);
        assert!(result.has_inv9_violation());
    }

    /// D-1 负控：与候选**无因果关系**的 CI 结果不得签发候选提升证据。
    ///
    /// WHY 这是负控而非回归：`CiGateResult::passed()` 是手工构造的结果——它
    /// 什么都没验证。若证据面只看 `passed` + 绑定，这类结果就能冒充
    /// 「候选通过了 CI」，证据链形式完整、语义为空（ADR-359 D-1）。
    #[tokio::test]
    async fn d1_evidence_refuses_results_unrelated_to_the_candidate() {
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        let handmade = CiGateResult::passed();
        assert_eq!(
            handmade.coverage,
            CiCoverage::CandidateUnrelated,
            "手工构造的结果什么都没验证，覆盖范围必须是「候选无关」"
        );
        let error = CandidateCiEvidence::from_materialized_binding(&handmade, binding)
            .expect_err("与候选无关的结果不得签发提升证据");
        assert!(
            error.to_string().contains("候选无关"),
            "拒绝理由必须点名覆盖缺口；实际: {error}"
        );
    }

    /// D-1 正控：真实 CiGate 的执行**确实检查了候选自身** ⇒ 可签发提升证据。
    ///
    /// WHY 必须有正控：只有负控时，「覆盖范围恒为候选无关」也能让负控变绿。
    #[tokio::test]
    async fn d1_real_gate_result_covers_the_candidate_and_can_mint_evidence() {
        let spec = make_test_spec();
        let (_workspace, binding) = bind_materialized(&spec).await;
        let gate = CargoCiGate::new().with_subprocess_enabled(false);
        let result = gate
            .execute(&spec, &binding)
            .await
            .expect("门执行应成功（空委托图 + 无子进程）");
        assert!(result.passed, "空委托图 + 无子进程应通过");
        assert_eq!(
            result.coverage,
            CiCoverage::CandidateRelated,
            "真实门检查了候选自身的委托图，覆盖范围必须是「候选相关」"
        );
        let evidence = CandidateCiEvidence::from_materialized_binding(&result, binding)
            .expect("真实门检查了候选，应能签发提升证据");
        assert_eq!(evidence.coverage(), CiCoverage::CandidateRelated);
    }
}
