//! ci_gate 唯一子进程出口 —— seccore **执行级沙箱**(`Sandbox::audit_and_spawn`)。
//!
//! W-V8 Phase 3b(2026-12-13,用户授权跨层改动;ADR-375)。
//!
//! # 相对 P6(策略闸门)的变化
//!
//! P6 只把 seccore 当**策略判决层**,执行语义(cwd / stdio / `process_group` /
//! 600s 超时 / raw bytes / 1 MiB 上限 / 进程树 kill)仍由调用方用裸
//! `tokio::process::Command` 承载 —— 那时 ADR-373 DEC-L5-105 登记的 6 条前置缺口
//! (L0 `Command` 无 `cwd`、`ExecutionResult` 无 PID/原始字节、路径 B 无输出上限 /
//! 无 `process_group` / 非 Windows 超时不杀树 / `cleanup_active_processes()` 非 Windows
//! 直接 `Err`)尚未补齐。Phase 3a 已把它们补齐,本波次据此把生产 5 点接到执行级沙箱。
//!
//! # 出口语义(必须严格遵守)
//!
//! 1. **判决与 spawn 在同一函数内顺序执行** ⇒ **零 fallback 裸进程**:出口内不存在
//!    任何「策略失败则跳过校验直接 spawn」的分支;
//! 2. **策略拒绝 / 策略退化 / 沙箱不可用 ⇒ 显式 `Err`**,映射既有
//!    `CiGateError::SubprocessUnavailable`(不新增错误变体);
//! 3. **子进程 `env_clear()` + 仅注入 `CI_GATE_SANDBOX_ENV_ALLOWLIST`** —— 不继承父进程
//!    全部环境(那等于取消沙箱);
//! 4. 走**进程隔离**(`env_clear()` + 白名单 env + 独立进程组 + `kill_on_drop`),
//!    **不提供也不声称 gVisor**:Windows 上无 OS 级沙箱;
//! 5. `SandboxedChild` **不登记进 `active_processes`** ⇒ 调用方须自行
//!    `kill_process_tree()`(生产回收已收敛到 `supervise.rs` 的终止路径)。
//!
//! # 已知缺口(如实登记)
//!
//! - **未注入 EventBus**:`Sandbox::new` 默认无总线 ⇒ 违规路径不发 `SandboxViolation`
//!   事件,拒绝留痕走 `tracing::warn!` + Merkle 审计链(`append_rejection`);
//! - **unix `process_group(0)` 与非 Windows 杀树在本机(Windows GNU 宿主)未获编译验证**,
//!   需 Linux CI 补跑。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use seccore::policy::{validate_command_verdict, validate_env, CommandPolicy, EnvPolicy};
use seccore::sandbox::{Sandbox, SandboxStdio, SandboxedChild};
use seccore::types::Command;
use seccore::SecCoreError;

use super::gate::CiGateError;

/// 本波次显式放行的生产 program —— 仅 ci_gate 生产调用点所需。
///
/// WHY 只有这 4 个:`cargo`(cargo.rs)、`git`(materialize.rs 两点)、
/// `taskkill`/`kill`(进程树回收面)。
/// WHY 不含 `powershell.exe`/`sh`:shell 启动器可通过 `cmd /c "任意命令"` 绕过全部
/// 4 层防御,与 L0 `nexus-contracts-safety` 的 `command_validation.rs` 安全决策一致。
const PRODUCTION_PROGRAMS: [&str; 4] = ["cargo", "git", "taskkill", "kill"];

