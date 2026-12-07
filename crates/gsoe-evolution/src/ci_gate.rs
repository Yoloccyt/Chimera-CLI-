//! RHI-CG 通道 B — CI 执行门(CiGate)统一抽象(P5.2.1)
//!
//! 对应架构层: L5 Knowledge(gsoe-evolution)
//! 对应 ADR: ADR-044 决策 5(CI 执行门接口设计)
//! 对应任务: P5.2.1(CiGate trait + CargoCiGate + MockCiGate + CiGateResult/Error)
//!
//! # 核心职责
//!
//! 通道 B 的 CI 执行门统一抽象 `cargo test` / `criterion` / `INV-7/8/9` 检查:
//! 1. 接收候选 spec(`HarnessSpec`)作为输入
//! 2. 执行 cargo test --workspace + cargo clippy -- -D warnings(生产路径)
//! 3. 调用 INV-9 委托图无环检查(gsoe-evolution 内独立实现,避免 L5→L9 依赖违规)
//! 4. 返回 `CiGateResult`(passed + failures + regression_streak)
//!
//! # 设计决策(WHY)
//!
//! ## 1. boxed Future + Arc<dyn> 共享模式(与通道 A JudgeClient 一致)
//!
//! - 项目 workspace 未引入 `async-trait` 依赖(保持依赖最小化)
//! - `Pin<Box<dyn Future>>` 是兼容 `dyn Trait` 的标准模式
//! - 与 `auto-dpo::JudgeClient` trait 模式一致,降低认知负担
//!
//! ## 2. INV-9 检查在 gsoe-evolution 内独立实现(关键设计偏差)
//!
//! ADR-045 决策 8 示例代码暗示通道 B 调用
//! `chimera_mas::invariants::InvariantChecker::check_inv9_delegation_acyclic`。但
//! gsoe-evolution (L5) 依赖 chimera-mas (L9) 违反 §2.2 依赖铁律(L(N)→L(N+1) 禁止)。
//!
//! 按代码基线优先 + 架构铁律不可妥协原则,本模块在 L5 层独立实现 INV-9 DFS
//! 三色标记法环检测,与 chimera-mas 的 INV-9 语义镜像但不共享实现。两者:
//! - **L5 INV-9**(本模块):通道 B CI 执行门内调用,检查 spec 候选对应的
//!   委托图是否无环(防止进化后引入循环委托)
//! - **L9 INV-9**(chimera-mas):MAS 子系统运行时不变量,委托派生前调用
//!
//! 此偏差在最终实施报告中记录,不修改 ADR-044/045(append-only 原则)。
//!
//! ## 3. CargoCiGate 子进程执行可选
//!
//! 生产环境 `CargoCiGate::new()` 默认启用子进程执行(`enable_subprocess=true`),
//! 测试环境 `with_subprocess_enabled(false)` 跳过 cargo 子进程,仅做 INV-9 检查。
//! 这样既保留生产路径完整性,又允许单元测试快速验证 INV-9 逻辑。
//!
//! ## 4. R2 冻结声明(ADR-042)
//!
//! 通道 B 仅服务 RHI-CG 通道 A 提议的否决,**不触碰** GSOE×AutoDPO 约束 RL
//! (R2)路径。R2 路径在 FormalVerifier 落地前完全冻结。
//!
//! # 学习不在关键路径(ADR-031 决策 4)
//!
//! CiGate::execute() 是 async 方法,调用方应在后台任务中 await,不阻塞推理路径。

use nexus_contracts::HarnessSpec;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use thiserror::Error;
use tokio::io::AsyncReadExt;

// ============================================================
// DelegationEdge — gsoe-evolution 内独立的 INV-9 输入类型
// ============================================================

/// 委托边 — gsoe-evolution 内 INV-9 委托图无环检查的输入单元(P5.2.1)
///
/// WHY 独立类型而非复用 `chimera_mas::invariants::DelegationEdge`:
/// gsoe-evolution (L5) 不能依赖 chimera-mas (L9),违反 §2.2 依赖铁律。
/// 本类型在 L5 层独立定义,与 L9 的同名类型语义镜像但实现分离。
///
/// ## 设计决策(与 chimera-mas 对齐)
///
/// - `String` owned 而非 `&str`:纯函数接口需 `'static` 生命周期
/// - `pub` 字段:纯数据类型,无不变量需保护
/// - `new(impl Into<String>, impl Into<String>)`:API 友好,接受 `&str`/`String`
///
/// ## 示例
///
/// ```
/// use gsoe_evolution::ci_gate::DelegationEdge;
///
/// let edge = DelegationEdge::new("root-agent", "main-agent-1");
/// assert_eq!(edge.from, "root-agent");
/// assert_eq!(edge.to, "main-agent-1");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DelegationEdge {
    /// 委托方 Agent ID(父 Agent,委托发起方)
    pub from: String,
    /// 被委托方 Agent ID(子 Agent,委托接收方)
    pub to: String,
}

impl DelegationEdge {
    /// 创建新的委托边
    pub fn new(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
        }
    }
}

// ============================================================
// INV-9 检查 — gsoe-evolution 内独立 DFS 三色标记法实现
// ============================================================

/// DFS 节点颜色 — INV-9 环检测标记(CLRS §22.3)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeColor {
    /// 正在访问(在 DFS 递归栈中,遇到即构成回边)
    Gray,
    /// 已完成访问(子树已全部遍历,再次遇到可安全跳过)
    Black,
}

