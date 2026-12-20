//! CRATE-CONTRACT BEGIN
//! LAYER:    L4
//! ROLE:     零信任执行核心 — SecCore
//! BACKEND:  fs
//! PRODUCERS: 4 AsaIntervention,AuditLogged,SandboxViolation,SecurityInterceptionReported
//! CONSUMERS: 5 chimera-cli,gqep-executor,gsoe-evolution,nexus-hook,pvl-layer
//! MATURITY: TRUE
//! CRATE-CONTRACT END
//! 零信任执行核心 — SecCore
//!
//! 基于 gVisor + seccomp 的沙箱化命令执行(Linux 生产环境),
//! Windows/macOS 降级为进程隔离 + 白名单模拟层(见 ADR-001)。
//!
//! 对应架构层:L4 Security
//! 对应尸检教训:
//! - Claude CVE-2026-35022:命令注入($(...)、|、;、&&)
//! - 环境变量泄露:SECRET/KEY/TOKEN/PASSWORD 明文传递
//! - 权限提升:sudo/su 未授权提权
//! - 审计篡改:日志可被静默修改
//!
//! 四层防御:
//! 1. 静态分析(`policy::validate_command`):拦截注入/越权/逃逸/泄露/篡改/滥用
//! 2. 环境过滤(`policy::validate_env`):拦截 SECRET/KEY/TOKEN 泄露
//! 3. 沙箱执行(`sandbox::Sandbox`):进程隔离(Windows 降级)/gVisor(Linux)
//! 4. 审计记录(`audit::AuditChain`):SHA-256 Merkle 链,不可篡改
//! 5. ASA 审计(`asa::AsaAuditor`):基于规则的实时评分,干预分级时发布 `AsaIntervention` 事件
//! 6. 高危操作强制升级通道(`escalation::EscalationHandler`,D6 修复):
//!    `risk_score ∈ [71,90]` 强制 Parliament 辩论;`risk_score ∈ [91,100]` 拒绝执行并升级人工
//!
//! # 设计文档落层偏差记录(L4 深度优化)
//! 设计文档 §9.2 将两项列为 L4 优化方向,实际按依赖铁律落层如下:
//! - §9.2 问题 1(AutoBuilder 环境构建验证)→ L7 `pvl-layer/src/auto_builder.rs`
//! - §9.2 问题 2(输出校验 D6 契约)→ L0 `nexus-contracts/harness_dimensions.rs`
//!   (D6 OutputProcessingContract)+ 本 crate command_validator.rs(L0 trait 实现)
//!
//! seccore 保持纯安全职责:沙箱/审计/衰减/零孤儿,不承载构建验证与输出契约。
//!
//! # Phase 4 新增模块(v3.4.0 §9)
//! - §9.3 错误签名提取(error_signature_collector.rs,5 正则模式 + SHA-256 哈希;
//!   W3-B/L4 第二波 2026-11-22 起为自由函数面 compute_error_hash + extract——
//!   频率聚类状态机零生产消费者已退役,ErrorSignatureMatched 随之无生产发布路径;
//!   该事件于 ADR-333 前批 U3(2026-11-22,用户书面授权)六锁整面退役,原实态
//!   登记行已随变体删除从 event_ownership_baseline.txt 移除)
//! - §9.3 六类状态反馈集成器(execution_feedback.rs,ExecutionFeedbackIntegrator
//!   纯函数,铁律8 全链路追踪)
//!
//! # 快速示例
//! ```no_run
//! use seccore::{Command, Sandbox};
//!
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let mut sandbox = Sandbox::with_default_policy();
//! let cmd = Command::new("ls").arg("-la");
//! let result = sandbox.audit_and_execute(cmd).await?;
//! println!("exit_code={}, audit_hash={}", result.exit_code, result.audit_hash);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::all)]