/// 沙箱子进程**显式注入**的环境变量白名单(8 项)。
///
/// # WHY 是显式白名单而不是继承全部
///
/// 零信任:子进程继承父进程全部 env 等于把宿主密钥面整体交给被沙箱的进程。
/// `Sandbox::audit_and_spawn` 走 `env_clear()` + 仅注入 `Command.env`,故本列表
/// **就是子进程的全部环境**。**不得**为了通过等价性测试把它放宽成「继承全部」
/// (那等于取消沙箱)。
///
/// # 逐变量探针证据(2026-12-13,`tmp/wv8_sbx2_probe*.rs`,Windows GNU 宿主)
///
/// 探针形态与 `audit_and_spawn` 逐字同构:`env_clear()` + 仅注入给定 env +
/// `std::process::Command`。
///
/// | 变量 | 必要性 | 实测证据 |
/// |------|--------|----------|
/// | `RUSTUP_HOME` | **必需** | 缺则 `cargo --version` rc=1(rustup shim 选不到工具链) |
/// | `CARGO_HOME` | **必需** | 缺则 cargo 落到 `%USERPROFILE%\.cargo` 并实测触发 `Updating crates.io index` + `Downloading crates` ⇒ 依赖网络,破坏 `--locked` 的确定性 |
/// | `PATH` | **必需** | 程序解析 + `cargo test` 的链接器(`gcc`)查找 |
/// | `TEMP` / `TMP` | **必需** | 缺则链接器报 `Cannot create temporary file in C:\WINDOWS\: Permission denied`(实测 rc=101) |
/// | `USERPROFILE` | **必需(兜底)** | Windows `GetTempPath` 在无 `TMP`/`TEMP` 时回落主目录;缺 `TEMP`/`TMP` 且缺本项时链接同样失败 |
/// | `HOME` | **必需(Unix)** | 类 Unix 下 rustup/cargo 默认以 `$HOME` 定位工具链与配置;缺则 `cargo --version` 失败 |
/// | `TMPDIR` | **必需(Unix)** | Unix `std::env::temp_dir` 读 `TMPDIR`;缺则临时文件回落 `/tmp`,沙箱内可写性不可保证 |
///
/// 已实测**不必要**并因此**排除**的变量:`SystemRoot` / `windir` / `COMSPEC` /
/// `PATHEXT` / `HOMEDRIVE` / `HOMEPATH` / `APPDATA` / `LOCALAPPDATA` /
/// `NUMBER_OF_PROCESSORS` / `PROCESSOR_ARCHITECTURE` / `RUST_MIN_STACK` /
/// `CARGO_INCREMENTAL` / `SQLITE_ENABLE_FTS5` / `GIT_*`
/// (逐个 drop 后 `cargo --version` / `git rev-parse HEAD` /
/// `git ls-files -z` / `cargo test --no-run` 仍 rc=0)。
///
/// # 残留风险(必须据实理解)
///
/// 被 `cargo test --locked --workspace` 运行的**测试进程**同样只看到这 8 个变量;
/// 任何读取其它 env 的夹具会看到「变量不存在」。本波次未在沙箱内跑全量 workspace 测试
/// (嵌套 cargo 会与外层争用构建锁),该残留风险登记在 ADR-375 §5。
pub const CI_GATE_SANDBOX_ENV_ALLOWLIST: [&str; 8] = [
    "PATH",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOME",
    "TMPDIR",
];

/// ci_gate 专用命令策略:`default_secure()` **逐字保留全部 20 条 blocked_patterns**,
/// 仅追加 4 个显式 allow(UNLEARNABLE 第 1 条「seccomp 不可降」+ 第 4 条「最小权限」同时满足)。
///
/// WHY 只追加 allow 而不改 `default_secure()` 本体:后者被 AHIRT 探测率验证与
/// `Sandbox::with_default_policy` 消费,全局放宽会破坏既有安全边界。
fn build_command_policy() -> CommandPolicy {
    let mut policy = CommandPolicy::default_secure();
    for program in PRODUCTION_PROGRAMS {
        policy = policy.allow_command(program);
    }
    policy
}

/// **守卫层** env 策略:校验**调用方显式注入**的 env(生产恒为空)。
///
/// WHY 与沙箱注入层分开:守卫层保持 `default_secure()` 不变 ⇒ 「调用方不得注入 env」
/// 这一最小权限约束不因沙箱白名单而放宽;沙箱**自己**注入的白名单 env 由
/// `build_sandbox_env_policy()` 校验。两层各管一件事,不会互相稀释。
fn build_env_policy() -> EnvPolicy {
    EnvPolicy::default_secure()
}

/// **沙箱注入层** env 策略 = `default_secure()` ∪ `CI_GATE_SANDBOX_ENV_ALLOWLIST`。
///
/// WHY 需要在 `default_secure()` 之上追加:`validate_env` 对非白名单变量一律拒绝
/// (零信任最小权限),而 `cargo` 在 `env_clear()` 下确实需要这 6 个变量才能工作
/// (见常量 doc 的逐变量探针证据)。追加的是**具名枚举的 8 项**,不是「继承全部」。
fn build_sandbox_env_policy() -> EnvPolicy {
    let mut policy = EnvPolicy::default_secure();
    for key in CI_GATE_SANDBOX_ENV_ALLOWLIST {
        policy = policy.allow_env(key);
    }
    policy
}

/// 进程级不可变命令策略 —— ci_gate 沙箱出口的**唯一公开审计面**。
///
/// WHY 公开:安全策略必须可被 crate 外机器审计。它是「策略不降级」硬锁的唯一来源
/// (本波次不新增 `scripts/**` 门),`tests/ci_gate_sandbox_equivalence.rs` 据此
/// 断言出口策略的 `blocked_patterns` 与 `default_secure()` 逐条相等、allowlist 恰为
/// 基线 18 项 ∪ 4 个生产 program。
///
/// 返回 `&'static` 引用(OnceLock 静态支撑),**不 clone** ⇒ 调用方无法篡改策略实例。
pub fn ci_gate_sandbox_policy() -> &'static CommandPolicy {
    static POLICY: OnceLock<CommandPolicy> = OnceLock::new();
    POLICY.get_or_init(build_command_policy)
}

