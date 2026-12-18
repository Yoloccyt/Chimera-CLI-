//! 沙箱执行 — 零信任沙箱的核心执行层
//!
//! 对应尸检教训:
//! - Claude Code 命令直接在用户 shell 执行,无隔离
//! - 审计日志在执行后才记录,可被绕过
//!
//! 跨平台策略(WHY):
//! - **Linux 生产环境**:应通过 gVisor(runsc)运行时 + seccomp 过滤器启动子进程,
//!   实现内核级隔离与系统调用过滤。gVisor 拦截系统调用,seccomp 限制调用集合。
//! - **Windows/macOS 降级**:无 gVisor/seccomp 等效物,降级为"进程隔离 + 白名单"
//!   模拟层。用 `tokio::process::Command` 直接执行,依赖策略层的静态分析拦截
//!   危险命令。这是**降级方案**,安全性弱于 Linux 生产环境。
//! - **ADR-001**:沙箱运行时选择 gVisor,Linux 优先。
//!
//! 四层防御(对应架构红线):
//! 1. 静态分析(validate_command):拦截注入/越权/逃逸/泄露/篡改
//! 2. 环境过滤(validate_env):拦截 SECRET/KEY/TOKEN 泄露
//! 3. 沙箱执行(execute_in_sandbox):进程隔离(Windows 降级)/gVisor(Linux)
//! 4. 审计记录(audit_chain.append):SHA-256 Merkle 链,不可篡改

use std::collections::{HashMap, HashSet};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use event_bus::EventBus;
use nexus_events::{EventMetadata, NexusEvent};
use sha2::{Digest, Sha256};
use tokio::process::Command as TokioCommand;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::asa::{AsaAuditor, OperationAuditInput};
use crate::audit::{AuditChain, AuditRecordStatus, DecisionChainBuilder, RecordId};
use crate::error::SecCoreError;
use crate::escalation::{DefaultEscalationHandler, EscalationHandler};
use crate::gvisor::GvisorRuntime;
// §16.5(Phase 10 Wave 6):沙箱拦截率统计(真实采集)
use crate::interception_stats::InterceptorStats;
use crate::policy::{validate_command, validate_env, CommandPolicy, EnvPolicy};
use crate::types::{Command, CommandSpec, EscalationTier, ExecutionResult};

/// 单条输出流的有界读取上限 —— **1 MiB**。
///
/// WHY 1 MiB:与 L5 `ci_gate/supervise.rs` 的 `MAX_CHILD_OUTPUT_BYTES` **同值**
/// (该常量正是 ADR-373 DEC-L5-105 缺口 1 里「切执行沙箱后会消失的那道保护」)。
/// 沙箱执行路径此前用 `read_to_end` **无界**收集,失控命令可把宿主内存吃满
/// (F-002 同族 DoS 面)。
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// 受管执行任务的产出 —— `std::process::Output` + 有界读取的截断标记。
///
/// WHY 不复用裸 `Output`:`std::process::Output` 没有承载「被截断」的位置,
/// 而**静默截断**会让调用方把「输出不全」误判成「输出完整」。
struct CollectedOutput {
    /// 子进程退出状态与**已按上限截断**的 stdout/stderr 字节
    output: std::process::Output,
    /// stdout 或 stderr 任一超限即置 `true`
    truncated: bool,
}

type ProcessOutputTask = JoinHandle<std::io::Result<CollectedOutput>>;

/// 有界读取单个输出管道**直到 EOF**。
///
/// 返回 `(已保留字节, 是否被截断)`;已保留字节长度恒 `<= MAX_OUTPUT_BYTES`。
///
/// # WHY 超限后**继续 drain 而不是停止读取**
///
/// 管道写满会让子进程阻塞在 `write` 上,直到沙箱超时才被杀 —— 那会把
/// 「输出过大」伪装成「超时」,既掩盖真实原因,又白耗整个超时窗口。
/// drain 掉超限部分同时保住内存上界与子进程正常退出。
///
/// # WHY 不用 `AsyncReadExt::take`
///
/// `take(n)` 读满 n 字节即**停止读取**,正是上面那个死锁面。
async fn read_bounded<R>(reader: &mut R, buf: &mut Vec<u8>) -> std::io::Result<bool>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        let room = MAX_OUTPUT_BYTES.saturating_sub(buf.len());
        if n <= room {
            buf.extend_from_slice(&chunk[..n]);
        } else {
            // 只保留还能放下的部分,其余继续 drain(见上 WHY)
            buf.extend_from_slice(&chunk[..room]);
            truncated = true;
        }
    }
    Ok(truncated)
}

#[derive(Default)]
struct ActiveProcessRegistry {
    active: Mutex<HashSet<u32>>,
    pending: Mutex<HashMap<u32, ProcessOutputTask>>,
}

/// 当前沙箱降级执行路径启动的本地进程树。
///
/// 执行任务独立持有 child 与输出管道；provider future 被 abort 时任务回到此处
/// 登记，使 cleanup barrier 能先按 `taskkill /T /F` 杀树，再 abort/drain 任务。
#[derive(Clone, Default)]
pub struct ActiveProcesses(Arc<ActiveProcessRegistry>);

impl ActiveProcesses {
    /// 返回当前仍待回收的 PID 快照。
    #[must_use]
    pub fn ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .0
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .copied()
            .collect();
        ids.sort_unstable();
        ids
    }

    fn start(&self, pid: u32, task: ProcessOutputTask) -> ActiveProcessLease {
        self.0
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(pid);
        ActiveProcessLease {
            pid,
            registry: self.clone(),
            task: Some(task),
        }
    }

    fn finish(&self, pid: u32) {
        self.0
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&pid);
    }

    fn restore(&self, pid: u32, task: ProcessOutputTask) {
        self.0
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(pid, task);
    }

    async fn drain(&self, pid: u32) -> Result<(), SecCoreError> {
        let task = self
            .0
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&pid);
        let Some(task) = task else {
            return Err(SecCoreError::SandboxError(format!(
                "进程 {pid} 未处于可回收状态"
            )));
        };
        task.abort();
        let result = task.await;
        self.finish(pid);
        match result {
            Ok(_) => Ok(()),
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(SecCoreError::SandboxError(format!(
                "进程 {pid} 的受管执行任务异常退出: {error}"
            ))),
        }
    }
}

/// 外层执行 future 的取消安全租赁；Drop 把仍在运行的执行任务交还登记表。
struct ActiveProcessLease {
    pid: u32,
    registry: ActiveProcesses,
    task: Option<ProcessOutputTask>,
}

impl ActiveProcessLease {
    async fn wait(&mut self) -> Result<std::io::Result<CollectedOutput>, SecCoreError> {
        let task = self
            .task
            .as_mut()
            .ok_or_else(|| SecCoreError::SandboxError("进程执行任务已结束".to_string()))?;
        let result = task.await;
        self.task = None;
        self.registry.finish(self.pid);
        result.map_err(|error| SecCoreError::SandboxError(format!("进程执行任务异常退出: {error}")))
    }

    async fn abort_and_drain(&mut self) -> Result<(), SecCoreError> {
        let Some(task) = self.task.take() else {
            return Ok(());
        };
        task.abort();
        let result = task.await;
        self.registry.finish(self.pid);
        match result {
            Ok(_) => Ok(()),
            Err(error) if error.is_cancelled() => Ok(()),
            Err(error) => Err(SecCoreError::SandboxError(format!(
                "进程 {} 的受管执行任务异常退出: {error}",
                self.pid
            ))),
        }
    }
}

impl Drop for ActiveProcessLease {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            self.registry.restore(self.pid, task);
        }
    }
}

