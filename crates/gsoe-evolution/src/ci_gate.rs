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

mod cargo;
mod gate;
mod inv9;
mod materialize;
mod mock;
mod sandbox_exit;
mod supervise;

pub use gate::{
    CargoCiGate, CiCoverage, CiFailure, CiFailureKind, CiGate, CiGateError, CiGateResult,
};
pub use inv9::{check_inv9_delegation_acyclic, DelegationEdge};
pub use materialize::{CandidateBinding, CandidateCiEvidence, SpecDigest, WorkspaceRevision};
pub use mock::MockCiGate;
// W-V8 P6:ci_gate 沙箱出口策略的**唯一公开审计面**(非新模块路径)。
// WHY 公开:安全策略必须可被 crate 外机器审计;它是「策略不降级」硬锁的唯一来源。
// W-V8 Phase 3b:追加 env 白名单常量 —— 同一理由(机器可审计),且 G7/G8 集成测试
// 需要按**同一份**白名单重建沙箱,不得在测试里复制第二份清单。
pub use sandbox_exit::{ci_gate_sandbox_policy, CI_GATE_SANDBOX_ENV_ALLOWLIST};