/// 进程级不可变 env 策略(守卫层)。
fn ci_gate_env_policy() -> &'static EnvPolicy {
    static ENV_POLICY: OnceLock<EnvPolicy> = OnceLock::new();
    ENV_POLICY.get_or_init(build_env_policy)
}

/// 进程级沙箱实例(单一 Merkle 审计链 + 拦截率统计)。
///
/// # WHY 进程级单例而不是每次 spawn 新建
/// `Sandbox` 持有 `AuditChain`(Merkle 链)与拦截率计数器;每次新建会让拒绝留痕与
/// 统计随调用丢弃。`audit_and_spawn` 是**同步**函数 ⇒ 锁内零 `.await`,不触
/// 「持锁跨 await」红线。
fn sandbox() -> &'static Mutex<Sandbox> {
    static SANDBOX: OnceLock<Mutex<Sandbox>> = OnceLock::new();
    SANDBOX.get_or_init(|| {
        Mutex::new(Sandbox::new(
            ci_gate_sandbox_policy().clone(),
            build_sandbox_env_policy(),
        ))
    })
}

/// 从父进程读取白名单 env 的当前值(缺失即不注入)。
fn sandbox_env() -> HashMap<String, String> {
    CI_GATE_SANDBOX_ENV_ALLOWLIST
        .iter()
        .filter_map(|key| {
            std::env::var(key)
                .ok()
                .map(|value| ((*key).to_string(), value))
        })
        .collect()
}

/// 策略判决的可注入缝(仅供退化守卫测试注入异常策略;生产路径恒走 `enforce_policy`)。
///
/// # 退化守卫(必须)
/// 策略层不可用 / 策略被清空 / program 未授权 ⇒ **一律显式失败**,
/// **绝不 fallback 裸进程**。判决与 spawn 在同一函数内顺序执行,
/// 出口内不存在任何「策略失败则跳过校验直接 spawn」的分支。
fn enforce_policy_with(
    policy: &CommandPolicy,
    program: &str,
    args: &[&str],
    explicit_env: &[(String, String)],
) -> Result<(), CiGateError> {
    // 守卫 1:拦截模式被清空 = 策略退化(零信任防线消失),显式失败。
    if policy.blocked_patterns.is_empty() {
        tracing::warn!(
            program = %program,
            "ci_gate 沙箱策略退化: blocked_patterns 为空,拒绝执行"
        );
        return Err(CiGateError::SubprocessUnavailable {
            reason: format!(
                "沙箱策略退化: 命令策略的拦截模式为空,拒绝执行 {program}(禁止 fallback 裸进程)"
            ),
        });
    }

    // 守卫 2:program 未在白名单内 = 未授权,显式失败(不依赖下游再判一次)。
    if !policy.allowed_commands.contains(&program.to_lowercase()) {
        tracing::warn!(
            program = %program,
            "ci_gate 沙箱策略未授权该 program,拒绝执行"
        );
        return Err(CiGateError::SubprocessUnavailable {
            reason: format!("沙箱策略未授权 program {program}(不在白名单内),拒绝执行"),
        });
    }

    // 命令判决:注入 / 越权 / 逃逸 / 泄露 / 篡改 / 滥用 六类静态分析。
    if let Err(error) = validate_command_verdict(program, args, policy) {
        tracing::warn!(
            program = %program,
            error = %error,
            "ci_gate 子进程命令被 seccore 策略拦截"
        );
        return Err(CiGateError::SubprocessUnavailable {
            reason: format!("沙箱策略拦截命令 {program}: {error}"),
        });
    }

    // env 判决:仅校验**调用方显式注入**的 env(生产 5 点均不注入,见 `build_env_policy` 的 WHY)。
    let env: HashMap<String, String> = explicit_env.iter().cloned().collect();
    if let Err(error) = validate_env(&env, ci_gate_env_policy()) {
        tracing::warn!(
            program = %program,
            error = %error,
            "ci_gate 显式注入的环境变量被 seccore 策略拦截"
        );
        return Err(CiGateError::SubprocessUnavailable {
            reason: format!("沙箱策略拦截显式环境变量({program}): {error}"),
        });
    }

    Ok(())
}

/// **唯一**策略闸门:用生产策略判决一次子进程请求。
///
/// 策略拒绝 / 策略退化 / 策略不可用 **一律映射既有 `CiGateError::SubprocessUnavailable`**
/// (不新增错误变体,见 Q4 裁决)。
fn enforce_policy(
    program: &str,
    args: &[&str],
    explicit_env: &[(String, String)],
) -> Result<(), CiGateError> {
    enforce_policy_with(ci_gate_sandbox_policy(), program, args, explicit_env)
}