pub mod asa;
pub mod asa_ppo;
pub mod asa_score_fusion;
pub mod audit;
/// ADR-054 决策 3(P9-T4):L0 CommandValidator trait 的 seccore 实现(parliament 注入载体)
pub mod command_validator;
pub mod error;
/// Phase 4 §9.3:错误签名提取(OpenMLE 结构化收集 + SHA-256 哈希;W3-B 后为自由函数面)
pub mod error_signature_collector;
pub mod escalation;
/// P3-T4: execpolicy 命令分类规则引擎（v4.0 WI-23,ADR-147;W3-B/L4 第二波删六模式
/// 映射 ModePolicy/ScopeSpec 与单次提权 SingleUseToken——零生产消费者,见模块头）
pub mod execpolicy;
/// Phase 4 §9.3:六类状态反馈集成器(ExecutionFeedbackIntegrator 纯函数,铁律8)
pub mod execution_feedback;
/// gVisor runsc 运行时检测与子进程启动(ADR-001)
pub mod gvisor;
/// §16.5(Phase 10 Wave 6):沙箱拦截率统计(真实采集,误拦截率 v4.0 预留)
pub mod interception_stats;
/// P2-T7: OS 级沙箱后端（v4.0 WI-14,四后端三档 + snapshot/fork/restore）
///
/// 后端降级链 Seatbelt→Landlock→Bwrap→ProcessFence;Windows 实现 ProcessFence
/// （命令校验 + 逃逸静态拒绝,决策级快照）;进程级快照由 Linux/macOS CI 承接。
pub mod os_backend;
pub mod policy;
pub mod rl_security;
pub mod sandbox;
pub mod types;

// === 公开 API 导出 ===
pub use asa::{AsaAuditor, AsaConfig, AuditResult, InterventionAction, OperationAuditInput};
pub use asa_ppo::PpoCritic;
pub use asa_score_fusion::ScoreFusion;
pub use audit::{
    AuditBlock, AuditChain, AuditRecordStatus, DecisionChainBuilder, DecisionStep,
    DecisionStepType, RecordId,
};
// ADR-054 决策 3(P9-T4):L0 CommandValidator trait 实现(供 L8 parliament 注入)
pub use command_validator::SecCoreCommandValidator;
pub use error::SecCoreError;
// P3-T4: execpolicy 公开 API（WI-23）
pub use escalation::{DefaultEscalationHandler, EscalationHandler};
pub use execpolicy::{DecisionStats, ExecPolicy, ExecPolicyRule, PolicyAction, RulePattern};
pub use gvisor::GvisorRuntime;
// ADR-331 W-L4-3: merkle.rs 已退役——4 个 spec 完整性校验函数全仓零消费者
// （唯一域内命中为 fuzz harness_spec_parse 对 harness spec 自身
// canonical_merkle_input() 方法的引用,与本模块无关）;审计链 Merkle 能力
// 由 audit.rs::AuditChain 承载,不受本删除影响（红线:审计链完整性不可篡改）
pub use policy::{
    validate_command, validate_command_verdict, validate_env, BlockedPattern, CommandPolicy,
    EnvPolicy,
};
// polish-v2.7 P1-4: 不可学习安全红线常量表(ADR-049 决策 3,AEGIS/Variant 审议否决依据)
pub use policy::UNLEARNABLE_SECURITY_RULES;
pub use sandbox::Sandbox;
// W-V8 前置:spawn 风格入口的两个公开类型(策略判决 + env 白名单 + 可监管子进程句柄)
pub use sandbox::{SandboxStdio, SandboxedChild};
// §16.5(Phase 10 Wave 6):沙箱拦截率周期报告器(真实采集,组合根装配)
pub use sandbox::spawn_interception_reporter;
// §16.5(Phase 10 Wave 6):拦截率统计器(原子计数,可独立采样)
pub use interception_stats::InterceptorStats;
// ADR-330 W-A（2026-11-21）: sandbox_wasm.rs（SandboxBackend/WasmSandbox）与
// paddock_sandbox.rs（Paddock 9 类型）随双死面退役——SandboxBackend 声称的
// audit_and_execute 分发从未兑现（sandbox.rs 零 backend 引用）,wasmtime PoC
// 退役记录见 ADR-035 修订节。
pub use types::{
    AttackType, Command, CommandSpec, EscalationTier, ExecutionResult, GvisorConfig, RiskLevel,
};

// === Phase 4 L4 安全层新增组件导出(v3.4.0 §9) ===
// §9.3 错误签名提取(W3-B/L4 第二波 2026-11-22:状态机 ErrorSignatureCollector 退役,
// 保留自由函数面 compute_error_hash[pvl-layer 生产消费] + extract[纯函数])
pub use error_signature_collector::{compute_error_hash, extract};
// §9.3 六类状态反馈集成器(ExecutionFeedbackIntegrator 纯函数,铁律8)
pub use execution_feedback::ExecutionFeedbackIntegrator;
// ADR-330 W-A: paddock_sandbox 9 类型随死面退役（全仓零引用,唯一仓内调用者
// ProcessSandboxRuntime 是 Sandbox 执行链尾,同批退场）。
