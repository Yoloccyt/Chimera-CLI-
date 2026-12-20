//! W-V8 Phase 3b —— ci_gate 执行级沙箱 **G7 / G8** 集成测试面。
//!
//! # 为什么这里能测「沙箱内 / 沙箱外」
//!
//! 本波次把 `ci_gate` 生产 5 点接到 `Sandbox::audit_and_spawn`(执行级沙箱)后,
//! 「沙箱内」= 经沙箱 spawn + `env_clear()` + 显式 env 白名单;「沙箱外」= 直接
//! `tokio::process::Command`(继承父进程全部 env)。本文件用**同一组命令**跑两条路径
//! 并对拍。
//!
//! # 本文件锁什么
//!
//! - **G7**:沙箱内 / 外**判定结果等价**(退出码语义 + `success()` + 诊断文本可解析
//!   + `git ls-files -z` 的 raw bytes 逐字节相等);
//! - **G8**:沙箱**不可用 / 策略拒绝 / 策略退化 ⇒ 显式失败**,且出口内**无 fallback
//!   裸进程分支**(源码结构锁);
//! - **env 白名单不降级**:白名单必须是显式具名枚举,不得放宽成「继承全部」。
//!
//! # 关于生产 `cargo test --locked --workspace` 的执行等价
//!
//! 全量 workspace 测试**无法**在本测试内执行(嵌套 cargo 会与外层争用构建锁,
//! 且耗时以小时计)。故本文件对生产 args 断言**判决等价**(沙箱内外同一结论),
//! 对执行等价用同 program / 同出口 / 同 env 白名单的 `cargo --version` 覆盖。
//! 该限制在 ADR-375 §5 与进度报告中如实登记。
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use gsoe_evolution::ci_gate::{ci_gate_sandbox_policy, CI_GATE_SANDBOX_ENV_ALLOWLIST};
use seccore::policy::{validate_command_verdict, EnvPolicy};
use seccore::types::Command;
use seccore::{Sandbox, SandboxStdio, SandboxedChild, SecCoreError};

type TestResult = Result<(), Box<dyn std::error::Error>>;
type OutputResult = Result<std::process::Output, Box<dyn std::error::Error>>;

/// 生产 CI 门的真实 cargo args(实读 `src/ci_gate/gate.rs` 的 `:382-400`)。
const PRODUCTION_CARGO_TEST_ARGS: [&str; 5] = ["test", "--locked", "--workspace", "--", "--quiet"];
const PRODUCTION_CARGO_CLIPPY_ARGS: [&str; 6] = [
    "clippy",
    "--locked",
    "--all-targets",
    "--",
    "-D",
    "warnings",
];

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn ci_gate_dir() -> PathBuf {
    src_dir().join("ci_gate")
}

/// 与生产出口同构的沙箱实例:命令策略 = `ci_gate_sandbox_policy()`,
/// env 策略 = `EnvPolicy::default_secure()` ∪ 公开白名单常量。
fn build_sandbox() -> Sandbox {
    let mut env_policy = EnvPolicy::default_secure();
    for key in CI_GATE_SANDBOX_ENV_ALLOWLIST {
        env_policy = env_policy.allow_env(key);
    }
    Sandbox::new(ci_gate_sandbox_policy().clone(), env_policy)
}

/// 与生产出口同构的注入 env:白名单 ∩ 父进程当前值(缺失即不注入)。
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

fn sandbox_command(program: &str, args: &[&str], cwd: &Path) -> Command {
    Command {
        program: program.to_string(),
        args: args.iter().map(|arg| (*arg).to_string()).collect(),
        env: sandbox_env(),
        cwd: Some(cwd.to_string_lossy().into_owned()),
    }
}