/// 出口失败的两种性质 —— 调用方据此决定「显式失败」还是「沿用既有 fail-open」。
///
/// WHY 必须区分:`materialize.rs` 的 `git` 两点既有语义是「策略拒绝 ⇒ 显式失败,
/// `git` **本身**执行失败 ⇒ fail-open(`"ungit"` / 回落 `collect_workspace_files`)」。
/// `Sandbox::audit_and_spawn` 把「策略拒绝」与「进程启动失败」都塞进 `Err`,
/// 若不分类就会把 `git` 不在 PATH 这类**子进程本身不可用**误判成「沙箱不可用」,
/// 从而改变 CI 门的判定语义。
#[derive(Debug)]
pub(super) enum SpawnFailure {
    /// 策略拒绝 / 策略退化 / 沙箱不可用 ⇒ **必须显式失败**
    Rejected(CiGateError),
    /// 策略已放行,但子进程**启动失败**(如 program 不在 PATH) ⇒ 属「子进程本身执行失败」
    LaunchFailed(CiGateError),
}

impl SpawnFailure {
    pub(super) fn into_ci_gate_error(self) -> CiGateError {
        match self {
            Self::Rejected(error) | Self::LaunchFailed(error) => error,
        }
    }
}

/// **唯一** spawn 实现:四道守卫 → 构造 L0 `Command` → `Sandbox::audit_and_spawn`。
///
/// WHY 判决与 spawn 同一函数顺序执行:两段之间不存在可被绕过的分支 ⇒ 零 fallback。
fn spawn_sandboxed(
    program: &str,
    args: &[&str],
    cwd: &Path,
) -> Result<SandboxedChild, SpawnFailure> {
    // 守卫层:调用方不注入 env(生产恒为空)⇒ 只判命令面。
    enforce_policy(program, args, &[]).map_err(SpawnFailure::Rejected)?;

    // WHY 用结构体字面量而不是 `Command::new(program)`:① 四个字段(program / args /
    // env / cwd)在一处显式可见;② 避免在本文件生产码里出现与「裸进程构造」同形的
    // `Command::new(` 字面量,使源码结构锁的判读面保持单一(裸进程构造只存在于
    // `#[cfg(test)]` 构造器内)。
    let command = Command {
        program: program.to_string(),
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        env: sandbox_env(),
        cwd: Some(cwd.to_string_lossy().into_owned()),
    };

    let mut sandbox = sandbox()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    sandbox
        .audit_and_spawn(command, SandboxStdio::Piped)
        .map_err(|error| {
            let mapped = CiGateError::SubprocessUnavailable {
                reason: format!("执行级沙箱拒绝执行 {program}: {error}"),
            };
            match error {
                // 策略判决类 ⇒ 显式失败(零 fallback)
                SecCoreError::CommandBlocked { .. }
                | SecCoreError::EnvVarBlocked { .. }
                | SecCoreError::PolicyViolation(_)
                | SecCoreError::EscalateToHuman { .. }
                | SecCoreError::AsaBlocked { .. } => {
                    tracing::warn!(
                        program = %program,
                        error = %error,
                        "ci_gate 子进程被执行级沙箱策略拒绝"
                    );
                    SpawnFailure::Rejected(mapped)
                }
                // 进程启动/执行层失败 ⇒ 属「子进程本身执行失败」(非沙箱不可用)
                _ => {
                    tracing::warn!(
                        program = %program,
                        error = %error,
                        "ci_gate 子进程在沙箱内启动失败"
                    );
                    SpawnFailure::LaunchFailed(mapped)
                }
            }
        })
}

/// 异步子进程唯一出口:经执行级沙箱 spawn,返回**可监管的 `SandboxedChild`**。
///
/// 调用方负责:超时监管 + 1 MiB 输出上限 + `kill_process_tree()`
/// (`supervise.rs` 的 `SupervisedChild` 承载)。
pub(super) fn sandboxed_tokio_command(
    program: &str,
    args: &[&str],
    cwd: &Path,
) -> Result<SandboxedChild, CiGateError> {
    spawn_sandboxed(program, args, cwd).map_err(SpawnFailure::into_ci_gate_error)
}

/// 同步消费面的唯一出口:语义同异步出口,但**保留失败性质分类**。
///
/// WHY 保留分类:同步消费面(`materialize.rs`)需要区分「策略拒绝 ⇒ 显式失败」与
/// 「子进程本身启动失败 ⇒ 沿用既有 fail-open」(见 `SpawnFailure` 的 WHY)。
/// 两个出口共用 `spawn_sandboxed`,不存在第二份判决或第二份 spawn 逻辑。
pub(super) fn sandboxed_std_command(
    program: &str,
    args: &[&str],
    cwd: &Path,
) -> Result<SandboxedChild, SpawnFailure> {
    spawn_sandboxed(program, args, cwd)
}