/// 检查委托图是否无环(gsoe-evolution 内独立 INV-9 实现)
///
/// 算法: DFS 三色标记法(Cormen et al., CLRS §22.3),O(V+E) 时间复杂度。
/// 与 `chimera_mas::invariants::check_inv9_delegation_acyclic` 语义镜像,
/// 但在 L5 层独立实现,避免 L5→L9 依赖违规(详见模块级文档"设计偏差")。
///
/// # 参数
/// - `edges`: 委托边列表,每条边 `from → to` 表示父 Agent 委托子 Agent
///
/// # 返回
/// - `Ok(())`: 委托图无环,允许继续
/// - `Err(cycle_path)`: 检测到环,返回环路径(首尾相同,如 `["A", "B", "A"]`)
///
/// # 边界场景
///
/// - 空边列表:通过(无委托关系,无环)
/// - 单条边(A→B):通过(无环)
/// - 自环(A→A):拒绝(单节点环,`[A, A]`)
/// - 两节点环(A→B, B→A):拒绝(环路径 `[A, B, A]`)
/// - 多连通分量:各分量独立检查,任一含环即拒绝
pub fn check_inv9_delegation_acyclic(edges: &[DelegationEdge]) -> Result<(), Vec<String>> {
    // 空图:无委托关系,直接通过
    if edges.is_empty() {
        return Ok(());
    }

    // 构建邻接表 + 收集所有节点(from / to 均纳入)
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut nodes: HashSet<&str> = HashSet::new();
    for edge in edges {
        adj.entry(edge.from.as_str())
            .or_default()
            .push(edge.to.as_str());
        nodes.insert(edge.from.as_str());
        nodes.insert(edge.to.as_str());
    }

    // DFS 三色标记法:遍历所有节点,每个未访问节点(HashMap 缺失 = White)启动 DFS
    let mut color: HashMap<&str, NodeColor> = HashMap::new();
    let mut path: Vec<&str> = Vec::new();

    for &node in &nodes {
        // 仅对未访问节点(White)启动 DFS,已完成的(Black)跳过
        if !color.contains_key(node) {
            if let Some(cycle) = dfs_visit_cycle(node, &adj, &mut color, &mut path) {
                return Err(cycle.into_iter().map(String::from).collect());
            }
        }
    }

    Ok(())
}

/// 迭代 DFS 遍历单个节点；显式帧栈避免深委托图耗尽调用栈。
fn dfs_visit_cycle<'a>(
    start: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    color: &mut HashMap<&'a str, NodeColor>,
    path: &mut Vec<&'a str>,
) -> Option<Vec<&'a str>> {
    let mut stack = vec![(start, 0_usize)];
    color.insert(start, NodeColor::Gray);
    path.push(start);
    while let Some((node, next_neighbor)) = stack.last_mut() {
        let neighbors = adj.get(*node).map(Vec::as_slice).unwrap_or(&[]);
        if *next_neighbor == neighbors.len() {
            color.insert(node, NodeColor::Black);
            path.pop();
            stack.pop();
            continue;
        }
        let neighbor = neighbors[*next_neighbor];
        *next_neighbor += 1;
        match color.get(neighbor).copied() {
            Some(NodeColor::Gray) => {
                let cycle_start = path.iter().position(|&entry| entry == neighbor)?;
                let mut cycle = path[cycle_start..].to_vec();
                cycle.push(neighbor);
                return Some(cycle);
            }
            None => {
                color.insert(neighbor, NodeColor::Gray);
                path.push(neighbor);
                stack.push((neighbor, 0));
            }
            Some(NodeColor::Black) => {}
        }
    }
    None
}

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
    candidate_binding: Option<CandidateBinding>,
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
// CandidateBinding — 候选与物化工作树的内容绑定
// ============================================================

/// 规范候选序列化的 SHA-256 摘要；私有字段防止伪造任意字符串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecDigest(String);

impl SpecDigest {
    fn from_spec(spec: &HarnessSpec) -> Result<Self, CiGateError> {
        let canonical = toml::to_string(spec).map_err(|error| CiGateError::InvalidCandidate {
            reason: format!("候选 spec 无法规范化序列化: {error}"),
        })?;
        Ok(Self(hex_digest(canonical.as_bytes())))
    }

    /// 返回小写十六进制摘要，供审计记录使用。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 已物化工作树的内容修订；同时记录 HEAD 和受版本控制/未忽略文件指纹。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRevision {
    root: PathBuf,
    head: String,
    tree_digest: SpecDigest,
}

impl WorkspaceRevision {
    /// 返回工作树根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 返回绑定时的 HEAD；非 Git 工作树使用 `ungit`。
    pub fn head(&self) -> &str {
        &self.head
    }
}

/// 把一次 CI 裁决绑定到具体候选和实际接受 cargo 检查的工作树。
#[derive(Debug, Clone)]
pub struct CandidateBinding {
    spec_digest: SpecDigest,
    // 目录必须存活到证据失效；产物内容校验使用 candidate_path。
    _candidate_artifact: Arc<tempfile::TempDir>,
    candidate_path: PathBuf,
    workspace_revision: WorkspaceRevision,
    #[cfg(test)]
    workspace_guard: Option<Arc<tempfile::TempDir>>,
}

impl PartialEq for CandidateBinding {
    fn eq(&self, other: &Self) -> bool {
        self.spec_digest == other.spec_digest && self.workspace_revision == other.workspace_revision
    }
}

impl Eq for CandidateBinding {}

/// 只能由真实 CI 执行结果提取的候选通过证据。
///
/// # WHY 携带覆盖范围(ADR-359 D-1)
/// 候选 spec 只被物化到隔离目录,cargo 子进程跑的却是绑定修订上的**工作树** ⇒
/// 「cargo 绿」与「候选通过」是两件事。本证据显式携带二者之间的因果关系等级,
/// 使「这次到底查了候选没有」成为可判定的机器事实,而非文档措辞。
#[derive(Debug, Clone)]
pub struct CandidateCiEvidence {
    binding: CandidateBinding,
    /// 本证据所依据的 CI 结果与候选的因果关系等级。
    coverage: CiCoverage,
}

/// 覆盖范围不足 ⇒ 拒绝签发候选提升证据(ADR-359 D-1 fail-closed)。
///
/// WHY 在**证据构造口**拦而不是在门里拦:门只知道自己查了什么,不知道调用方
/// 会拿结果去做什么。证据是「可提升」的唯一载体,把闸门放在这里才能保证
/// 「与候选无关的结果永远到不了 active 指针切换」。
fn ensure_candidate_covered(coverage: CiCoverage) -> Result<(), CiGateError> {
    match coverage {
        CiCoverage::CandidateRelated => Ok(()),
        CiCoverage::CandidateUnrelated => Err(CiGateError::InvalidCandidate {
            reason:
                "CI 结果与候选无关(覆盖范围=候选无关)：候选未进入被测面，该结果不能作为候选提升证据"
                    .to_string(),
        }),
    }
}

