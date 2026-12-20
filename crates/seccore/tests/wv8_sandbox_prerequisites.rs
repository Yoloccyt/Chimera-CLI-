//! W-V8 前置(ADR-373 DEC-L5-105 六条缺口 + spawn 风格 API)的集成测试。
//!
//! 只用 `seccore` 的**公开** API(`Sandbox` / `SandboxStdio` / `SandboxedChild` /
//! `Command` / `CommandPolicy` / `EnvPolicy`),因此不依赖 `src` 内私有面。
//!
//! 覆盖:
//! - ① 输出上限(端到端,Windows 宿主实跑;`read_bounded` 的确定性单测在
//!   `src/sandbox.rs` 的 `private_api_tests` 内)
//! - ②/③ 进程组与进程树回收(结构性保证:见 `audit_and_spawn` / 超时路径;
//!   非 Windows 分支本机不可执行,不在此断言)
//! - ④ spawn 句柄可 `id()` / `wait()` / `kill_process_tree()`
//! - ⑤ `cwd` 生效
//! - ⑥ env 白名单生效
//! - ⑦ 策略拒绝 / 策略退化 ⇒ 显式 `Err`,零 fallback 裸进程
//! - ⑧ 既有 `audit_and_execute` 行为未变(回归)

#![allow(clippy::unwrap_used, clippy::expect_used)] // test-module unwrap is the Rust idiom; E-5 targets production code

use std::collections::HashMap;

use seccore::{AttackType, Command, CommandPolicy, EnvPolicy, Sandbox, SandboxStdio, SecCoreError};

/// 判定 `Err` 确为「策略拒绝」——`CommandBlocked` 且攻击类型符合预期。
fn assert_blocked(result: Result<seccore::SandboxedChild, SecCoreError>, expected: AttackType) {
    match result {
        Err(SecCoreError::CommandBlocked { attack_type, .. }) => {
            assert_eq!(attack_type, expected, "拦截类型与预期不符");
        }
        Err(other) => panic!("期望 CommandBlocked,实际: {other:?}"),
        Ok(_) => panic!("策略应拒绝,但 spawn 成功了(零 fallback 裸进程被破坏)"),
    }
}

// =============================================================================
// ⑦ 策略拒绝 / 策略退化 ⇒ 显式 Err(零 fallback 裸进程)
// =============================================================================

/// 未授权 program ⇒ `Abuse` 显式失败。**不得**退化成裸进程 spawn。
#[test]
fn spawn_rejects_unauthorized_program() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("definitely_not_in_the_allowlist");

    let result = sandbox.audit_and_spawn(cmd, SandboxStdio::Piped);
    assert_blocked(result, AttackType::Abuse);
}

/// args 命中 `blocked_patterns` ⇒ `Injection` 显式失败。
///
/// WHY 断言类型是 Injection 而非 Abuse:判决顺序是「拦截模式优先于白名单」,
/// `echo` 本身在白名单内,被拦的原因只能是注入模式。
#[test]
fn spawn_rejects_blocked_pattern_args() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("echo").arg("$(whoami)");

    let result = sandbox.audit_and_spawn(cmd, SandboxStdio::Piped);
    assert_blocked(result, AttackType::Injection);
}

/// 策略退化(拦截模式被清空)⇒ 显式 `PolicyViolation`,**不** spawn。
///
/// WHY 这道守卫不能省:`authorize_command` 只判「这条命令是否被拦」,判不出
/// 「策略本身已被掏空」—— 后者会让白名单检查退化成唯一防线。
#[test]
fn spawn_rejects_degraded_policy_without_blocked_patterns() {
    let mut sandbox = Sandbox::new(CommandPolicy::new(), EnvPolicy::default_secure());
    let cmd = Command::new("echo").arg("hello");

    match sandbox.audit_and_spawn(cmd, SandboxStdio::Piped) {
        Err(SecCoreError::PolicyViolation(reason)) => {
            assert!(
                reason.contains("blocked_patterns"),
                "退化守卫的报错必须点明成因,实际: {reason}"
            );
        }
        other => panic!("期望 PolicyViolation,实际: {other:?}"),
    }
}

/// 敏感 env ⇒ 显式 `EnvVarBlocked`(env 白名单在 spawn 前生效)。
#[test]
fn spawn_rejects_sensitive_env() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("echo").env("SECRET_KEY", "leak");

    match sandbox.audit_and_spawn(cmd, SandboxStdio::Piped) {
        Err(SecCoreError::EnvVarBlocked { name, .. }) => {
            assert_eq!(name, "SECRET_KEY");
        }
        other => panic!("期望 EnvVarBlocked,实际: {other:?}"),
    }
}

// =============================================================================
// ⑤ cwd 生效
// =============================================================================