/// 零信任沙箱 — 封装策略、环境策略与审计链,提供统一的执行入口。
///
/// 所有外部命令必须经 `Sandbox::audit_and_execute` 执行,
/// 确保经过四层防御:静态分析 → 环境过滤 → 沙箱执行 → 审计记录。
pub struct Sandbox {
    /// 命令策略(白名单 + 拦截模式)
    pub policy: CommandPolicy,
    /// 环境变量策略(白名单 + 敏感模式)
    pub env_policy: EnvPolicy,
    /// 审计链(SHA-256 Merkle 链)
    pub audit_chain: AuditChain,
    /// 沙箱执行超时 — 防止恶意命令(如 `sleep infinity`)永久阻塞,导致 DoS (F-002)。
    ///
    /// WHY: 无超时限制时,恶意命令可永久阻塞子进程,耗尽调度资源造成 DoS。
    /// 默认 30 秒,可通过 `with_timeout` 按场景调整(如长命令设为 5 分钟)。
    pub timeout: Duration,
    /// 高危操作升级处理器(`risk_score ∈ [71,90]` 时调用)。
    ///
    /// WHY D6 修复: seccore 位于 L4,parliament 位于 L8,依赖铁律禁止 L4 → L8。
    /// 通过 trait 注入,上层(chimera-cli / quest-engine)注入实际 Parliament 实现,
    /// seccore 仅定义契约。默认为 `DefaultEscalationHandler`(拒绝所有 Parliament 档操作,
    /// 强制调用方显式配置真实 handler,避免"忘记配置"导致高危操作静默执行)。
    escalation_handler: Box<dyn EscalationHandler>,
    /// ASA 审计器 — 可选,配置后对 Parliament 档操作做前置实时审计(P1-W3.2 / D6 修复)。
    ///
    /// WHY: spec.md D6 修复要求高危操作(risk_score ∈ [71,90])前置实时审计。
    /// ASA 审计在 `escalation_handler.parliament_debate()` **之前**执行:
    /// - ASA Block → 返回 `AsaBlocked` 错误,Parliament 辩论被跳过(事中拦截优先)
    /// - ASA Allow/Warn → 继续进入 Parliament 辩论(handler 决定是否批准)
    /// - 未配置(None)→ 直接进入 Parliament 辩论(回退到 P1-W3.1 既有行为)
    ///
    /// ReadOnly/Normal/EscalateToHuman 档不触发 ASA(快速路径,零开销)。
    asa_auditor: Option<AsaAuditor>,
    /// 是否启用 gVisor 内核级隔离 — Linux 上默认启用,非 Linux 平台自动降级为进程隔离。
    ///
    /// WHY: gVisor(runsc) 提供内核级系统调用拦截与 seccomp 过滤,是 Linux 生产环境
    /// 的推荐沙箱运行时(ADR-001)。非 Linux 平台(Windows/macOS)无等效物,需降级为
    /// `tokio::process::Command` 进程隔离。调用方可通过 `with_gvisor(false)` 显式禁用
    /// (如测试环境或无需内核隔离的受控场景)。
    ///
    /// 默认 `true` — Linux 上启用 gVisor 隔离,非 Linux 平台 `execute_in_sandbox()`
    /// 内部自动降级(不需调用方感知)。
    pub use_gvisor: bool,
    /// gVisor 运行时实例 — 封装 runsc 路径检测与子进程启动(Task 12)。
    ///
    /// WHY: `use_gvisor=true` 仅表示"意图启用",实际是否可用取决于:
    /// 1. 当前平台是否为 Linux
    /// 2. runsc 二进制是否存在且可执行
    ///
    /// 运行时实例在 `execute_in_sandbox()` 中被检测,不可用时自动降级。
    ///
    /// 默认 `None` — 调用方通过 `with_gvisor_runtime()` 或 `with_gvisor_config()`
    /// 注入运行时实例。未注入时即使 `use_gvisor=true` 也会降级为进程隔离。
    gvisor_runtime: Option<GvisorRuntime>,
    /// 事件总线(可选)— 注入后沙箱违规拦截路径发布 SandboxViolation 事件(P2-4)
    ///
    /// WHY Option 而非必填:与 `AsaAuditor::new()` 保留私有总线不同,Sandbox 有
    /// 63+ 处测试调用点(`with_default_policy()`),默认 None 时发布静默跳过,
    /// 既有测试零改动。生产代码通过 `with_event_bus` 注入共享总线,
    /// 复用 asa.rs 的注入模式(L4 → L1 依赖合规)。
    event_bus: Option<EventBus>,
    /// §16.5(Phase 10 Wave 6):拦截率统计(请求/拦截原子计数,周期报告)
    stats: Arc<InterceptorStats>,
    /// 本地降级执行路径的在飞 PID；cleanup barrier 与执行面共享同一登记。
    active_processes: ActiveProcesses,
}

// ============================================================
// 升级通道处理结果枚举
// ============================================================

/// 升级通道处理结果 — `handle_escalation` 的返回值(P2-1 提取)。
///
/// WHY: 封装 `audit_and_execute` 步骤3中升级通道的三种分档决策结果,
/// 使调用方能通过 match 清晰处理"继续执行"与"拒绝返回"两种路径。
enum EscalationOutcome {
    /// 升级通过，继续执行流程（ReadOnly/Normal 直接执行，或 Parliament 辩论通过）
    Proceed,
    /// 操作被拒绝，含错误原因（EscalateToHuman / ASA Block / Parliament 否决）
    Rejected(SecCoreError),
}

/// 策略判决通过后的产物 — `authorize_command` 的返回值。
///
/// WHY 结构体而非元组:两个入口都要用到 `spec` / `is_high_risk` / `decision_builder`
/// 三者,元组会让「哪个是哪个」在调用点变成位置猜测;结构体字段名即文档。
struct AuthorizedCommand {
    /// 步骤 1-2 产出的安全命令规格(env 已过白名单)
    spec: CommandSpec,
    /// 是否 Parliament / EscalateToHuman 档(决定执行后是否补决策链)
    is_high_risk: bool,
    /// pre-execution 决策链构建器(高危路径已含 Proposal / AsaAudit / Debate / Confession)
    decision_builder: DecisionChainBuilder,
}

/// spawn 风格入口的 stdio 模式(W-V8 前置:spawn API)。
///
/// WHY 需要可配置:`ci_gate/supervise.rs` 的「进程树 kill」类调用需要**继承**
/// 父进程 stdio(输出直接进调用方终端/日志),而判决/收集类调用需要管道捕获。
/// 固定成一种会让另一类调用要么拿不到输出、要么把沙箱输出与宿主输出混在一起。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxStdio {
    /// 管道捕获:调用方经 `SandboxedChild::take_stdout` / `take_stderr` 自取
    Piped,
    /// 继承父进程 stdio:子进程输出直接写入宿主的 stdout/stderr
    Inherit,
}

/// 可监管的沙箱子进程句柄(W-V8 前置:spawn API)。
///
/// # WHY 是一个薄封装而不是裸 `tokio::process::Child`
///
/// 调用方拿裸 `Child` 后,进程树回收要自己重新拼一遍
/// (`taskkill /PID … /T /F` / `kill -KILL -<pid>`),那正是本波次要收敛的
/// 「回收语义散落在调用点」问题。封装后 `kill_process_tree()` 是唯一回收口,
/// 且与 `cleanup_active_processes()` / 超时路径**同源**。
///
/// # WHY 不登记进 `active_processes`
///
/// 该登记表存的是「受管执行任务」(`JoinHandle`,即跑到底 + 内部超时的形态)。
/// spawn 入口的生命周期**由调用方拥有**,登记进去会让 `cleanup_active_processes()`
/// 拿到一个它无法 drain 的条目(`drain` 会因不在 `pending` 而报 `Err`)。
/// 调用方须自行在本句柄上 `kill_process_tree()`。
#[derive(Debug)]
pub struct SandboxedChild {
    child: tokio::process::Child,
}

impl SandboxedChild {
    /// 子进程 PID(`spawn` 后立即可用;`None` 仅在进程已退出且句柄被回收时出现)。
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// 取走 stdout 管道(`SandboxStdio::Piped` 时有值;`Inherit` 时恒为 `None`)。
    pub fn take_stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.stdout.take()
    }

    /// 取走 stderr 管道(语义同 `take_stdout`)。
    pub fn take_stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.child.stderr.take()
    }

    /// 等待子进程退出,返回退出状态。
    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    /// 终止**直接**子进程(不含孙进程;整棵树请用 `kill_process_tree`)。
    pub async fn kill(&mut self) -> std::io::Result<()> {
        self.child.kill().await
    }

    /// 终止**整棵进程树**(与超时路径 / `cleanup_active_processes` 同源实现)。
    ///
    /// 失败即 `Err`:零信任下不得谎报「已回收」。
    pub async fn kill_process_tree(&mut self) -> Result<(), SecCoreError> {
        let pid = self
            .child
            .id()
            .ok_or_else(|| SecCoreError::SandboxError("子进程已退出,无 PID 可回收".to_string()))?;
        kill_process_tree(pid).await
    }
}

impl Sandbox {
    /// 取回在飞本地进程登记句柄；执行期间读取无需等待沙箱租赁。
    #[must_use]
    pub fn active_processes(&self) -> ActiveProcesses {
        self.active_processes.clone()
    }

    /// 回收 abort 后仍登记的本地进程树。
    ///
    /// 跨平台同口径:先按 PID 终止**整棵进程树**,再 drain 掉受管执行任务。
    /// Windows 走 `taskkill /PID <pid> /T /F`,非 Windows 走 `kill -KILL -<pid>`
    /// (负 PID = 进程组,依赖路径 B 的 `process_group(0)`)。
    ///
    /// 任一 PID 无法确认终止即返回错误,调用方必须把 cleanup 状态降为 `Unknown`。
    ///
    /// # WHY 非 Windows 不再直接 `Err`(W-V8 前置 ④)
    ///
    /// 旧实现 `#[cfg(not(windows))]` 直接返回 `SandboxError`,等于在非 Windows
    /// 上**放弃**进程树回收:取消路径(外层 future 被 abort)会泄漏整棵进程树。
    /// 现改为与 Windows 同语义的真实回收 —— 能确认终止才返回 `Ok`。
    pub async fn cleanup_active_processes(&self) -> Result<usize, SecCoreError> {
        let pids = self.active_processes.ids();
        if pids.is_empty() {
            return Ok(0);
        }
        let count = pids.len();
        for pid in pids {
            kill_process_tree(pid).await?;
            self.active_processes.drain(pid).await?;
        }
        Ok(count)
    }

    /// 创建沙箱,携带指定的命令策略与环境变量策略。
    ///
    /// 默认超时 30 秒(防止恶意命令永久阻塞),可用 `with_timeout` 调整。
    /// 默认升级处理器为 `DefaultEscalationHandler`(拒绝 Parliament 档操作),
    /// 可用 `with_escalation_handler` 注入实际 Parliament 实现。
    pub fn new(policy: CommandPolicy, env_policy: EnvPolicy) -> Self {
        Self {
            policy,
            env_policy,
            audit_chain: AuditChain::new(),
            timeout: Duration::from_secs(30),
            escalation_handler: Box::new(DefaultEscalationHandler),
            asa_auditor: None,
            use_gvisor: true,
            gvisor_runtime: None,
            event_bus: None,
            stats: Arc::new(InterceptorStats::new()),
            active_processes: ActiveProcesses::default(),
        }
    }

    /// 创建使用默认安全策略的沙箱。
    pub fn with_default_policy() -> Self {
        Self::new(CommandPolicy::default_secure(), EnvPolicy::default_secure())
    }

    /// 链式设置沙箱执行超时(F-002)。
    ///
    /// WHY: 不同场景命令耗时差异大,需可配置超时。短命令设小超时快速失败,
    /// 长命令(如构建)设大超时避免误杀。默认 30 秒。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 链式设置升级处理器 — 注入 Parliament 辩论实现(D6 修复)。
    ///
    /// WHY: 默认 `DefaultEscalationHandler` 会拒绝所有 Parliament 档操作
    /// (`risk_score ∈ [71,90]`),强制调用方显式注入实际 handler。
    /// 上层(chimera-cli / quest-engine)负责构造 Parliament 实现并注入,
    /// 避免 seccore 直接依赖 L8 的 parliament crate(违反依赖铁律)。
    pub fn with_escalation_handler(mut self, handler: Box<dyn EscalationHandler>) -> Self {
        self.escalation_handler = handler;
        self
    }