impl CandidateCiEvidence {
    /// 从生产 CiGate 的结果提取证据；Mock/手工 passed 结果没有绑定，必须拒绝。
    pub fn from_ci_result(result: CiGateResult) -> Result<Self, CiGateError> {
        if !result.passed || !result.failures.is_empty() {
            return Err(CiGateError::InvalidCandidate {
                reason: "CI 未通过，不能作为候选提升证据".to_string(),
            });
        }
        ensure_candidate_covered(result.coverage)?;
        let binding = result
            .candidate_binding
            .ok_or_else(|| CiGateError::InvalidCandidate {
                reason: "CI 结果缺少真实候选绑定证据".to_string(),
            })?;
        Ok(Self {
            binding,
            coverage: result.coverage,
        })
    }

    /// AEGIS Critic 内部构造：以**本地物化的候选绑定** + CI 通过裁决生成证据。
    ///
    /// WHY 独立于 `from_ci_result`(D-19 证据链):Critic 在调用 gate 前已自行
    /// 物化绑定(`CandidateBinding::materialize`,真实隔离产物 + 工作树指纹),
    /// 且真实 `CargoCiGate` 在非 subprocess 档的 passed 结果**不携带**
    /// `candidate_binding`——若只认结果内嵌绑定,AEGIS 接受候选的证据链会
    /// 系统断裂。此处以本地绑定为准(二者本为同一对象),同样拒绝未通过/带
    /// 失败的裁决;绑定真实性由物化路径保证,不由调用方口头声明。
    pub(crate) fn from_materialized_binding(
        result: &CiGateResult,
        binding: CandidateBinding,
    ) -> Result<Self, CiGateError> {
        if !result.passed || !result.failures.is_empty() {
            return Err(CiGateError::InvalidCandidate {
                reason: "CI 未通过，不能作为候选提升证据".to_string(),
            });
        }
        ensure_candidate_covered(result.coverage)?;
        Ok(Self {
            binding,
            coverage: result.coverage,
        })
    }

    /// 本证据所依据的 CI 结果与候选的因果关系等级。
    ///
    /// WHY 暴露给调用方:登记/提升路径需要把「这次验证覆盖到了候选的哪一层」
    /// 落到审计面,而不是只留一个布尔值。
    pub fn coverage(&self) -> CiCoverage {
        self.coverage
    }

    /// 注册表单测使用已校验绑定，不启动嵌套 cargo；该入口不会编译进生产库。
    #[cfg(test)]
    pub(crate) async fn from_test_binding(
        spec: &HarnessSpec,
        binding: CandidateBinding,
    ) -> Result<Self, CiGateError> {
        binding.validate(spec).await?;
        Ok(Self {
            binding,
            // WHY:测试专用入口不经 CI,覆盖范围由「已校验绑定」承担;
            // 该入口不会编译进生产库,不参与生产证据链。
            coverage: CiCoverage::CandidateRelated,
        })
    }

    pub(crate) fn validate_for_promote(&self, spec: &HarnessSpec) -> Result<(), CiGateError> {
        self.binding.validate_bound_content(spec)
    }
}

impl CandidateBinding {
    /// 将候选规范 TOML 写入独立临时目录，并只捕获工作树自身指纹。
    pub async fn materialize(
        spec: &HarnessSpec,
        workspace_root: &Path,
    ) -> Result<Self, CiGateError> {
        let canonical = canonical_spec(spec)?;
        let spec_digest = SpecDigest::from_spec(spec)?;
        let root = workspace_root.to_path_buf();
        let (artifact, workspace_revision) = tokio::join!(
            tokio::task::spawn_blocking(move || materialize_artifact(&canonical)),
            tokio::task::spawn_blocking(move || WorkspaceRevision::capture(&root)),
        );
        let (artifact, candidate_path) =
            artifact.map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("候选物化任务失败: {error}"),
            })??;
        let workspace_revision =
            workspace_revision.map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("工作树指纹任务失败: {error}"),
            })??;
        Ok(Self {
            spec_digest,
            _candidate_artifact: Arc::new(artifact),
            candidate_path,
            workspace_revision,
            #[cfg(test)]
            workspace_guard: None,
        })
    }

    /// 测试证据持有工作树守卫，避免 set/promote 之间临时目录被提前删除。
    #[cfg(test)]
    pub(crate) async fn materialize_for_test(
        spec: &HarnessSpec,
        workspace: Arc<tempfile::TempDir>,
    ) -> Result<Self, CiGateError> {
        let mut binding = Self::materialize(spec, workspace.path()).await?;
        binding.workspace_guard = Some(workspace);
        Ok(binding)
    }

    /// 捕获绑定的兼容入口；与 materialize 一样不写入工作树。
    pub async fn capture(spec: &HarnessSpec, workspace_root: &Path) -> Result<Self, CiGateError> {
        Self::materialize(spec, workspace_root).await
    }

    /// 返回隔离候选产物路径，供审计与测试核验。
    pub fn candidate_artifact(&self) -> &Path {
        &self.candidate_path
    }

    /// 返回候选摘要。
    pub fn spec_digest(&self) -> &SpecDigest {
        &self.spec_digest
    }

    /// 返回物化工作树修订。
    pub fn workspace_revision(&self) -> &WorkspaceRevision {
        &self.workspace_revision
    }

    async fn validate(&self, spec: &HarnessSpec) -> Result<(), CiGateError> {
        let bound = self.clone();
        let spec = spec.clone();
        tokio::task::spawn_blocking(move || bound.validate_bound_content(&spec))
            .await
            .map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("候选绑定复核任务失败: {error}"),
            })??;
        Ok(())
    }

    fn validate_bound_content(&self, spec: &HarnessSpec) -> Result<(), CiGateError> {
        let canonical = canonical_spec(spec)?;
        if SpecDigest::from_spec(spec)? != self.spec_digest {
            return Err(CiGateError::CandidateBindingMismatch {
                reason: "候选 spec 摘要与绑定不一致".to_string(),
            });
        }
        let artifact = std::fs::read(self.candidate_artifact()).map_err(|error| {
            CiGateError::CandidateBindingMismatch {
                reason: format!("候选产物不可读取: {error}"),
            }
        })?;
        if artifact != canonical.as_bytes() {
            return Err(CiGateError::CandidateBindingMismatch {
                reason: "隔离候选产物内容已偏离绑定".to_string(),
            });
        }
        if WorkspaceRevision::capture(&self.workspace_revision.root)? != self.workspace_revision {
            return Err(CiGateError::CandidateBindingMismatch {
                reason: "工作树内容或 HEAD 已偏离绑定".to_string(),
            });
        }
        Ok(())
    }
}