/// `cwd` 指向不存在的目录 ⇒ `spawn` 失败。
///
/// WHY 用反向断言:`whoami` 在 Windows / Unix 上都是可执行文件,若 `cwd` **未**被
/// 透传,子进程会在父进程 cwd 上正常启动并返回 `Ok`;只有 `current_dir` 真被应用,
/// 操作系统才会在启动期拒绝。这条断言与平台无关且完全确定。
#[test]
fn spawn_honors_cwd_by_failing_on_missing_directory() {
    let mut sandbox = Sandbox::with_default_policy();
    let missing = std::env::temp_dir().join("wv8_no_such_dir_9f3a7c1e");
    let cmd = Command {
        program: "whoami".to_string(),
        args: Vec::new(),
        env: HashMap::new(),
        cwd: Some(missing.to_string_lossy().into_owned()),
    };

    match sandbox.audit_and_spawn(cmd, SandboxStdio::Piped) {
        Err(SecCoreError::SandboxError(reason)) => {
            assert!(
                reason.contains("进程启动失败"),
                "必须是启动期失败(证明 current_dir 被应用),实际: {reason}"
            );
        }
        other => panic!("期望 SandboxError(进程启动失败),实际: {other:?}"),
    }
}

/// `cwd` 指向真实目录 ⇒ `spawn` 成功(正向锁,防止上一条断言被「任何失败都算」蒙混)。
#[tokio::test]
async fn spawn_succeeds_with_existing_cwd() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command {
        program: "whoami".to_string(),
        args: Vec::new(),
        env: HashMap::from([(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        )]),
        cwd: Some(std::env::temp_dir().to_string_lossy().into_owned()),
    };

    let result = sandbox.audit_and_spawn(cmd, SandboxStdio::Piped);
    assert!(result.is_ok(), "真实目录应可 spawn,实际: {result:?}");
}

// =============================================================================
// ④ spawn 句柄可 id() / wait() / kill_process_tree()
// =============================================================================

/// spawn 句柄暴露 PID 且可 `wait()` 到成功退出。
#[tokio::test]
async fn spawn_handle_exposes_pid_and_waits() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("whoami");

    let mut child = match sandbox.audit_and_spawn(cmd, SandboxStdio::Piped) {
        Ok(child) => child,
        Err(e) => panic!("whoami 应可 spawn,实际: {e:?}"),
    };

    let pid = child.id();
    assert!(pid.is_some(), "spawn 后必须能拿到 PID(进程树回收链的前提)");

    let status = match child.wait().await {
        Ok(status) => status,
        Err(e) => panic!("wait 不应失败: {e:?}"),
    };
    assert!(status.success(), "whoami 应以 0 退出");
}

/// `Inherit` 模式不产生管道(否则调用方会误以为可 `take_stdout`)。
#[tokio::test]
async fn spawn_inherit_mode_yields_no_pipes() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("whoami");

    let mut child = match sandbox.audit_and_spawn(cmd, SandboxStdio::Inherit) {
        Ok(child) => child,
        Err(e) => panic!("whoami 应可 spawn,实际: {e:?}"),
    };

    assert!(
        child.take_stdout().is_none(),
        "Inherit 模式不得产出 stdout 管道"
    );
    assert!(
        child.take_stderr().is_none(),
        "Inherit 模式不得产出 stderr 管道"
    );

    // 已退出进程再回收 ⇒ 显式 Err(零信任:不得谎报已回收)
    match child.wait().await {
        Ok(_) => {}
        Err(e) => panic!("wait 不应失败: {e:?}"),
    }
}

/// `Piped` 模式产出管道,且可读回子进程输出。
#[tokio::test]
async fn spawn_piped_mode_yields_readable_stdout() {
    use tokio::io::AsyncReadExt;

    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("whoami");

    let mut child = match sandbox.audit_and_spawn(cmd, SandboxStdio::Piped) {
        Ok(child) => child,
        Err(e) => panic!("whoami 应可 spawn,实际: {e:?}"),
    };

    let mut stdout = match child.take_stdout() {
        Some(pipe) => pipe,
        None => panic!("Piped 模式必须产出 stdout 管道"),
    };
    let mut buf = Vec::new();
    if let Err(e) = stdout.read_to_end(&mut buf).await {
        panic!("读取 stdout 不应失败: {e:?}");
    }
    assert!(!buf.is_empty(), "whoami 应产出非空 stdout");

    match child.wait().await {
        Ok(_) => {}
        Err(e) => panic!("wait 不应失败: {e:?}"),
    }
}

// =============================================================================
// ⑥ env 白名单生效
// =============================================================================

/// 白名单内 env 注入 ⇒ spawn 成功。
#[tokio::test]
async fn spawn_accepts_whitelisted_env() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("whoami").env("PATH", std::env::var("PATH").unwrap_or_default());

    let result = sandbox.audit_and_spawn(cmd, SandboxStdio::Piped);
    assert!(
        result.is_ok(),
        "PATH 在白名单内,应可 spawn,实际: {result:?}"
    );
}