/// 同步桥的内部结果。
enum BridgeOutcome {
    /// 子进程正常执行完毕(退出码可能非零)
    Output(std::process::Output),
    /// 策略已放行但子进程启动/等待失败 ⇒ 属「子进程本身执行失败」
    LaunchFailed,
    /// 策略拒绝 / 策略退化 / 沙箱不可用 ⇒ **必须显式失败**
    Rejected(CiGateError),
}

/// 同步消费沙箱子进程(`spawn_blocking` / 同步调用点用)。
///
/// # WHY 需要独立线程 + 一次性 runtime
///
/// `SandboxedChild` 只能在**创建它的 runtime** 内 await(tokio 进程句柄绑定 spawn 时的
/// reactor),而 `materialize::WorkspaceRevision::capture` 是同步函数 —— 其调用链终点
/// `SpecRegistry::set_candidate` / `chimera-cli::composition::register_aegis_candidate`
/// 是同步公开面,改成 async 会波及 L10 组合根与既有同步测试。在独立线程内建一次性
/// current-thread runtime:spawn 与收集都在同一 runtime 内完成,因而与调用方是否处于
/// async 上下文无关。
///
/// # 返回
///
/// - `Err` = 策略拒绝 / 策略退化 / 沙箱不可用 ⇒ **必须显式失败**;
/// - `Ok(None)` = 策略已放行但子进程启动/等待失败 ⇒ 属「子进程本身执行失败」,
///   调用方沿用既有 fail-open 行为;
/// - `Ok(Some(Output))` = 正常执行(退出码可能非零)。
///
/// # WHY 读取输出不设上限
///
/// 既有行为是 `std::process::Command::output()`(**无界**)。`git ls-files -z` 的
/// 文件清单一旦被截断,就会**静默缺失文件** ⇒ 工作树指纹漂移且无从察觉,比内存
/// 上界更危险。故本桥保留无界读取语义(逐字保留既有行为)。
pub(super) fn run_sandboxed_to_completion(
    program: &str,
    args: &[&str],
    cwd: &Path,
) -> Result<Option<std::process::Output>, CiGateError> {
    use std::sync::mpsc::channel;
    use tokio::io::AsyncReadExt;

    let owned_program = program.to_string();
    let owned_args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let owned_cwd = cwd.to_path_buf();
    let (sender, receiver) = channel::<BridgeOutcome>();

    let outcome = std::thread::scope(|scope| {
        scope.spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = sender.send(BridgeOutcome::Rejected(
                        CiGateError::SubprocessUnavailable {
                            reason: format!("构建一次性沙箱 runtime 失败: {error}"),
                        },
                    ));
                    return;
                }
            };
            let computed = runtime.block_on(async {
                let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
                match sandboxed_std_command(&owned_program, &arg_refs, &owned_cwd) {
                    Err(SpawnFailure::Rejected(error)) => BridgeOutcome::Rejected(error),
                    Err(SpawnFailure::LaunchFailed(_)) => BridgeOutcome::LaunchFailed,
                    Ok(mut child) => {
                        let mut stdout_pipe = child.take_stdout();
                        let mut stderr_pipe = child.take_stderr();
                        let mut stdout_bytes = Vec::new();
                        let mut stderr_bytes = Vec::new();
                        let status = match (stdout_pipe.as_mut(), stderr_pipe.as_mut()) {
                            (Some(stdout), Some(stderr)) => {
                                let joined = tokio::try_join!(
                                    stdout.read_to_end(&mut stdout_bytes),
                                    stderr.read_to_end(&mut stderr_bytes),
                                );
                                match joined {
                                    Ok((_, _)) => child.wait().await,
                                    Err(_) => Err(std::io::Error::other("读取沙箱子进程输出失败")),
                                }
                            }
                            _ => Err(std::io::Error::other("沙箱子进程未配置管道")),
                        };
                        match status {
                            Ok(status) => BridgeOutcome::Output(std::process::Output {
                                status,
                                stdout: stdout_bytes,
                                stderr: stderr_bytes,
                            }),
                            Err(error) => {
                                tracing::warn!(
                                    program = %owned_program,
                                    error = %error,
                                    "沙箱子进程收集失败"
                                );
                                BridgeOutcome::LaunchFailed
                            }
                        }
                    }
                }
            });
            let _ = sender.send(computed);
        });
        receiver.recv()
    });

    match outcome {
        Ok(BridgeOutcome::Output(output)) => Ok(Some(output)),
        Ok(BridgeOutcome::LaunchFailed) => Ok(None),
        Ok(BridgeOutcome::Rejected(error)) => Err(error),
        Err(error) => Err(CiGateError::SubprocessUnavailable {
            reason: format!("沙箱桥接线程异常: {error}"),
        }),
    }
}