fn canonical_spec(spec: &HarnessSpec) -> Result<String, CiGateError> {
    let canonical = toml::to_string(spec).map_err(|error| CiGateError::InvalidCandidate {
        reason: format!("候选 spec 无法规范化序列化: {error}"),
    })?;
    if canonical.len() > crate::spec_loader::MAX_SPEC_BYTES {
        return Err(CiGateError::InvalidCandidate {
            reason: format!(
                "候选规范序列化超过 {} 字节预算: {}",
                crate::spec_loader::MAX_SPEC_BYTES,
                canonical.len()
            ),
        });
    }
    Ok(canonical)
}

fn materialize_artifact(canonical: &str) -> Result<(tempfile::TempDir, PathBuf), CiGateError> {
    let directory = tempfile::Builder::new()
        .prefix("chimera-candidate-")
        .tempdir_in(std::env::temp_dir())
        .map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("创建隔离候选目录失败: {error}"),
        })?;
    let candidate_path = directory.path().join("candidate.toml");
    std::fs::write(&candidate_path, canonical.as_bytes()).map_err(|error| {
        CiGateError::SubprocessUnavailable {
            reason: format!("物化候选 spec 失败: {error}"),
        }
    })?;
    Ok((directory, candidate_path))
}

fn hex_digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl WorkspaceRevision {
    fn capture(root: &Path) -> Result<Self, CiGateError> {
        let root =
            std::fs::canonicalize(root).map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("解析工作树根目录 {} 失败: {error}", root.display()),
            })?;
        let head = std::process::Command::new("git")
            .current_dir(&root)
            .args(["rev-parse", "HEAD"])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
            .unwrap_or_else(|| "ungit".to_string());
        let files = workspace_files(&root)?;
        let mut hasher = Sha256::new();
        for relative in files {
            hasher.update(relative.as_os_str().to_string_lossy().as_bytes());
            hasher.update([0]);
            let mut file = std::fs::File::open(root.join(&relative)).map_err(|error| {
                CiGateError::SubprocessUnavailable {
                    reason: format!("读取工作树文件 {} 失败: {error}", relative.display()),
                }
            })?;
            let mut buffer = [0_u8; 16 * 1024];
            loop {
                let count =
                    file.read(&mut buffer)
                        .map_err(|error| CiGateError::SubprocessUnavailable {
                            reason: format!("读取工作树文件 {} 失败: {error}", relative.display()),
                        })?;
                if count == 0 {
                    break;
                }
                hasher.update(&buffer[..count]);
            }
            hasher.update([0]);
        }
        Ok(Self {
            root,
            head,
            tree_digest: SpecDigest(hex_digest(&hasher.finalize())),
        })
    }
}

fn workspace_files(root: &Path) -> Result<Vec<PathBuf>, CiGateError> {
    // 临时目录可能位于某个 Git 仓库内部；git ls-files 会向上发现父仓库，
    // 从而把调用方目录误判为已跟踪并静默丢弃其中的文件。
    if !root.join(".git").exists() {
        let mut files = Vec::new();
        collect_workspace_files(root, root, &mut files)?;
        files.sort();
        return Ok(files);
    }
    if let Ok(output) = std::process::Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
    {
        if output.status.success() {
            let mut files: Vec<PathBuf> = output
                .stdout
                .split(|byte| *byte == 0)
                .filter(|bytes| !bytes.is_empty())
                .map(|bytes| {
                    path_from_git_output(bytes)
                        .map_err(|reason| CiGateError::SubprocessUnavailable { reason })
                })
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|relative| root.join(relative).is_file())
                .collect();
            files.sort();
            files.dedup();
            return Ok(files);
        }
    }
    let mut files = Vec::new();
    collect_workspace_files(root, root, &mut files)?;
    files.sort();
    Ok(files)
}

fn path_from_git_output(bytes: &[u8]) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())))
    }
    #[cfg(windows)]
    {
        let path = String::from_utf8(bytes.to_vec())
            .map_err(|error| format!("Git 工作树路径不是合法 UTF-8: {error}"))?;
        Ok(PathBuf::from(path))
    }
}

fn collect_workspace_files(
    root: &Path,
    directory: &Path,
    files: &mut Vec<PathBuf>,
) -> Result<(), CiGateError> {
    for entry in
        std::fs::read_dir(directory).map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("枚举工作树 {} 失败: {error}", directory.display()),
        })?
    {
        let entry = entry.map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("枚举工作树条目失败: {error}"),
        })?;
        let path = entry.path();
        let name = entry.file_name();
        if name == ".git" || name == "target" {
            continue;
        }
        let kind = entry
            .file_type()
            .map_err(|error| CiGateError::SubprocessUnavailable {
                reason: format!("读取工作树条目类型失败: {error}"),
            })?;
        if kind.is_dir() {
            collect_workspace_files(root, &path, files)?;
        } else if kind.is_file() {
            files.push(
                path.strip_prefix(root)
                    .map_err(|error| CiGateError::SubprocessUnavailable {
                        reason: format!("计算工作树相对路径失败: {error}"),
                    })?
                    .to_path_buf(),
            );
        }
    }
    Ok(())
}

/// 从候选 auxiliary 显式解析委托边；缺失表示为空图，非法结构 fail-closed。
pub(crate) fn candidate_delegation_edges(
    spec: &HarnessSpec,
) -> Result<Vec<DelegationEdge>, CiGateError> {
    let Some(auxiliary) = &spec.auxiliary else {
        return Ok(Vec::new());
    };
    let value: toml::Value =
        toml::from_str(auxiliary).map_err(|error| CiGateError::InvalidCandidate {
            reason: format!("候选 auxiliary 无法解析: {error}"),
        })?;
    let Some(value) = value.get("delegation_edges") else {
        return Ok(Vec::new());
    };
    let entries = value
        .as_array()
        .ok_or_else(|| CiGateError::InvalidCandidate {
            reason: "auxiliary.delegation_edges 必须是数组".to_string(),
        })?;
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let table = entry
                .as_table()
                .ok_or_else(|| CiGateError::InvalidCandidate {
                    reason: format!("auxiliary.delegation_edges[{index}] 必须是表"),
                })?;
            let from = table
                .get("from")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| CiGateError::InvalidCandidate {
                    reason: format!("auxiliary.delegation_edges[{index}].from 必须是非空字符串"),
                })?;
            let to = table
                .get("to")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| CiGateError::InvalidCandidate {
                    reason: format!("auxiliary.delegation_edges[{index}].to 必须是非空字符串"),
                })?;
            if from.is_empty() || to.is_empty() {
                return Err(CiGateError::InvalidCandidate {
                    reason: format!("auxiliary.delegation_edges[{index}] 端点不能为空"),
                });
            }
            Ok(DelegationEdge::new(from, to))
        })
        .collect()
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