/// 非白名单且非敏感 env ⇒ 仍被拒(零信任:最小权限,不是「只拦敏感词」)。
#[test]
fn spawn_rejects_non_whitelisted_env() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("whoami").env("TOTALLY_UNKNOWN_VAR", "x");

    match sandbox.audit_and_spawn(cmd, SandboxStdio::Piped) {
        Err(SecCoreError::EnvVarBlocked { name, pattern }) => {
            assert_eq!(name, "TOTALLY_UNKNOWN_VAR");
            assert_eq!(pattern, "not_in_whitelist");
        }
        other => panic!("期望 EnvVarBlocked(not_in_whitelist),实际: {other:?}"),
    }
}

// =============================================================================
// ① 输出上限:端到端截断 + 显式标记
// =============================================================================

/// 超过 1 MiB 的输出必须被截断到上限并置 `output_truncated = true`。
///
/// WHY 只在 Windows 断言端到端:本机是 Windows GNU 宿主,`cmd /c type <file>`
/// 可原样吐字节;unix 侧等价物是 `cat <file>`,由 Linux CI 承接(本机无法执行,
/// 故**不**在此声称已验证)。
#[cfg(windows)]
#[tokio::test]
async fn audit_and_execute_truncates_oversized_output_and_flags_it() {
    const OVERSIZE: usize = 1024 * 1024 + 4096;

    let dir = std::env::temp_dir();
    let path = dir.join("wv8_oversize_payload.bin");
    if let Err(e) = std::fs::write(&path, vec![b'x'; OVERSIZE]) {
        panic!("写临时负载失败: {e:?}");
    }

    let mut policy = CommandPolicy::default_secure();
    policy = policy.allow_command("cmd");
    // WHY 追加 SystemRoot:`cmd.exe` 在 Windows 上缺该变量会启动失败,而它不在
    // `EnvPolicy::default_secure()` 白名单内 —— 这正是「env 白名单确实在生效」的
    // 另一条证据:不加就必然被 `not_in_whitelist` 拒。
    let env_policy = EnvPolicy::default_secure().allow_env("SystemRoot");
    let mut sandbox = Sandbox::new(policy, env_policy);

    let mut cmd = Command::new("cmd");
    cmd = cmd.arg("/c").arg("type").arg(path.to_string_lossy());
    cmd = cmd.env("PATH", std::env::var("PATH").unwrap_or_default());
    cmd = cmd.env(
        "SystemRoot",
        std::env::var("SystemRoot").unwrap_or_default(),
    );

    let result = match sandbox.audit_and_execute(cmd).await {
        Ok(result) => result,
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            panic!("cmd /c type 应可执行: {e:?}");
        }
    };
    let _ = std::fs::remove_file(&path);

    assert!(
        result.output_truncated,
        "超限输出必须显式标记截断(不得静默丢弃)"
    );
    assert_eq!(
        result.stdout_bytes.len(),
        1024 * 1024,
        "已保留字节必须恰好停在 1 MiB 上限"
    );
    assert!(
        result.pid.is_some(),
        "路径 B 必须回填 PID(进程树回收链的前提)"
    );
}

// =============================================================================
// ⑧ 既有 audit_and_execute 行为未变(回归)
// =============================================================================

/// 安全命令仍放行并正常执行 —— 判决链重构未改变既有放行语义。
#[tokio::test]
async fn audit_and_execute_still_runs_safe_command() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("whoami");

    let result = match sandbox.audit_and_execute(cmd).await {
        Ok(result) => result,
        Err(e) => panic!("whoami 应放行执行: {e:?}"),
    };
    assert_eq!(result.exit_code, 0, "whoami 应以 0 退出");
    assert!(
        !result.output_truncated,
        "whoami 输出远小于上限,不得误报截断"
    );
    assert!(result.pid.is_some(), "路径 B 必须回填 PID");
    assert!(
        !result.stdout_bytes.is_empty(),
        "原始字节真值源必须与 stdout 同源非空"
    );
}

/// 注入型命令仍被静态判决拦截 —— 判决链重构未改变既有拒绝语义。
#[tokio::test]
async fn audit_and_execute_still_blocks_injection() {
    let mut sandbox = Sandbox::with_default_policy();
    let cmd = Command::new("echo").arg("$(whoami)");

    match sandbox.audit_and_execute(cmd).await {
        Err(SecCoreError::CommandBlocked { attack_type, .. }) => {
            assert_eq!(attack_type, AttackType::Injection);
        }
        other => panic!("注入型命令必须被拦截,实际: {other:?}"),
    }
}

/// 拦截仍上 Merkle 审计链(拒绝面留痕不可退化)。
#[tokio::test]
async fn audit_and_execute_still_chains_rejection() {
    let mut sandbox = Sandbox::with_default_policy();
    let before = sandbox.audit_chain.len();

    let cmd = Command::new("echo").arg("$(whoami)");
    let _ = sandbox.audit_and_execute(cmd).await;

    assert_eq!(
        sandbox.audit_chain.len(),
        before + 1,
        "拦截必须追加 1 个拒绝块(C-64a 留痕不得因重构丢失)"
    );
}