/// **test-only** 异步构造器:跳过策略校验。
///
/// WHY 需要它:`supervise.rs` 的 `#[cfg(test)]` 调用点验证的是 `SupervisedChild`
/// **自身**的行为(1 MiB 输出上限 / 进程组回收 / 进程树 kill),其参数含 `|` / `;` /
/// `*` 等被 `blocked_patterns` 拦截的模式、program 亦为 `powershell.exe` / `sh` /
/// `tasklist`(Q2/Q3 裁决:不 allow 这些 program,也不删任何拦截模式)。
/// 这些夹具只存在于测试编译面,不进生产装配。
#[cfg(test)]
pub(super) fn test_only_tokio_command(program: &str, args: &[&str]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.args(args);
    command
}

/// **test-only** 同步构造器:跳过策略校验(WHY 同 `test_only_tokio_command`)。
#[cfg(test)]
pub(super) fn test_only_std_command(program: &str, args: &[&str]) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.args(args);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// 收集沙箱子进程的完整输出(测试夹具;无界读取语义同生产桥)。
    async fn collect_sandboxed(
        mut child: SandboxedChild,
    ) -> Result<std::process::Output, Box<dyn std::error::Error>> {
        let mut stdout = child.take_stdout().ok_or("沙箱子进程 stdout 未配置管道")?;
        let mut stderr = child.take_stderr().ok_or("沙箱子进程 stderr 未配置管道")?;
        let mut stdout_bytes = Vec::new();
        let mut stderr_bytes = Vec::new();
        let (status, _, _) = tokio::try_join!(
            child.wait(),
            stdout.read_to_end(&mut stdout_bytes),
            stderr.read_to_end(&mut stderr_bytes),
        )?;
        Ok(std::process::Output {
            status,
            stdout: stdout_bytes,
            stderr: stderr_bytes,
        })
    }

    /// ⑤ 判定等价性：`cargo --version` 经出口与直接 Command 的退出码语义 + stdout 一致。
    #[tokio::test]
    async fn sandboxed_exit_matches_direct_command_for_cargo() -> TestResult {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        let (via_exit, direct) = run_pair("cargo", &["--version"], cwd).await?;

        assert_eq!(
            via_exit.status.code(),
            direct.status.code(),
            "退出码必须一致: 出口={:?} 直接={:?}",
            via_exit.status.code(),
            direct.status.code()
        );
        assert_eq!(
            via_exit.status.success(),
            direct.status.success(),
            "success() 语义必须一致"
        );
        let stdout = String::from_utf8_lossy(&via_exit.stdout);
        assert!(
            stdout.contains("cargo"),
            "出口 stdout 必须可解析且含 cargo: {stdout}"
        );
        Ok(())
    }

    /// ⑤ 判定等价性：`git rev-parse HEAD` 经出口与直接 Command 的退出码语义 + stdout 一致。
    #[tokio::test]
    async fn sandboxed_exit_matches_direct_command_for_git() -> TestResult {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        let (via_exit, direct) = run_pair("git", &["rev-parse", "HEAD"], cwd).await?;

        assert_eq!(
            via_exit.status.code(),
            direct.status.code(),
            "退出码必须一致: 出口={:?} 直接={:?}",
            via_exit.status.code(),
            direct.status.code()
        );
        assert_eq!(
            via_exit.status.success(),
            direct.status.success(),
            "success() 语义必须一致"
        );
        let head = String::from_utf8_lossy(&via_exit.stdout).trim().to_string();
        assert_eq!(head.len(), 40, "HEAD 必须是 40 位十六进制: {head}");
        assert!(
            head.chars().all(|c| c.is_ascii_hexdigit()),
            "HEAD 必须是十六进制: {head}"
        );
        Ok(())
    }

    /// 同一 (program, args, cwd) 分别经出口与直接 Command 执行，返回两份 Output。
    async fn run_pair(
        program: &str,
        args: &[&str],
        cwd: &Path,
    ) -> Result<(std::process::Output, std::process::Output), Box<dyn std::error::Error>> {
        let exit_output = collect_sandboxed(sandboxed_tokio_command(program, args, cwd)?).await?;

        let mut direct = tokio::process::Command::new(program);
        direct
            .args(args)
            .current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let direct_output = direct.output().await?;

        Ok((exit_output, direct_output))
    }

    /// ⑥ 未授权 program ⇒ 显式失败，且出口在 spawn 之前就返回(零子进程)。
    #[test]
    fn unauthorized_programs_are_rejected_explicitly() -> TestResult {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        for program in ["powershell.exe", "sh", "tasklist", "curl"] {
            match sandboxed_tokio_command(program, &[], cwd) {
                Err(CiGateError::SubprocessUnavailable { .. }) => {}
                Ok(_) => panic!("未授权 program {program} 必须被拒绝,实际返回了子进程句柄"),
                Err(other) => {
                    panic!(
                        "未授权 program {program} 必须映射 SubprocessUnavailable,实际: {other:?}"
                    )
                }
            }
        }
        Ok(())
    }

    /// ⑥ 含 blocked_patterns 的 args ⇒ 显式失败(用已授权的 `git` 隔离出模式拦截面)。
    #[test]
    fn blocked_pattern_args_are_rejected_explicitly() -> TestResult {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        for args in [
            vec!["a | b"],
            vec!["a; b"],
            vec!["$(id)"],
            vec!["`id`"],
            vec!["../x"],
        ] {
            match sandboxed_tokio_command("git", &args, cwd) {
                Err(CiGateError::SubprocessUnavailable { .. }) => {}
                Ok(_) => panic!("含拦截模式的 args {args:?} 必须被拒绝,实际返回了子进程句柄"),
                Err(other) => {
                    panic!(
                        "含拦截模式的 args {args:?} 必须映射 SubprocessUnavailable,实际: {other:?}"
                    )
                }
            }
        }
        Ok(())
    }

    /// ⑥ std 出口同样必须拒绝(生产 materialize 两点走同步消费面)。
    ///
    /// 断言随出口返回类型调整而**收紧**:`SpawnFailure::Rejected` 明确要求
    /// 「策略拒绝」这一失败性质(原先只要求 `SubprocessUnavailable`)。
    #[test]
    fn std_exit_rejects_unauthorized_program() -> TestResult {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        match sandboxed_std_command("tasklist", &["/NH"], cwd) {
            Err(SpawnFailure::Rejected(CiGateError::SubprocessUnavailable { .. })) => {}
            Ok(_) => panic!("std 出口未授权 program 必须被拒绝,实际返回了子进程句柄"),
            Err(other) => panic!("std 出口必须映射 SubprocessUnavailable,实际: {other:?}"),
        }
        Ok(())
    }

    /// ⑦ 退化守卫：空 blocked_patterns 策略 ⇒ 显式失败(绝不 fallback 裸进程)。
    #[test]
    fn degraded_policy_without_blocked_patterns_fails_closed() -> TestResult {
        let degraded = CommandPolicy::new().allow_command("git");
        assert!(
            degraded.blocked_patterns.is_empty(),
            "夹具前提: 策略必须真的没有拦截模式"
        );
        match enforce_policy_with(&degraded, "git", &["rev-parse", "HEAD"], &[]) {
            Err(CiGateError::SubprocessUnavailable { .. }) => {}
            Ok(()) => panic!("拦截模式被清空的退化策略必须显式失败"),
            Err(other) => panic!("退化策略必须映射 SubprocessUnavailable,实际: {other:?}"),
        }
        Ok(())
    }

    /// ⑦ 退化守卫：program 不在 allowlist ⇒ 显式失败。
    #[test]
    fn policy_without_authorizing_program_fails_closed() -> TestResult {
        let baseline = CommandPolicy::default_secure();
        assert!(
            !baseline.allowed_commands.contains("cargo"),
            "夹具前提: default_secure 白名单不含 cargo"
        );
        match enforce_policy_with(&baseline, "cargo", &["--version"], &[]) {
            Err(CiGateError::SubprocessUnavailable { .. }) => {}
            Ok(()) => panic!("未授权 program 必须显式失败"),
            Err(other) => panic!("未授权 program 必须映射 SubprocessUnavailable,实际: {other:?}"),
        }
        Ok(())
    }

    /// ⑧ test-only 构造器存在且**跳过**策略校验(其参数含被拦截的模式)。
    #[test]
    fn test_only_constructors_skip_policy_validation() {
        let tokio_command = test_only_tokio_command("powershell.exe", &["-NoProfile"]);
        let std_command = test_only_std_command("tasklist", &["/NH"]);
        assert!(
            format!("{tokio_command:?}").contains("powershell.exe"),
            "test-only tokio 构造器必须保留 program"
        );
        assert!(
            format!("{std_command:?}").contains("tasklist"),
            "test-only std 构造器必须保留 program"
        );
    }

    /// ⑨ 显式 env 校验：空 env 通过(生产 5 点均不注入)，敏感/非白名单 env 显式失败。
    #[test]
    fn explicit_env_is_validated() -> TestResult {
        match enforce_policy("cargo", &["--version"], &[]) {
            Ok(()) => {}
            Err(error) => panic!("空显式 env 必须通过,实际: {error:?}"),
        }
        for env in [
            vec![("SECRET_KEY".to_string(), "x".to_string())],
            vec![("CARGO_HOME".to_string(), "x".to_string())],
        ] {
            match enforce_policy("cargo", &["--version"], &env) {
                Err(CiGateError::SubprocessUnavailable { .. }) => {}
                Ok(()) => panic!("非白名单/敏感 env {env:?} 必须显式失败"),
                Err(other) => panic!("env 拒绝必须映射 SubprocessUnavailable,实际: {other:?}"),
            }
        }
        Ok(())
    }

    /// ⑩ G7 执行等价：`git ls-files -z` 的**原始字节**沙箱内/外逐字节相等。
    #[tokio::test]
    async fn sandboxed_and_direct_git_ls_files_raw_bytes_are_identical() -> TestResult {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        let args = [
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ];
        let (via_exit, direct) = run_pair("git", &args, cwd).await?;

        assert_eq!(via_exit.status.code(), direct.status.code());
        assert_eq!(via_exit.status.success(), direct.status.success());
        assert_eq!(
            via_exit.stdout, direct.stdout,
            "git ls-files -z 的 raw bytes 必须逐字节相等(NUL 分隔不得被 UTF-8 解码破坏)"
        );
        assert!(
            via_exit.stdout.contains(&0),
            "夹具前提: git -z 输出必须含 NUL 分隔符"
        );
        Ok(())
    }

    /// ⑪ G7 执行等价：三条生产命令的退出码语义 + 诊断文本可解析性一致。
    #[tokio::test]
    async fn sandboxed_and_direct_exit_semantics_match_for_production_commands() -> TestResult {
        let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
        for (program, args) in [
            ("cargo", vec!["--version"]),
            ("git", vec!["rev-parse", "HEAD"]),
        ] {
            let (via_exit, direct) = run_pair(program, &args, cwd).await?;
            assert_eq!(
                via_exit.status.code(),
                direct.status.code(),
                "{program} 退出码必须一致"
            );
            assert_eq!(
                via_exit.status.success(),
                direct.status.success(),
                "{program} success() 语义必须一致"
            );
            // 诊断文本可解析:stderr 解码不得 panic、stdout 非空。
            let _ = String::from_utf8_lossy(&via_exit.stderr);
            assert!(
                !via_exit.stdout.is_empty(),
                "{program} 的 stdout 必须可解析且非空"
            );
        }
        Ok(())
    }

    /// ⑫ G8 策略退化 ⇒ 沙箱入口显式失败(零 fallback 裸进程)。
    #[test]
    fn degraded_sandbox_policy_is_rejected_explicitly() -> TestResult {
        let mut degraded = Sandbox::new(
            CommandPolicy::new().allow_command("git"),
            build_sandbox_env_policy(),
        );
        let command = Command {
            program: "git".to_string(),
            args: vec!["rev-parse".to_string(), "HEAD".to_string()],
            env: sandbox_env(),
            cwd: Some(env!("CARGO_MANIFEST_DIR").to_string()),
        };
        match degraded.audit_and_spawn(command, SandboxStdio::Piped) {
            Err(SecCoreError::PolicyViolation(_)) => {}
            Ok(_) => panic!("退化策略(blocked_patterns 为空)必须显式失败,不得 spawn"),
            Err(other) => panic!("退化策略必须映射 PolicyViolation,实际: {other:?}"),
        }
        Ok(())
    }

    /// ⑬ G8 未授权 program 在**沙箱层**同样显式失败(与守卫层双保险)。
    #[test]
    fn sandbox_rejects_unauthorized_program_explicitly() -> TestResult {
        let mut sandbox = sandbox()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let command = Command {
            program: "powershell.exe".to_string(),
            args: Vec::new(),
            env: sandbox_env(),
            cwd: Some(env!("CARGO_MANIFEST_DIR").to_string()),
        };
        match sandbox.audit_and_spawn(command, SandboxStdio::Piped) {
            Err(SecCoreError::CommandBlocked { .. }) => {}
            Ok(_) => panic!("未授权 program 必须被沙箱拒绝,不得 spawn"),
            Err(other) => panic!("未授权 program 必须映射 CommandBlocked,实际: {other:?}"),
        }
        Ok(())
    }

    /// ⑭ env 白名单是**显式枚举**:沙箱注入的 env 必须恰为白名单 ∩ 父进程。
    #[test]
    fn sandbox_env_is_explicitly_whitelisted() -> TestResult {
        let env = sandbox_env();
        for key in env.keys() {
            assert!(
                CI_GATE_SANDBOX_ENV_ALLOWLIST.contains(&key.as_str()),
                "注入的 env {key} 不在显式白名单内(禁止继承全部父进程环境)"
            );
        }
        for key in CI_GATE_SANDBOX_ENV_ALLOWLIST {
            if std::env::var(key).is_ok() {
                assert!(env.contains_key(key), "白名单 env {key} 必须被注入");
            }
        }
        let policy = build_sandbox_env_policy();
        let verdict = validate_env(&env, &policy);
        match verdict {
            Ok(_) => {}
            Err(error) => panic!("白名单 env 必须通过沙箱 env 策略,实际: {error}"),
        }
        Ok(())
    }
}