/// 单条子进程诊断最多保留的 UTF-8 字节数(含截断标记)。
const MAX_STDERR_BYTES: usize = 4096;

/// 将有界诊断限制在固定字节预算内,并保证截断点落在 UTF-8 字符边界。
fn bounded_stderr(stderr: &[u8]) -> String {
    const TRUNCATED: &str = "...[truncated]";

    let decoded = String::from_utf8_lossy(stderr);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return "(empty stderr)".to_string();
    }
    if trimmed.len() <= MAX_STDERR_BYTES {
        return trimmed.to_string();
    }

    let mut end = MAX_STDERR_BYTES - TRUNCATED.len();
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNCATED}", &trimmed[..end])
}

/// cargo 子进程超时上限(秒)
///
/// WHY 600:全 workspace `cargo test` 在大型 workspace 实测可达数分钟;
/// 超时属于"执行故障"而非"检查未通过",映射 `CiGateError::SubprocessTimeout`。
/// 该变体自引入以来从未在生产路径可达(此前 std::process 无超时概念),
/// 本次(W0-F2)落地兑现。workspace tokio 依赖已启用 `full` features
/// (根 Cargo.toml,含 process),`tokio::process::Command` 可直接使用。
const CARGO_SUBPROCESS_TIMEOUT_SECS: u64 = 600;

/// 异步执行 cargo 子进程并施加超时(W0-F2)
///
/// 返回 `Ok(Output)` 表示子进程正常退出(退出码可能非零——那是"检查未通过",
/// 由调用方映射为 `CiFailure`);返回 `Err(CiGateError)` 表示"执行本身失败"
/// (子进程不可达 / 等待异常 / 超时),调用方应中止本次执行并向上传播。
///
/// WHY tokio::process 而非 std::process:trait 的 Future 在 async 上下文被
/// `.await`,std::process::output() 会阻塞 tokio worker 线程数分钟级
/// (整个 workspace 的 test/clippy),在常驻进程内造成全局假死。
async fn run_cargo_subprocess(
    args: &[&str],
    workspace_root: &Path,
) -> Result<std::process::Output, CiGateError> {
    run_cargo_with_timeout_in(
        args,
        workspace_root,
        std::time::Duration::from_secs(CARGO_SUBPROCESS_TIMEOUT_SECS),
    )
    .await
}

/// 带可注入超时的 cargo 子进程执行(超时值独立参数以便测试)
#[cfg(test)]
async fn run_cargo_with_timeout(
    args: &[&str],
    timeout: std::time::Duration,
) -> Result<std::process::Output, CiGateError> {
    run_cargo_with_timeout_in(args, Path::new("."), timeout).await
}

async fn run_cargo_with_timeout_in(
    args: &[&str],
    workspace_root: &Path,
    timeout: std::time::Duration,
) -> Result<std::process::Output, CiGateError> {
    let mut command = tokio::process::Command::new("cargo");
    #[cfg(unix)]
    command.process_group(0);
    let child = command
        .args(args)
        .current_dir(workspace_root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| CiGateError::SubprocessUnavailable {
            reason: format!("{e}"),
        })?;
    SupervisedChild::new(child).wait_with_timeout(timeout).await
}

/// 持有子进程直至输出读取完成；drop 时启动进程树终止并等待回收。
pub(crate) struct SupervisedChild {
    child: Option<tokio::process::Child>,
    completed: bool,
}

impl SupervisedChild {
    pub(crate) fn new(child: tokio::process::Child) -> Self {
        Self {
            child: Some(child),
            completed: false,
        }
    }

    pub(crate) async fn wait_with_output(&mut self) -> Result<std::process::Output, CiGateError> {
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程已被回收".to_string(),
            })?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程 stdout 未配置管道".to_string(),
            })?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程 stderr 未配置管道".to_string(),
            })?;
        let result = tokio::try_join!(
            async {
                child
                    .wait()
                    .await
                    .map_err(|error| CiGateError::SubprocessUnavailable {
                        reason: format!("回收子进程失败: {error}"),
                    })
            },
            read_child_output(&mut stdout, "stdout"),
            read_child_output(&mut stderr, "stderr"),
        );
        match result {
            Ok((status, stdout, stderr)) => {
                self.completed = true;
                Ok(std::process::Output {
                    status,
                    stdout,
                    stderr,
                })
            }
            Err(error) => {
                if let Err(cleanup_error) = self.terminate().await {
                    tracing::warn!(error = %cleanup_error, "输出超限后子进程清理失败");
                }
                Err(error)
            }
        }
    }

    pub(crate) async fn wait_with_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<std::process::Output, CiGateError> {
        match tokio::time::timeout(timeout, self.wait_with_output()).await {
            Ok(result) => result,
            Err(_) => {
                self.terminate().await?;
                Err(CiGateError::SubprocessTimeout {
                    timeout_secs: timeout.as_secs(),
                })
            }
        }
    }

    async fn terminate(&mut self) -> Result<(), CiGateError> {
        if self.completed {
            return Ok(());
        }
        let child = self
            .child
            .take()
            .ok_or_else(|| CiGateError::SubprocessUnavailable {
                reason: "子进程已被回收".to_string(),
            })?;
        cleanup_child(child).await
    }
}