async fn collect_sandboxed(child: SandboxedChild) -> OutputResult {
    use tokio::io::AsyncReadExt;
    let mut child = child;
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

/// 沙箱内执行:经 `Sandbox::audit_and_spawn`。
async fn run_sandboxed(program: &str, args: &[&str], cwd: &Path) -> OutputResult {
    let mut sandbox = build_sandbox();
    let child =
        sandbox.audit_and_spawn(sandbox_command(program, args, cwd), SandboxStdio::Piped)?;
    collect_sandboxed(child).await
}

/// 沙箱外执行:直接 `tokio::process::Command`(继承父进程全部 env)。
async fn run_direct(program: &str, args: &[&str], cwd: &Path) -> OutputResult {
    let mut direct = tokio::process::Command::new(program);
    direct
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(direct.output().await?)
}

/// G7-1:`git rev-parse HEAD` 沙箱内 / 外判定等价(退出码 + success + raw bytes)。
#[tokio::test]
async fn g7_git_rev_parse_is_equivalent_inside_and_outside_sandbox() -> TestResult {
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
    let via_sandbox = run_sandboxed("git", &["rev-parse", "HEAD"], cwd).await?;
    let direct = run_direct("git", &["rev-parse", "HEAD"], cwd).await?;

    assert_eq!(
        via_sandbox.status.code(),
        direct.status.code(),
        "退出码语义必须一致"
    );
    assert_eq!(
        via_sandbox.status.success(),
        direct.status.success(),
        "success() 分类必须一致"
    );
    assert_eq!(
        via_sandbox.stdout, direct.stdout,
        "HEAD raw bytes 必须逐字节相等"
    );
    let head = String::from_utf8_lossy(&via_sandbox.stdout)
        .trim()
        .to_string();
    assert_eq!(head.len(), 40, "诊断文本必须可解析为 40 位十六进制: {head}");
    Ok(())
}

/// G7-2:`git ls-files -z` 的 **raw bytes** 沙箱内 / 外逐字节相等(NUL 不得被破坏)。
#[tokio::test]
async fn g7_git_ls_files_raw_bytes_are_identical_inside_and_outside_sandbox() -> TestResult {
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
    let args = [
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
    ];
    let via_sandbox = run_sandboxed("git", &args, cwd).await?;
    let direct = run_direct("git", &args, cwd).await?;

    assert_eq!(via_sandbox.status.code(), direct.status.code());
    assert_eq!(via_sandbox.status.success(), direct.status.success());
    assert_eq!(
        via_sandbox.stdout, direct.stdout,
        "git -z 的 raw bytes 必须逐字节相等(不得经 String 解码)"
    );
    assert!(
        via_sandbox.stdout.contains(&0),
        "夹具前提: git -z 输出必须含 NUL 分隔符"
    );
    Ok(())
}

/// G7-3:`cargo --version`(生产 program + 生产出口 + 生产 env 白名单)判定等价。
#[tokio::test]
async fn g7_cargo_version_is_equivalent_inside_and_outside_sandbox() -> TestResult {
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
    let via_sandbox = run_sandboxed("cargo", &["--version"], cwd).await?;
    let direct = run_direct("cargo", &["--version"], cwd).await?;

    assert_eq!(via_sandbox.status.code(), direct.status.code());
    assert_eq!(via_sandbox.status.success(), direct.status.success());
    let stdout = String::from_utf8_lossy(&via_sandbox.stdout);
    assert!(
        stdout.contains("cargo"),
        "沙箱内诊断文本必须可解析且含 cargo: {stdout}"
    );
    assert_eq!(
        via_sandbox.stdout, direct.stdout,
        "cargo --version 的 stdout 必须逐字节相等"
    );
    Ok(())
}

/// G7-4:生产 CI 门 args 的**判决**在沙箱内外一致(沙箱放行 ⇒ 不得出现策略类拒绝)。
///
/// WHY 不真的 spawn:`cargo test --locked --workspace` 会在测试内嵌套全量构建。
/// 这里用「不存在的工作目录」让 spawn 必然失败 —— 于是错误变体本身即判决探针:
/// 判决放行 ⇒ `SandboxError`(启动失败);判决拒绝 ⇒ `CommandBlocked`。
#[test]
fn g7_production_ci_gate_args_get_the_same_verdict_inside_and_outside_sandbox() -> TestResult {
    let policy = ci_gate_sandbox_policy();
    let nonexistent = Path::new("Z:\\chimera-wv8-nonexistent-cwd");
    let mut sandbox = build_sandbox();
    let cases: [&[&str]; 2] = [&PRODUCTION_CARGO_TEST_ARGS, &PRODUCTION_CARGO_CLIPPY_ARGS];

    for args in cases {
        // 沙箱外判决(纯策略层,生产 P6 路径同源)
        let outside = validate_command_verdict("cargo", args, policy);
        assert!(
            outside.is_ok(),
            "生产 args {args:?} 必须被策略放行(不得命中 blocked_patterns)"
        );

        // 沙箱内判决(经 audit_and_spawn)
        let command = sandbox_command("cargo", args, nonexistent);
        match sandbox.audit_and_spawn(command, SandboxStdio::Piped) {
            Err(SecCoreError::SandboxError(_)) => {}
            Err(SecCoreError::CommandBlocked {
                attack_type,
                detail,
            }) => panic!("沙箱内判决与沙箱外分叉: {args:?} 被拦截({attack_type:?}: {detail})"),
            Err(other) => panic!("沙箱内必须只因 spawn 失败而报错,实际: {other:?}"),
            Ok(_) => panic!("不存在的 cwd 不可能 spawn 成功: {args:?}"),
        }
    }
    Ok(())
}

/// G7-5:生产 args 与 `gate.rs` 源文一致(防「测试里的 args 与生产漂移」)。
#[test]
fn g7_production_args_match_gate_rs_source() -> TestResult {
    let gate_source = std::fs::read_to_string(ci_gate_dir().join("gate.rs"))?;
    assert!(
        gate_source.contains("[\"test\", \"--locked\", \"--workspace\", \"--\", \"--quiet\"]"),
        "gate.rs 的 cargo test args 已漂移,本测试的 PRODUCTION_CARGO_TEST_ARGS 必须同步"
    );
    for token in ["\"clippy\"", "\"--all-targets\"", "\"-D\"", "\"warnings\""] {
        assert!(
            gate_source.contains(token),
            "gate.rs 的 cargo clippy args 已漂移(缺 {token}),本测试必须同步"
        );
    }
    Ok(())
}

/// G8-1:未授权 program ⇒ 沙箱**显式失败**(零子进程)。
#[test]
fn g8_unauthorized_program_is_rejected_explicitly() -> TestResult {
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sandbox = build_sandbox();
    for program in ["powershell.exe", "sh", "tasklist", "curl"] {
        match sandbox.audit_and_spawn(sandbox_command(program, &[], cwd), SandboxStdio::Piped) {
            Err(SecCoreError::CommandBlocked { .. }) => {}
            Ok(_) => panic!("未授权 program {program} 必须被拒绝,实际 spawn 成功"),
            Err(other) => {
                panic!("未授权 program {program} 必须映射 CommandBlocked,实际: {other:?}")
            }
        }
    }
    Ok(())
}

/// G8-2:含 blocked_patterns 的 args ⇒ 沙箱**显式失败**。
#[test]
fn g8_blocked_pattern_args_are_rejected_explicitly() -> TestResult {
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut sandbox = build_sandbox();
    for args in [
        vec!["a | b"],
        vec!["a; b"],
        vec!["$(id)"],
        vec!["`id`"],
        vec!["../x"],
    ] {
        match sandbox.audit_and_spawn(sandbox_command("git", &args, cwd), SandboxStdio::Piped) {
            Err(SecCoreError::CommandBlocked { .. }) => {}
            Ok(_) => panic!("含拦截模式的 args {args:?} 必须被拒绝,实际 spawn 成功"),
            Err(other) => panic!("拦截模式必须映射 CommandBlocked,实际: {other:?}"),
        }
    }
    Ok(())
}

/// G8-3:策略退化(`blocked_patterns` 空)⇒ 沙箱**显式失败**,绝不 fallback 裸进程。
#[test]
fn g8_degraded_policy_is_rejected_explicitly() -> TestResult {
    let cwd = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut env_policy = EnvPolicy::default_secure();
    for key in CI_GATE_SANDBOX_ENV_ALLOWLIST {
        env_policy = env_policy.allow_env(key);
    }
    let mut degraded = Sandbox::new(
        seccore::policy::CommandPolicy::new().allow_command("git"),
        env_policy,
    );
    match degraded.audit_and_spawn(
        sandbox_command("git", &["rev-parse", "HEAD"], cwd),
        SandboxStdio::Piped,
    ) {
        Err(SecCoreError::PolicyViolation(_)) => {}
        Ok(_) => panic!("退化策略必须显式失败,实际 spawn 成功(fallback 裸进程)"),
        Err(other) => panic!("退化策略必须映射 PolicyViolation,实际: {other:?}"),
    }
    Ok(())
}

/// 非注释行中 `Command::new(` 的行号(1-based)。
fn bare_command_new_lines(source: &str) -> Vec<usize> {
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .filter(|(_, line)| line.contains("Command::new("))
        .map(|(index, _)| index + 1)
        .collect()
}

/// G8-4:出口内**无 fallback 裸进程分支** —— 源码结构锁。
///
/// 判据:① `ci_gate/*.rs` 内除 `sandbox_exit.rs` 外,裸 `Command::new(` 调用点 = 0;
/// ② `sandbox_exit.rs` 内的每一处 `Command::new(` 都必须落在 `#[cfg(test)]` 作用域
/// (test-only 构造器或测试模块)内 —— 生产码零裸进程构造。
#[test]
fn g8_no_bare_process_construction_outside_test_only_scope() -> TestResult {
    let mut offenders: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(ci_gate_dir())? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("rs") {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_string();
        let source = std::fs::read_to_string(&path)?;
        let sites = bare_command_new_lines(&source);
        if name != "sandbox_exit.rs" {
            if !sites.is_empty() {
                offenders.push(format!("{name}: {sites:?}"));
            }
            continue;
        }

        // 反假绿:出口文件必须真的被扫到调用点,否则本锁等于没扫。
        assert!(
            !sites.is_empty(),
            "sandbox_exit.rs 必须仍持有 test-only 构造点;若为 0 说明扫描口径失效"
        );
        let lines: Vec<&str> = source.lines().collect();
        let tests_mod_line = lines
            .iter()
            .enumerate()
            .find(|(index, line)| {
                line.trim_start().starts_with("mod tests")
                    && index
                        .checked_sub(1)
                        .and_then(|previous| lines.get(previous))
                        .is_some_and(|previous| previous.trim() == "#[cfg(test)]")
            })
            .map(|(index, _)| index + 1)
            .unwrap_or(usize::MAX);
        for site in sites {
            let scoped = site > tests_mod_line
                || (1..site).rev().take(4).any(|line| {
                    lines
                        .get(line - 1)
                        .is_some_and(|text| text.trim() == "#[cfg(test)]")
                });
            if !scoped {
                offenders.push(format!("sandbox_exit.rs:{site} 生产码裸 Command::new"));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "生产码不得存在裸进程构造(零 fallback): {offenders:?}"
    );
    Ok(())
}

/// G8-5:env 白名单是**显式具名枚举**,不得放宽成「继承全部父进程环境」。
#[test]
fn g8_env_allowlist_is_explicit_and_narrow() -> TestResult {
    let expected = [
        "PATH",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "TEMP",
        "TMP",
        "USERPROFILE",
        "HOME",
        "TMPDIR",
    ];
    assert_eq!(
        CI_GATE_SANDBOX_ENV_ALLOWLIST.as_slice(),
        expected.as_slice(),
        "env 白名单必须恰为探针验证过的 8 项;放宽即等于取消沙箱"
    );

    // 白名单之外的变量必须被沙箱 env 策略拒绝(零信任最小权限)。
    let mut env_policy = EnvPolicy::default_secure();
    for key in CI_GATE_SANDBOX_ENV_ALLOWLIST {
        env_policy = env_policy.allow_env(key);
    }
    let mut hostile = HashMap::new();
    hostile.insert("CHIMERA_UNLISTED".to_string(), "x".to_string());
    assert!(
        seccore::policy::validate_env(&hostile, &env_policy).is_err(),
        "非白名单 env 必须被拒绝"
    );
    Ok(())
}