    /// 链式设置 ASA 审计器 — 配置后对 Parliament 档操作做前置实时审计(P1-W3.2 / D6 修复)。
    ///
    /// WHY: spec.md D6 修复要求高危操作(risk_score ∈ [71,90])在 Parliament 辩论前
    /// 先经 ASA 实时审计。ASA Block 时操作被拦截不进入辩论;Allow/Warn 时继续辩论。
    /// 未调用此方法时 `asa_auditor` 为 `None`,回退到 P1-W3.1 既有行为(直接辩论)。
    ///
    /// 注意:`AsaAuditor` 由 Sandbox 拥有(非 Arc 共享)。如需执行后访问审计器做
    /// 反馈闭环(record_success/record_failure),请通过 `asa_auditor()` getter 获取引用。
    pub fn with_asa_auditor(mut self, auditor: AsaAuditor) -> Self {
        self.asa_auditor = Some(auditor);
        self
    }

    /// 链式注入事件总线 — 沙箱违规时发布 SandboxViolation 事件(P2-4)
    ///
    /// WHY:复用 asa.rs 的 EventBus 注入 + publish_blocking 模式。
    /// EventBus 内部为 Arc,Clone 廉价;生产代码注入共享总线使违规可被
    /// quest-engine/L9 订阅者感知并中止/告警 Quest(§6.2 安全事件观测)。
    pub fn with_event_bus(mut self, bus: EventBus) -> Self {
        // WS-4B:审计链共享同一总线,使审计记录完成时发布 AuditLogged 事件
        self.audit_chain = self.audit_chain.with_event_bus(bus.clone());
        self.event_bus = Some(bus);
        self
    }

    /// 发布 SandboxViolation 事件(P2-4)— 违规路径统一出口
    ///
    /// WHY publish_blocking:`audit_and_execute` 错误路径在返回前同步调用,
    /// 用 event-bus 官方同步 API(与 asa.rs 一致);未注入 EventBus 时
    /// 静默跳过(向后兼容,既有测试零改动)。发布失败仅 warn 不上抛——
    /// 违规拦截的主语义是"拒绝执行",事件发布是观测增强。
    fn publish_violation(&self, violation_type: &str, detail: String) {
        if let Some(bus) = &self.event_bus {
            let event = NexusEvent::SandboxViolation {
                metadata: EventMetadata::new("seccore"),
                violation_type: violation_type.to_string(),
                detail,
            };
            if let Err(e) = bus.publish_blocking(event) {
                tracing::warn!(error = %e, "发布 SandboxViolation 事件失败");
            }
        }
    }

    /// 链式设置是否启用 gVisor 内核级隔离 — 为 gVisor 集成做准备(Task 10)。
    ///
    /// WHY: Linux 生产环境推荐启用 gVisor(runsc) 实现内核级系统调用拦截与 seccomp
    /// 过滤(ADR-001)。调用方可通过 `with_gvisor(false)` 显式禁用,适用场景:
    /// - 测试环境(无需真实内核隔离,快速验证)
    /// - 非 Linux 平台(无 gVisor 等效物,自动降级为进程隔离)
    /// - 受控内网环境(已通过其他手段保证安全)
    ///
    /// 默认 `true`(Linux 上启用 gVisor 隔离,非 Linux 平台自动降级)。
    pub fn with_gvisor(mut self, enabled: bool) -> Self {
        self.use_gvisor = enabled;
        self
    }

    /// 链式注入 gVisor 运行时实例 — 为 gVisor 集成做准备(Task 12)。
    ///
    /// WHY: `GvisorRuntime` 封装 runsc 路径检测与子进程启动逻辑,
    /// 注入后 `execute_in_sandbox()` 在 Linux 平台且 runsc 可用时
    /// 通过 gVisor 执行命令,否则降级为进程隔离。
    ///
    /// 调用方通常使用 `with_gvisor_config()` 便捷方法,由 `GvisorRuntime::detect()`
    /// 自动检测 runsc 路径。此方法适用于需要自定义 `GvisorRuntime` 的场景(如测试 mock)。
    pub fn with_gvisor_runtime(mut self, runtime: GvisorRuntime) -> Self {
        self.gvisor_runtime = Some(runtime);
        self
    }

    /// 链式配置 gVisor — 从 `GvisorConfig` 自动检测 runsc 并注入运行时(Task 12)。
    ///
    /// WHY: 便捷方法,封装 `GvisorRuntime::detect()` 调用。
    /// 调用方只需提供 `GvisorConfig`,无需手动构造 `GvisorRuntime`。
    /// runsc 不可用时 `gvisor_runtime` 保持 `None`,`execute_in_sandbox()`
    /// 自动降级为进程隔离。
    ///
    /// # 参数
    /// - `config`: gVisor 配置(含 runsc_path 等)
    pub fn with_gvisor_config(mut self, config: &crate::types::GvisorConfig) -> Self {
        if let Some(runtime) = GvisorRuntime::detect(&config.runsc_path) {
            self.gvisor_runtime = Some(runtime);
        }
        self
    }

    /// 获取 ASA 审计器引用 — 用于执行后反馈闭环(record_success/record_failure)。
    ///
    /// WHY: `audit_and_execute()` 内部对 Parliament 档调用 ASA 审计,但不会自动
    /// 调用 record_success/record_failure(因为成功/失败需调用方根据业务语义判断)。
    /// 上层调用方执行后可通过此 getter 获取审计器,按结果更新历史失败率。
    pub fn asa_auditor(&self) -> Option<&AsaAuditor> {
        self.asa_auditor.as_ref()
    }

    /// §16.5(Phase 10 Wave 6):拦截率统计只读快照 `(total, blocked, rate)`
    ///
    /// 真实采集:总请求数在 `audit_and_execute` 入口递增,拦截数在任一
    /// 防御层拒绝时递增。误拦截率需人工真值标注,标注 v4.0 预留(不假采集)。
    pub fn interception_stats(&self) -> (u64, u64, f64) {
        let (total, blocked) = self.stats.snapshot();
        (total, blocked, self.stats.interception_rate())
    }

    /// §16.5(Phase 10 Wave 6):拦截统计器 Arc 引用(供周期报告器共享采样)
    pub fn interception_stats_handle(&self) -> Arc<InterceptorStats> {
        Arc::clone(&self.stats)
    }