impl Drop for SupervisedChild {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        if let Some(child) = self.child.take() {
            // 先 taskkill /T 再杀父进程；若在此 start_kill，父进程先退出会使 /T 失去孙进程枚举能力。
            // drop 不能 await；由独立任务完成树终止与 wait,kill_on_drop 是 runtime 退出时的最后防线。
            tokio::spawn(async move {
                if let Err(error) = cleanup_child(child).await {
                    tracing::warn!(error = %error, "取消路径子进程清理失败");
                }
            });
        }
    }
}

const MAX_CHILD_OUTPUT_BYTES: usize = 1024 * 1024;

async fn read_child_output(
    output: &mut (impl AsyncReadExt + Unpin),
    stream: &'static str,
) -> Result<Vec<u8>, CiGateError> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let count =
            output
                .read(&mut buffer)
                .await
                .map_err(|error| CiGateError::SubprocessUnavailable {
                    reason: format!("读取子进程 {stream} 失败: {error}"),
                })?;
        if count == 0 {
            return Ok(bytes);
        }
        if bytes.len().saturating_add(count) > MAX_CHILD_OUTPUT_BYTES {
            return Err(CiGateError::OutputLimitExceeded {
                stream,
                limit: MAX_CHILD_OUTPUT_BYTES,
            });
        }
        bytes.extend_from_slice(&buffer[..count]);
    }
}