    /// 审计并执行命令 — 零信任四层防御的统一入口。
    ///
    /// 执行流程(N5 修复 + D6 修复 + P1-W3.2 ASA 前置审计 + P1-W3.3 决策链上链):
    /// 1. `validate_command`:静态分析,拦截注入/越权/逃逸/泄露/篡改/滥用
    /// 2. `validate_env`:环境变量过滤,拦截 SECRET/KEY/TOKEN 泄露
    /// 3. **escalation check (D6 修复 + P1-W3.2 + P1-W3.3)**:按 `risk_score` 分档处理
    ///    - `EscalateToHuman` (91-100):拒绝执行,决策链 [Proposal, Result(rejected)] 上链
    ///    - `Parliament` (71-90):
    ///      - a. 若配置了 `asa_auditor`,先做 ASA 前置实时审计(P1-W3.2)
    ///        - ASA Block → 返回 `AsaBlocked`,决策链 [Proposal, Result(rejected)] 上链
    ///        - ASA Allow/Warn → AsaAudit 步骤加入决策链,继续
    ///      - b. 调用 `escalation_handler.parliament_debate()`
    ///        - 通过 → Debate(approved) + Confession 步骤加入决策链,继续
    ///        - 否决 → 决策链 [Proposal, (AsaAudit), Debate(rejected), Result(rejected)] 上链
    ///    - `ReadOnly`/`Normal`:直接执行(决策链为空,向后兼容)
    /// 4. `audit_chain.append_intent_with_chain`(高危)/`append_intent`(低危):
    ///    **执行前**记录 Intent 审计块(关闭 N5 漏洞,P1-W3.3 携带 pre-execution 决策链)
    /// 5. `execute_in_sandbox`:进程隔离执行(Windows 降级 / Linux gVisor)
    ///    - P1-W3.3 子步骤:执行后 `extend_decision_chain` 补充 Execution + Result 步骤(仅高危)
    /// 6. `audit_chain.update_status`:执行后更新为 Executed/Failed
    ///
    /// WHY(N5 修复): 原实现步骤4在步骤5之后(后置 append),若执行成功但 append
    /// 失败则无审计痕迹。改为 pre-execution 模式:执行前先写 Intent,即使后续
    /// 崩溃也有意图痕迹;执行失败也更新为 Failed,保持审计链完整。
    ///
    /// WHY(D6 修复): escalation check 位于 `validate_env` 之后、`append_intent` 之前:
    /// - handler 调用前 spec 已通过完整校验(注入/越权/逃逸/泄露/滥用/环境变量),
    ///   Parliament 辩论基于已验证的安全命令规格,不暴露未校验的攻击向量。
    ///
    /// WHY(P1-W3.2 ASA 前置审计): spec.md D6 修复要求高危操作(risk_score ∈ [71,90])
    /// 在 Parliament 辩论前先经 ASA 实时审计。ASA Block 时操作被拦截不进入辩论(事中
    /// 拦截优先,避免危险操作触发 Parliament 资源浪费)。ReadOnly/Normal 档不触发 ASA
    /// (零开销快速路径)。
    ///
    /// WHY(P1-W3.3 决策链上链): spec.md:206 要求高危操作的完整决策链
    /// (提案→辩论→自白→执行→结果)全量上 Merkle 审计链,支持事后完整重放。
    /// 决策链分两阶段记录:N5 pre-execution audit 模式要求执行前先写 Intent,
    /// 故 pre-execution 步骤(Proposal/AsaAudit/Debate/Confession)在步骤4写入,
    /// post-execution 步骤(Execution/Result)在步骤5a 通过 `extend_decision_chain` 补充。
    /// 拒绝路径(EscalateToHuman/ASA Block/Parliament 否决)也上链,消除审计盲区。
    /// `decision_chain` 纳入 `merkle_root` 计算,篡改任意步骤被 `verify()` 检测。
    ///
    /// # 参数
    /// - `command`:原始命令(不可信,需经策略校验)
    ///
    /// # 返回
    /// - `Ok(ExecutionResult)`:执行成功,携带退出码、输出、审计哈希
    /// - `Err(SecCoreError::EscalateToHuman)`:`risk_score ≥ 91`,操作被拒绝升级人工
    /// - `Err(SecCoreError)`:任一防御层拦截、Parliament 否决或执行失败
    ///
    /// # P1-W4.1 tracing 贯穿观测
    /// 顶层 span 携带 `program` / `risk_score` / `tier` 三个核心字段,
    /// 供 efficiency-monitor 与下游订阅者关联同一操作的完整决策链。
    /// `risk_score` 与 `tier` 在函数内部由 `spec` 计算后通过
    /// `Span::current().record()` 填充(instrument fields 不能引用局部变量)。
    #[tracing::instrument(
        skip(self, command),
        fields(
            program = %command.program,
            risk_score,
            tier,
            decision_chain_id = tracing::field::Empty
        )
    )]
    pub async fn audit_and_execute(
        &mut self,
        command: Command,
    ) -> Result<ExecutionResult, SecCoreError> {
        // 步骤 1-3(静态分析 / env 过滤 / 升级通道)—— 与 `audit_and_spawn`
        // **共用同一实现**(见 `authorize_command` 的 WHY:两份安全逻辑 = 一条旁路)。
        let authorized = self.authorize_command(&command)?;
        let spec = authorized.spec;
        let is_high_risk = authorized.is_high_risk;
        let mut decision_builder = authorized.decision_builder;

        info!(
            program = %spec.program,
            risk_level = ?spec.risk_level,
            risk_score = spec.risk_score,
            "命令通过策略校验,进入沙箱执行"
        );

        // 步骤4(N5 修复 + P1-W3.3):pre-execution audit — 执行前记录 Intent(带决策链)
        // WHY: append_intent 失败时 `?` 短路,阻止命令执行,确保无意图无执行
        //      P1-W3.3:高危操作用 append_intent_with_chain 携带 pre-execution 决策链
        let record_id = if is_high_risk {
            let pre_chain = decision_builder.build();
            self.audit_chain
                .append_intent_with_chain(&spec, pre_chain)?
        } else {
            self.audit_chain.append_intent(&spec)?
        };
        // P1-W4.1: record_id 即决策链标识,填充到顶层 span 的 decision_chain_id 字段
        // 供 efficiency-monitor 与 TUI 关联同一操作的完整审计链与 tracing 事件
        tracing::Span::current().record("decision_chain_id", record_id);

        // 步骤5:沙箱执行 — 进程隔离(Windows 降级 / Linux gVisor)
        // W-V8 前置 ⑤:把 `Command.cwd` 透传到执行层(`None` = 既有语义不变)。
        let exec_result = self.execute_in_sandbox(&spec, command.cwd.as_deref()).await;

        // 步骤5b-6(P1-W3.3 + N5 修复):post-execution audit — 补充决策链 + 更新审计状态
        // WHY: P1-W3.3:高危操作补充 Execution + Result 步骤到决策链
        //      N5:无论成功失败都要更新审计链,防止 Intent 记录永久悬挂
        self.post_execution_audit(record_id, &exec_result, is_high_risk);
        exec_result
    }

    /// 步骤 1-3 的**唯一**实现:静态分析 → env 过滤 → 升级通道。
    ///
    /// # WHY 提取成共用方法
    ///
    /// `audit_and_execute`(跑到底 + 内部超时)与 `audit_and_spawn`(spawn 后由调用方
    /// 自行监管超时)是两个入口,但它们的**策略判决必须同口径**。若各写一份,
    /// 「借用入口 / 拥有入口」就各存一份安全逻辑 —— 那正是 ADR-241 D3 明确的旁路
    /// 形态(快路成了旁路)。本方法因此是两个入口的**唯一**判决实现。
    ///
    /// # WHY 不含步骤 4(`append_intent`)
    ///
    /// spawn 入口在返回 `Child` 句柄时尚无执行结果,写 Intent 会留下**永久悬挂**
    /// 的 Intent 记录(N5 修复要防的正是这个)。拒绝路径仍照常上链留痕。
    fn authorize_command(&mut self, command: &Command) -> Result<AuthorizedCommand, SecCoreError> {
        // §16.5(Phase 10 Wave 6):入口记录总请求数(真实采集拦截率分子)
        self.stats.record_request();

        // 步骤1:静态分析 — 拦截注入/越权/逃逸/泄露/篡改/滥用
        // P2-4:错误路径注入 SandboxViolation 发布(违规不再只写 Merkle 审计链)
        let mut spec = match validate_command(command, &self.policy) {
            Ok(spec) => spec,
            Err(SecCoreError::CommandBlocked {
                attack_type,
                detail,
            }) => {
                self.publish_violation(&format!("{attack_type:?}"), detail.clone());
                // C-64a(M49):拦截必须上 Merkle 审计链。在这一步之前只有计数与
                // 可丢的 broadcast 事件 ⇒ 「拒了就无痕」。必须在这里写而不是在
                // `publish_violation` 里写:该方法持 `&self`,而 append_rejection 需 `&mut`。
                // WHY 写失败不替换掉拦截结果:命令已被拒绝执行,这是安全决定;
                //      把 CommandBlocked 降级成 AuditError 会让调用方误判为「策略引擎
                //      故障」而可能重试/绕过。留痕失败的可见性走 warn(与同文件
                //      `:194-196`「未注入 EventBus 时静默跳过、发布失败仅 warn」同一取舍),
                //      并由 C-65 的启动侧 `verify()` 在下一轮暴露块数与拦截计数的偏差。
                if let Err(audit_err) =
                    self.audit_chain
                        .append_rejection(command, &format!("{attack_type:?}"), &detail)
                {
                    warn!(
                        error = %audit_err,
                        "拦截记录写入 Merkle 审计链失败(命令仍按拦截处理)"
                    );
                }
                self.stats.record_blocked();
                return Err(SecCoreError::CommandBlocked {
                    attack_type,
                    detail,
                });
            }
            Err(e) => return Err(e),
        };

        // 步骤2:环境变量过滤 — 拦截 SECRET/KEY/TOKEN 泄露
        let filtered_env = match validate_env(&command.env, &self.env_policy) {
            Ok(filtered) => filtered,
            Err(SecCoreError::EnvVarBlocked { name, pattern }) => {
                self.publish_violation(
                    "env_blocked",
                    format!("env var '{name}' matched pattern '{pattern}'"),
                );
                // C-64a(M49):同上——环境变量过滤拦截也必须在返回前上链。
                // 分类用 `"env_blocked"` 与 publish_violation 里的字面同一口径,
                // 避免观测面与审计面对同一次拦截给出两个不同的原因标签。
                if let Err(audit_err) = self.audit_chain.append_rejection(
                    command,
                    "env_blocked",
                    &format!("env var '{name}' matched pattern '{pattern}'"),
                ) {
                    warn!(
                        error = %audit_err,
                        "环境变量拦截记录写入 Merkle 审计链失败(命令仍按拦截处理)"
                    );
                }
                self.stats.record_blocked();
                return Err(SecCoreError::EnvVarBlocked { name, pattern });
            }
            Err(e) => return Err(e),
        };
        spec.env_whitelist = filtered_env;

        // 步骤3(D6 修复 + P1-W3.3):高危操作强制升级通道 — 按 risk_score 分档处理
        // WHY: 位于 validate_env 之后(已通过完整校验)、append_intent 之前(拒绝意图不污染审计链)
        //      P1-W3.3:高危操作(Parliament/EscalateToHuman)的完整决策链全量上 Merkle 审计链
        let tier = EscalationTier::from_score(spec.risk_score);
        // P1-W4.1: 填充 instrument span 的延迟字段(risk_score / tier 在 spec 校验后才确定)
        // WHY Span::current().record:instrument fields 表达式只能引用函数参数,不能引用
        // 局部变量 `spec.risk_score` / `tier`。声明空占位字段后用 record 填充是 tracing
        // 处理"运行时才能确定的 span 字段"的惯用法,确保 span 元信息完整可用。
        // WHY tracing::field::debug:&tier 是自定义 enum,不满足 tracing::Value 约束,
        // 用 debug() 包装为 Debug Value(?value 是宏语法,record 方法不接受)
        tracing::Span::current()
            .record("risk_score", spec.risk_score)
            .record("tier", tracing::field::debug(&tier));
        let is_high_risk = matches!(
            tier,
            EscalationTier::Parliament | EscalationTier::EscalateToHuman
        );

        // P1-W3.3:高危操作创建决策链构建器,逐步收集决策步骤
        let mut decision_builder = DecisionChainBuilder::new();
        if is_high_risk {
            decision_builder.add_proposal(&spec);
        }

        if let EscalationOutcome::Rejected(e) =
            self.handle_escalation(&spec, tier, &mut decision_builder)
        {
            // §16.5(Phase 10 Wave 6):升级通道拒绝(EscalateToHuman/ASA Block/否决)
            self.stats.record_blocked();
            return Err(e);
        }

        Ok(AuthorizedCommand {
            spec,
            is_high_risk,
            decision_builder,
        })
    }

    /// spawn 风格入口 —— 策略判决 + env 白名单注入 + 返回可监管的子进程句柄。
    ///
    /// # WHY 需要 spawn 风格入口(与 `audit_and_execute` 的职责分工)
    ///
    /// `audit_and_execute` 的语义是「**跑到底** + 沙箱内部超时」:调用方拿不到
    /// `Child`,无法自行监管。而 L5 `ci_gate` 的既有语义是「**spawn → 调用方自行
    /// 超时监管 → 超时杀进程树**」(`ci_gate/cargo.rs` / `ci_gate/supervise.rs`)。
    /// 把两种语义塞进同一个入口,要么让 `ci_gate` 丢掉它的自管超时与流式输出上限,
    /// 要么让 `audit_and_execute` 退化成裸 spawn。
    ///
    /// 本方法因此只做 `audit_and_execute` 的**步骤 1-3(判决)+ env 白名单注入**,
    /// 然后把子进程句柄交还调用方:
    /// - **判决同口径**:与 `audit_and_execute` 共用 `authorize_command`(唯一实现),
    ///   静态分析 / env 过滤 / risk 分档 / ASA 前置审计 / Parliament 辩论全量复用;
    /// - **零 fallback 裸进程**:策略拒绝 / 策略退化 ⇒ 显式 `Err`;判决与 `spawn`
    ///   在同一函数内顺序执行,**不存在**任何「判决失败则跳过校验直接 spawn」的分支;
    /// - **不写 pre-execution Intent**:返回句柄时还没有执行结果,写 Intent 会留下
    ///   永久悬挂记录(N5 修复要防的正是这个);拒绝路径仍照常上链留痕。
    ///
    /// # 隔离边界(必须据实理解,不得当作 `audit_and_execute` 的等价物)
    ///
    /// 本方法走**进程隔离**(与 `execute_in_sandbox` 路径 B 同一形态:策略判决 +
    /// `env_clear()` + 仅注入白名单 env + 独立进程组 + `kill_on_drop`),**不提供**
    /// gVisor 内核级隔离,也**不声称**提供。调用方须据此评估其风险模型。
    ///
    /// # 参数
    /// - `command`:原始命令(不可信;含 `cwd`)
    /// - `stdio`:`Piped` = 调用方自取管道;`Inherit` = 继承父进程 stdio
    ///
    /// # 返回
    /// - `Ok(SandboxedChild)`:可 `id()` / `kill()` / `wait()` / `kill_process_tree()`
    /// - `Err(SecCoreError)`:策略拒绝 / 策略退化 / 升级通道否决 / 进程启动失败
    pub fn audit_and_spawn(
        &mut self,
        command: Command,
        stdio: SandboxStdio,
    ) -> Result<SandboxedChild, SecCoreError> {
        // 退化守卫:拦截模式被清空 = 零信任防线消失 ⇒ 显式失败。
        // WHY 在 `authorize_command` 之外再加一道:后者只判「这条命令是否被拦」,
        // 判不出「策略本身已被掏空」—— 那会让白名单检查退化成唯一防线。
        if self.policy.blocked_patterns.is_empty() {
            self.stats.record_blocked();
            return Err(SecCoreError::PolicyViolation(
                "命令策略已退化:blocked_patterns 为空,拒绝 spawn".to_string(),
            ));
        }

        let authorized = self.authorize_command(&command)?;
        let spec = authorized.spec;

        let mut cmd = TokioCommand::new(&spec.program);
        cmd.args(&spec.allowed_args);
        if let Some(dir) = command.cwd.as_deref() {
            cmd.current_dir(dir);
        }

        // 仅传递白名单过滤后的环境变量(零信任:不继承父进程环境)
        cmd.env_clear();
        for (k, v) in &spec.env_whitelist {
            cmd.env(k, v);
        }

        // 与路径 B 同口径:unix 下独立进程组,使 `kill_process_tree` 能回收整棵树
        #[cfg(unix)]
        cmd.process_group(0);

        match stdio {
            SandboxStdio::Piped => {
                cmd.stdout(Stdio::piped());
                cmd.stderr(Stdio::piped());
            }
            SandboxStdio::Inherit => {
                cmd.stdout(Stdio::inherit());
                cmd.stderr(Stdio::inherit());
            }
        }
        cmd.kill_on_drop(true);

        let child = cmd
            .spawn()
            .map_err(|e| SecCoreError::SandboxError(format!("进程启动失败: {e}")))?;

        info!(
            program = %spec.program,
            risk_score = spec.risk_score,
            "命令通过策略校验,已 spawn 可监管子进程"
        );
        Ok(SandboxedChild { child })
    }

    /// 升级通道处理 — 按 EscalationTier 分档处理高危操作(P2-1 提取)。
    ///
    /// 对应 `audit_and_execute` 步骤3:
    /// - EscalateToHuman (91-100):拒绝执行,决策链 [Proposal, Result(rejected)] 上链
    /// - Parliament (71-90):
    ///   - a. 若配置了 asa_auditor,先做 ASA 前置实时审计(P1-W3.2)
    ///   - b. 调用 escalation_handler.parliament_debate()
    /// - ReadOnly/Normal:直接执行(决策链为空,向后兼容)
    ///
    /// # 返回
    /// - `EscalationOutcome::Proceed`:升级通过,继续执行流程
    /// - `EscalationOutcome::Rejected(e)`:操作被拒绝,含错误原因
    fn handle_escalation(
        &mut self,
        spec: &CommandSpec,
        tier: EscalationTier,
        decision_builder: &mut DecisionChainBuilder,
    ) -> EscalationOutcome {
        match tier {
            EscalationTier::EscalateToHuman => {
                // risk_score ∈ [91,100]:拒绝执行,升级人工
                // WHY: 不调用 escalation_handler,直接返回错误。
                //      此类操作过于危险,Parliament 辩论不足以承担风险。
                // P1-W4.1: tier / decision_chain_id 与顶层 span 字段对齐
                // decision_chain_id 在 append_intent_with_chain 后填充(占位 Empty)
                tracing::warn!(
                    program = %spec.program,
                    risk_score = spec.risk_score,
                    tier = ?tier,
                    decision_chain_id = tracing::field::Empty,
                    "高危操作强制升级人工 (risk_score ≥ 91)"
                );
                // P1-W3.3:拒绝操作决策链上链 [Proposal, Result(rejected)]
                decision_builder.add_rejected_result("escalate_to_human");
                let chain = decision_builder.build();
                if let Err(e) = self.audit_chain.append_intent_with_chain(spec, chain) {
                    tracing::error!(error = %e, "EscalateToHuman 决策链 append 失败");
                } else if let Err(e) = self.audit_chain.update_status(
                    (self.audit_chain.len() - 1) as u64,
                    AuditRecordStatus::Failed,
                    None,
                ) {
                    tracing::error!(error = %e, "EscalateToHuman update_status(Failed) 失败");
                }
                return EscalationOutcome::Rejected(SecCoreError::EscalateToHuman {
                    risk_score: spec.risk_score,
                    program: spec.program.clone(),
                    reason: format!(
                        "risk_score {} ≥ 91, 操作过于危险, 必须人工确认后执行",
                        spec.risk_score
                    ),
                });
            }
            EscalationTier::Parliament => {
                // risk_score ∈ [71,90]:ASA 前置实时审计 → Parliament 辩论 + 自白通道复核
                //
                // WHY(P1-W3.2 / D6 修复): spec.md 要求高危操作在 Parliament 辩论前
                // 先经 ASA 实时审计。ASA Block → 返回 AsaBlocked(辩论跳过,事中拦截优先);
                // ASA Allow/Warn → 继续进入 parliament_debate(handler 决定是否批准)。
                // 未配置 asa_auditor 时回退到 P1-W3.1 既有行为(直接辩论)。
                tracing::info!(
                    program = %spec.program,
                    risk_score = spec.risk_score,
                    tier = ?tier,
                    decision_chain_id = tracing::field::Empty,
                    "高危操作进入 ASA 前置审计 + Parliament 辩论"
                );
                // P1-W3.3:ASA 审计结果纳入决策链
                if let Some(ref asa) = self.asa_auditor {
                    let input = build_asa_input(spec, &self.audit_chain);
                    match asa.audit_and_intervene(&input) {
                        Ok(asa_result) => {
                            // ASA 通过(Allow/Warn):记录审计结果,继续进入 Parliament 辩论
                            decision_builder.add_asa_audit(&asa_result);
                        }
                        Err(e) => {
                            // P1-W3.3:ASA Block 决策链上链 [Proposal, Result(rejected:asa_blocked)]
                            decision_builder.add_rejected_result("asa_blocked");
                            let chain = decision_builder.build();
                            if let Err(audit_err) =
                                self.audit_chain.append_intent_with_chain(spec, chain)
                            {
                                tracing::error!(error = %audit_err, "ASA Block 决策链 append 失败");
                            } else if let Err(audit_err) = self.audit_chain.update_status(
                                (self.audit_chain.len() - 1) as u64,
                                AuditRecordStatus::Failed,
                                None,
                            ) {
                                tracing::error!(
                                    error = %audit_err,
                                    "ASA Block update_status(Failed) 失败"
                                );
                            }
                            return EscalationOutcome::Rejected(e);
                        }
                    }
                }
                // Parliament 辩论 + 自白通道复核
                // P1-W4.1: 嵌套 span 标记 Parliament 辩论阶段,在 tracing 树中
                // 与外层 audit_and_execute span 形成父子关系,便于效率监控定位辩论耗时
                let debate_span = tracing::info_span!(
                    "parliament_debate",
                    program = %spec.program,
                    risk_score = spec.risk_score,
                    tier = ?tier,
                    decision_chain_id = tracing::field::Empty
                );
                let _debate_guard = debate_span.enter();
                match self
                    .escalation_handler
                    .parliament_debate(spec, spec.risk_score)
                {
                    Ok(()) => {
                        // 辩论通过:记录辩论结果 + 自白,继续执行流程
                        tracing::info!(decision = "approved", "Parliament 辩论通过");
                        decision_builder.add_debate(true);
                        // 自白:操作意图披露(program + risk_score)
                        decision_builder.add_confession(&format!(
                            "program={}, risk_score={}",
                            spec.program, spec.risk_score
                        ));
                    }
                    Err(e) => {
                        // P1-W3.3:Parliament 否决决策链上链 [Proposal, (AsaAudit), Debate(rejected), Result(rejected)]
                        tracing::info!(decision = "rejected", "Parliament 辩论否决");
                        decision_builder.add_debate(false);
                        decision_builder.add_rejected_result("parliament_rejected");
                        let chain = decision_builder.build();
                        if let Err(audit_err) =
                            self.audit_chain.append_intent_with_chain(spec, chain)
                        {
                            tracing::error!(error = %audit_err, "Parliament 否决决策链 append 失败");
                        } else if let Err(audit_err) = self.audit_chain.update_status(
                            (self.audit_chain.len() - 1) as u64,
                            AuditRecordStatus::Failed,
                            None,
                        ) {
                            tracing::error!(
                                error = %audit_err,
                                "Parliament 否决 update_status(Failed) 失败"
                            );
                        }
                        return EscalationOutcome::Rejected(e);
                    }
                }
            }
            EscalationTier::ReadOnly | EscalationTier::Normal => {
                // 直接执行,无需升级(决策链为空,向后兼容)
                // P1-W4.1: 即使低危路径也记录 tier,与高危路径字段对齐便于过滤聚合
                tracing::info!(
                    program = %spec.program,
                    risk_score = spec.risk_score,
                    tier = ?tier,
                    "低危操作直接进入沙箱执行(无需升级通道)"
                );
            }
        }
        EscalationOutcome::Proceed
    }

    /// 后执行审计 — 补充决策链 + 更新审计状态(P2-1 提取)。
    ///
    /// 对应 `audit_and_execute` 步骤5b-6:
    /// - P1-W3.3:高危操作补充 Execution + Result 步骤到决策链
    /// - N5 修复:根据执行结果更新审计状态(Executed/Failed)
    fn post_execution_audit(
        &mut self,
        record_id: RecordId,
        exec_result: &Result<ExecutionResult, SecCoreError>,
        is_high_risk: bool,
    ) {
        // P1-W3.3:执行后补充 Execution + Result 步骤到决策链(仅高危操作)
        if is_high_risk {
            let mut post_builder = DecisionChainBuilder::new();
            post_builder.add_execution();
            match exec_result {
                Ok(result) => {
                    post_builder.add_result(result.exit_code);
                }
                Err(_) => {
                    post_builder.add_result(-1);
                }
            }
            if let Err(e) = self
                .audit_chain
                .extend_decision_chain(record_id, post_builder.build())
            {
                tracing::error!(
                    record_id = record_id,
                    error = %e,
                    "审计链 extend_decision_chain 失败,决策链可能不完整(缺 Execution/Result 步骤)"
                );
            }
        }

        // 步骤6(N5 修复):post-execution update — 根据执行结果更新审计状态
        // WHY: 无论成功失败都要更新审计链,防止 Intent 记录永久悬挂
        match exec_result {
            Ok(result) => {
                // 执行成功:更新为 Executed,填充 result_hash
                if let Err(e) = self.audit_chain.update_status(
                    record_id,
                    AuditRecordStatus::Executed,
                    Some(result),
                ) {
                    // WHY: update_status 失败不影响已执行的命令结果,但记录错误供审计
                    // 审计链更新失败是严重异常(理论上不会发生),仅记日志不阻塞返回
                    tracing::error!(
                        record_id = record_id,
                        error = %e,
                        "审计链 update_status(Executed) 失败,执行结果仍返回但审计可能不完整"
                    );
                }

                info!(
                    exit_code = result.exit_code,
                    audit_hash = %result.audit_hash,
                    "命令执行完成,审计记录已更新为 Executed"
                );
            }
            Err(e) => {
                // 执行失败:更新为 Failed,保持审计链完整(记录失败意图)
                // WHY: 用 let _ = 忽略 update_status 的二次错误,优先返回原始执行错误
                //      审计更新失败仅记日志,不掩盖原始执行失败原因
                if let Err(audit_err) =
                    self.audit_chain
                        .update_status(record_id, AuditRecordStatus::Failed, None)
                {
                    tracing::error!(
                        record_id = record_id,
                        error = %audit_err,
                        "审计链 update_status(Failed) 失败,执行错误仍返回但审计可能不完整"
                    );
                }

                info!(error = %e, "命令执行失败,审计记录已更新为 Failed");
            }
        }
    }

    /// 在沙箱中执行校验通过的命令规格。
    ///
    /// 跨平台策略(Task 12 gVisor 集成):
    /// - **Linux + gVisor 可用**:通过 `GvisorRuntime::spawn()` 在 gVisor 用户空间内核
    ///   中执行命令,实现内核级系统调用拦截与 seccomp 过滤(ADR-001)
    /// - **Linux + gVisor 不可用**:降级为 `tokio::process::Command` 进程隔离,
    ///   记录 `warn!` 日志(须人工排查 runsc 部署问题)
    /// - **Windows/macOS**:始终使用 `tokio::process::Command` 进程隔离,
    ///   记录 `info!` 日志(平台限制,预期行为)
    ///
    /// # 安全提示
    /// 此函数只接受 `CommandSpec`(已通过策略校验),不接受原始 `Command`。
    /// 调用方必须先调用 `validate_command`。
    ///
    /// # gVisor 可用性判定(三层检测)
    /// 1. `self.use_gvisor` — 配置层是否启用
    /// 2. `self.gvisor_runtime` — 运行时是否已注入
    /// 3. `runtime.is_available()` — 平台(仅 Linux) + runsc 二进制是否存在
    async fn execute_in_sandbox(
        &self,
        spec: &CommandSpec,
        cwd: Option<&str>,
    ) -> Result<ExecutionResult, SecCoreError> {
        let start = Instant::now();

        // ── gVisor 可用性检测 ──
        // WHY: 三层检测确保"意图启用 → 已配置 → 运行时可用"全链路通过,
        // 任一层不满足即降级为进程隔离,避免在非预期环境(如测试)误用 gVisor
        // Option 形态直接携带 runtime 引用,消除后续 expect 重复检查
        let gvisor_runtime = self
            .gvisor_runtime
            .as_ref()
            .filter(|rt| self.use_gvisor && rt.is_available());

        // ── 执行路径选择 ──
        // 三元组 = (输出, 子进程 PID, 是否被截断)。
        // WHY PID 在路径 A 为 None:`GvisorRuntime::spawn` 内部托管 runsc 进程并只返回
        // `std::process::Output`,不暴露 `Child` 句柄 ⇒ 调用方不得假定可按 PID 回收。
        let (output, pid, truncated) = if let Some(runtime) = gvisor_runtime {
            // 路径 A: gVisor 内核级隔离 (Linux 生产环境)
            info!(
                runsc_path = %runtime.runsc_path(),
                program = %spec.program,
                "通过 gVisor runsc 执行命令 (内核级隔离)"
            );

            // WHY: 超时保护 — gVisor spawn 与 TokioCommand 使用相同的超时机制,
            // 防止恶意命令(如 sleep infinity)永久阻塞,导致 DoS (F-002)
            match tokio::time::timeout(self.timeout, runtime.spawn(spec)).await {
                Ok(Ok(output)) => (output, None, false),
                Ok(Err(e)) => {
                    return Err(SecCoreError::SandboxError(format!(
                        "gVisor runsc 执行失败: {}",
                        e
                    )));
                }
                Err(_) => {
                    // WHY: 此分支与降级路径(路径 B)的超时清理语义不同,系刻意差异非遗漏:
                    // - 降级路径超时后显式调 kill_process_tree(见本文件该函数注释:
                    //   Windows 上 cmd /C 的孙进程不随 kill_on_drop 退出,须遍历进程树);
                    // - gVisor 路径不做显式清理,依赖 GvisorRuntime::spawn 内
                    //   kill_on_drop(true)(gvisor.rs):超时 drop 本 future 时 runsc
                    //   子进程随 Child drop 被 kill。runsc 以前台模式运行(runsc run,
                    //   非 detach),主进程即沙箱宿主,被 kill 时 sentry 随之终止、
                    //   沙箱内全部进程(含任意嵌套)一并回收,故无需遍历进程树。
                    // SandboxTimeout「已强制终止」承诺(error.rs)由此隐式路径兑现;
                    // 若线上观测到 runsc 残留进程,再升级为显式清理(l0l10-r1 L11 处置:
                    // 否决修复、仅注差异,残留观测驱动升级)。
                    return Err(SecCoreError::SandboxTimeout {
                        timeout: self.timeout,
                        program: spec.program.clone(),
                    });
                }
            }
        } else {
            // 路径 B: 进程隔离降级 (Windows/macOS 或 Linux 无 runsc)
            // WHY: 区分降级原因 — warn 表示"预期启用但不可用"(需人工排查),
            // info 表示"平台限制或显式禁用"(预期行为)
            if self.use_gvisor {
                warn!(
                    program = %spec.program,
                    "gVisor 不可用，降级为进程隔离执行 (请检查 runsc 是否已安装)"
                );
            } else {
                info!(
                    program = %spec.program,
                    "gVisor 已禁用，使用进程隔离执行"
                );
            }

            // 构建子进程命令
            // 注意:此处不使用 shell(无 sh -c),避免 shell 注入风险
            // 参数直接传递给 execve,不经 shell 二次解析
            let mut cmd = TokioCommand::new(&spec.program);
            cmd.args(&spec.allowed_args);

            // W-V8 前置 ⑤:子进程工作目录。此前路径 B **从不**设 `current_dir`,
            // `cargo --locked --workspace` 这类对工作树敏感的调用会在父进程 cwd 上
            // 执行,可能对**错误的工作树**判绿(ADR-373 DEC-L5-105 缺口 5)。
            // `None` = 沿用父进程 cwd(既有语义不变)。
            if let Some(dir) = cwd {
                cmd.current_dir(dir);
            }

            // 仅传递白名单过滤后的环境变量(零信任:不继承父进程环境)
            cmd.env_clear();
            for (k, v) in &spec.env_whitelist {
                cmd.env(k, v);
            }

            // W-V8 前置 ②:unix 下把子进程放进**独立进程组**,使超时/取消路径的
            // `kill -KILL -<pid>`(负 PID = 进程组)能回收整棵进程树。与 L5
            // `ci_gate/cargo.rs` 的 `process_group(0)` 同口径;Windows 不设。
            #[cfg(unix)]
            cmd.process_group(0);

            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
            cmd.kill_on_drop(true);

            // WHY: 超时保护 — 防止恶意命令永久阻塞(F-002)
            // 2026-08-07 ultra-plan 修复:原 `cmd.output()` 在超时后无法访问 child 句柄,
            // 只能依赖 kill_on_drop 杀直接子进程;Windows 上 `cmd /C <long-cmd>` 的孙进程
            // (如 ping)不随父进程退出,既造成进程泄漏(违背沙箱"超时即终止"承诺),
            // 又阻塞 tokio current_thread runtime 的 drop(blocking 清理等待孙进程自然
            // 退出,实测 1s 超时测试被拖至 ~29s)。重构为 spawn + 手动收集输出,超时后
            // 显式终止整个进程树,把清理时间收敛到 ~1s(probe 实测 29.3s → 1.35s)。
            let mut child = cmd
                .spawn()
                .map_err(|e| SecCoreError::SandboxError(format!("进程启动失败: {e}")))?;
            let process_id = child
                .id()
                .ok_or_else(|| SecCoreError::SandboxError("子进程启动后缺少 PID".to_string()))?;

            // 受管任务独立持有 child 与管道，外层 provider 被 abort 时仍保留树根。
            let mut stdout_pipe = child.stdout.take();
            let mut stderr_pipe = child.stderr.take();
            let collect_task = tokio::spawn(async move {
                let mut stdout_buf = Vec::new();
                let mut stderr_buf = Vec::new();
                // W-V8 前置 ①:`read_to_end` 无界 ⇒ 改为有界读取 + 显式截断标记。
                // 超限部分继续 drain(见 `read_bounded` 的 WHY),不读会卡死子进程。
                let mut truncated = false;
                if let Some(s) = stdout_pipe.as_mut() {
                    truncated |= read_bounded(s, &mut stdout_buf).await?;
                }
                if let Some(e) = stderr_pipe.as_mut() {
                    truncated |= read_bounded(e, &mut stderr_buf).await?;
                }
                let status = child.wait().await?;
                Ok::<CollectedOutput, std::io::Error>(CollectedOutput {
                    output: std::process::Output {
                        status,
                        stdout: stdout_buf,
                        stderr: stderr_buf,
                    },
                    truncated,
                })
            });
            let mut process = self.active_processes.start(process_id, collect_task);

            match tokio::time::timeout(self.timeout, process.wait()).await {
                Ok(Ok(Ok(collected))) => (collected.output, Some(process_id), collected.truncated),
                Ok(Ok(Err(e))) => {
                    return Err(SecCoreError::SandboxError(format!("进程执行失败: {e}")));
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    // W-V8 前置 ③:非 Windows 此前是 `kill_result = Ok(())` —— **完全不杀
                    // 进程树**,却照常返回 `SandboxTimeout`,等于谎报「已强制终止」。
                    // 现两侧同口径:先确认进程树已终止,再 drain 受管任务。
                    let kill_result = kill_process_tree(process_id).await;
                    let drain_result = process.abort_and_drain().await;
                    kill_result?;
                    drain_result?;
                    return Err(SecCoreError::SandboxTimeout {
                        timeout: self.timeout,
                        program: spec.program.clone(),
                    });
                }
            }
        };

        // ── 共享输出处理(两个路径的输出格式一致) ──
        let duration = start.elapsed();

        // 解码输出(UTF-8 失败时用替换字符,避免 panic)
        // WHY 仍保留 `String` 视图:既有消费方零改动;原始字节经 `stdout_bytes` /
        // `stderr_bytes` 并行提供,供 `git ls-files -z` 这类 NUL 分隔调用取用。
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

        // 退出码:信号终止时 code() 返回 None,用 -1 表示
        let exit_code = output.status.code().unwrap_or(-1);

        // 计算审计哈希(执行结果摘要,用于审计链)
        // WHY 不把新增字段纳入哈希:该哈希被 `AuditChain::hash_result` 以同一口径
        // 重算,纳入新字段会改变既有 Merkle 根 ⇒ 既有审计链验证语义漂移。
        let audit_hash = compute_audit_hash(exit_code, &stdout, &stderr, duration);

        Ok(ExecutionResult {
            exit_code,
            stdout,
            stderr,
            duration,
            audit_hash,
            pid,
            stdout_bytes: output.stdout,
            stderr_bytes: output.stderr,
            output_truncated: truncated,
        })
    }
}