async fn cleanup_child(mut child: tokio::process::Child) -> Result<(), CiGateError> {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        if let Ok(status) = tokio::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status()
            .await
        {
            if !status.success() {
                let _ = child.kill().await;
            }
        } else {
            let _ = child.kill().await;
        }
    }
    #[cfg(not(windows))]
    if let Some(pid) = child.id() {
        let group_kill = tokio::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .status()
            .await;
        if !group_kill.is_ok_and(|status| status.success()) {
            let _ = child.kill().await;
        }
    } else {
        let _ = child.kill().await;
    }
    child
        .wait()
        .await
        .map(|_| ())
        .map_err(|error| CiGateError::SubprocessUnavailable {
            reason: format!("回收子进程失败: {error}"),
        })
}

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
    use nexus_contracts::{HarnessMeta, RetryPolicy};
    use std::time::Duration;

    async fn bind_materialized(spec: &HarnessSpec) -> (tempfile::TempDir, CandidateBinding) {
        let workspace = tempfile::tempdir().unwrap();
        let binding = CandidateBinding::materialize(spec, workspace.path())
            .await
            .unwrap();
        (workspace, binding)
    }

    /// 构造最小合法 spec 用于测试
    fn make_test_spec() -> HarnessSpec {
        HarnessSpec {
            meta: HarnessMeta {
                name: "test-spec".to_string(),
                version: 1,
                immutable: false,
                parent: None,
                task_type: None,
            },
            contracts: vec![],
            hops: vec![],
            retry: RetryPolicy::default(),
            auxiliary: None,
        }
    }

    // ============================================================
    // DelegationEdge 测试
    // ============================================================

    #[test]
    fn test_delegation_edge_new() {
        let edge = DelegationEdge::new("agent-a", "agent-b");
        assert_eq!(edge.from, "agent-a");
        assert_eq!(edge.to, "agent-b");
    }

    #[test]
    fn test_delegation_edge_equality() {
        let e1 = DelegationEdge::new("a", "b");
        let e2 = DelegationEdge::new("a", "b");
        let e3 = DelegationEdge::new("b", "a");
        assert_eq!(e1, e2);
        assert_ne!(e1, e3);
    }

    // ============================================================
    // check_inv9_delegation_acyclic 测试
    // ============================================================

    #[test]
    fn test_inv9_empty_edges_passes() {
        assert!(check_inv9_delegation_acyclic(&[]).is_ok());
    }

    #[test]
    fn test_inv9_single_edge_passes() {
        let edges = vec![DelegationEdge::new("a", "b")];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_linear_chain_passes() {
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("c", "d"),
        ];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_tree_passes() {
        let edges = vec![
            DelegationEdge::new("root", "a"),
            DelegationEdge::new("root", "b"),
            DelegationEdge::new("a", "c"),
            DelegationEdge::new("a", "d"),
        ];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_self_loop_rejected() {
        let edges = vec![DelegationEdge::new("a", "a")];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert!(cycle.len() >= 2);
        assert_eq!(cycle.first(), cycle.last());
    }

    #[test]
    fn test_inv9_two_node_cycle_rejected() {
        let edges = vec![DelegationEdge::new("a", "b"), DelegationEdge::new("b", "a")];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert!(cycle.len() >= 3);
        assert_eq!(cycle.first(), cycle.last());
    }

    #[test]
    fn test_inv9_three_node_cycle_rejected() {
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("c", "a"),
        ];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert!(cycle.len() >= 4);
        assert_eq!(cycle.first(), cycle.last());
    }

    #[test]
    fn test_inv9_dag_with_cross_edges_passes() {
        // A→B, A→C, B→D, C→D(D 有两父但无环)
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("a", "c"),
            DelegationEdge::new("b", "d"),
            DelegationEdge::new("c", "d"),
        ];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_multi_component_one_cycle_rejected() {
        // 分量 1: A→B→C(无环)
        // 分量 2: D→E→D(有环)
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("d", "e"),
            DelegationEdge::new("e", "d"),
        ];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
    }

    #[test]
    fn test_inv9_multi_component_all_acyclic_passes() {
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("c", "d"),
            DelegationEdge::new("e", "f"),
        ];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

    #[test]
    fn test_inv9_dag_plus_back_edge_rejected() {
        // DAG: A→B→C→D, 回边: D→B(形成 B→C→D→B 环)
        let edges = vec![
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "c"),
            DelegationEdge::new("c", "d"),
            DelegationEdge::new("d", "b"),
        ];
        let result = check_inv9_delegation_acyclic(&edges);
        assert!(result.is_err());
        let cycle = result.unwrap_err();
        assert_eq!(cycle.first(), cycle.last());
    }

    #[test]
    fn test_inv9_duplicate_edges_passes() {
        // 重复边 A→B, A→B 不构成环
        let edges = vec![DelegationEdge::new("a", "b"), DelegationEdge::new("a", "b")];
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
    }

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
    // W0-F2:tokio::process 异步子进程 + 超时(真实行为测试)
    // ============================================================

    #[tokio::test]
    async fn test_run_cargo_subprocess_success_path() {
        // 真实执行 `cargo --version`(毫秒级):验证异步子进程正常退出路径,
        // 且不阻塞 runtime(该测试自身在 #[tokio::test] 中通过即为佐证)。
        let output = run_cargo_with_timeout(["--version"].as_slice(), Duration::from_secs(30))
            .await
            .expect("cargo --version 应正常退出");
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("cargo"));
    }

    #[tokio::test]
    async fn test_run_cargo_subprocess_timeout_fires() {
        // 1ms 超时对任何真实子进程都必然触发:验证 SubprocessTimeout 变体
        // 在生产路径首次可达(W0-F2 前该变体是死代码,std Command 无超时)。
        let result =
            run_cargo_with_timeout(["--version"].as_slice(), Duration::from_millis(1)).await;
        match result {
            Err(CiGateError::SubprocessTimeout { .. }) => {}
            other => panic!("期望 SubprocessTimeout,实际: {other:?}"),
        }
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

    #[test]
    fn test_bounded_stderr_truncates_without_splitting_utf8() {
        let input = format!("{}界", "x".repeat(MAX_STDERR_BYTES));
        let diagnostic = bounded_stderr(input.as_bytes());
        assert!(diagnostic.len() <= MAX_STDERR_BYTES);
        assert!(diagnostic.ends_with("[truncated]"));
        assert!(diagnostic.starts_with('x'));
    }

    #[test]
    fn test_bounded_stderr_preserves_short_and_reports_empty() {
        assert_eq!(bounded_stderr(b"  failure\n"), "failure");
        assert_eq!(bounded_stderr(b" \n"), "(empty stderr)");
    }

    // ============================================================
    // A5: candidate binding 与子进程回收
    // ============================================================

    fn make_candidate_with_edges(edges: &[DelegationEdge]) -> HarnessSpec {
        let mut spec = make_test_spec();
        let edge_values: Vec<toml::Value> = edges
            .iter()
            .map(|edge| {
                toml::Value::Table(toml::map::Map::from_iter([
                    ("from".to_string(), toml::Value::String(edge.from.clone())),
                    ("to".to_string(), toml::Value::String(edge.to.clone())),
                ]))
            })
            .collect();
        let mut auxiliary = toml::map::Map::new();
        auxiliary.insert(
            "acceptance_gates".to_string(),
            toml::Value::Array(
                nexus_contracts::REQUIRED_ACCEPTANCE_GATES
                    .iter()
                    .map(|gate| toml::Value::String((*gate).to_string()))
                    .collect(),
            ),
        );
        auxiliary.insert(
            "delegation_edges".to_string(),
            toml::Value::Array(edge_values),
        );
        spec.auxiliary = Some(toml::to_string(&toml::Value::Table(auxiliary)).unwrap());
        spec
    }

    #[tokio::test]
    async fn test_a5_different_candidates_produce_different_inv9_verdicts() {
        let dag = make_candidate_with_edges(&[DelegationEdge::new("a", "b")]);
        let cyclic = make_candidate_with_edges(&[
            DelegationEdge::new("a", "b"),
            DelegationEdge::new("b", "a"),
        ]);
        let dag_workspace = tempfile::tempdir().unwrap();
        let cyclic_workspace = tempfile::tempdir().unwrap();
        let dag_binding = CandidateBinding::materialize(&dag, dag_workspace.path())
            .await
            .unwrap();
        let cyclic_binding = CandidateBinding::materialize(&cyclic, cyclic_workspace.path())
            .await
            .unwrap();
        let gate = CargoCiGate::new().with_subprocess_enabled(false);

        let dag_result = gate.execute(&dag, &dag_binding).await.unwrap();
        let cyclic_result = gate.execute(&cyclic, &cyclic_binding).await.unwrap();
        assert!(dag_result.passed);
        assert!(!cyclic_result.passed);
        assert!(cyclic_result.has_inv9_violation());
    }

    #[tokio::test]
    async fn test_a5_rejects_candidate_digest_mismatch() {
        let bound = make_candidate_with_edges(&[]);
        let mut changed = bound.clone();
        changed.meta.version = 2;
        let workspace = tempfile::tempdir().unwrap();
        let binding = CandidateBinding::materialize(&bound, workspace.path())
            .await
            .unwrap();
        let gate = CargoCiGate::new().with_subprocess_enabled(false);

        let error = gate.execute(&changed, &binding).await.unwrap_err();
        assert!(matches!(
            error,
            CiGateError::CandidateBindingMismatch { .. }
        ));
    }

    #[tokio::test]
    async fn test_a5_rejects_materialized_workspace_change() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source.rs");
        std::fs::write(&source, "fn source() {}").unwrap();
        let spec = make_candidate_with_edges(&[]);
        std::fs::write(
            workspace.path().join("candidate.toml"),
            toml::to_string(&spec).unwrap(),
        )
        .unwrap();
        let binding = CandidateBinding::capture(&spec, workspace.path())
            .await
            .unwrap();
        std::fs::write(&source, "fn source() { /* changed */ }").unwrap();
        let gate = CargoCiGate::new().with_subprocess_enabled(false);

        let error = gate.execute(&spec, &binding).await.unwrap_err();
        assert!(matches!(
            error,
            CiGateError::CandidateBindingMismatch { .. }
        ));
    }

    #[cfg(windows)]
    fn pid_exists(pid: u32) -> bool {
        let output = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).lines().any(|line| {
            line.split_whitespace()
                .any(|field| field == pid.to_string())
        })
    }

    #[cfg(windows)]
    async fn wait_for_pid_exit(pid: u32) {
        for _ in 0..100 {
            if !pid_exists(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("子进程 {pid} 在清理后仍存在");
    }

    #[cfg(windows)]
    async fn spawn_long_running_child() -> (tokio::process::Child, u32, u32, tempfile::TempDir) {
        let workspace = tempfile::tempdir().unwrap();
        let pid_file = workspace.path().join("descendant.pid");
        let script = r#"
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = 'ping.exe'
$psi.Arguments = '-n 30 127.0.0.1'
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $true
$child = [System.Diagnostics.Process]::Start($psi)
Set-Content -LiteralPath $env:CHIMERA_TEST_PID_FILE -Value $child.Id
Wait-Process -Id $child.Id
"#;
        let child = tokio::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("CHIMERA_TEST_PID_FILE", &pid_file)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        for _ in 0..100 {
            if let Ok(value) = std::fs::read_to_string(&pid_file) {
                if let Ok(descendant_pid) = value.trim().parse() {
                    return (child, pid, descendant_pid, workspace);
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("后代进程未在期限内报告 PID");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_a5_timeout_kills_and_reaps_process_tree() {
        let (child, pid, descendant_pid, _workspace) = spawn_long_running_child().await;
        let result = SupervisedChild::new(child)
            .wait_with_timeout(Duration::from_millis(100))
            .await;
        assert!(matches!(result, Err(CiGateError::SubprocessTimeout { .. })));
        wait_for_pid_exit(pid).await;
        wait_for_pid_exit(descendant_pid).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn test_a5_cancellation_kills_and_reaps_process_tree() {
        let (child, pid, descendant_pid, _workspace) = spawn_long_running_child().await;
        let mut supervised = SupervisedChild::new(child);
        let task = tokio::spawn(async move { supervised.wait_with_output().await });
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        wait_for_pid_exit(pid).await;
        wait_for_pid_exit(descendant_pid).await;
    }

    #[test]
    fn test_a8_workspace_revision_detects_content_drift() {
        let workspace = tempfile::tempdir().unwrap();
        let source = workspace.path().join("source.rs");
        std::fs::write(&source, "fn source() {}").unwrap();
        let before = WorkspaceRevision::capture(workspace.path()).unwrap();
        std::fs::write(&source, "fn source() { /* changed */ }").unwrap();
        let after = WorkspaceRevision::capture(workspace.path()).unwrap();
        assert_ne!(before, after, "工作树内容漂移必须改变指纹");
    }

    #[tokio::test]
    async fn test_a8_materialization_does_not_pollute_workspace() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("source.rs"), "fn source() {}").unwrap();
        let before = workspace_entries(workspace.path());
        let spec = make_candidate_with_edges(&[]);
        let binding = CandidateBinding::materialize(&spec, workspace.path())
            .await
            .unwrap();

        assert_eq!(workspace_entries(workspace.path()), before);
        assert!(!binding.candidate_artifact().starts_with(workspace.path()));
        assert_eq!(
            std::fs::read(binding.candidate_artifact()).unwrap(),
            toml::to_string(&spec).unwrap().as_bytes()
        );
    }

    fn workspace_entries(root: &Path) -> Vec<String> {
        let mut entries: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        entries
    }

    #[tokio::test]
    async fn test_a8_output_limit_terminates_child() {
        let mut command = {
            #[cfg(windows)]
            {
                let mut command = tokio::process::Command::new("powershell.exe");
                command.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[Console]::Out.Write('x' * 1048577)",
                ]);
                command
            }
            #[cfg(not(windows))]
            {
                let mut command = tokio::process::Command::new("sh");
                command.args(["-c", "head -c 1048577 /dev/zero | tr '\\0' x"]);
                command
            }
        };
        let child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let result = tokio::time::timeout(
            nexus_contracts::scaled_timeout!(10),
            SupervisedChild::new(child).wait_with_output(),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(CiGateError::OutputLimitExceeded { .. })
        ));
    }

    #[tokio::test]
    async fn test_a8_stderr_limit_terminates_child() {
        let mut command = {
            #[cfg(windows)]
            {
                let mut command = tokio::process::Command::new("powershell.exe");
                command.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "[Console]::Error.Write('x' * 1048577)",
                ]);
                command
            }
            #[cfg(not(windows))]
            {
                let mut command = tokio::process::Command::new("sh");
                command.args(["-c", "head -c 1048577 /dev/zero | tr '\\0' x >&2"]);
                command
            }
        };
        let child = command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let result = tokio::time::timeout(
            nexus_contracts::scaled_timeout!(10),
            SupervisedChild::new(child).wait_with_output(),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(CiGateError::OutputLimitExceeded {
                stream: "stderr",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn test_a8_output_limit_exact_boundary() {
        let exact = vec![b'x'; MAX_CHILD_OUTPUT_BYTES];
        let mut exact_reader = exact.as_slice();
        assert_eq!(
            read_child_output(&mut exact_reader, "stdout")
                .await
                .unwrap()
                .len(),
            MAX_CHILD_OUTPUT_BYTES
        );

        let mut oversized = vec![b'x'; MAX_CHILD_OUTPUT_BYTES];
        oversized.push(b'x');
        let mut oversized_reader = oversized.as_slice();
        assert!(matches!(
            read_child_output(&mut oversized_reader, "stdout").await,
            Err(CiGateError::OutputLimitExceeded {
                stream: "stdout",
                limit: MAX_CHILD_OUTPUT_BYTES,
            })
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_a8_unix_timeout_reaps_process_group() {
        use tokio::io::{AsyncBufReadExt, BufReader};

        let mut command = tokio::process::Command::new("sh");
        command
            .args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        let mut child = SupervisedChild::new(command.spawn().unwrap());
        let mut stdout = child.child.as_mut().unwrap().stdout.take().unwrap();
        {
            let mut pid_line = String::new();
            BufReader::new(&mut stdout)
                .read_line(&mut pid_line)
                .await
                .unwrap();
            let descendant_pid = pid_line.trim().parse::<u32>().unwrap();
            child.child.as_mut().unwrap().stdout = Some(stdout);

            assert!(matches!(
                child.wait_with_timeout(Duration::from_millis(100)).await,
                Err(CiGateError::SubprocessTimeout { .. })
            ));

            for _ in 0..20 {
                let alive = tokio::process::Command::new("kill")
                    .args(["-0", &descendant_pid.to_string()])
                    .status()
                    .await
                    .is_ok_and(|status| status.success());
                if !alive {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            panic!("Unix 孙进程在进程组回收后仍存活: {descendant_pid}");
        }
    }

    #[test]
    fn test_a8_inv9_deep_chain_and_cycle_are_iterative() {
        let mut edges: Vec<DelegationEdge> = (0..100_000)
            .map(|index| DelegationEdge::new(format!("n{index}"), format!("n{}", index + 1)))
            .collect();
        assert!(check_inv9_delegation_acyclic(&edges).is_ok());
        edges.push(DelegationEdge::new("n100000", "n0"));
        assert!(check_inv9_delegation_acyclic(&edges).is_err());
    }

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