/// 计算执行结果的审计哈希(SHA-256 十六进制)。
///
/// 哈希内容:exit_code || stdout || stderr || duration_nanos。
/// 此哈希存储在 `ExecutionResult.audit_hash`,用于快速比对。
/// 审计链验证时会重新计算(不信任此字段),防止篡改。
fn compute_audit_hash(exit_code: i32, stdout: &str, stderr: &str, duration: Duration) -> String {
    let mut hasher = Sha256::new();
    hasher.update(exit_code.to_le_bytes());
    hasher.update(stdout.as_bytes());
    hasher.update(stderr.as_bytes());
    hasher.update(duration.as_nanos().to_le_bytes());
    hex::encode(hasher.finalize())
}

/// 终止整个进程树(超时清理路径)
///
/// WHY: `kill_on_drop` 只终止直接子进程;Windows 上 `cmd /C <long-cmd>` 的孙进程
/// (如 ping)不随父进程退出。若不清理,泄漏进程会阻塞 tokio runtime 的 blocking
/// 清理(实测 1s 超时测试被拖至 ~29s),且违背沙箱"超时即终止"的安全承诺。
/// Windows 用 `taskkill /T`(终止进程树);Unix 直接 kill(目标命令为单进程)。
#[cfg(windows)]
async fn taskkill_process_tree(pid: u32) -> Result<(), SecCoreError> {
    let output = TokioCommand::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .output()
        .await
        .map_err(|e| SecCoreError::SandboxError(format!("taskkill 失败: {e}")))?;
    // taskkill returns 128 when the PID no longer exists (already exited or
    // killed concurrently). Process-tree termination is already satisfied in
    // that case; treating it as failure turns an otherwise clean cancellation
    // into CleanupState::Unknown (Windows-only race, deterministic when the
    // child exits before cleanup's taskkill).
    if output.status.success() || output.status.code() == Some(128) {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(SecCoreError::SandboxError(format!(
        "taskkill /PID {pid} /T /F 未成功 (code={:?}): {}",
        output.status.code(),
        stderr.trim()
    )))
}

#[cfg(windows)]
async fn kill_process_tree(pid: u32) -> Result<(), SecCoreError> {
    taskkill_process_tree(pid).await
}

/// 非 Windows 进程树回收 —— `kill -KILL -<pid>`(**负 PID = 进程组**)。
///
/// # WHY 能杀整棵树(W-V8 前置 ③)
///
/// 路径 B 在 unix 下给子进程设了 `process_group(0)`(前置 ②),子进程自成一个
/// 进程组且组号 = 自身 PID,因此 `kill -KILL -<pid>` 作用于**整个进程组**,
/// 孙进程一并回收 —— 与 Windows 侧 `taskkill /T` 等价语义。
///
/// # WHY 失败即 `Err` 而非静默放过
///
/// 与 Windows 侧逐字同口径:「无法确认进程树已终止」必须上抛,调用方据此把
/// cleanup 状态降为 `Unknown`。零信任下宁可报错,不可谎报已清理。
///
/// # 平台边界
///
/// 该实现覆盖所有 POSIX `kill` 可用的非 Windows 平台;若某平台没有 `kill`,
/// 或进程已先于调用退出导致返回非零,均返回 `Err`(fail-closed),不伪造成功。
#[cfg(not(windows))]
async fn kill_process_tree(pid: u32) -> Result<(), SecCoreError> {
    let status = TokioCommand::new("kill")
        .args(["-KILL", &format!("-{pid}")])
        .status()
        .await
        .map_err(|e| SecCoreError::SandboxError(format!("kill 失败: {e}")))?;
    if !status.success() {
        return Err(SecCoreError::SandboxError(format!(
            "kill -KILL -{pid} 未成功"
        )));
    }
    Ok(())
}

/// 从 CommandSpec 构造 ASA 审计输入 — 用于 Parliament 档前置审计(P1-W3.2 / D6 修复)。
///
/// WHY: ASA 审计需要 `OperationAuditInput`(content/risk_keywords/complexity_score),
/// 但 Sandbox 内部只有 `CommandSpec`。此函数做适配转换:
/// - `operation_id`:用审计链长度作序号(单调递增,保证唯一)
/// - `content`:program + allowed_args 拼接(与 `assess_risk` 输入对齐)
/// - `risk_keywords`:预定义高危关键字列表(覆盖 rm/dd/mkfs/sudo/secret 等)
/// - `complexity_score`:risk_score / 100.0(高危操作复杂度高)
fn build_asa_input(spec: &CommandSpec, audit_chain: &AuditChain) -> OperationAuditInput {
    let operation_id = format!("sandbox-esc-{}", audit_chain.len());
    let content = format!("{} {}", spec.program, spec.allowed_args.join(" "));
    let risk_keywords = vec![
        "rm".to_string(),
        "dd".to_string(),
        "mkfs".to_string(),
        "fdisk".to_string(),
        "shred".to_string(),
        "wipe".to_string(),
        "sudo".to_string(),
        "chmod".to_string(),
        "chown".to_string(),
        "secret".to_string(),
        "password".to_string(),
    ];
    let complexity_score = (spec.risk_score as f32) / 100.0;
    OperationAuditInput {
        operation_id,
        content,
        risk_keywords,
        complexity_score,
    }
}

/// §16.5(Phase 10 Wave 6):沙箱拦截率周期报告器
///
/// 周期采样 [`InterceptorStats`] 快照,发布 `SecurityInterceptionReported`
/// 观测面事件(真实采集,非伪造指标)。首 tick 立即返回采样基线,
/// 窗口长度由 `interval_secs` 决定(下限 1 秒防忙循环)。
pub fn spawn_interception_reporter(
    bus: EventBus,
    stats: Arc<InterceptorStats>,
    interval_secs: u64,
) -> tokio::task::JoinHandle<()> {
    let window_secs = interval_secs.max(1);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(window_secs));
        interval.tick().await; // 基线采样:跳过首个立即 tick
        loop {
            interval.tick().await;
            let (total, blocked) = stats.snapshot();
            let event = NexusEvent::SecurityInterceptionReported {
                metadata: EventMetadata::new("seccore"),
                total_requests: total,
                blocked_requests: blocked,
                interception_rate: stats.interception_rate(),
            };
            if let Err(e) = bus.publish_blocking(event) {
                warn!(error = %e, "SecurityInterceptionReported 发布失败");
            }
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod private_api_tests {
    // L4 深度优化 P2-1:私有 API 白盒测试(handle_escalation/post_execution_audit
    // 访问私有字段)保留在 src 内;公共 API 测试已外移 tests/sandbox_integration.rs。
    use super::*;
    use crate::audit::{AuditRecordStatus, DecisionChainBuilder, DecisionStepType};
    use crate::types::{CommandSpec, EscalationTier, ExecutionResult, RiskLevel};
    use std::collections::HashMap;
    use std::time::Duration;
    fn make_spec(program: &str, risk_score: u8) -> CommandSpec {
        CommandSpec {
            program: program.to_string(),
            allowed_args: Vec::new(),
            env_whitelist: HashMap::new(),
            risk_level: RiskLevel::from_score(risk_score),
            risk_score,
        }
    }

    /// 辅助函数:构造测试用的 ExecutionResult
    fn make_result() -> ExecutionResult {
        ExecutionResult {
            exit_code: 0,
            stdout: "output".to_string(),
            stderr: String::new(),
            duration: Duration::from_millis(10),
            audit_hash: "0".repeat(64),
            pid: None,
            stdout_bytes: b"output".to_vec(),
            stderr_bytes: Vec::new(),
            output_truncated: false,
        }
    }

    /// W-V8 前置 ①:有界读取在超限时应**截断并显式标记**,且把流 drain 到 EOF。
    ///
    /// WHY 用内存切片而非真实子进程:`&[u8]` 即 `tokio::io::AsyncRead`,输入长度
    /// 完全可控 ⇒ 断言是确定性的,不经受进程调度/平台 shell 差异影响。
    #[tokio::test]
    async fn read_bounded_truncates_and_flags_oversized_stream() {
        let payload = vec![b'x'; MAX_OUTPUT_BYTES + 4096];
        let mut reader: &[u8] = &payload;
        let mut buf = Vec::new();

        let truncated = read_bounded(&mut reader, &mut buf)
            .await
            .expect("内存切片读取不应失败");

        assert!(truncated, "超限输入必须置截断标记(不得静默丢弃)");
        assert_eq!(buf.len(), MAX_OUTPUT_BYTES, "已保留字节必须恰好停在上限");
    }

    /// W-V8 前置 ① 的反向锁:未超限时**不得**误报截断,内容必须完整。
    #[tokio::test]
    async fn read_bounded_keeps_short_stream_intact() {
        let payload = vec![b'y'; MAX_OUTPUT_BYTES - 1];
        let mut reader: &[u8] = &payload;
        let mut buf = Vec::new();

        let truncated = read_bounded(&mut reader, &mut buf)
            .await
            .expect("内存切片读取不应失败");

        assert!(!truncated, "未超限不得置截断标记");
        assert_eq!(buf.len(), payload.len(), "未超限内容必须完整保留");
    }

    /// W-V8 前置 ①:恰好等于上限不算截断(边界必须确定,否则调用方无法判断)。
    #[tokio::test]
    async fn read_bounded_exact_limit_is_not_truncated() {
        let payload = vec![b'z'; MAX_OUTPUT_BYTES];
        let mut reader: &[u8] = &payload;
        let mut buf = Vec::new();

        let truncated = read_bounded(&mut reader, &mut buf)
            .await
            .expect("内存切片读取不应失败");

        assert!(!truncated, "恰好等于上限不算截断");
        assert_eq!(buf.len(), MAX_OUTPUT_BYTES);
    }

    /// 总是批准的 EscalationHandler mock — 用于测试 Parliament 档位通过路径。
    struct MockApprovingHandler;

    impl EscalationHandler for MockApprovingHandler {
        fn parliament_debate(
            &self,
            _spec: &CommandSpec,
            _risk_score: u8,
        ) -> Result<(), SecCoreError> {
            Ok(())
        }
    }

    /// 测试 handle_escalation: EscalateToHuman 档位返回 Rejected 并增加审计链长度。
    #[test]
    fn test_handle_escalation_escalate_to_human_rejected() {
        let mut sandbox = Sandbox::with_default_policy();
        let spec = make_spec("dd", 95);
        let tier = EscalationTier::EscalateToHuman;
        let mut decision_builder = DecisionChainBuilder::new();
        decision_builder.add_proposal(&spec);

        let initial_len = sandbox.audit_chain.len();
        let result = sandbox.handle_escalation(&spec, tier, &mut decision_builder);

        assert!(matches!(result, EscalationOutcome::Rejected(_)));
        assert_eq!(
            sandbox.audit_chain.len(),
            initial_len + 1,
            "EscalateToHuman 应追加审计记录"
        );
    }

    /// 测试 handle_escalation: ReadOnly 和 Normal 档位返回 Proceed。
    #[test]
    fn test_handle_escalation_readonly_normal_proceed() {
        let mut sandbox = Sandbox::with_default_policy();
        let mut decision_builder = DecisionChainBuilder::new();

        let spec = make_spec("echo", 10);
        let result =
            sandbox.handle_escalation(&spec, EscalationTier::ReadOnly, &mut decision_builder);
        assert!(matches!(result, EscalationOutcome::Proceed));

        let spec2 = make_spec("echo", 50);
        let mut decision_builder2 = DecisionChainBuilder::new();
        let result2 =
            sandbox.handle_escalation(&spec2, EscalationTier::Normal, &mut decision_builder2);
        assert!(matches!(result2, EscalationOutcome::Proceed));
    }

    /// 测试 handle_escalation: Parliament 档位 + 总是批准的 handler 返回 Proceed。
    #[test]
    fn test_handle_escalation_parliament_with_handler_approved_proceed() {
        let mut sandbox =
            Sandbox::with_default_policy().with_escalation_handler(Box::new(MockApprovingHandler));
        let spec = make_spec("rm", 80);
        let tier = EscalationTier::Parliament;
        let mut decision_builder = DecisionChainBuilder::new();
        decision_builder.add_proposal(&spec);

        let result = sandbox.handle_escalation(&spec, tier, &mut decision_builder);
        assert!(matches!(result, EscalationOutcome::Proceed));
    }

    /// 测试 handle_escalation: Parliament 档位 + 默认 handler 返回 Rejected。
    #[test]
    fn test_handle_escalation_parliament_default_handler_rejected() {
        let mut sandbox = Sandbox::with_default_policy();
        let spec = make_spec("rm", 80);
        let tier = EscalationTier::Parliament;
        let mut decision_builder = DecisionChainBuilder::new();
        decision_builder.add_proposal(&spec);

        let result = sandbox.handle_escalation(&spec, tier, &mut decision_builder);
        assert!(matches!(result, EscalationOutcome::Rejected(_)));
    }

    /// 测试 post_execution_audit: 成功执行后更新审计状态为 Executed。
    #[test]
    fn test_post_execution_audit_success_updates_executed() {
        let mut sandbox = Sandbox::with_default_policy();
        let spec = make_spec("echo", 10);
        let record_id = sandbox.audit_chain.append_intent(&spec).unwrap();
        let exec_result = Ok(make_result());

        sandbox.post_execution_audit(record_id, &exec_result, false);

        let block = &sandbox.audit_chain.blocks[record_id as usize];
        assert_eq!(block.status, AuditRecordStatus::Executed);
    }

    /// 测试 post_execution_audit: 执行失败后更新审计状态为 Failed。
    #[test]
    fn test_post_execution_audit_failure_updates_failed() {
        let mut sandbox = Sandbox::with_default_policy();
        let spec = make_spec("echo", 10);
        let record_id = sandbox.audit_chain.append_intent(&spec).unwrap();
        let exec_result: Result<ExecutionResult, SecCoreError> =
            Err(SecCoreError::SandboxError("test failure".to_string()));

        sandbox.post_execution_audit(record_id, &exec_result, false);

        let block = &sandbox.audit_chain.blocks[record_id as usize];
        assert_eq!(block.status, AuditRecordStatus::Failed);
    }

    /// 测试 post_execution_audit: 高危操作成功执行后更新状态为 Executed,决策链扩展。
    #[test]
    fn test_post_execution_audit_high_risk_extend_chain() {
        let mut sandbox = Sandbox::with_default_policy();
        let spec = make_spec("rm", 80);
        let pre_chain = DecisionChainBuilder::new().add_proposal(&spec).build();
        let record_id = sandbox
            .audit_chain
            .append_intent_with_chain(&spec, pre_chain)
            .unwrap();
        let exec_result = Ok(make_result());

        sandbox.post_execution_audit(record_id, &exec_result, true);

        let block = &sandbox.audit_chain.blocks[record_id as usize];
        assert_eq!(block.status, AuditRecordStatus::Executed);
        assert!(
            block
                .decision_chain
                .iter()
                .any(|s| s.step_type == DecisionStepType::Execution),
            "高危操作决策链应包含 Execution 步骤"
        );
        assert!(
            block
                .decision_chain
                .iter()
                .any(|s| s.step_type == DecisionStepType::Result),
            "高危操作决策链应包含 Result 步骤"
        );
    }
}
